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
//! - Verification checks HMAC-SHA256 in constant time, expiry, revocation, and exact agreement
//!   between signed claims and the `bridge_tokens` row.

use std::fmt;
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use ut_protocol::api::policy::{self, Venue};
use ut_protocol::api::types::{
    Attempt, DeviceId, Epoch, LaneId, OriginKind, RunId, SecretToken, SelfScope, TsMs,
};
use ut_protocol::node::BridgeGrant;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::store::{Store, StoreError, now_ms};

type HmacSha256 = Hmac<Sha256>;

const TOKEN_PREFIX: &str = "ut1";
const HMAC_DOMAIN: &[u8] = b"ut-bridge-token/v1:";

/// Default bridge token lifetime (1 hour). Long runs can be refreshed only by starting a new run.
pub const DEFAULT_TOKEN_TTL_MS: i64 = 60 * 60 * 1000;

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

    /// Creates a signer from an existing 32-byte secret key (e.g. derived from `hub.key`).
    pub fn from_key(key: [u8; 32]) -> Self {
        Self { key }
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

/// Parameters required to mint a run-bound bridge token.
#[derive(Debug, Clone)]
pub struct IssueTokenRequest {
    pub lane: LaneId,
    pub run_id: RunId,
    pub origin_kind: OriginKind,
    pub venue: Venue,
    pub epoch: Option<Epoch>,
    pub attempt: Attempt,
    pub node_id: DeviceId,
    /// Optional explicit TTL in ms; defaults to [`DEFAULT_TOKEN_TTL_MS`].
    pub ttl_ms: Option<i64>,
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
}

impl fmt::Debug for TokenAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenAuthority")
            .field("store", &self.store)
            .field("signer", &self.signer)
            .finish()
    }
}

impl TokenAuthority {
    pub fn new(store: Store, signer: TokenSigner) -> Self {
        Self {
            store,
            signer: Arc::new(signer),
        }
    }

    /// Mints a new bridge token for a single run, computing and freezing `self_scope` via
    /// [`policy::self_scope`]. Persists only `sha256(token)` in `bridge_tokens`.
    pub async fn issue(&self, req: IssueTokenRequest) -> Result<BridgeGrant, TokenError> {
        let ttl_ms = req.ttl_ms.unwrap_or(DEFAULT_TOKEN_TTL_MS).max(1_000);
        let scope = policy::self_scope(req.origin_kind, req.venue);

        let mut jti_bytes = [0u8; 16];
        getrandom::fill(&mut jti_bytes).map_err(|e| TokenError::Random(e.to_string()))?;
        let jti = hex::encode(jti_bytes);

        let issued_at = now_ms();
        let expires_at = issued_at.saturating_add(ttl_ms);
        // Round up to next whole second so `exp` in seconds is never earlier than `expires_at` ms.
        let exp_secs = u64::try_from((expires_at.max(0) + 999) / 1_000).unwrap_or(0);

        let claims = WireClaims {
            lane: req.lane.0.clone(),
            run: req.run_id.0.clone(),
            source: origin_to_str(req.origin_kind).to_owned(),
            venue: venue_to_str(req.venue).to_owned(),
            self_scope: scope_to_str(scope).to_owned(),
            epoch: req.epoch,
            attempt: req.attempt,
            node: req.node_id.0.clone(),
            exp: exp_secs,
            jti,
        };

        let payload_bytes = serde_json::to_vec(&claims).map_err(StoreError::from)?;
        let sig = self.signer.sign(&payload_bytes);
        let token_str = format!(
            "{TOKEN_PREFIX}.{}.{}",
            hex::encode(&payload_bytes),
            hex::encode(sig)
        );
        let token_hash = sha256_hex(token_str.as_bytes());
        let token = SecretToken(token_str);

        let lane = req.lane.0;
        let run_id = req.run_id.0;
        let origin_s = origin_to_str(req.origin_kind).to_owned();
        let venue_s = venue_to_str(req.venue).to_owned();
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

    /// Verifies signature, expiry, revocation status, and DB binding for `token`.
    /// Passing `now_override_ms = Some(ts)` is supported for deterministic expiry tests.
    pub async fn verify(
        &self,
        token: &SecretToken,
        now_override_ms: Option<TsMs>,
    ) -> Result<VerifiedRun, TokenError> {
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

        let now = now_override_ms.unwrap_or_else(now_ms);
        let now_secs = u64::try_from(now.max(0) / 1_000).unwrap_or(0);
        if claims.exp <= now_secs {
            return Err(TokenError::Expired);
        }

        let token_hash = sha256_hex(trimmed.as_bytes());
        let row = self
            .store
            .read(move |conn| {
                let rec = conn
                    .query_row(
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
                    .map_err(StoreError::from)?;
                Ok::<_, TokenError>(rec)
            })
            .await?;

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

        Ok(VerifiedRun {
            lane: LaneId(row.lane),
            run_id: RunId(row.run_id),
            origin_kind,
            venue,
            self_scope,
            epoch: row.epoch,
            attempt: row.attempt,
            node_id: DeviceId(row.node_id),
            issued_at: row.issued_at,
            expires_at: row.expires_at,
        })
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
