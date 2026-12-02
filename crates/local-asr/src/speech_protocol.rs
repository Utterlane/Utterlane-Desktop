//! Shared wire constants for the resident Windows decoder and its owning process.

#[cfg(windows)]
pub(super) const CAPTION_PROTOCOL_ENV: &str = "UTTERLANE_SPEECH_CAPTION_PROTOCOL";
#[cfg(windows)]
pub(super) const OWNERSHIP_PROTOCOL_ENV: &str = "UTTERLANE_SPEECH_OWNERSHIP_PROTOCOL";
#[cfg(windows)]
pub(super) const WORD_ENDS_ENV: &str = "UTTERLANE_SPEECH_WORD_ENDS";
pub(super) const TIMED_WORD_PROTOCOL: u8 = 4;
pub(super) const FULL_SOURCE: u8 = 1;
pub(super) const CAPTIONS: u8 = 2;
pub(super) const OWNED_FRAMES: u8 = 4;
pub(super) const MAX_CAPTION_BYTES: usize = 8 * 1024;
