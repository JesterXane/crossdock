//! The signing key file and the trusted-keys list (wiki ARCH-Artifact-Format, "Signing key file"; decision 33).

use crate::signed::hex;
use crossdb_crypto::ed25519::SigningKey;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// The key file's prefix, with the space that follows it.
pub const PREFIX: &str = "cxa-ed25519-seed-1 ";

fn invalid(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {why}", path.display()),
    )
}

/// 64 lower-case hex digits as 32 bytes.
pub fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// Creates a new key file (never overwriting one), mode 0600 on Unix, and returns the key.
pub fn create(path: &Path) -> io::Result<SigningKey> {
    let key = SigningKey::generate()?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(format!("{PREFIX}{}\n", hex(key.seed())).as_bytes())?;
    f.sync_all()?;
    Ok(key)
}

/// Reads a key file, refusing anything but the exact form, and on Unix a file its group or others can access.
pub fn read(path: &Path) -> io::Result<SigningKey> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(invalid(
                path,
                &format!(
                    "mode {:o} lets other users read or write the key; use 600",
                    mode & 0o777
                ),
            ));
        }
    }
    let bytes = fs::read(path)?;
    let body = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    let text = std::str::from_utf8(body).map_err(|_| invalid(path, "not a key file"))?;
    let seed = text
        .strip_prefix(PREFIX)
        .and_then(parse_hex32)
        .ok_or_else(|| {
            invalid(
                path,
                "not a key file: expected one line 'cxa-ed25519-seed-1 <64 lower-case hex digits>'",
            )
        })?;
    Ok(SigningKey::from_seed(&seed))
}

/// Reads a trusted-keys file: one public key per line, 64 lower-case hex digits, LF line ends.
pub fn read_trusted(path: &Path) -> io::Result<Vec<[u8; 32]>> {
    let text = fs::read_to_string(path)?;
    let mut keys = Vec::new();
    for (i, line) in text.lines().enumerate() {
        keys.push(parse_hex32(line).ok_or_else(|| {
            invalid(
                path,
                &format!("line {} is not 64 lower-case hex digits", i + 1),
            )
        })?);
    }
    if keys.is_empty() {
        return Err(invalid(path, "no trusted keys"));
    }
    Ok(keys)
}
