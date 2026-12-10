//! The encoder's statistics (DB 79's plain stats API; DB 79d, JAM-986, sends them to OBS through DB 11): bytes in
//! and out, time, and each codec the chooser picked, with its estimates and the reason.

use std::fmt;

use crate::block::{Codec, ValueType};

/// What one [`crate::block::encode_with_stats`] call did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub value_type: ValueType,
    pub values: usize,
    /// The column's declared decoded size.
    pub bytes_in: u64,
    /// The block's size.
    pub bytes_out: u64,
    /// Wall-clock time of the call, in nanoseconds.
    pub nanos: u64,
    /// Every node the chooser coded, parents before their children.
    pub choices: Vec<Choice>,
}

/// One node the chooser coded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub depth: u8,
    pub value_type: ValueType,
    pub values: usize,
    pub codec: Codec,
    /// The estimated size in bytes of each codec tried on the sample, in the order tried.
    pub estimates: Vec<(Codec, u64)>,
    pub reason: Reason,
}

/// Why the chooser picked a codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Every value is the same.
    OneValue,
    /// The smallest estimate on the sample.
    SmallestEstimate,
    /// Tied for the smallest estimate; this codec decodes faster.
    TieFasterDecode,
    /// The deepest level: integers are bit-packed and other types stored plain.
    MaxDepth,
    /// An empty child column.
    Empty,
    /// The codec picked on the sample could not code the whole column; this is the next best.
    Fallback,
    /// The caller forced the codec.
    Forced,
}

impl Stats {
    /// `bytes_in / bytes_out`.
    pub fn ratio(&self) -> f64 {
        self.bytes_in as f64 / self.bytes_out.max(1) as f64
    }
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "type={} values={} bytes_in={} bytes_out={} ratio={:.2} nanos={}",
            self.value_type.name(),
            self.values,
            self.bytes_in,
            self.bytes_out,
            self.ratio(),
            self.nanos
        )?;
        for c in &self.choices {
            write!(
                f,
                "\n{:indent$}depth={} {} {}/1 values={} reason={:?}",
                "",
                c.depth,
                c.value_type.name(),
                c.codec.format(),
                c.values,
                c.reason,
                indent = 2 * c.depth as usize + 2
            )?;
        }
        Ok(())
    }
}
