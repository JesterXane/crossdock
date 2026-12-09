//! The signed artifact file (wiki ARCH-Artifact-Format, "File layout" and "Reading order"): the manifest bytes followed
//! by a 104-byte signature block. [`open`] checks the signature before it parses a single manifest field.

use crate::manifest::{self, Manifest};
use crossdb_crypto::ed25519::{self, SigningKey, VerifyError};
use crossdb_crypto::sha512::Sha512;
use std::fmt;

/// The signature block's magic.
pub const SIG_MAGIC: [u8; 4] = *b"CXAS";
/// The signature block's size.
pub const SIG_LEN: usize = 104;
/// The largest artifact file a reader accepts (step 1).
pub const MAX_LEN: usize = 64 << 20;
/// The smallest: a signature block plus the manifest's magic, format and reserved field.
pub const MIN_LEN: usize = SIG_LEN + 8;

/// Every error code [`open`] reports: its own, then the manifest's.
pub const CODES: &[&str] = &[
    "bad-size",
    "bad-signature-block",
    "untrusted-key",
    "bad-signature",
];

/// Why an artifact file was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// Over [`MAX_LEN`] or under [`MIN_LEN`] bytes.
    BadSize(usize),
    /// The signature block's magic, format or reserved field is wrong.
    BadSignatureBlock,
    /// The signing key is not in the trusted list.
    UntrustedKey([u8; 32]),
    /// The signature does not verify.
    BadSignature(VerifyError),
    /// The signature verified but the manifest breaks a rule.
    Manifest(manifest::Error),
}

impl OpenError {
    /// The stable code of this error, as listed on the wiki page.
    pub fn code(&self) -> &'static str {
        match self {
            OpenError::BadSize(_) => "bad-size",
            OpenError::BadSignatureBlock => "bad-signature-block",
            OpenError::UntrustedKey(_) => "untrusted-key",
            OpenError::BadSignature(_) => "bad-signature",
            OpenError::Manifest(e) => e.code(),
        }
    }
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::BadSize(n) => write!(
                f,
                "bad-size: {n} bytes (an artifact is {MIN_LEN} to {MAX_LEN} bytes)"
            ),
            OpenError::BadSignatureBlock => {
                write!(f, "bad-signature-block: the signature block is malformed")
            }
            OpenError::UntrustedKey(k) => write!(
                f,
                "untrusted-key: signed by {}, which is not trusted",
                hex(k)
            ),
            OpenError::BadSignature(e) => write!(f, "bad-signature: {e}"),
            OpenError::Manifest(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for OpenError {}

/// Lower-case hex of `b`.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The signed artifact file for `m`.
pub fn seal(m: &Manifest, key: &SigningKey) -> Result<Vec<u8>, manifest::Error> {
    let mut out = m.encode()?;
    let digest = Sha512::digest(&out);
    let sig = key.sign(&digest);
    out.extend_from_slice(&SIG_MAGIC);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&key.public_key());
    out.extend_from_slice(&sig);
    Ok(out)
}

/// A manifest whose signature verified, with the key that signed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub manifest: Manifest,
    pub signer: [u8; 32],
    /// SHA-512 of the manifest bytes: the artifact's identity.
    pub digest: [u8; 64],
}

/// Checks and parses an artifact file, in the page's reading order.
pub fn open(bytes: &[u8], trusted: &[[u8; 32]]) -> Result<Opened, OpenError> {
    if !(MIN_LEN..=MAX_LEN).contains(&bytes.len()) {
        return Err(OpenError::BadSize(bytes.len()));
    }
    let (body, block) = bytes.split_at(bytes.len() - SIG_LEN);
    if block[..4] != SIG_MAGIC || block[4..6] != 1u16.to_le_bytes() || block[6..8] != [0, 0] {
        return Err(OpenError::BadSignatureBlock);
    }
    let signer: [u8; 32] = block[8..40].try_into().expect("32 bytes");
    let sig: [u8; 64] = block[40..].try_into().expect("64 bytes");
    if !trusted.contains(&signer) {
        return Err(OpenError::UntrustedKey(signer));
    }
    let digest = Sha512::digest(body);
    ed25519::verify(&signer, &digest, &sig).map_err(OpenError::BadSignature)?;
    let manifest = Manifest::decode(body).map_err(OpenError::Manifest)?;
    Ok(Opened {
        manifest,
        signer,
        digest,
    })
}
