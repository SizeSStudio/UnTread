//! Device pairing and auth (§触6.7). The hub keeps only public keys; invite secrets only as sha256.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use ut_protocol::api::types::{
    AuthProof, DeviceId, DeviceRole, HubId, PairRequest, PairResult, SecretToken, auth_transcript,
};
use ut_protocol::api::views::EntityKind;

use crate::lane::{wire_parse, wire_str};
use crate::store::{ChangeOp, WriteTx};

/// Invites expire after 10 minutes and work once (`device_invites.expires_at`).
pub const INVITE_TTL_MS: i64 = 10 * 60 * 1000;

/// `device_id = "dev_" + hex(sha256(public_key))[..16 bytes]`. Opaque to clients.
pub fn device_id_for(public_key: &[u8; 32]) -> DeviceId {
    DeviceId(format!(
        "dev_{}",
        hex::encode(&Sha256::digest(public_key)[..16])
    ))
}

pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    // getrandom only fails if the OS has no entropy source; there is no safe fallback for secrets.
    if let Err(e) = getrandom::fill(&mut b) {
        panic!("OS randomness unavailable: {e}");
    }
    b
}

fn secret_hash(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

/// Creates an invite; returns the one-time secret (shown once, never stored) and its expiry.
pub(crate) fn create_invite(
    tx: &WriteTx<'_>,
    role: DeviceRole,
    created_by: &DeviceId,
) -> rusqlite::Result<(SecretToken, i64)> {
    let secret = SecretToken(B64URL.encode(random_bytes::<32>()));
    let expires_at = tx.now() + INVITE_TTL_MS;
    tx.prepare_cached(
        "INSERT INTO device_invites(secret_hash, role, created_by, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        secret_hash(&secret.0),
        wire_str(&role),
        created_by.0,
        tx.now(),
        expires_at
    ])?;
    Ok((secret, expires_at))
}

/// Builds `untread://pair?hub=<id>&relay=<url>&pub=<b64>#<secret>` (the format `ut-client` parses).
pub(crate) fn invite_link(
    hub: &HubId,
    url: &str,
    hub_pub_b64: &str,
    secret: &SecretToken,
) -> SecretToken {
    let mut u = match url::Url::parse("untread://pair") {
        Ok(u) => u,
        Err(_) => return SecretToken(String::new()),
    };
    u.query_pairs_mut()
        .append_pair("hub", &hub.0)
        .append_pair("relay", url)
        .append_pair("pub", hub_pub_b64);
    u.set_fragment(Some(&secret.0));
    SecretToken(u.to_string())
}

fn decode_pub(b64: &str) -> Option<[u8; 32]> {
    let bytes = B64.decode(b64.trim()).ok()?;
    let key: [u8; 32] = bytes.try_into().ok()?;
    VerifyingKey::from_bytes(&key).ok()?;
    Some(key)
}

fn audit(
    tx: &WriteTx<'_>,
    device: Option<&str>,
    action: &str,
    actor: &str,
    detail: Option<&str>,
) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO device_audit(ts, device_id, action, actor, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![tx.now(), device, action, actor, detail])?;
    Ok(())
}

pub(crate) fn audit_in_tx(
    tx: &WriteTx<'_>,
    device: &DeviceId,
    action: &str,
    actor: &str,
    detail: Option<&str>,
) -> rusqlite::Result<()> {
    audit(tx, Some(&device.0), action, actor, detail)
}

/// Emits `device` (and `node` for node devices) so lists refresh.
pub(crate) fn emit_device(
    tx: &WriteTx<'_>,
    device: &DeviceId,
    role: DeviceRole,
) -> rusqlite::Result<()> {
    tx.emit(EntityKind::Device, &device.0, ChangeOp::Upsert)?;
    if role == DeviceRole::Node {
        tx.emit(EntityKind::Node, &device.0, ChangeOp::Upsert)?;
    }
    Ok(())
}

/// Consumes an invite and records the device. The role comes from the invite, never the request.
/// Retrying the same request after success answers `Paired` again.
pub(crate) fn pair(
    tx: &WriteTx<'_>,
    req: &PairRequest,
    hub: &HubId,
) -> rusqlite::Result<PairResult> {
    let rejected = |reason: &str| PairResult::Rejected {
        reason: reason.into(),
    };
    let Some(key) = decode_pub(&req.public_key) else {
        return Ok(rejected("public key is not a valid Ed25519 key"));
    };
    let device = device_id_for(&key);
    let invite: Option<(i64, String, i64, Option<String>)> = tx
        .prepare_cached(
            "SELECT id, role, expires_at, used_by FROM device_invites WHERE secret_hash = ?1",
        )?
        .query_row([secret_hash(&req.invite_secret.0)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((invite_id, role, expires_at, used_by)) = invite else {
        audit(tx, None, "auth_failed", "pair", Some("unknown invite"))?;
        return Ok(rejected("invite is invalid or expired"));
    };
    let role: DeviceRole = wire_parse(&role).unwrap_or(DeviceRole::Client);
    match used_by {
        Some(u) if u == device.0 => {
            return Ok(PairResult::Paired {
                device_id: device,
                hub_id: hub.clone(),
                role,
            });
        }
        Some(_) => return Ok(rejected("invite already used")),
        None if expires_at <= tx.now() => return Ok(rejected("invite is invalid or expired")),
        None => {}
    }
    let name: String = req.name.chars().take(64).collect();
    let platform: String = req.platform.chars().take(32).collect();
    // A removed device that pairs again with a fresh invite comes back with the invite's role.
    tx.prepare_cached(
        "INSERT INTO devices(id, public_key, name, platform, role, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, platform = excluded.platform,
                                       role = excluded.role, removed_at = NULL, removed_by = NULL",
    )?
    .execute(params![
        device.0,
        B64.encode(key),
        name,
        platform,
        wire_str(&role),
        tx.now()
    ])?;
    tx.prepare_cached("UPDATE device_invites SET used_at = ?2, used_by = ?3 WHERE id = ?1")?
        .execute(params![invite_id, tx.now(), device.0])?;
    audit(
        tx,
        Some(&device.0),
        "paired",
        "invite",
        Some(&wire_str(&role)),
    )?;
    emit_device(tx, &device, role)?;
    Ok(PairResult::Paired {
        device_id: device,
        hub_id: hub.clone(),
        role,
    })
}

/// Result of checking an `AuthProof`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuthCheck {
    Ok { device: DeviceId, role: DeviceRole },
    Revoked,
    Failed,
}

/// Verifies the device's signature over this channel's transcript (read-only).
pub(crate) fn check_auth(
    c: &Connection,
    proof: &AuthProof,
    handshake_hash: &[u8; 32],
    hub: &HubId,
    nonce: &[u8],
) -> rusqlite::Result<AuthCheck> {
    let row: Option<(String, String, Option<i64>)> = c
        .prepare_cached("SELECT public_key, role, removed_at FROM devices WHERE id = ?1")?
        .query_row([&proof.device_id.0], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((public_key, role, removed)) = row else {
        return Ok(AuthCheck::Failed);
    };
    if removed.is_some() {
        return Ok(AuthCheck::Revoked);
    }
    let Some(key) = decode_pub(&public_key).and_then(|k| VerifyingKey::from_bytes(&k).ok()) else {
        return Ok(AuthCheck::Failed);
    };
    let Some(sig) = B64
        .decode(proof.signature.trim())
        .ok()
        .and_then(|b| <[u8; 64]>::try_from(b).ok())
        .map(|b| Signature::from_bytes(&b))
    else {
        return Ok(AuthCheck::Failed);
    };
    let transcript = auth_transcript(handshake_hash, hub, nonce);
    if key.verify(&transcript, &sig).is_err() {
        return Ok(AuthCheck::Failed);
    }
    Ok(AuthCheck::Ok {
        device: proof.device_id.clone(),
        role: wire_parse(&role).unwrap_or(DeviceRole::Client),
    })
}

/// Records a failed auth and, on success, `last_seen`.
pub(crate) fn note_auth(tx: &WriteTx<'_>, device: &DeviceId, ok: bool) -> rusqlite::Result<()> {
    if ok {
        tx.prepare_cached("UPDATE devices SET last_seen = ?2 WHERE id = ?1")?
            .execute(params![device.0, tx.now()])?;
    } else {
        audit(tx, Some(&device.0), "auth_failed", "auth", None)?;
    }
    Ok(())
}
