//! `callcore` — platform-independent LAN voice call core.
//!
//! Chapters 2 and 6 of the build handbook describe this crate as the single Rust core
//! shared by every shell (Windows/macOS desktop now, Android/iOS later):
//!
//! * [`protocol`] — UDP packet header, control payloads and framing
//! * [`crypto`] — X25519 + HKDF-SHA256 handshake, ChaCha20-Poly1305 audio sealing, replay window
//! * [`codec`] — Opus 48 kHz mono 20 ms voice codec wrapper
//! * [`jitter`] — jitter buffer with loss concealment signalling
//! * [`engine`] — UDP transport thread, call state machine, discovery, PCM in/out API
//!
//! No platform audio or GUI crate is referenced here, so the crate keeps compiling and
//! testing the same way on every target (rlib for the desktop shell, staticlib/cdylib for
//! the mobile shells added in the Android/iOS chapters).

pub mod codec;
pub mod crypto;
pub mod engine;
pub mod jitter;
pub mod protocol;

pub use codec::{FRAME_MS, FRAME_SAMPLES, SAMPLE_RATE};
pub use engine::{
    parse_dial_addr, CallEvent, EndReason, Engine, EngineConfig, PeerInfo, Phase, PlaybackStatus,
    Snapshot, DEFAULT_PORT,
};
pub use protocol::RejectReason;
