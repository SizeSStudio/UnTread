//! Bridge token signing, storage (SHA-256 hash only), verification, and revocation (12 §3.2).
//!
//! One token per run: issued when a session starts (`StartSession.bridge`) or a new run begins
//! (`Prompt.bridge` with `interject = false`). Interjections (`interject = true`) reuse the active
//! run's token, so an owner interjecting in a timer/job run never upgrades its `origin_kind` or
//! `self_scope`.
//!
//! Security properties:
//! - Token wire format: `ut1.<hex(canonical JSON claims)>.<hex(HMAC-SHA256)>`.
//! - Plaintext token is wrapped in [`SecretToken`] (`Debug` prints `***`, zeroized on drop) and is
//!   never stored in SQLite, logged, or echoed back in MCP responses/errors.
//! - `bridge_tokens` stores only `sha256(token)` plus the frozen `(lane, run_id, origin_kind,
//!   venue, self_scope, epoch, attempt, node_id, expires_at)` claims.
//! - Verification checks HMAC-SHA256 in constant time, revocation, exact agreement between signed
//!   claims and the `bridge_tokens` row, and that the run is still live (※ review #7, #8): the
//!   `runs` row is `starting`/`running` with the same lane/attempt/origin/node, and a seat-lane
//!   token's epoch is still the seat's. A run that ends or a seat that moves kills its token at once;
//!   a live run keeps it however long it takes. [`DEFAULT_TOKEN_MAX_TTL_MS`] is only a backstop.
//! - The HMAC key lives in `$UT_HOME/keys/bridge.key` (0600, created once), so a hub restart does
//!   not invalidate tokens of runs still going (※ review #9). It is not derived from the Noise
//!   `hub.key`, so rotating one never touches the other.

use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use ut_protocol::api::policy::{self, Venue};
use ut_protocol::api::types::{
    Attempt, DeviceId, Domain, Epoch, LaneId, OriginKind, ProjectId, RunId, SecretToken, SelfScope,
    TsMs,
};
use ut_protocol::api::views::ThreadKind;
use ut_protocol::node::BridgeGrant;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::store::{Store, StoreError, now_ms};

type HmacSha256 = Hmac<Sha256>;

const TOKEN_PREFIX: &str = "ut1";
const HMAC_DOMAIN: &[u8] = b"ut-bridge-token/v1:";

/// Backstop lifetime (24 h, configurable via [`TokenAuthority::with_max_ttl`]). The real lifetime is
/// the run's: verification fails the moment the run ends or the seat epoch moves (※ review #7, #8).
pub const DEFAULT_TOKEN_MAX_TTL_MS: i64 = 24 * 60 * 60 * 1000;

/// `$UT_HOME/keys/bridge.key`, relative to `$UT_HOME`.
pub const BRIDGE_KEY_REL_PATH: &str = "keys/bridge.key";

/// Errors returned while issuing, verifying, or revoking bridge tokens.
/// Never carries the raw token value.
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    #[error("malformed bridge token")]
    Malformed,
    #[error("invalid bridge token signature")]
    InvalidSignature,
    #[error("bridge token not recognized")]
    Unknown,
    #[error("bridge token expired")]
    Expired,
    #[error("bridge token revoked ({0})")]
    Revoked(String),
    #[error("bridge token claims mismatch")]
    ClaimsMismatch,
    #[error("run is not active")]
    RunNotActive,
    #[error("seat epoch changed")]
    EpochChanged,
    #[error("run does not match the token request ({0})")]
    RunMismatch(&'static str),
    #[error("lane not found")]
    LaneUnknown,
    #[error("bridge key: {0}")]
    Key(String),
    #[error("randomness unavailable: {0}")]
    Random(String),
    #[error("store: {0}")]
    Store(#[from] StoreError),
}

/// 32-byte HMAC-SHA256 signing key for bridge tokens. Zeroized on drop; never printed in `Debug`.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct TokenSigner {
    key: [u8; 32],
}

impl fmt::Debug for TokenSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenSigner(***)")
    }
}

impl TokenSigner {
    /// Generates a fresh random 256-bit signing key from the OS CSPRNG.
    pub fn random() -> Result<Self, TokenError> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| TokenError::Random(e.to_string()))?;
        Ok(Self { key })
    }

    /// Creates a signer from an existing 32-byte secret key (tests; production uses
    /// [`TokenSigner::load_or_create`]).
    pub fn from_key(key: [u8; 32]) -> Self {
        Self { key }
    }

    /// `$UT_HOME/keys/bridge.key` under `ut_home`.
    pub fn key_path(ut_home: &Path) -> PathBuf {
        ut_home.join(BRIDGE_KEY_REL_PATH)
    }

    /// Reads the 32-byte key at `path`, or creates it (0600, parent 0700) from the OS CSPRNG on first
    /// start. Never logs or prints the key. Refuses a key file of the wrong length rather than
    /// silently replacing it (that would kill every live run's token).
    ///
    /// The new key is written to a private temp file, synced, then hard-linked to the final name
    /// (round 2 N11): the final name only ever appears with all 32 bytes, so a crash mid-write
    /// cannot leave a 0-byte `bridge.key` that blocks the next start. `link` fails if another start
    /// won the race, and then that key is read instead.
    pub fn load_or_create(path: &Path) -> Result<Self, TokenError> {
        let key_err = |what: &str, e: std::io::Error| TokenError::Key(format!("{what}: {e}"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| key_err("create key dir", e))?;
            restrict_mode(parent, 0o700).map_err(|e| key_err("chmod key dir", e))?;
        }
        if !path.exists() {
            match create_key_file(path) {
                Ok(key) => return Ok(Self { key }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(key_err("create key", e)),
            }
        }
        restrict_mode(path, 0o600).map_err(|e| key_err("chmod key", e))?;
        let mut f = std::fs::File::open(path).map_err(|e| key_err("open key", e))?;
        let mut buf = Vec::with_capacity(33);
        Read::by_ref(&mut f)
            .take(33)
            .read_to_end(&mut buf)
            .map_err(|e| key_err("read key", e))?;
        let mut key = [0u8; 32];
        if buf.len() != key.len() {
            buf.zeroize();
            return Err(TokenError::Key(format!(
                "{} is not 32 bytes; refusing to replace it",
                path.display()
            )));
        }
        key.copy_from_slice(&buf);
        buf.zeroize();
        Ok(Self { key })
    }

    fn sign(&self, payload_bytes: &[u8]) -> [u8; 32] {
        let mut mac = <HmacSha256 as KeyInit>::new_from_slice(&self.key)
            .expect("HMAC-SHA256 accepts any key length");
        mac.update(HMAC_DOMAIN);
        mac.update(payload_bytes);
        mac.finalize().into_bytes().into()
    }

    fn verify_sig(&self, payload_bytes: &[u8], provided_sig: &[u8]) -> bool {
        if provided_sig.len() != 32 {
            return false;
        }
        let expected = self.sign(payload_bytes);
        bool::from(expected.ct_eq(provided_sig))
    }
}

/// Parameters required to mint a run-bound bridge token. Every field is checked against the
/// `runs` / `lanes` rows at issue time; the venue is computed from the lane
/// ([`policy::venue_for_lane`], review #14), never taken from the caller.
#[derive(Debug, Clone)]
pub struct IssueTokenRequest {
    pub lane: LaneId,
    pub run_id: RunId,
    pub origin_kind: OriginKind,
    /// If the caller already computed one (e.g. `RunStart`), it must equal the lane's.
    pub venue: Option<Venue>,
    pub epoch: Option<Epoch>,
    pub attempt: Attempt,
    pub node_id: DeviceId,
    /// Optional backstop lifetime in ms, capped at the authority's max.
    pub ttl_ms: Option<i64>,
}

/// What a run-bound token says, for [`TokenAuthority::sign`].
#[derive(Debug, Clone, Copy)]
pub struct RunTokenFacts<'a> {
    pub lane: &'a LaneId,
    pub run: &'a RunId,
    pub origin_kind: OriginKind,
    pub venue: Venue,
    pub epoch: Option<Epoch>,
    pub attempt: Attempt,
    pub node: &'a DeviceId,
}

/// A signed token plus what goes into its `bridge_tokens` row.
#[derive(Debug, Clone)]
pub struct SignedToken {
    pub token: SecretToken,
    pub token_hash: String,
    pub expires_at: TsMs,
}

/// Reason recorded in `bridge_tokens.revoke_reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevokeReason {
    RunEnded,
    EpochChanged,
    DeviceRemoved,
    Expired,
}

impl RevokeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RunEnded => "run_ended",
            Self::EpochChanged => "epoch_changed",
            Self::DeviceRemoved => "device_removed",
            Self::Expired => "expired",
        }
    }
}

/// Verified identity of a single run obtained from a valid bridge token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRun {
    pub lane: LaneId,
    pub run_id: RunId,
    pub origin_kind: OriginKind,
    pub venue: Venue,
    pub self_scope: SelfScope,
    pub epoch: Option<Epoch>,
    pub attempt: Attempt,
    pub node_id: DeviceId,
    pub issued_at: TsMs,
    pub expires_at: TsMs,
}

/// Signed claims inside the `ut1.<hex>.<sig>` token. Field names (`lane`, `run`, `source`, `exp`)
/// stay compatible with `ut-node/src/bridge.rs` `TokenClaims`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WireClaims {
    lane: String,
    run: String,
    source: String,
    venue: String,
    self_scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    epoch: Option<u64>,
    attempt: u32,
    node: String,
    /// Expiration timestamp in Unix seconds (matches `bridge.rs`).
    exp: u64,
    /// Unique per-token nonce so two issuances never collide.
    jti: String,
}

/// Issues, verifies, and revokes run-scoped MCP bridge tokens backed by `ut.db`'s `bridge_tokens`.
#[derive(Clone)]
pub struct TokenAuthority {
    store: Store,
    signer: Arc<TokenSigner>,
    max_ttl_ms: i64,
}

impl fmt::Debug for TokenAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenAuthority")
            .field("store", &self.store)
            .field("signer", &self.signer)
            .field("max_ttl_ms", &self.max_ttl_ms)
            .finish()
    }
}

impl TokenAuthority {
    pub fn new(store: Store, signer: TokenSigner) -> Self {
        Self {
            store,
            signer: Arc::new(signer),
            max_ttl_ms: DEFAULT_TOKEN_MAX_TTL_MS,
        }
    }

    /// Overrides the backstop lifetime (config). Live-run checks still apply on every call.
    pub fn with_max_ttl(mut self, max_ttl_ms: i64) -> Self {
        self.max_ttl_ms = max_ttl_ms.max(1_000);
        self
    }

    /// Mints a new bridge token for a single run, computing and freezing the venue (from the lane)
    /// and `self_scope` (via [`policy::self_scope`]). Persists only `sha256(token)`.
    ///
    /// The run must already be claimed (`runs` row `starting`/`running`) with the same lane, origin,
    /// attempt and epoch; its `node_id`, if set, must be `req.node_id`.
    /// Signs a token for facts the caller has already checked against `runs` / `lanes` (the run
    /// launcher, inside its own transaction) and returns it with the hash and expiry to store in
    /// `bridge_tokens`. [`Self::issue`] is the checked, self-storing form.
    pub fn sign(
        &self,
        facts: &RunTokenFacts<'_>,
        issued_at: TsMs,
        ttl_ms: i64,
    ) -> Result<SignedToken, TokenError> {
        let ttl_ms = ttl_ms.clamp(1_000, self.max_ttl_ms);
        let mut jti_bytes = [0u8; 16];
        getrandom::fill(&mut jti_bytes).map_err(|e| TokenError::Random(e.to_string()))?;
        let expires_at = issued_at.saturating_add(ttl_ms);
        // Round up to next whole second so `exp` in seconds is never earlier than `expires_at` ms.
        let exp_secs = u64::try_from((expires_at.max(0) + 999) / 1_000).unwrap_or(0);
        let claims = WireClaims {
            lane: facts.lane.0.clone(),
            run: facts.run.0.clone(),
            source: origin_to_str(facts.origin_kind).to_owned(),
            venue: venue_to_str(facts.venue).to_owned(),
            self_scope: scope_to_str(policy::self_scope(facts.origin_kind, facts.venue)).to_owned(),
            epoch: facts.epoch,
            attempt: facts.attempt,
            node: facts.node.0.clone(),
            exp: exp_secs,
            jti: hex::encode(jti_bytes),
        };
        let payload_bytes = serde_json::to_vec(&claims).map_err(StoreError::from)?;
        let sig = self.signer.sign(&payload_bytes);
        let token_str = format!(
            "{TOKEN_PREFIX}.{}.{}",
            hex::encode(&payload_bytes),
            hex::encode(sig)
        );
        Ok(SignedToken {
            token_hash: sha256_hex(token_str.as_bytes()),
            token: SecretToken(token_str),
            expires_at,
        })
    }

    pub async fn issue(&self, req: IssueTokenRequest) -> Result<BridgeGrant, TokenError> {
        let ttl_ms = req
            .ttl_ms
            .unwrap_or(self.max_ttl_ms)
            .clamp(1_000, self.max_ttl_ms);

        let facts = {
            let lane = req.lane.0.clone();
            let run = req.run_id.0.clone();
            self.store
                .read(move |conn| {
                    let lane_row: Option<(String, String, Option<String>)> = conn
                        .query_row(
                            "SELECT kind, domain, project_id FROM lanes WHERE id = ?1",
                            params![lane],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .optional()
                        .map_err(StoreError::from)?;
                    let run_row = load_run(conn, &run)?;
                    Ok::<_, TokenError>((lane_row, run_row))
                })
                .await?
        };
        // A lane with no row, or whose kind / domain cannot be read, is refused outright rather
        // than given a venue (round 2: never fall through to `Client`).
        let (Some((kind_s, domain_s, project)), run_row) = facts else {
            return Err(TokenError::LaneUnknown);
        };
        let kind: ThreadKind = parse_snake(&kind_s).ok_or(TokenError::LaneUnknown)?;
        let domain: Domain = parse_snake(&domain_s).ok_or(TokenError::LaneUnknown)?;
        // The one venue rule (hub-core #361, round 2 N1): a lane with a project is the workbench,
        // only the owner's own DM is a DM, personal tasks / actions and other people's DMs get the
        // narrowest venue.
        let project = project.map(ProjectId);
        let venue = policy::venue_for_lane(&req.lane, kind, domain, project.as_ref());
        if req.venue.is_some_and(|v| v != venue) {
            return Err(TokenError::RunMismatch("venue"));
        }
        let run = run_row.ok_or(TokenError::RunNotActive)?;
        if !run.active() {
            return Err(TokenError::RunNotActive);
        }
        if run.lane != req.lane.0 {
            return Err(TokenError::RunMismatch("lane"));
        }
        if run.origin_kind != origin_to_str(req.origin_kind) {
            return Err(TokenError::RunMismatch("origin"));
        }
        if run.attempt != req.attempt {
            return Err(TokenError::RunMismatch("attempt"));
        }
        if run.epoch != req.epoch {
            return Err(TokenError::RunMismatch("epoch"));
        }
        if run.node_id.as_ref().is_some_and(|n| *n != req.node_id.0) {
            return Err(TokenError::RunMismatch("node"));
        }

        let scope = policy::self_scope(req.origin_kind, venue);
        let issued_at = now_ms();
        let SignedToken {
            token,
            token_hash,
            expires_at,
        } = self.sign(
            &RunTokenFacts {
                lane: &req.lane,
                run: &req.run_id,
                origin_kind: req.origin_kind,
                venue,
                epoch: req.epoch,
                attempt: req.attempt,
                node: &req.node_id,
            },
            issued_at,
            ttl_ms,
        )?;

        let lane = req.lane.0;
        let run_id = req.run_id.0;
        let origin_s = origin_to_str(req.origin_kind).to_owned();
        let venue_s = venue_to_str(venue).to_owned();
        let scope_s = scope_to_str(scope).to_owned();
        let epoch_i64 = req.epoch.map(|e| e as i64);
        let attempt_i64 = i64::from(req.attempt);
        let node_id = req.node_id.0;

        self.store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO bridge_tokens(
                         token_hash, lane, run_id, origin_kind, venue, self_scope,
                         epoch, attempt, node_id, issued_at, expires_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        token_hash,
                        lane,
                        run_id,
                        origin_s,
                        venue_s,
                        scope_s,
                        epoch_i64,
                        attempt_i64,
                        node_id,
                        issued_at,
                        expires_at,
                    ],
                )
                .map_err(StoreError::from)?;
                Ok::<_, TokenError>(())
            })
            .await?;

        Ok(BridgeGrant { token, expires_at })
    }

    /// Verifies signature, backstop expiry, revocation, DB binding, and that the run is still live
    /// (run active with matching lane/attempt/origin/node; seat-lane epoch unchanged).
    /// Passing `now_override_ms = Some(ts)` is supported for deterministic expiry tests.
    pub async fn verify(
        &self,
        token: &SecretToken,
        now_override_ms: Option<TsMs>,
    ) -> Result<VerifiedRun, TokenError> {
        let now = now_override_ms.unwrap_or_else(now_ms);
        let (claims, token_hash) = self.parse_signed(token, now)?;
        let run_key = claims.run.clone();
        let (row, run_row, seat_epoch) = self
            .store
            .read(move |conn| {
                let rec = load_token_row(conn, &token_hash)?;
                let run_row = load_run(conn, &run_key)?;
                let seat_epoch = load_seat_epoch(conn)?;
                Ok::<_, TokenError>((rec, run_row, seat_epoch))
            })
            .await?;
        let checked = check_row(row, &claims, now)?;
        let row = &checked.row;

        // The token lives exactly as long as its run (※ review #7, #8).
        let run = run_row.ok_or(TokenError::RunNotActive)?;
        if !run.active() {
            return Err(TokenError::RunNotActive);
        }
        if run.lane != row.lane
            || run.attempt != row.attempt
            || run.origin_kind != row.origin_kind
            || run.epoch != row.epoch
            || run.node_id.as_ref().is_some_and(|n| *n != row.node_id)
        {
            return Err(TokenError::ClaimsMismatch);
        }
        if let Some(epoch) = row.epoch
            && seat_epoch != Some(epoch)
        {
            return Err(TokenError::EpochChanged);
        }
        Ok(checked.into_verified())
    }

    /// A warm session's token (`run_id = warm:<attempt>`, `node::warm`), for `tools/list` only: it has no
    /// run, so [`Self::verify`] refuses it and with it every `tools/call`. It lists while its session
    /// generation is the lane's current, still open one on `caller` and the seat is still on its epoch.
    /// Once a run binds the session the token is revoked (`bound`), and the run's own token takes over.
    pub async fn verify_warm_list(
        &self,
        token: &SecretToken,
        caller: &DeviceId,
        now_override_ms: Option<TsMs>,
    ) -> Result<VerifiedRun, TokenError> {
        let now = now_override_ms.unwrap_or_else(now_ms);
        let (claims, token_hash) = self.parse_signed(token, now)?;
        if !claims.run.starts_with(WARM_RUN_PREFIX) {
            return Err(TokenError::RunNotActive);
        }
        let (lane, attempt) = (claims.lane.clone(), claims.attempt);
        let (row, session, current, seat_epoch) = self
            .store
            .read(move |conn| {
                let rec = load_token_row(conn, &token_hash)?;
                let session: Option<(String, Option<i64>)> = conn
                    .query_row(
                        "SELECT node_id, epoch FROM lane_sessions
                         WHERE lane = ?1 AND attempt = ?2 AND closed_at IS NULL",
                        params![lane, attempt],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(StoreError::from)?;
                let current: i64 = conn
                    .query_row(
                        "SELECT COALESCE(MAX(attempt), 0) FROM lane_sessions WHERE lane = ?1",
                        params![lane],
                        |r| r.get(0),
                    )
                    .map_err(StoreError::from)?;
                let seat_epoch = load_seat_epoch(conn)?;
                Ok::<_, TokenError>((rec, session, current, seat_epoch))
            })
            .await?;
        let checked = check_row(row, &claims, now)?;
        let row = &checked.row;
        if row.node_id != caller.0 {
            return Err(TokenError::ClaimsMismatch);
        }
        let Some((node, epoch)) = session else {
            return Err(TokenError::RunNotActive);
        };
        if current != i64::from(row.attempt)
            || node != row.node_id
            || epoch.map(|e| e as u64) != row.epoch
        {
            return Err(TokenError::RunNotActive);
        }
        if let Some(epoch) = row.epoch
            && seat_epoch != Some(epoch)
        {
            return Err(TokenError::EpochChanged);
        }
        Ok(checked.into_verified())
    }

    /// Format, signature and the signed expiry; returns the claims and the token's hash.
    fn parse_signed(
        &self,
        token: &SecretToken,
        now: TsMs,
    ) -> Result<(WireClaims, String), TokenError> {
        let trimmed = token.0.trim();
        let mut parts = trimmed.split('.');
        let Some(prefix) = parts.next() else {
            return Err(TokenError::Malformed);
        };
        let Some(body_hex) = parts.next() else {
            return Err(TokenError::Malformed);
        };
        let Some(sig_hex) = parts.next() else {
            return Err(TokenError::Malformed);
        };
        if prefix != TOKEN_PREFIX || parts.next().is_some() {
            return Err(TokenError::Malformed);
        }

        let payload_bytes = hex::decode(body_hex).map_err(|_| TokenError::Malformed)?;
        let sig_bytes = hex::decode(sig_hex).map_err(|_| TokenError::Malformed)?;

        if !self.signer.verify_sig(&payload_bytes, &sig_bytes) {
            return Err(TokenError::InvalidSignature);
        }

        let claims: WireClaims =
            serde_json::from_slice(&payload_bytes).map_err(|_| TokenError::Malformed)?;

        let now_secs = u64::try_from(now.max(0) / 1_000).unwrap_or(0);
        if claims.exp <= now_secs {
            return Err(TokenError::Expired);
        }
        Ok((claims, sha256_hex(trimmed.as_bytes())))
    }

    /// Revokes all active tokens belonging to `run_id` (e.g. when a run finishes or stops).
    pub async fn revoke_run(
        &self,
        run_id: &RunId,
        reason: RevokeReason,
    ) -> Result<usize, TokenError> {
        let run_id = run_id.0.clone();
        let reason_str = reason.as_str().to_owned();
        self.store
            .write(move |tx| {
                let n = tx
                    .execute(
                        "UPDATE bridge_tokens
                         SET revoked_at = ?1, revoke_reason = ?2
                         WHERE run_id = ?3 AND revoked_at IS NULL",
                        params![tx.now(), reason_str, run_id],
                    )
                    .map_err(StoreError::from)?;
                Ok::<_, TokenError>(n)
            })
            .await
    }

    /// Revokes every active seat-lane token whose `epoch < new_epoch` (seat handoff fencing).
    pub async fn revoke_epoch_before(&self, new_epoch: Epoch) -> Result<usize, TokenError> {
        let new_epoch = new_epoch as i64;
        self.store
            .write(move |tx| {
                let n = tx
                    .execute(
                        "UPDATE bridge_tokens
                         SET revoked_at = ?1, revoke_reason = ?2
                         WHERE epoch IS NOT NULL AND epoch < ?3 AND revoked_at IS NULL",
                        params![tx.now(), RevokeReason::EpochChanged.as_str(), new_epoch],
                    )
                    .map_err(StoreError::from)?;
                Ok::<_, TokenError>(n)
            })
            .await
    }

    /// Revokes all active tokens bound to a removed node device.
    pub async fn revoke_node(&self, node_id: &DeviceId) -> Result<usize, TokenError> {
        let node_id = node_id.0.clone();
        self.store
            .write(move |tx| {
                let n = tx
                    .execute(
                        "UPDATE bridge_tokens
                         SET revoked_at = ?1, revoke_reason = ?2
                         WHERE node_id = ?3 AND revoked_at IS NULL",
                        params![tx.now(), RevokeReason::DeviceRemoved.as_str(), node_id],
                    )
                    .map_err(StoreError::from)?;
                Ok::<_, TokenError>(n)
            })
            .await
    }

    /// Revokes one specific token by its SHA-256 hash.
    pub async fn revoke_token(
        &self,
        token: &SecretToken,
        reason: RevokeReason,
    ) -> Result<bool, TokenError> {
        let hash = sha256_hex(token.0.trim().as_bytes());
        let reason_str = reason.as_str().to_owned();
        self.store
            .write(move |tx| {
                let n = tx
                    .execute(
                        "UPDATE bridge_tokens
                         SET revoked_at = ?1, revoke_reason = ?2
                         WHERE token_hash = ?3 AND revoked_at IS NULL",
                        params![tx.now(), reason_str, hash],
                    )
                    .map_err(StoreError::from)?;
                Ok::<_, TokenError>(n > 0)
            })
            .await
    }
}

/// `bridge_tokens.run_id` of a warm session's token (`node::warm`); never a real run id (`r_…`).
pub(crate) const WARM_RUN_PREFIX: &str = "warm:";

/// A `bridge_tokens` row that exists, is not revoked or expired, agrees with the signed claims, and
/// whose scope is the one policy gives its origin and venue.
struct CheckedRow {
    row: DbTokenRow,
    origin_kind: OriginKind,
    venue: Venue,
    self_scope: SelfScope,
}

impl CheckedRow {
    fn into_verified(self) -> VerifiedRun {
        let row = self.row;
        VerifiedRun {
            lane: LaneId(row.lane),
            run_id: RunId(row.run_id),
            origin_kind: self.origin_kind,
            venue: self.venue,
            self_scope: self.self_scope,
            epoch: row.epoch,
            attempt: row.attempt,
            node_id: DeviceId(row.node_id),
            issued_at: row.issued_at,
            expires_at: row.expires_at,
        }
    }
}

fn check_row(
    row: Option<DbTokenRow>,
    claims: &WireClaims,
    now: TsMs,
) -> Result<CheckedRow, TokenError> {
    let Some(row) = row else {
        return Err(TokenError::Unknown);
    };
    if row.revoked_at.is_some() {
        return Err(TokenError::Revoked(
            row.revoke_reason.unwrap_or_else(|| "revoked".to_owned()),
        ));
    }
    if now >= row.expires_at {
        return Err(TokenError::Expired);
    }

    // Defense in depth: signed wire claims and persisted DB row must match exactly.
    if row.lane != claims.lane
        || row.run_id != claims.run
        || row.origin_kind != claims.source
        || row.venue != claims.venue
        || row.self_scope != claims.self_scope
        || row.epoch != claims.epoch
        || row.attempt != claims.attempt
        || row.node_id != claims.node
    {
        return Err(TokenError::ClaimsMismatch);
    }

    let origin_kind = str_to_origin(&row.origin_kind).ok_or(TokenError::ClaimsMismatch)?;
    let venue = str_to_venue(&row.venue).ok_or(TokenError::ClaimsMismatch)?;
    let self_scope = str_to_scope(&row.self_scope).ok_or(TokenError::ClaimsMismatch)?;
    // Never trust a wider scope than policy allows even if a DB row were hand-edited.
    if self_scope != policy::self_scope(origin_kind, venue) {
        return Err(TokenError::ClaimsMismatch);
    }
    Ok(CheckedRow {
        row,
        origin_kind,
        venue,
        self_scope,
    })
}

fn load_token_row(
    conn: &rusqlite::Connection,
    token_hash: &str,
) -> Result<Option<DbTokenRow>, TokenError> {
    conn.query_row(
        "SELECT lane, run_id, origin_kind, venue, self_scope,
                epoch, attempt, node_id, issued_at, expires_at,
                revoked_at, revoke_reason
         FROM bridge_tokens
         WHERE token_hash = ?1",
        params![token_hash],
        |r| {
            Ok(DbTokenRow {
                lane: r.get(0)?,
                run_id: r.get(1)?,
                origin_kind: r.get(2)?,
                venue: r.get(3)?,
                self_scope: r.get(4)?,
                epoch: r.get::<_, Option<i64>>(5)?.map(|e| e as u64),
                attempt: r.get::<_, i64>(6)? as u32,
                node_id: r.get(7)?,
                issued_at: r.get(8)?,
                expires_at: r.get(9)?,
                revoked_at: r.get(10)?,
                revoke_reason: r.get(11)?,
            })
        },
    )
    .optional()
    .map_err(|e| TokenError::Store(StoreError::from(e)))
}

fn load_seat_epoch(conn: &rusqlite::Connection) -> Result<Option<u64>, TokenError> {
    Ok(conn
        .query_row("SELECT epoch FROM seat WHERE role = 'main'", [], |r| {
            r.get::<_, i64>(0)
        })
        .optional()
        .map_err(StoreError::from)?
        .map(|e| e as u64))
}

/// Re-checks, inside the caller's transaction, that `run` is still live: `runs` row
/// `starting`/`running` with the same lane/attempt/origin/epoch, and for a seat-lane run the seat
/// still on its epoch. Writes on a run's behalf (progress, memory) call it in the same transaction
/// as the write, so a run that ended — or a seat that moved — after `verify` writes nothing
/// (round 2 N10).
pub(crate) fn ensure_run_live(
    conn: &rusqlite::Connection,
    run: &VerifiedRun,
) -> Result<(), TokenError> {
    let facts = load_run(conn, &run.run_id.0)?.ok_or(TokenError::RunNotActive)?;
    if !facts.active() {
        return Err(TokenError::RunNotActive);
    }
    if facts.lane != run.lane.0
        || facts.attempt != run.attempt
        || facts.origin_kind != origin_to_str(run.origin_kind)
        || facts.epoch != run.epoch
    {
        return Err(TokenError::ClaimsMismatch);
    }
    if let Some(epoch) = run.epoch {
        let seat: Option<i64> = conn
            .query_row("SELECT epoch FROM seat WHERE role = 'main'", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(StoreError::from)?;
        if seat.map(|e| e as u64) != Some(epoch) {
            return Err(TokenError::EpochChanged);
        }
    }
    Ok(())
}

/// The facts of a `runs` row the token is bound to.
struct RunFacts {
    lane: String,
    origin_kind: String,
    attempt: u32,
    epoch: Option<u64>,
    node_id: Option<String>,
    status: String,
}

impl RunFacts {
    fn active(&self) -> bool {
        matches!(self.status.as_str(), "starting" | "running")
    }
}

fn load_run(conn: &rusqlite::Connection, run_id: &str) -> Result<Option<RunFacts>, TokenError> {
    conn.query_row(
        "SELECT lane, origin_kind, attempt, epoch, node_id, status FROM runs WHERE id = ?1",
        params![run_id],
        |r| {
            Ok(RunFacts {
                lane: r.get(0)?,
                origin_kind: r.get(1)?,
                attempt: u32::try_from(r.get::<_, i64>(2)?).unwrap_or(u32::MAX),
                epoch: r.get::<_, Option<i64>>(3)?.map(|e| e as u64),
                node_id: r.get(4)?,
                status: r.get(5)?,
            })
        },
    )
    .optional()
    .map_err(|e| TokenError::Store(StoreError::from(e)))
}

/// Parses a snake_case enum stored as plain text (`lanes.kind`, `lanes.domain`).
fn parse_snake<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_owned())).ok()
}

/// Writes a fresh random key to a private temp file next to `path`, then links it into place.
/// `AlreadyExists` = someone else created `path` first (read theirs).
fn create_key_file(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!("tmp-{}", hex::encode(nonce)));
    let mut key = [0u8; 32];
    let result = (|| {
        getrandom::fill(&mut key).map_err(std::io::Error::other)?;
        let mut f = open_new_private(&tmp)?;
        f.write_all(&key)?;
        f.sync_all()?;
        drop(f);
        std::fs::hard_link(&tmp, path)?;
        if let Some(parent) = path.parent()
            && let Ok(dir) = std::fs::File::open(parent)
        {
            // Best effort: make the new directory entry durable too.
            let _ = dir.sync_all();
        }
        Ok(key)
    })();
    let _ = std::fs::remove_file(&tmp);
    // The caller owns the returned copy; wipe this one either way.
    key.zeroize();
    result
}

/// Creates `path` exclusively with mode 0600 (fails with `AlreadyExists` if present).
fn open_new_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn restrict_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let current = std::fs::metadata(path)?.permissions().mode() & 0o777;
        if current & !mode != 0 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

struct DbTokenRow {
    lane: String,
    run_id: String,
    origin_kind: String,
    venue: String,
    self_scope: String,
    epoch: Option<u64>,
    attempt: u32,
    node_id: String,
    issued_at: TsMs,
    expires_at: TsMs,
    revoked_at: Option<TsMs>,
    revoke_reason: Option<String>,
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub(crate) fn origin_to_str(origin: OriginKind) -> &'static str {
    match origin {
        OriginKind::Owner => "owner",
        OriginKind::Job => "job",
        OriginKind::System => "system",
        OriginKind::Other => "other",
    }
}

pub(crate) fn str_to_origin(s: &str) -> Option<OriginKind> {
    match s {
        "owner" => Some(OriginKind::Owner),
        "job" => Some(OriginKind::Job),
        "system" => Some(OriginKind::System),
        "other" => Some(OriginKind::Other),
        _ => None,
    }
}

pub(crate) fn venue_to_str(venue: Venue) -> &'static str {
    match venue {
        Venue::Client => "client",
        Venue::Dm => "dm",
        Venue::Group => "group",
        Venue::Workbench => "workbench",
    }
}

pub(crate) fn str_to_venue(s: &str) -> Option<Venue> {
    match s {
        "client" => Some(Venue::Client),
        "dm" => Some(Venue::Dm),
        "group" => Some(Venue::Group),
        "workbench" => Some(Venue::Workbench),
        _ => None,
    }
}

pub(crate) fn scope_to_str(scope: SelfScope) -> &'static str {
    match scope {
        SelfScope::Full => "full",
        SelfScope::Item => "item",
        SelfScope::None => "none",
    }
}

pub(crate) fn str_to_scope(s: &str) -> Option<SelfScope> {
    match s {
        "full" => Some(SelfScope::Full),
        "item" => Some(SelfScope::Item),
        "none" => Some(SelfScope::None),
        _ => None,
    }
}
