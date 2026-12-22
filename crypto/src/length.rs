//! Exact and bounded byte lengths of a binary age file to one recipient.
//!
//! A sized upload is reserved before its ciphertext exists, so both ends must
//! agree on how long it will be.

use crate::RecipientKind;

/// Plaintext chunk size of the age STREAM payload.
pub const STREAM_CHUNK_SIZE: u64 = 64 * 1024;
/// Poly1305 tag appended to each chunk.
pub const STREAM_TAG_LEN: u64 = 16;
/// Payload nonce after the header.
pub const STREAM_NONCE_LEN: u64 = 16;
/// Room allowed for the random "grease" stanza the Rust age writer may add
/// (at most 190 bytes today).
pub const MAX_GREASE_LEN: u64 = 328;

/// `age-encryption.org/v1\n`
const INTRO_LEN: u64 = 22;
/// A 32-byte value in unpadded base64, and a newline.
const B64_32_LINE_LEN: u64 = 44;
/// `--- ` and the header MAC line.
const MAC_LINE_LEN: u64 = 4 + B64_32_LINE_LEN;

impl RecipientKind {
    /// Header length with this recipient's stanza alone (no grease stanza).
    #[must_use]
    pub const fn min_header_len(self) -> u64 {
        let stanza = match self {
            // `-> X25519 ` + share line, body line.
            Self::X25519 => 10 + B64_32_LINE_LEN + B64_32_LINE_LEN,
            // `-> mlkem768x25519 ` + 1120-byte encapsulated key in unpadded
            // base64 + newline, body line.
            Self::MlKem768X25519 => 18 + 1494 + 1 + B64_32_LINE_LEN,
        };
        INTRO_LEN + stanza + MAC_LINE_LEN
    }

    /// Inclusive `(min, max)` ciphertext length for `plain_len` bytes.
    /// `None` on overflow.
    #[must_use]
    pub const fn ciphertext_len_bounds(self, plain_len: u64) -> Option<(u64, u64)> {
        let Some(payload) = stream_payload_len(plain_len) else {
            return None;
        };
        let Some(min) = payload.checked_add(self.min_header_len() + STREAM_NONCE_LEN) else {
            return None;
        };
        let Some(max) = min.checked_add(MAX_GREASE_LEN) else {
            return None;
        };
        Some((min, max))
    }
}

/// Length of the encrypted payload after the header and nonce: the plaintext
/// plus one tag per chunk. An empty plaintext still has one (empty) chunk; an
/// exact multiple of the chunk size has no extra one.
#[must_use]
pub const fn stream_payload_len(plain_len: u64) -> Option<u64> {
    let chunks = if plain_len == 0 {
        1
    } else {
        plain_len.div_ceil(STREAM_CHUNK_SIZE)
    };
    let Some(tags) = chunks.checked_mul(STREAM_TAG_LEN) else {
        return None;
    };
    plain_len.checked_add(tags)
}
