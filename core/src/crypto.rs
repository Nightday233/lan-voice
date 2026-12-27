//! Handshake key agreement and audio packet encryption.
//!
//! Handshake: each side generates an ephemeral X25519 key pair. After both public keys
//! and nonces have been exchanged, both sides derive the same 256-bit session key with
//! HKDF-SHA256 over the X25519 shared secret. Audio packets are sealed with
//! ChaCha20-Poly1305; the UDP header is authenticated as AAD and the packet sequence
//! number is the AEAD nonce, so replayed or reordered-tampered packets are rejected.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

pub const KEY_LEN: usize = 32;
/// Length of the key-confirmation tag carried in RINGING / ACCEPT.
pub const TAG_LEN: usize = 8;
/// Length of the ChaCha20-Poly1305 authentication tag appended to audio ciphertext.
pub const AEAD_TAG_LEN: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    InvalidPeerKey,
    SealFailed,
    OpenFailed,
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPeerKey => write!(f, "invalid peer public key"),
            Self::SealFailed => write!(f, "failed to encrypt packet"),
            Self::OpenFailed => write!(f, "failed to decrypt or authenticate packet"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// An ephemeral X25519 key pair used for a single call.
pub struct EphemeralKey {
    secret: StaticSecret,
    public: [u8; 32],
}

impl EphemeralKey {
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&secret).to_bytes();
        Self { secret, public }
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        self.public
    }

    /// Derive the session key. `nonce_caller` is the nonce from INVITE and
    /// `nonce_callee` the nonce from RINGING, so both sides pass identical inputs.
    pub fn derive_session_key(
        &self,
        peer_public: &[u8; 32],
        call_id: u64,
        nonce_caller: &[u8; 16],
        nonce_callee: &[u8; 16],
    ) -> Result<[u8; KEY_LEN], CryptoError> {
        let shared = self.secret.diffie_hellman(&PublicKey::from(*peer_public));
        if !shared.was_contributory() {
            return Err(CryptoError::InvalidPeerKey);
        }
        let mut salt = [0u8; 8 + 16 + 16];
        salt[0..8].copy_from_slice(&call_id.to_be_bytes());
        salt[8..24].copy_from_slice(nonce_caller);
        salt[24..40].copy_from_slice(nonce_callee);
        let hk = Hkdf::<Sha256>::new(Some(&salt), shared.as_bytes());
        let mut key = [0u8; KEY_LEN];
        hk.expand(b"callcore/v1/audio", &mut key)
            .map_err(|_| CryptoError::InvalidPeerKey)?;
        Ok(key)
    }
}

/// Key-confirmation tag. Used in RINGING ("ringing") and ACCEPT ("accept") so each side
/// can verify the peer derived the exact same session key before trusting the call.
pub fn confirmation_tag(key: &[u8; KEY_LEN], label: &[u8]) -> [u8; TAG_LEN] {
    let mut h = Sha256::new();
    h.update(key);
    h.update(label);
    let digest = h.finalize();
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&digest[..TAG_LEN]);
    tag
}

/// Short authentication string: a 6-digit code both ends display; if the two codes match
/// the user has out-of-band confirmation that there is no man-in-the-middle.
pub fn sas_code(key: &[u8; KEY_LEN]) -> String {
    let mut h = Sha256::new();
    h.update(key);
    h.update(b"sas");
    let digest = h.finalize();
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{n:06}")
}

fn audio_nonce(seq: u32) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..12].copy_from_slice(&(seq as u64).to_be_bytes());
    nonce
}

pub fn seal(key: &[u8; KEY_LEN], seq: u32, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let nonce = audio_nonce(seq);
    cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| CryptoError::SealFailed)
}

pub fn open(
    key: &[u8; KEY_LEN],
    seq: u32,
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let nonce = audio_nonce(seq);
    cipher
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| CryptoError::OpenFailed)
}

/// Sliding anti-replay window (64 packets wide) keyed on audio sequence numbers.
#[derive(Debug, Clone)]
pub struct ReplayWindow {
    initialized: bool,
    max_seq: u32,
    bitmap: u64,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self {
            initialized: false,
            max_seq: 0,
            bitmap: 0,
        }
    }

    /// Returns `true` if `seq` is fresh (and marks it seen), `false` for duplicates/old packets.
    pub fn accept(&mut self, seq: u32) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = 1;
            return true;
        }
        if seq > self.max_seq {
            let shift = seq - self.max_seq;
            if shift >= 64 {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << shift) | 1;
            }
            self.max_seq = seq;
            true
        } else {
            let diff = self.max_seq - seq;
            if diff >= 64 {
                return false;
            }
            let mask = 1u64 << diff;
            if self.bitmap & mask != 0 {
                false
            } else {
                self.bitmap |= mask;
                true
            }
        }
    }
}

impl Default for ReplayWindow {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_derive_same_key_and_tags() {
        let caller = EphemeralKey::generate();
        let callee = EphemeralKey::generate();
        let call_id = 0xABCDEF;
        let nonce_c = [1u8; 16];
        let nonce_s = [2u8; 16];

        let k1 = caller
            .derive_session_key(&callee.public_bytes(), call_id, &nonce_c, &nonce_s)
            .unwrap();
        let k2 = callee
            .derive_session_key(&caller.public_bytes(), call_id, &nonce_c, &nonce_s)
            .unwrap();
        assert_eq!(k1, k2);
        assert_eq!(
            confirmation_tag(&k1, b"ringing"),
            confirmation_tag(&k2, b"ringing")
        );
        assert_ne!(
            confirmation_tag(&k1, b"ringing"),
            confirmation_tag(&k1, b"accept")
        );
        assert_eq!(sas_code(&k1), sas_code(&k2));
        assert_eq!(sas_code(&k1).len(), 6);
    }

    #[test]
    fn different_call_id_gives_different_key() {
        let a = EphemeralKey::generate();
        let b = EphemeralKey::generate();
        let k1 = a.derive_session_key(&b.public_bytes(), 1, &[0; 16], &[0; 16]).unwrap();
        let k2 = a.derive_session_key(&b.public_bytes(), 2, &[0; 16], &[0; 16]).unwrap();
        assert_ne!(k1, k2);
    }

    #[test]
    fn seal_open_roundtrip_and_tamper_detection() {
        let key = [42u8; 32];
        let aad = b"header-bytes";
        let msg = b"opus frame";
        let ct = seal(&key, 7, aad, msg).unwrap();
        assert_ne!(&ct[..msg.len()], &msg[..]);
        assert_eq!(open(&key, 7, aad, &ct).unwrap(), msg);

        // wrong seq (nonce reuse check), wrong aad, modified ciphertext all fail
        assert!(open(&key, 8, aad, &ct).is_err());
        assert!(open(&key, 7, b"other", &ct).is_err());
        let mut bad = ct.clone();
        bad[0] ^= 0xff;
        assert!(open(&key, 7, aad, &bad).is_err());
        // truncated tag
        assert!(open(&key, 7, aad, &ct[..ct.len() - 1]).is_err());
    }

    #[test]
    fn replay_window_accepts_new_and_rejects_duplicates() {
        let mut w = ReplayWindow::new();
        assert!(w.accept(10));
        assert!(!w.accept(10));
        assert!(w.accept(12));
        assert!(w.accept(11));
        assert!(!w.accept(11));
        assert!(w.accept(9));
        assert!(w.accept(200));
        assert!(!w.accept(136)); // 64 behind -> out of window
        assert!(w.accept(199));
        assert!(!w.accept(9));
    }

    #[test]
    fn replay_window_accepts_zero_first() {
        let mut w = ReplayWindow::new();
        assert!(w.accept(0));
        assert!(!w.accept(0));
        assert!(w.accept(1));
    }
}
