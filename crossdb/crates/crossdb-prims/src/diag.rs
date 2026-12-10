//! crossdb-prims on DB 11's error model and telemetry (JAM-738).
//!
//! - Every error type here implements [`Diagnostic`]: its registry [`Code`] and its fields.
//! - [`register_format_metrics`] exports the per-format unit counts of [`crate::format::stats`] as
//!   `crossdb.format.units` counters, read when a snapshot is taken (the counting itself is unchanged).

use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field};
use crossdb_diag::metrics::{Descriptor, MetricPoint, MetricValue, MetricsRegistry};

use crate::bitpack::PackError;
use crate::bitset::BitsetError;
use crate::format::{FormatError, Problem, VERSION_SLOTS};
use crate::simd::KernelError;
use crate::varint::VarintError;

impl Diagnostic for FormatError {
    fn code(&self) -> Code {
        match self.problem {
            Problem::Truncated { .. } => Code::FileTruncated,
            Problem::BadMagic { .. } => Code::FileBadMagic,
            Problem::ChecksumMismatch { .. } => Code::FormatChecksumMismatch,
            Problem::UnknownVersion { .. } => Code::FormatVersionUnknown,
            Problem::EpochTooNew { .. } => Code::FormatEpochTooNew,
            Problem::NotMultipleOf8 { .. }
            | Problem::TooSmall { .. }
            | Problem::NonZeroReserved { .. }
            | Problem::NotAllowed { .. }
            // Two length fields of a complete unit disagree: no bytes are missing, so not a truncation.
            | Problem::LengthMismatch { .. } => Code::FormatFieldInvalid,
            Problem::NotUtf8 { .. } => Code::EncodingInvalid,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        out.push(Field::new("offset", self.offset));
        out.push(Field::new("field", self.field));
    }
}

impl Diagnostic for VarintError {
    fn code(&self) -> Code {
        Code::EncodingInvalid
    }

    fn fields(&self, out: &mut Vec<Field>) {
        let offset = match self {
            VarintError::Truncated { offset }
            | VarintError::Overflow { offset }
            | VarintError::NonCanonical { offset } => *offset,
        };
        out.push(Field::new("offset", offset));
    }
}

impl Diagnostic for PackError {
    fn code(&self) -> Code {
        match self {
            // Bits set where the format requires zeros: the input is not a valid encoding.
            PackError::NonZeroPadding { .. } => Code::EncodingInvalid,
            _ => Code::InvalidArgument,
        }
    }
}

impl Diagnostic for BitsetError {
    fn code(&self) -> Code {
        Code::InvalidArgument
    }
}

impl Diagnostic for KernelError {
    fn code(&self) -> Code {
        match self {
            KernelError::Tier(_) => Code::FeatureNotSupported,
            KernelError::Length { .. } | KernelError::Index { .. } => Code::InvalidArgument,
        }
    }
}

/// Adds the per-format unit counts to every snapshot of `registry`: one `crossdb.format.units` counter per format,
/// version and event (`read`, `written`, `upgraded`), with those as attributes. A version slot that stands for
/// every later version is labelled `15+`.
pub fn register_format_metrics(registry: &MetricsRegistry) {
    registry.add_source(|out| {
        let d = Descriptor {
            name: "crossdb.format.units",
            unit: "{unit}",
            description: "Units of each registered format read, written and upgraded on write.",
        };
        for s in crate::format::stats() {
            let version = if usize::from(s.version) == VERSION_SLOTS - 1 {
                format!("{}+", s.version)
            } else {
                s.version.to_string()
            };
            for (event, n) in [
                ("read", s.reads),
                ("written", s.writes),
                ("upgraded", s.upgrades),
            ] {
                if n == 0 {
                    continue;
                }
                out.push(MetricPoint {
                    descriptor: d.clone(),
                    attributes: vec![
                        Field::new("format", s.format),
                        Field::new("version", version.clone()),
                        Field::new("event", event),
                    ],
                    value: MetricValue::Counter(n),
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{Event, FormatKey, count};

    #[test]
    fn errors_carry_their_codes() {
        let e = FormatError {
            offset: 24,
            field: "reserved",
            problem: Problem::NonZeroReserved { value: 1 },
        };
        assert_eq!(e.code(), Code::FormatFieldInvalid);
        let mut f = Vec::new();
        e.fields(&mut f);
        assert_eq!(
            f,
            vec![Field::new("offset", 24u64), Field::new("field", "reserved")]
        );
        assert_eq!(
            VarintError::Overflow { offset: 3 }.code(),
            Code::EncodingInvalid
        );
        assert_eq!(
            PackError::NonZeroPadding { index: 0 }.code(),
            Code::EncodingInvalid
        );
        assert_eq!(
            PackError::TooManyValues { count: 9 }.code(),
            Code::InvalidArgument
        );
    }

    #[test]
    fn format_counts_are_exported_as_counters() {
        let key = FormatKey::of("zigzag");
        count(key, 1, Event::Read);
        let r = MetricsRegistry::new(1, 0);
        register_format_metrics(&r);
        let snap = r.snapshot(1);
        let p = snap
            .points
            .iter()
            .find(|p| {
                p.attributes.contains(&Field::new("format", "zigzag"))
                    && p.attributes.contains(&Field::new("event", "read"))
            })
            .expect("zigzag reads");
        assert!(matches!(p.value, MetricValue::Counter(n) if n >= 1));
        assert!(p.attributes.contains(&Field::new("version", "1")));
    }
}
