//! Encryption at rest shared by `dyson` and `dyson-swarm`.
//!
//! Files are standard age v1, so anything written here can also be opened
//! with the stock `age` CLI (1.3 or later for the hybrid kind). This crate
//! owns the ciphers and their wire format only: which kind a caller writes,
//! which it still accepts and where keys live are the caller's policy.
//!
//! An [`Identity`] opens files of its own [`RecipientKind`] and no other, so
//! a caller that asks for the hybrid key never falls back to the classical
//! one.

// age 0.13 deprecates its X25519 types in favour of the hybrid ones. They stay
// here on purpose: see `RecipientKind::X25519`.
#![allow(deprecated)]

mod length;

use std::fmt;
use std::io::{self, Read, Write};
use std::str::FromStr;

use age::secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub use length::{
    MAX_GREASE_LEN, STREAM_CHUNK_SIZE, STREAM_NONCE_LEN, STREAM_TAG_LEN, stream_payload_len,
};

/// Key agreement protecting a file's key. The payload cipher is
/// ChaCha20-Poly1305 for both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RecipientKind {
    /// Classical X25519. A quantum computer that learns the recipient can
    /// open recorded files.
    #[serde(rename = "x25519")]
    X25519,
    /// ML-KEM-768 with X25519 (X-Wing): private while either holds.
    #[serde(rename = "mlkem768x25519")]
    MlKem768X25519,
}

impl RecipientKind {
    pub const ALL: [Self; 2] = [Self::X25519, Self::MlKem768X25519];

    /// Stable name, stored and sent on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X25519 => "x25519",
            Self::MlKem768X25519 => "mlkem768x25519",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    #[must_use]
    pub const fn is_post_quantum(self) -> bool {
        matches!(self, Self::MlKem768X25519)
    }
}

impl fmt::Display for RecipientKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// No variant carries key material, plaintext or ciphertext.
#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("invalid age identity")]
    InvalidIdentity,
    #[error("invalid age recipient")]
    InvalidRecipient,
    #[error("encryption failed: {0}")]
    Encrypt(String),
    /// Wrong key, wrong kind, or damaged bytes.
    #[error("ciphertext corrupt or wrong key")]
    Decrypt,
}

#[derive(Clone)]
enum IdentityInner {
    X25519(age::x25519::Identity),
    MlKem768X25519(Box<age::pq::Identity>),
}

/// A secret key. `Debug` shows only its kind.
#[derive(Clone)]
pub struct Identity(IdentityInner);

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("kind", &self.kind())
            .finish_non_exhaustive()
    }
}

impl Identity {
    #[must_use]
    pub fn generate(kind: RecipientKind) -> Self {
        Self(match kind {
            RecipientKind::X25519 => IdentityInner::X25519(age::x25519::Identity::generate()),
            RecipientKind::MlKem768X25519 => {
                IdentityInner::MlKem768X25519(Box::new(age::pq::Identity::generate()))
            }
        })
    }

    /// Read an age identity file: the first line that is neither blank nor a
    /// `#` comment.
    pub fn from_file_text(text: &str) -> Result<Self, CryptoError> {
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .ok_or(CryptoError::InvalidIdentity)?
            .parse()
    }

    #[must_use]
    pub fn kind(&self) -> RecipientKind {
        match self.0 {
            IdentityInner::X25519(_) => RecipientKind::X25519,
            IdentityInner::MlKem768X25519(_) => RecipientKind::MlKem768X25519,
        }
    }

    #[must_use]
    pub fn recipient(&self) -> Recipient {
        Recipient(match &self.0 {
            IdentityInner::X25519(id) => RecipientInner::X25519(id.to_public()),
            IdentityInner::MlKem768X25519(id) => {
                RecipientInner::MlKem768X25519(Box::new(id.to_public()))
            }
        })
    }

    /// The `AGE-SECRET-KEY-…` text. Seal it before storing it anywhere.
    #[must_use]
    pub fn to_secret_text(&self) -> Zeroizing<String> {
        let secret = match &self.0 {
            IdentityInner::X25519(id) => id.to_string(),
            IdentityInner::MlKem768X25519(id) => id.to_string(),
        };
        Zeroizing::new(secret.expose_secret().to_owned())
    }

    fn as_age(&self) -> &dyn age::Identity {
        match &self.0 {
            IdentityInner::X25519(id) => id,
            IdentityInner::MlKem768X25519(id) => id.as_ref(),
        }
    }
}

impl FromStr for Identity {
    type Err = CryptoError;

    fn from_str(text: &str) -> Result<Self, CryptoError> {
        let text = text.trim();
        if let Ok(id) = text.parse::<age::pq::Identity>() {
            return Ok(Self(IdentityInner::MlKem768X25519(Box::new(id))));
        }
        text.parse::<age::x25519::Identity>()
            .map(|id| Self(IdentityInner::X25519(id)))
            .map_err(|_| CryptoError::InvalidIdentity)
    }
}

#[derive(Clone)]
enum RecipientInner {
    X25519(age::x25519::Recipient),
    MlKem768X25519(Box<age::pq::Recipient>),
}

/// A public key: `age1…`, or `age1pq1…` for the hybrid kind.
#[derive(Clone)]
pub struct Recipient(RecipientInner);

impl Recipient {
    #[must_use]
    pub fn kind(&self) -> RecipientKind {
        match self.0 {
            RecipientInner::X25519(_) => RecipientKind::X25519,
            RecipientInner::MlKem768X25519(_) => RecipientKind::MlKem768X25519,
        }
    }

    fn as_age(&self) -> &dyn age::Recipient {
        match &self.0 {
            RecipientInner::X25519(r) => r,
            RecipientInner::MlKem768X25519(r) => r.as_ref(),
        }
    }
}

impl FromStr for Recipient {
    type Err = CryptoError;

    fn from_str(text: &str) -> Result<Self, CryptoError> {
        let text = text.trim();
        if let Ok(r) = text.parse::<age::pq::Recipient>() {
            return Ok(Self(RecipientInner::MlKem768X25519(Box::new(r))));
        }
        text.parse::<age::x25519::Recipient>()
            .map(|r| Self(RecipientInner::X25519(r)))
            .map_err(|_| CryptoError::InvalidRecipient)
    }
}

impl fmt::Display for Recipient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            RecipientInner::X25519(r) => r.fmt(f),
            RecipientInner::MlKem768X25519(r) => r.fmt(f),
        }
    }
}

impl fmt::Debug for Recipient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Recipient({self})")
    }
}

/// Streaming encryption. The header is written by [`EncryptWriter::new`];
/// [`EncryptWriter::finish`] must be called or the file is truncated.
pub struct EncryptWriter<W: Write>(age::stream::StreamWriter<W>);

impl<W: Write> EncryptWriter<W> {
    pub fn new(recipient: &Recipient, output: W) -> io::Result<Self> {
        age::Encryptor::with_recipients(std::iter::once(recipient.as_age()))
            .map_err(io::Error::other)?
            .wrap_output(output)
            .map(Self)
    }

    pub fn finish(self) -> io::Result<W> {
        self.0.finish()
    }
}

impl<W: Write> Write for EncryptWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Streaming decryption. Each chunk is authenticated before it is returned,
/// but the file is complete only once a read returns `Ok(0)`.
pub struct DecryptReader<R: Read>(age::stream::StreamReader<R>);

impl<R: Read> DecryptReader<R> {
    /// Reads the header. Any failure, including an I/O error of `input`,
    /// is [`CryptoError::Decrypt`]: a caller that needs to tell them apart
    /// watches its own reader.
    ///
    /// The file's own header picks the key among `identities`, so a store
    /// holding both kinds passes both and needs no trusted record of which
    /// file is which.
    pub fn new(identities: &[&Identity], input: R) -> Result<Self, CryptoError> {
        age::Decryptor::new(input)
            .and_then(|d| d.decrypt(identities.iter().map(|id| id.as_age())))
            .map(Self)
            .map_err(|_| CryptoError::Decrypt)
    }
}

impl<R: Read> Read for DecryptReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

/// Encrypt to a binary age file.
pub fn seal(recipient: &Recipient, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let mut out = Vec::with_capacity(plaintext.len() + 2048);
    seal_into(recipient, plaintext, &mut out).map_err(encrypt_error)?;
    Ok(out)
}

/// Encrypt to an ASCII-armored age file.
pub fn seal_armored(recipient: &Recipient, plaintext: &[u8]) -> Result<String, CryptoError> {
    let mut out = Vec::with_capacity(plaintext.len() * 4 / 3 + 3072);
    let armor = age::armor::ArmoredWriter::wrap_output(&mut out, age::armor::Format::AsciiArmor)
        .map_err(encrypt_error)?;
    seal_into(recipient, plaintext, armor)
        .and_then(age::armor::ArmoredWriter::finish)
        .map_err(encrypt_error)?;
    String::from_utf8(out).map_err(|_| CryptoError::Encrypt("armor is not UTF-8".into()))
}

/// Decrypt a binary age file.
pub fn open(identity: &Identity, ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    read_all(identity, ciphertext)
}

/// Decrypt an ASCII-armored age file. A binary one is accepted too.
pub fn open_armored(
    identity: &Identity,
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    read_all(identity, age::armor::ArmoredReader::new(ciphertext))
}

fn seal_into<W: Write>(recipient: &Recipient, plaintext: &[u8], output: W) -> io::Result<W> {
    let mut writer = EncryptWriter::new(recipient, output)?;
    writer.write_all(plaintext)?;
    writer.finish()
}

fn read_all<R: Read>(identity: &Identity, input: R) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let mut reader = DecryptReader::new(&[identity], input)?;
    let mut out = Zeroizing::new(Vec::new());
    reader
        .read_to_end(&mut out)
        .map_err(|_| CryptoError::Decrypt)?;
    Ok(out)
}

fn encrypt_error(error: io::Error) -> CryptoError {
    CryptoError::Encrypt(error.to_string())
}
