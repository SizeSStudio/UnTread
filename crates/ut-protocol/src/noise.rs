//! Noise NK handshake and stateless transport wrapper (`docs/tech/12-rust-migration.md` §7.1, P4).
//!
//! Uses `Noise_NK_25519_ChaChaPoly_SHA256`: the initiator knows only the responder's static
//! X25519 public key (distributed via QR code as the trust anchor), achieving responder
//! authentication and forward secrecy in 1 RTT (2 handshake messages).

use std::fmt;

use snow::params::NoiseParams;
use zeroize::Zeroizing;

/// Noise NK cipher suite used across all `ut-relay` tunnels.
pub const NOISE_PARAMS: &str = "Noise_NK_25519_ChaChaPoly_SHA256";

/// Default Noise prologue binding handshakes to UnTread v0.30 wire protocol v1.
pub const NOISE_PROLOGUE: &[u8] = b"ut-noise/1";

/// X25519 static/ephemeral key length in bytes.
pub const NOISE_KEY_LEN: usize = 32;

/// Poly1305 AEAD authentication tag length in bytes.
pub const NOISE_TAG_LEN: usize = 16;

/// SHA-256 handshake hash length in bytes.
pub const NOISE_HASH_LEN: usize = 32;

/// Maximum Noise message size mandated by the Noise Protocol Framework specification.
pub const NOISE_MAX_MESSAGE_BYTES: usize = 65_535;

/// Maximum plaintext bytes in a single Noise transport message (`65_535 - 16`).
pub const NOISE_MAX_PLAINTEXT_BYTES: usize = NOISE_MAX_MESSAGE_BYTES - NOISE_TAG_LEN;

/// Errors returned by Noise NK key generation, handshake, or transport operations.
#[derive(Debug, thiserror::Error)]
pub enum NoiseError {
    /// Failed to parse Noise protocol parameters.
    #[error("invalid noise parameters: {0}")]
    InvalidParams(String),

    /// A static key or handshake hash did not match the expected 32-byte length.
    #[error("invalid key length: expected {expected} bytes, got {actual}")]
    InvalidKeyLength { expected: usize, actual: usize },

    /// Input plaintext or ciphertext exceeds the Noise 65,535-byte message bound.
    #[error("noise message too large: {len} bytes (max {max})")]
    MessageTooLarge { len: usize, max: usize },

    /// Caller attempted to write when expecting a read, or read when expecting a write.
    #[error("unexpected noise handshake turn")]
    UnexpectedTurn,

    /// Attempted to enter transport mode before both NK handshake messages completed.
    #[error("noise handshake is not finished")]
    HandshakeIncomplete,

    /// Send or receive nonce reached the Noise-reserved `u64::MAX` sentinel.
    #[error("noise transport nonce exhausted")]
    NonceExhausted,

    /// AEAD tag verification failed (tampered ciphertext, wrong nonce/AD, or wrong static key).
    #[error("noise decryption/authentication failed")]
    DecryptionFailed,

    /// Underlying `snow` cryptographic or protocol failure.
    #[error("noise crypto error: {0}")]
    Snow(snow::Error),
}

impl From<snow::Error> for NoiseError {
    fn from(err: snow::Error) -> Self {
        match err {
            snow::Error::Decrypt => Self::DecryptionFailed,
            other => Self::Snow(other),
        }
    }
}

/// X25519 static keypair held by the responder (hub).
///
/// The private key is zeroized on drop and redacted in `Debug` output so secret material never
/// leaks into logs or error messages.
#[derive(Clone)]
pub struct StaticKeypair {
    public: [u8; NOISE_KEY_LEN],
    private: Zeroizing<[u8; NOISE_KEY_LEN]>,
}

impl StaticKeypair {
    /// Generates a fresh X25519 static keypair using `snow`'s OS-backed RNG.
    pub fn generate() -> Result<Self, NoiseError> {
        let params = parse_params()?;
        let keypair = snow::Builder::new(params).generate_keypair()?;
        let public = to_key_array(&keypair.public)?;
        let private = to_key_array(&keypair.private)?;
        Ok(Self {
            public,
            private: Zeroizing::new(private),
        })
    }

    /// Reconstructs a static keypair from raw 32-byte X25519 private and public keys.
    #[must_use]
    pub fn from_bytes(private: [u8; NOISE_KEY_LEN], public: [u8; NOISE_KEY_LEN]) -> Self {
        Self {
            public,
            private: Zeroizing::new(private),
        }
    }

    /// Returns the 32-byte static public key (safe to encode in QR codes and logs).
    #[must_use]
    pub const fn public_key(&self) -> &[u8; NOISE_KEY_LEN] {
        &self.public
    }

    /// Returns the 32-byte static private key. Callers must never log or serialize this in plaintext.
    #[must_use]
    pub fn private_key(&self) -> &[u8; NOISE_KEY_LEN] {
        &self.private
    }
}

impl fmt::Debug for StaticKeypair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticKeypair")
            .field("public", &HexSlice(&self.public))
            .field("private", &"[REDACTED]")
            .finish()
    }
}

/// Noise NK handshake state machine (`-> e, es`, `<- e, ee`).
pub struct NoiseHandshake {
    inner: snow::HandshakeState,
}

impl NoiseHandshake {
    /// Creates an initiator (client/node) handshake knowing only the responder's static public key.
    pub fn new_initiator(responder_static_pub: &[u8; NOISE_KEY_LEN]) -> Result<Self, NoiseError> {
        Self::new_initiator_with_prologue(responder_static_pub, NOISE_PROLOGUE)
    }

    /// Creates an initiator handshake with a custom Noise prologue.
    pub fn new_initiator_with_prologue(
        responder_static_pub: &[u8; NOISE_KEY_LEN],
        prologue: &[u8],
    ) -> Result<Self, NoiseError> {
        let params = parse_params()?;
        let inner = snow::Builder::new(params)
            .prologue(prologue)?
            .remote_public_key(responder_static_pub)?
            .build_initiator()?;
        Ok(Self { inner })
    }

    /// Creates a responder (hub) handshake using its static keypair.
    pub fn new_responder(local_static: &StaticKeypair) -> Result<Self, NoiseError> {
        Self::new_responder_with_prologue(local_static, NOISE_PROLOGUE)
    }

    /// Creates a responder handshake with a custom Noise prologue.
    pub fn new_responder_with_prologue(
        local_static: &StaticKeypair,
        prologue: &[u8],
    ) -> Result<Self, NoiseError> {
        let params = parse_params()?;
        let inner = snow::Builder::new(params)
            .prologue(prologue)?
            .local_private_key(local_static.private_key())?
            .build_responder()?;
        Ok(Self { inner })
    }

    /// Returns `true` if this side initiated the handshake.
    #[must_use]
    pub fn is_initiator(&self) -> bool {
        self.inner.is_initiator()
    }

    /// Returns `true` if it is this side's turn to call [`Self::write_message`].
    #[must_use]
    pub fn is_my_turn(&self) -> bool {
        self.inner.is_my_turn()
    }

    /// Returns `true` once both NK handshake messages have been exchanged.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.inner.is_handshake_finished()
    }

    /// Generates the next outgoing handshake message with an optional encrypted payload.
    pub fn write_message(&mut self, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if self.inner.is_handshake_finished() || !self.inner.is_my_turn() {
            return Err(NoiseError::UnexpectedTurn);
        }
        // Overhead for NK message 1/2 is ephemeral key (32) + AEAD tag (16) = 48 bytes.
        let max_payload = NOISE_MAX_MESSAGE_BYTES - NOISE_KEY_LEN - NOISE_TAG_LEN;
        if payload.len() > max_payload {
            return Err(NoiseError::MessageTooLarge {
                len: payload.len(),
                max: max_payload,
            });
        }
        let mut buf = vec![0u8; payload.len() + NOISE_KEY_LEN + NOISE_TAG_LEN];
        let written = self.inner.write_message(payload, &mut buf)?;
        buf.truncate(written);
        Ok(buf)
    }

    /// Processes an incoming handshake message and returns its decrypted payload.
    pub fn read_message(&mut self, message: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if self.inner.is_handshake_finished() || self.inner.is_my_turn() {
            return Err(NoiseError::UnexpectedTurn);
        }
        if message.len() > NOISE_MAX_MESSAGE_BYTES {
            return Err(NoiseError::MessageTooLarge {
                len: message.len(),
                max: NOISE_MAX_MESSAGE_BYTES,
            });
        }
        let mut buf = vec![0u8; message.len()];
        let written = self.inner.read_message(message, &mut buf)?;
        buf.truncate(written);
        Ok(buf)
    }

    /// Transitions a completed handshake into authenticated transport mode.
    pub fn into_transport(self) -> Result<NoiseTransport, NoiseError> {
        if !self.inner.is_handshake_finished() {
            return Err(NoiseError::HandshakeIncomplete);
        }
        let handshake_hash = to_key_array(self.inner.get_handshake_hash())?;
        // Stateless transport lets callers pass explicit envelope sequence numbers as nonces
        // and pair decryption with a sliding replay window without mutating cipher counters
        // on unauthenticated packets.
        let inner = self.inner.into_stateless_transport_mode()?;
        Ok(NoiseTransport {
            inner,
            handshake_hash,
            next_send_nonce: 0,
        })
    }
}

impl fmt::Debug for NoiseHandshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoiseHandshake")
            .field("initiator", &self.is_initiator())
            .field("my_turn", &self.is_my_turn())
            .field("finished", &self.is_finished())
            .finish()
    }
}

/// Post-handshake Noise NK transport state.
///
/// Outgoing nonces are strictly monotonic and managed internally so a nonce is never reused.
/// Incoming decryption takes an explicit `nonce` from the wire envelope so the caller can check
/// the replay window first and commit it only after AEAD authentication succeeds.
pub struct NoiseTransport {
    inner: snow::StatelessTransportState,
    handshake_hash: [u8; NOISE_HASH_LEN],
    next_send_nonce: u64,
}

impl NoiseTransport {
    /// Returns the 32-byte Noise channel binding hash (`h`), identical on both peers.
    #[must_use]
    pub const fn handshake_hash(&self) -> &[u8; NOISE_HASH_LEN] {
        &self.handshake_hash
    }

    /// Returns `true` if this transport belongs to the handshake initiator.
    #[must_use]
    pub fn is_initiator(&self) -> bool {
        self.inner.is_initiator()
    }

    /// Returns the sequence number that will be assigned to the next outgoing ciphertext.
    #[must_use]
    pub const fn next_send_nonce(&self) -> u64 {
        self.next_send_nonce
    }

    /// Encrypts `plaintext` with empty associated data, returning `(nonce, ciphertext)`.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<(u64, Vec<u8>), NoiseError> {
        self.encrypt_with_ad(|_| &[][..], plaintext)
    }

    /// Encrypts `plaintext` while authenticating caller-supplied associated data derived from
    /// the allocated `nonce` (for example, the serialized wire envelope header).
    pub fn encrypt_with_ad<A, F>(
        &mut self,
        build_ad: F,
        plaintext: &[u8],
    ) -> Result<(u64, Vec<u8>), NoiseError>
    where
        A: AsRef<[u8]>,
        F: FnOnce(u64) -> A,
    {
        if self.next_send_nonce == u64::MAX {
            return Err(NoiseError::NonceExhausted);
        }
        if plaintext.len() > NOISE_MAX_PLAINTEXT_BYTES {
            return Err(NoiseError::MessageTooLarge {
                len: plaintext.len(),
                max: NOISE_MAX_PLAINTEXT_BYTES,
            });
        }
        let nonce = self.next_send_nonce;
        let ad = build_ad(nonce);
        let mut out = vec![0u8; plaintext.len() + NOISE_TAG_LEN];
        let written = self.inner.write_message_with_additional_data(
            nonce,
            ad.as_ref(),
            plaintext,
            &mut out,
        )?;
        out.truncate(written);
        self.next_send_nonce = nonce + 1;
        Ok((nonce, out))
    }

    /// Decrypts and authenticates `ciphertext` using `nonce` and empty associated data.
    pub fn decrypt(&self, nonce: u64, ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        self.decrypt_with_ad(nonce, &[], ciphertext)
    }

    /// Decrypts and authenticates `ciphertext` using `nonce` and associated data `ad`.
    pub fn decrypt_with_ad(
        &self,
        nonce: u64,
        ad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, NoiseError> {
        if nonce == u64::MAX {
            return Err(NoiseError::NonceExhausted);
        }
        if ciphertext.len() > NOISE_MAX_MESSAGE_BYTES {
            return Err(NoiseError::MessageTooLarge {
                len: ciphertext.len(),
                max: NOISE_MAX_MESSAGE_BYTES,
            });
        }
        if ciphertext.len() < NOISE_TAG_LEN {
            return Err(NoiseError::DecryptionFailed);
        }
        let mut out = vec![0u8; ciphertext.len() - NOISE_TAG_LEN];
        let written = self
            .inner
            .read_message_with_additional_data(nonce, ad, ciphertext, &mut out)?;
        out.truncate(written);
        Ok(out)
    }
}

impl fmt::Debug for NoiseTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoiseTransport")
            .field("initiator", &self.is_initiator())
            .field("next_send_nonce", &self.next_send_nonce)
            .field("handshake_hash", &HexSlice(&self.handshake_hash))
            .finish()
    }
}

fn parse_params() -> Result<NoiseParams, NoiseError> {
    NOISE_PARAMS
        .parse()
        .map_err(|err| NoiseError::InvalidParams(format!("{err}")))
}

fn to_key_array(bytes: &[u8]) -> Result<[u8; NOISE_KEY_LEN], NoiseError> {
    bytes.try_into().map_err(|_| NoiseError::InvalidKeyLength {
        expected: NOISE_KEY_LEN,
        actual: bytes.len(),
    })
}

struct HexSlice<'a>(&'a [u8]);

impl fmt::Debug for HexSlice<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete_handshake() -> (NoiseTransport, NoiseTransport) {
        let hub_kp = StaticKeypair::generate().expect("keygen");
        let mut client = NoiseHandshake::new_initiator(hub_kp.public_key()).expect("initiator");
        let mut hub = NoiseHandshake::new_responder(&hub_kp).expect("responder");

        assert!(client.is_initiator());
        assert!(!hub.is_initiator());
        assert!(client.is_my_turn());
        assert!(!hub.is_my_turn());

        let m1 = client.write_message(b"client-hello").expect("m1");
        let p1 = hub.read_message(&m1).expect("read m1");
        assert_eq!(p1, b"client-hello");

        let m2 = hub.write_message(b"hub-hello").expect("m2");
        let p2 = client.read_message(&m2).expect("read m2");
        assert_eq!(p2, b"hub-hello");

        assert!(client.is_finished());
        assert!(hub.is_finished());

        let client_tx = client.into_transport().expect("client transport");
        let hub_tx = hub.into_transport().expect("hub transport");
        assert_eq!(client_tx.handshake_hash(), hub_tx.handshake_hash());
        (client_tx, hub_tx)
    }

    #[test]
    fn nk_handshake_and_bidirectional_transport() {
        let (mut client, mut hub) = complete_handshake();

        let (seq, ct) = client.encrypt(b"ping from client").expect("encrypt");
        assert_eq!(seq, 0);
        assert_ne!(ct, b"ping from client");
        let pt = hub.decrypt(seq, &ct).expect("decrypt");
        assert_eq!(pt, b"ping from client");

        let (seq_r, ct_r) = hub.encrypt(b"pong from hub").expect("encrypt");
        assert_eq!(seq_r, 0);
        let pt_r = client.decrypt(seq_r, &ct_r).expect("decrypt");
        assert_eq!(pt_r, b"pong from hub");
    }

    #[test]
    fn wrong_responder_public_key_fails_handshake() {
        let hub_kp = StaticKeypair::generate().expect("hub keygen");
        let wrong_kp = StaticKeypair::generate().expect("wrong keygen");

        let mut client = NoiseHandshake::new_initiator(wrong_kp.public_key()).expect("initiator");
        let mut hub = NoiseHandshake::new_responder(&hub_kp).expect("responder");

        let m1 = client.write_message(b"hello").expect("m1");
        let err = hub
            .read_message(&m1)
            .expect_err("wrong static key must fail");
        assert!(matches!(err, NoiseError::DecryptionFailed));
    }

    #[test]
    fn tampered_ciphertext_and_ad_fail_authentication() {
        let (mut client, hub) = complete_handshake();

        let (seq, mut ct) = client
            .encrypt_with_ad(|n| n.to_be_bytes(), b"sensitive payload")
            .expect("encrypt");

        // Wrong associated data must fail.
        let err = hub
            .decrypt_with_ad(seq, &(seq + 1).to_be_bytes(), &ct)
            .expect_err("wrong ad must fail");
        assert!(matches!(err, NoiseError::DecryptionFailed));

        // Wrong nonce must fail.
        let err = hub
            .decrypt_with_ad(seq + 1, &seq.to_be_bytes(), &ct)
            .expect_err("wrong nonce must fail");
        assert!(matches!(err, NoiseError::DecryptionFailed));

        // Bit-flipped ciphertext must fail.
        ct[0] ^= 0x01;
        let err = hub
            .decrypt_with_ad(seq, &seq.to_be_bytes(), &ct)
            .expect_err("tampered ciphertext must fail");
        assert!(matches!(err, NoiseError::DecryptionFailed));
    }

    #[test]
    fn debug_redacts_static_private_key() {
        let kp = StaticKeypair::from_bytes([0xab; NOISE_KEY_LEN], [0xcd; NOISE_KEY_LEN]);
        let rendered = format!("{kp:?}");
        assert!(rendered.contains("[REDACTED]"));
        assert!(!rendered.contains("abababab"));
    }

    #[test]
    fn enforces_turn_order_and_max_plaintext_bound() {
        let hub_kp = StaticKeypair::generate().expect("keygen");
        let mut hub = NoiseHandshake::new_responder(&hub_kp).expect("responder");
        assert!(matches!(
            hub.write_message(b"early"),
            Err(NoiseError::UnexpectedTurn)
        ));

        let (mut client, _hub) = complete_handshake();
        let oversized = vec![0u8; NOISE_MAX_PLAINTEXT_BYTES + 1];
        assert!(matches!(
            client.encrypt(&oversized),
            Err(NoiseError::MessageTooLarge { .. })
        ));
    }
}
