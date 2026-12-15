//! Device pairing link parsing, `PairRequest`/`PairResult` execution, and G5 unpairing
//! (`docs/tech/12-rust-migration.md` §5.1, §7.2 G5).
//!
//! Note: `hub_id` derivation from `pub` (`derive_hub_id`) and the relay `/v1/peer/<hub_id>/<channel_id>`
//! route will be aligned across `ut-protocol`, `ut-node`, and `ut-client` once relay PR #351 merges.
//! Meanwhile `parse_invite_link` already requires `pub` (32-byte base64) and a canonical 32-hex `hub_id`.

use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use thiserror::Error;
use url::Url;
use ut_protocol::PROTOCOL_VERSION;
use ut_protocol::api::types::{
    ChannelHello, ClientOpId, DeviceId, DeviceRole, HubId, PairRequest, PairResult, SecretToken,
};
use ut_protocol::api::{ClientFrame, Command, HubFrame, Reply};

use crate::HubProfileKind;
use crate::connection::{
    ConnectionError, HubEndpoint, HubProfile, is_loopback_or_tailscale_host,
};
use crate::keystore::{DeviceKeyStore, DeviceKeypair, KeystoreError};
use crate::session::{HubTransport, default_desktop_version};
use crate::store::{CacheError, HubCacheStore, is_valid_hub_id};

/// Default timeout waiting for `HubFrame::PairResult` on an async/delayed transport (N6).
pub const DEFAULT_PAIRING_TIMEOUT: Duration = Duration::from_secs(10);

/// Parsed pairing link containing target hub metadata and a zeroizing one-time [`SecretToken`].
#[derive(Debug, Clone)]
pub struct ParsedInviteLink {
    pub hub_id: HubId,
    pub endpoint: HubEndpoint,
    pub kind: HubProfileKind,
    /// One-time invite secret extracted from the URL `#` fragment (redacted in `Debug`).
    pub invite_secret: SecretToken,
}

/// Errors raised while parsing an invite link or completing device pairing.
#[derive(Debug, Error)]
pub enum PairingError {
    #[error("无效的配对链接：{0}")]
    InvalidLink(String),
    #[error("配对链接缺少 `#` 后的一次性配对密钥")]
    MissingSecret,
    #[error("配对链接缺少 `hub` 主标识")]
    MissingHubId,
    #[error("配对链接中的 `hub` 标识非法（期望 32 位小写十六进制）：{0}")]
    InvalidHubId(String),
    #[error("配对链接缺少 `relay` 或 `url` 连接地址")]
    MissingEndpoint,
    #[error("配对链接缺少必填的 `pub` 主静态公钥")]
    MissingHubPublicKey,
    #[error("主静态公钥无效（期望 32 字节 base64）：{0}")]
    InvalidHubPublicKey(String),
    #[error(transparent)]
    Endpoint(#[from] ConnectionError),
    #[error(transparent)]
    Keystore(#[from] KeystoreError),
    #[error("配对传输错误：{0}")]
    Transport(String),
    #[error("主拒绝了配对：{0}")]
    Rejected(String),
    #[error("主返回的 hub_id 与配对链接不一致（期望 {expected}，返回 {actual}）")]
    HubIdMismatch { expected: HubId, actual: HubId },
    #[error(
        "等待主返回 PairResult 超时（{0:?}）；主可能已登记了这台设备，请到设备列表检查并移除残留的设备记录"
    )]
    Timeout(Duration),
    #[error(
        "设备私钥写入钥匙串失败（设备 ID：{device_id}，{}）：{source}",
        if *revoked_on_hub {
            "已向主请求撤销该设备"
        } else {
            "自动撤销失败，请在其他设备上手动移除该设备"
        }
    )]
    KeystoreSaveFailed {
        device_id: DeviceId,
        revoked_on_hub: bool,
        #[source]
        source: KeystoreError,
    },
    #[error(transparent)]
    Cache(#[from] CacheError),
}

/// Outcome of a successful device pairing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDevice {
    pub profile: HubProfile,
    pub device_id: DeviceId,
    pub role: DeviceRole,
}

/// Parses a pairing link of the form:
/// `untread://pair?hub=<32-hex-hub_id>&relay=<wss://... or loopback/Tailscale ws://...>&pub=<base64_32B>#<secret>`
///
/// Requires `pub` (the hub's 32-byte X25519 static public key) unconditionally so Noise NK trust
/// anchoring is never bypassed.
pub fn parse_invite_link(raw: &str) -> Result<ParsedInviteLink, PairingError> {
    let trimmed = raw.trim();
    // The secret fragment never goes through `Url` (its buffers aren't zeroized): split it off first.
    let (head, fragment) = trimmed.split_once('#').unwrap_or((trimmed, ""));
    let parsed = Url::parse(head).map_err(|e| PairingError::InvalidLink(e.to_string()))?;
    let secret = Some(fragment.trim())
        .filter(|s| !s.is_empty())
        .ok_or(PairingError::MissingSecret)?;

    let mut hub_id: Option<String> = None;
    let mut relay_url: Option<String> = None;
    let mut hub_pub_b64: Option<String> = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "hub" | "hub_id" => hub_id = Some(v.into_owned()),
            "relay" | "url" => relay_url = Some(v.into_owned()),
            "pub" | "hub_pub" => hub_pub_b64 = Some(v.into_owned()),
            _ => {}
        }
    }

    let hub_id_str = hub_id
        .filter(|s| !s.trim().is_empty())
        .ok_or(PairingError::MissingHubId)?;
    if !is_valid_hub_id(&hub_id_str) {
        return Err(PairingError::InvalidHubId(hub_id_str));
    }
    let hub_id = HubId(hub_id_str);

    let url_str = relay_url
        .filter(|s| !s.trim().is_empty())
        .ok_or(PairingError::MissingEndpoint)?;
    let pub_b64 = hub_pub_b64
        .filter(|s| !s.trim().is_empty())
        .ok_or(PairingError::MissingHubPublicKey)?;

    let bytes = BASE64
        .decode(pub_b64.as_bytes())
        .map_err(|e| PairingError::InvalidHubPublicKey(e.to_string()))?;
    let key: [u8; 32] = bytes
        .try_into()
        .map_err(|_| PairingError::InvalidHubPublicKey("must be 32 bytes".to_owned()))?;

    let target_url = Url::parse(&url_str).map_err(|e| PairingError::InvalidLink(e.to_string()))?;
    let is_local_or_tailscale = is_loopback_or_tailscale_host(target_url.host_str());

    let endpoint = HubEndpoint::Relay {
        url: url_str,
        hub_static_pub: key,
    };
    let kind = if is_local_or_tailscale {
        HubProfileKind::LocalSelfHosted
    } else {
        HubProfileKind::RemoteCloud
    };

    endpoint.validate()?;
    Ok(ParsedInviteLink {
        hub_id,
        endpoint,
        kind,
        invite_secret: SecretToken(secret.to_owned()),
    })
}

/// Executes pairing against a dedicated `transport` connected to `invite.endpoint` with
/// [`DEFAULT_PAIRING_TIMEOUT`].
pub fn execute_pairing<T: HubTransport>(
    invite: ParsedInviteLink,
    device_name: String,
    platform: String,
    key_store: &DeviceKeyStore,
    transport: &mut T,
) -> Result<PairedDevice, PairingError> {
    execute_pairing_with_timeout(
        invite,
        device_name,
        platform,
        key_store,
        transport,
        DEFAULT_PAIRING_TIMEOUT,
    )
}

/// Executes pairing against a dedicated `transport` connected to `invite.endpoint` (N6):
///
/// 1. Pre-checks `key_store` BEFORE generating a keypair or sending `PairRequest` so an existing
///    key never wastes a one-time invite secret or creates an orphan device on the hub.
/// 2. Generates the fresh Ed25519 keypair in memory ONLY (never writes to `key_store` beforehand).
/// 3. Sends [`ClientFrame::Pair`] and polls for [`HubFrame::PairResult`] until `timeout`.
/// 4. On any failure (transport error, timeout, `Rejected`, `HubIdMismatch`), leaves any
///    pre-existing key in `key_store` completely untouched.
/// 5. Only upon receiving a matching `PairResult::Paired` stores the key via
///    [`DeviceKeyStore::store_if_absent`]. If persisting to the keychain fails, attempts to
///    authenticate with the in-memory keypair and send `Command::DeviceRemove` to revoke the
///    orphan device on the hub, then returns [`PairingError::KeystoreSaveFailed`] carrying the
///    `device_id`.
pub fn execute_pairing_with_timeout<T: HubTransport>(
    invite: ParsedInviteLink,
    device_name: String,
    platform: String,
    key_store: &DeviceKeyStore,
    transport: &mut T,
    timeout: Duration,
) -> Result<PairedDevice, PairingError> {
    // N6-1: check keystore BEFORE sending PairRequest so we never consume an invite or orphan a device.
    match key_store.load(&invite.hub_id) {
        Ok(_) => return Err(PairingError::Keystore(KeystoreError::KeyAlreadyExists)),
        Err(KeystoreError::KeyNotFound) => {}
        Err(err) => return Err(PairingError::Keystore(err)),
    }

    let keypair = DeviceKeypair::generate()?;
    let req = ClientFrame::Pair(PairRequest {
        invite_secret: invite.invite_secret,
        public_key: keypair.public_key_base64(),
        name: device_name,
        platform,
    });

    transport.send(req).map_err(PairingError::Transport)?;

    // N6-2: poll for PairResult with an explicit timeout instead of polling only once.
    let deadline = Instant::now() + timeout;
    let pair_result = loop {
        let responses = transport.poll().map_err(PairingError::Transport)?;
        if let Some(res) = responses.into_iter().find_map(|frame| match frame {
            HubFrame::PairResult(r) => Some(r),
            _ => None,
        }) {
            break res;
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(PairingError::Timeout(timeout));
        }
        transport.wait_for_activity(deadline - now);
    };

    match pair_result {
        PairResult::Paired {
            device_id,
            hub_id,
            role,
        } => {
            if hub_id != invite.hub_id {
                return Err(PairingError::HubIdMismatch {
                    expected: invite.hub_id,
                    actual: hub_id,
                });
            }
            // Commit to keystore only AFTER the hub confirms pairing; if saving fails, request hub
            // revocation of `device_id` using the in-memory keypair and surface `device_id` (N6-3).
            if let Err(source) = key_store.store_if_absent(&hub_id, &keypair) {
                let revoke_timeout = timeout.min(Duration::from_secs(3));
                let revoked_on_hub = best_effort_revoke_orphan_device(
                    transport,
                    &hub_id,
                    &device_id,
                    &keypair,
                    revoke_timeout,
                );
                return Err(PairingError::KeystoreSaveFailed {
                    device_id,
                    revoked_on_hub,
                    source,
                });
            }
            let label = match invite.kind {
                HubProfileKind::LocalSelfHosted => "本机主".to_owned(),
                HubProfileKind::RemoteCloud => "远端主".to_owned(),
            };
            Ok(PairedDevice {
                profile: HubProfile {
                    hub_id,
                    label,
                    kind: invite.kind,
                    endpoint: invite.endpoint,
                    device_id: Some(device_id.clone()),
                },
                device_id,
                role,
            })
        }
        PairResult::Rejected { reason } => Err(PairingError::Rejected(reason)),
    }
}

/// Best-effort revocation of an orphan device when saving its key to the OS keychain fails (N6).
fn best_effort_revoke_orphan_device<T: HubTransport>(
    transport: &mut T,
    hub_id: &HubId,
    device_id: &DeviceId,
    keypair: &DeviceKeypair,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    let hello = ClientFrame::Hello(ChannelHello {
        protocol: PROTOCOL_VERSION,
        expect_hub: Some(hub_id.clone()),
        version: default_desktop_version(),
    });
    if transport.send(hello).is_err() {
        return false;
    }

    let Some(challenge) = wait_for_frame(transport, deadline, |f| match f {
        HubFrame::Challenge(ch) => Some(ch),
        _ => None,
    }) else {
        return false;
    };

    let Ok(proof) =
        keypair.sign_challenge(device_id.clone(), &transport.handshake_hash(), &challenge)
    else {
        return false;
    };
    if transport.send(ClientFrame::Auth(proof)).is_err() {
        return false;
    }

    let welcomed = wait_for_frame(transport, deadline, |f| match f {
        HubFrame::Welcome(w) => Some(w),
        _ => None,
    });
    if welcomed.is_none() {
        return false;
    }

    let req_id = 999_001u64;
    let remove = ClientFrame::Write {
        id: req_id,
        client_op_id: ClientOpId(format!("revoke_orphan_{}", device_id.0)),
        command: Command::DeviceRemove {
            device: device_id.clone(),
        },
    };
    if transport.send(remove).is_err() {
        return false;
    }

    wait_for_frame(transport, deadline, |f| match f {
        HubFrame::Reply { id, reply } if id == req_id => Some(matches!(*reply, Reply::Written(_))),
        _ => None,
    })
    .unwrap_or(false)
}

fn wait_for_frame<T: HubTransport, R>(
    transport: &mut T,
    deadline: Instant,
    mut extract: impl FnMut(HubFrame) -> Option<R>,
) -> Option<R> {
    loop {
        let frames = transport.poll().ok()?;
        for frame in frames {
            if let Some(found) = extract(frame) {
                return Some(found);
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        transport.wait_for_activity(deadline - now);
    }
}

/// Unpairs this device from `hub_id`: deletes the private key from OS keychain and wipes its
/// G5-isolated cache directory.
pub fn unpair_hub(
    hub_id: &HubId,
    key_store: &DeviceKeyStore,
    cache_store: Option<&HubCacheStore>,
) -> Result<(), PairingError> {
    key_store.delete(hub_id)?;
    if let Some(cache) = cache_store {
        cache.remove(hub_id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_hub::{DEMO_HUB_ID, DEMO_HUB_STATIC_PUB};
    use crate::platform::KeystoreBackend;
    use crate::session::FakeHubTransport;
    use tempfile::TempDir;

    fn demo_pub_b64() -> String {
        BASE64.encode(DEMO_HUB_STATIC_PUB)
    }

    #[test]
    fn parses_valid_invite_links_and_enforces_required_pub_secret_and_wss() {
        let pub_b64 = demo_pub_b64();
        let hub_hex = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let remote = format!(
            "untread://pair?hub={hub_hex}&relay=wss://relay.example.invalid/v1/channel/00000000000000000000000000000000&pub={pub_b64}#one-time-secret"
        );
        let parsed = parse_invite_link(&remote).expect("valid remote invite");
        assert_eq!(parsed.hub_id, HubId::from(hub_hex));
        assert_eq!(parsed.kind, HubProfileKind::RemoteCloud);
        assert!(format!("{parsed:?}").contains("SecretToken(***)"));

        // Missing fragment secret fails.
        assert!(matches!(
            parse_invite_link(&format!(
                "untread://pair?hub={hub_hex}&relay=ws://127.0.0.1:7840/v1/api&pub={pub_b64}"
            )),
            Err(PairingError::MissingSecret)
        ));

        // Missing `pub` fails unconditionally (even on loopback).
        assert!(matches!(
            parse_invite_link(&format!(
                "untread://pair?hub={hub_hex}&relay=ws://127.0.0.1:7840/v1/api#sec"
            )),
            Err(PairingError::MissingHubPublicKey)
        ));

        // Non-32-lowercase-hex hub_id fails.
        assert!(matches!(
            parse_invite_link(&format!(
                "untread://pair?hub=hub-not-hex&relay=ws://127.0.0.1:7840/v1/api&pub={pub_b64}#sec"
            )),
            Err(PairingError::InvalidHubId(_))
        ));

        // Plaintext ws:// to non-loopback/non-Tailscale host fails.
        let insecure = format!(
            "untread://pair?hub={hub_hex}&relay=ws://relay.example.invalid/v1/channel/00&pub={pub_b64}#sec"
        );
        assert!(matches!(
            parse_invite_link(&insecure),
            Err(PairingError::Endpoint(ConnectionError::InsecureRemoteUrl(
                _
            )))
        ));

        // Direct Tailscale ws:// links (IPv4, bracketed IPv6, MagicDNS) parse cleanly as LocalSelfHosted.
        let ts_fqdn_url = format!("ws://hub-01.example.{}.{}:17860/v1/api", "ts", "net");
        for ts_url in [
            "ws://100.64.0.10:17860/v1/api",
            "ws://[fd7a:115c:a1e0::1]:17860/v1/api",
            ts_fqdn_url.as_str(),
        ] {
            let link = format!("untread://pair?hub={hub_hex}&relay={ts_url}&pub={pub_b64}#sec");
            let parsed = parse_invite_link(&link).expect("valid Tailscale direct invite");
            assert_eq!(parsed.hub_id, HubId::from(hub_hex));
            assert_eq!(parsed.kind, HubProfileKind::LocalSelfHosted);
            assert_eq!(parsed.endpoint.url(), ts_url);
        }
    }

    /// Regression #2: a failed or rejected re-pairing attempt MUST NEVER overwrite or delete an
    /// existing device private key in the keystore.
    #[test]
    fn pairing_stores_key_on_success_preserves_existing_key_on_failure_and_unpair_deletes_key_and_cache()
     {
        let key_store =
            DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("mock keystore");
        let dir = TempDir::new().expect("tempdir");
        let cache = HubCacheStore::new(dir.path());
        let mut transport = FakeHubTransport::demo();
        let pub_b64 = demo_pub_b64();
        let hub_id = HubId::from(DEMO_HUB_ID);

        let invite = parse_invite_link(&format!(
            "untread://pair?hub={DEMO_HUB_ID}&relay=ws://127.0.0.1:7840/v1/api&pub={pub_b64}#demo-invite-secret-01"
        ))
        .expect("parse");
        let paired = execute_pairing(
            invite,
            "测试 Mac".to_owned(),
            "macos".to_owned(),
            &key_store,
            &mut transport,
        )
        .expect("pair");
        assert_eq!(paired.role, DeviceRole::Client);
        let original_pub = key_store
            .load(&hub_id)
            .expect("key stored")
            .public_key_base64();

        // 1. Reusing the same one-time secret when no key exists is rejected; when key ALREADY exists,
        //    pre-check rejects BEFORE sending PairRequest so the one-time invite is NOT consumed (N6)!
        transport
            .hub
            .active_invites
            .insert("second-valid-secret".to_owned(), DeviceRole::Client);
        let dup_invite = parse_invite_link(&format!(
            "untread://pair?hub={DEMO_HUB_ID}&relay=ws://127.0.0.1:7840/v1/api&pub={pub_b64}#second-valid-secret"
        ))
        .expect("parse");
        let devices_before = transport.hub.devices.len();
        assert!(matches!(
            execute_pairing(
                dup_invite,
                "覆盖尝试".to_owned(),
                "macos".to_owned(),
                &key_store,
                &mut transport,
            ),
            Err(PairingError::Keystore(KeystoreError::KeyAlreadyExists))
        ));
        // Pre-check prevented wasting the invite or registering an orphan device on the hub!
        assert!(
            transport
                .hub
                .active_invites
                .contains_key("second-valid-secret")
        );
        assert_eq!(transport.hub.devices.len(), devices_before);
        assert_eq!(
            key_store
                .load(&hub_id)
                .expect("original key must not be overwritten")
                .public_key_base64(),
            original_pub
        );

        // Explicit unpair deletes the key and isolated cache cleanly.
        unpair_hub(&hub_id, &key_store, Some(&cache)).expect("unpair");
        assert!(matches!(
            key_store.load(&hub_id),
            Err(KeystoreError::KeyNotFound)
        ));

        // 2. With no key present, a rejected pairing leaves keystore empty cleanly.
        let bad_invite = parse_invite_link(&format!(
            "untread://pair?hub={DEMO_HUB_ID}&relay=ws://127.0.0.1:7840/v1/api&pub={pub_b64}#demo-invite-secret-01"
        ))
        .expect("parse");
        assert!(matches!(
            execute_pairing(
                bad_invite,
                "过期配对".to_owned(),
                "macos".to_owned(),
                &key_store,
                &mut transport,
            ),
            Err(PairingError::Rejected(_))
        ));
        assert!(matches!(
            key_store.load(&hub_id),
            Err(KeystoreError::KeyNotFound)
        ));
    }

    /// Regression N6: pairing over a delayed transport polls until `PairResult` arrives within
    /// timeout, and returns `PairingError::Timeout` when the hub never replies in time.
    #[test]
    fn pairing_waits_for_delayed_pair_result_and_times_out_when_silent_n6() {
        struct DelayedTransport {
            inner: FakeHubTransport,
            empty_polls_left: usize,
        }
        impl HubTransport for DelayedTransport {
            fn send(&mut self, frame: ClientFrame) -> Result<(), String> {
                self.inner.send(frame)
            }
            fn poll(&mut self) -> Result<Vec<HubFrame>, String> {
                if self.empty_polls_left > 0 {
                    self.empty_polls_left -= 1;
                    return Ok(Vec::new());
                }
                self.inner.poll()
            }
            fn close(&mut self) {
                self.inner.close();
            }
            fn handshake_hash(&self) -> [u8; 32] {
                self.inner.handshake_hash()
            }
            fn wait_for_activity(&mut self, max: Duration) {
                self.inner.wait_for_activity(max);
            }
        }

        let key_store =
            DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("mock keystore");
        let pub_b64 = demo_pub_b64();
        let invite = parse_invite_link(&format!(
            "untread://pair?hub={DEMO_HUB_ID}&relay=ws://127.0.0.1:7840/v1/api&pub={pub_b64}#demo-invite-secret-01"
        ))
        .expect("parse");

        // 1. Delayed transport returning 3 empty polls before delivering PairResult must succeed.
        let mut delayed = DelayedTransport {
            inner: FakeHubTransport::demo(),
            empty_polls_left: 3,
        };
        let paired = execute_pairing_with_timeout(
            invite,
            "延迟传输 Mac".to_owned(),
            "macos".to_owned(),
            &key_store,
            &mut delayed,
            Duration::from_secs(2),
        )
        .expect("delayed pairing should succeed");
        assert_eq!(paired.role, DeviceRole::Client);

        // 2. Silent transport (deferred without delivery) hits PairingError::Timeout.
        let key_store2 =
            DeviceKeyStore::new_mock(KeystoreBackend::MacOsKeychain).expect("mock keystore 2");
        let mut silent = FakeHubTransport::new_deferred(crate::fake_hub::FakeHub::demo());
        let invite2 = parse_invite_link(&format!(
            "untread://pair?hub={DEMO_HUB_ID}&relay=ws://127.0.0.1:7840/v1/api&pub={pub_b64}#demo-invite-secret-01"
        ))
        .expect("parse");
        let err = execute_pairing_with_timeout(
            invite2,
            "超时 Mac".to_owned(),
            "macos".to_owned(),
            &key_store2,
            &mut silent,
            Duration::from_millis(40),
        )
        .expect_err("silent transport must time out");
        assert!(matches!(err, PairingError::Timeout(_)));
    }

    /// Regression N6: if persisting the new key into the OS keychain fails AFTER the hub returns
    /// `Paired`, report the `device_id` AND request hub revocation of that orphan device!
    #[test]
    fn pairing_keystore_save_failure_reports_device_id_and_revokes_orphan_device_on_hub_n6() {
        let key_store = DeviceKeyStore::new_mock_failing_writes(KeystoreBackend::MacOsKeychain)
            .expect("failing-write mock keystore");
        let mut transport = FakeHubTransport::demo();
        let pub_b64 = demo_pub_b64();
        let invite = parse_invite_link(&format!(
            "untread://pair?hub={DEMO_HUB_ID}&relay=ws://127.0.0.1:7840/v1/api&pub={pub_b64}#demo-invite-secret-01"
        ))
        .expect("parse");

        let err = execute_pairing_with_timeout(
            invite,
            "写钥匙串失败设备".to_owned(),
            "macos".to_owned(),
            &key_store,
            &mut transport,
            Duration::from_secs(2),
        )
        .expect_err("must fail when keychain save fails");

        match &err {
            PairingError::KeystoreSaveFailed {
                device_id,
                revoked_on_hub,
                ..
            } => {
                assert!(*revoked_on_hub, "must have revoked orphan device on hub");
                assert!(err.to_string().contains(&device_id.0));
                assert!(!transport.hub.devices.contains_key(device_id));
                assert!(transport.hub.revoked_devices.contains(device_id));
            }
            other => panic!("expected KeystoreSaveFailed, got {other:?}"),
        }
    }
}
