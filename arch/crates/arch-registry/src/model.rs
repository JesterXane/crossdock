//! The registry's records (wiki ARCH-Registry-Format, "Instances").

use std::cmp::Ordering;
use std::fmt;

/// An instance's status as it reports it, or `OutOfService` from an override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    Starting,
    Up,
    Down,
    OutOfService,
}

impl Status {
    /// The upper-case name the digest and the vectors use.
    pub fn name(self) -> &'static str {
        match self {
            Status::Starting => "STARTING",
            Status::Up => "UP",
            Status::Down => "DOWN",
            Status::OutOfService => "OUT_OF_SERVICE",
        }
    }

    /// The status of an upper-case name.
    pub fn from_name(s: &str) -> Option<Status> {
        Some(match s {
            "STARTING" => Status::Starting,
            "UP" => Status::Up,
            "DOWN" => Status::Down,
            "OUT_OF_SERVICE" => Status::OutOfService,
            _ => return None,
        })
    }
}

/// An admin's override and its stamp (wiki "Override stamps"). `out_of_service` false is a cleared override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Override {
    pub out_of_service: bool,
    pub revision: u64,
    pub node: u32,
}

impl Override {
    /// The stamp, compared by revision and then node.
    pub fn stamp(&self) -> (u64, u32) {
        (self.revision, self.node)
    }
}

/// A UUID's 16 bytes, compared unsigned in order (RFC 9562, section 5.7: a later UUIDv7 is greater).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Uuid(pub [u8; 16]);

impl Uuid {
    /// A UUIDv7 (RFC 9562, section 5.7) from a Unix time in milliseconds and 74 random bits.
    pub fn v7(unix_ms: u64, random: [u8; 10]) -> Uuid {
        let mut b = [0u8; 16];
        b[..6].copy_from_slice(&unix_ms.to_be_bytes()[2..]);
        b[6..].copy_from_slice(&random);
        b[6] = 0x70 | (b[6] & 0x0F);
        b[8] = 0x80 | (b[8] & 0x3F);
        Uuid(b)
    }

    /// The vectors' incarnation `k`: `00000000-0000-7000-8000-` and k as 12 hex digits.
    pub fn vector(k: u64) -> Uuid {
        let mut b = [0u8; 16];
        b[6] = 0x70;
        b[8] = 0x80;
        b[10..].copy_from_slice(&k.to_be_bytes()[2..]);
        Uuid(b)
    }

    /// The `k` of a vector incarnation, if this is one.
    pub fn vector_number(&self) -> Option<u64> {
        let b = &self.0;
        (b[..6] == [0; 6] && b[6] == 0x70 && b[7] == 0 && b[8] == 0x80 && b[9] == 0).then(|| {
            let mut k = [0u8; 8];
            k[2..].copy_from_slice(&b[10..]);
            u64::from_be_bytes(k)
        })
    }

    /// Parses the lower- or upper-case hyphenated form.
    pub fn parse(s: &str) -> Option<Uuid> {
        let hex: Vec<u8> = s.bytes().filter(|c| *c != b'-').collect();
        let dashes = s
            .bytes()
            .enumerate()
            .filter(|(_, c)| *c == b'-')
            .map(|(i, _)| i);
        if hex.len() != 32 || s.len() != 36 || !dashes.eq([8, 13, 18, 23]) {
            return None;
        }
        let mut b = [0u8; 16];
        for i in 0..16 {
            let hi = (hex[2 * i] as char).to_digit(16)?;
            let lo = (hex[2 * i + 1] as char).to_digit(16)?;
            b[i] = (hi * 16 + lo) as u8;
        }
        Some(Uuid(b))
    }
}

impl fmt::Display for Uuid {
    /// The lower-case hyphenated form.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, x) in self.0.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{x:02x}")?;
        }
        Ok(())
    }
}

/// One process of a unit, as it registers itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    /// `<service>@<address>`.
    pub id: String,
    pub service: String,
    pub address: String,
    pub zone: String,
    pub cell: String,
    pub build: String,
    pub incarnation: Uuid,
    pub revision: u64,
    /// What it reports: never `OutOfService`.
    pub status: Status,
    /// The admin's override, set or cleared, if one was ever set.
    pub override_: Option<Override>,
}

impl Instance {
    /// Its version: incarnation, then revision.
    pub fn version(&self) -> (Uuid, u64) {
        (self.incarnation, self.revision)
    }

    /// `OutOfService` when the override is set, else the reported status.
    pub fn effective(&self) -> Status {
        if self.override_.is_some_and(|o| o.out_of_service) {
            Status::OutOfService
        } else {
            self.status
        }
    }

    /// The record's rules (wiki "The contract", valid records); `Err` is `invalid_instance`.
    pub fn validate(&self) -> Result<(), ErrorCode> {
        let ok = arch_topology::valid_place(&self.service)
            && arch_topology::valid_address(&self.address)
            && self.id == format!("{}@{}", self.service, self.address)
            && arch_topology::valid_place(&self.zone)
            && arch_topology::valid_place(&self.cell)
            && (1..=64).contains(&self.build.len())
            && self.build.bytes().all(|b| (0x21..=0x7E).contains(&b))
            && self.revision >= 1
            && self.status != Status::OutOfService;
        if ok {
            Ok(())
        } else {
            Err(ErrorCode::InvalidInstance)
        }
    }
}

/// Merges a newer view of one instance into `held`: the record when its version is at least the held one's, and the
/// override when its stamp is greater. True when anything changed.
pub fn merge(held: &mut Instance, incoming: &Instance) -> bool {
    let before = held.clone();
    let keep_override = held.override_;
    if incoming.version() >= held.version() {
        *held = incoming.clone();
        held.override_ = keep_override;
    }
    if let Some(o) = incoming.override_
        && held
            .override_
            .is_none_or(|h| o.stamp().cmp(&h.stamp()) == Ordering::Greater)
    {
        held.override_ = Some(o);
    }
    *held != before
}

/// Why a registry call failed (the contract's `RegistryErrorCode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// The node holds no record of the instance, or an older one: register again.
    NotFound,
    /// The node holds a newer version: the caller is an older process.
    Superseded,
    /// The node started empty and waits `sync-empty-wait` before it answers fetches.
    Syncing,
    /// The record breaks a rule.
    InvalidInstance,
}

impl ErrorCode {
    /// The contract's name.
    pub fn name(self) -> &'static str {
        match self {
            ErrorCode::NotFound => "not_found",
            ErrorCode::Superseded => "superseded",
            ErrorCode::Syncing => "syncing",
            ErrorCode::InvalidInstance => "invalid_instance",
        }
    }
}
