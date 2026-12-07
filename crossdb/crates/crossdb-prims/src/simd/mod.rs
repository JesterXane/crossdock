//! SIMD kernels with run-time dispatch (DB 4, JAM-731).
//!
//! CrossDB's baseline is plain x86-64 (or aarch64). Faster instruction sets are detected when the process starts
//! and every kernel picks the best [`Tier`] the CPU has: AVX-512, AVX2 or SSE4.2 on x86-64, NEON on aarch64, and
//! the scalar code everywhere else. The scalar code is also the reference every other tier is tested against.
//!
//! Kernels:
//!
//! - [`compare`]: the six comparisons and an inclusive BETWEEN, column against a constant or against another
//!   column, producing a bitmask (one bit per row, in `u64` words);
//! - [`select`]: a bitmask to a selection vector (the `u32` row numbers whose bit is set), and filters that take
//!   and return selection vectors so they chain;
//! - [`gather`]: values at given row numbers, checked or unchecked;
//! - [`prefix`]: inclusive and exclusive prefix sums;
//! - bit unpacking of both bit-packed layouts lives in [`crate::bitpack`] and uses the same tiers.
//!
//! Hand-written `std::arch` intrinsics implement compare, BETWEEN, bitmask to selection, gather and integer prefix
//! sums. The unpack kernels are one branch-free kernel compiled once per tier with `#[target_feature]`, the method
//! the FastLanes paper measures. Both choices were approved by the user on 2026-12-07.

#[cfg(target_arch = "aarch64")]
mod arm;
pub mod calibrate;
pub mod compare;
mod dispatch;
pub mod element;
pub mod gather;
mod kernels;
mod luts;
pub mod prefix;
pub mod probe;
pub mod select;
#[cfg(target_arch = "x86_64")]
mod x86;

pub use element::{Element, FloatOrder, Op};

use std::sync::OnceLock;

/// An instruction-set tier a kernel can run on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    /// Plain Rust, no SIMD intrinsics. Runs everywhere, including under Miri.
    Scalar,
    /// x86-64 with SSE4.2 (and the SSE4.1 and SSSE3 it implies): 128-bit vectors.
    Sse42,
    /// x86-64 with AVX2 (and AVX, BMI1, BMI2, POPCNT): 256-bit vectors.
    Avx2,
    /// x86-64 with AVX-512 F, BW and VL: 512-bit vectors and mask registers.
    Avx512,
    /// aarch64 Advanced SIMD (NEON), part of the base architecture: 128-bit vectors.
    Neon,
}

/// Every tier, in the order reports list them.
pub const ALL_TIERS: [Tier; 5] = [
    Tier::Scalar,
    Tier::Sse42,
    Tier::Avx2,
    Tier::Avx512,
    Tier::Neon,
];

impl Tier {
    /// The name used in reports and events.
    pub const fn label(self) -> &'static str {
        match self {
            Tier::Scalar => "scalar",
            Tier::Sse42 => "sse4.2",
            Tier::Avx2 => "avx2",
            Tier::Avx512 => "avx512",
            Tier::Neon => "neon",
        }
    }

    /// Whether this CPU can run the tier. Under Miri only [`Tier::Scalar`] is reported, because Miri does not
    /// interpret every vector intrinsic the other tiers use.
    pub fn is_available(self) -> bool {
        if cfg!(miri) {
            return self == Tier::Scalar;
        }
        match self {
            Tier::Scalar => true,
            #[cfg(target_arch = "x86_64")]
            Tier::Sse42 => std::arch::is_x86_feature_detected!("sse4.2"),
            #[cfg(target_arch = "x86_64")]
            Tier::Avx2 => {
                std::arch::is_x86_feature_detected!("avx2")
                    && std::arch::is_x86_feature_detected!("bmi1")
                    && std::arch::is_x86_feature_detected!("bmi2")
                    && std::arch::is_x86_feature_detected!("popcnt")
            }
            #[cfg(target_arch = "x86_64")]
            Tier::Avx512 => {
                std::arch::is_x86_feature_detected!("avx512f")
                    && std::arch::is_x86_feature_detected!("avx512bw")
                    && std::arch::is_x86_feature_detected!("avx512vl")
                    && Tier::Avx2.is_available()
            }
            #[cfg(target_arch = "aarch64")]
            Tier::Neon => true,
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    /// The tiers this CPU can run, scalar first.
    pub fn available() -> Vec<Tier> {
        ALL_TIERS.into_iter().filter(|t| t.is_available()).collect()
    }

    /// The fastest tier this CPU can run, detected once per process.
    pub fn best() -> Tier {
        static BEST: OnceLock<Tier> = OnceLock::new();
        *BEST.get_or_init(|| {
            [Tier::Avx512, Tier::Avx2, Tier::Neon, Tier::Sse42]
                .into_iter()
                .find(|t| t.is_available())
                .unwrap_or(Tier::Scalar)
        })
    }

    /// `self` if this CPU can run it, otherwise an error naming it. Kernels called with an explicit tier use this,
    /// so a test or benchmark can never run a tier the CPU lacks.
    pub fn require(self) -> Result<Tier, TierUnavailable> {
        if self.is_available() {
            Ok(self)
        } else {
            Err(TierUnavailable(self))
        }
    }
}

impl std::fmt::Display for Tier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// A kernel was asked to run on a tier this CPU does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierUnavailable(pub Tier);

impl std::fmt::Display for TierUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "this CPU cannot run the {} tier", self.0)
    }
}

impl std::error::Error for TierUnavailable {}

/// Why a kernel refused to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelError {
    /// The tier asked for is not available on this CPU.
    Tier(TierUnavailable),
    /// An input or output has the wrong length.
    Length {
        what: &'static str,
        expected: usize,
        actual: usize,
    },
    /// A row number is outside the column.
    Index {
        position: usize,
        index: u32,
        len: usize,
    },
}

impl From<TierUnavailable> for KernelError {
    fn from(e: TierUnavailable) -> Self {
        KernelError::Tier(e)
    }
}

impl std::fmt::Display for KernelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KernelError::Tier(t) => t.fmt(f),
            KernelError::Length {
                what,
                expected,
                actual,
            } => {
                write!(f, "{what} has {actual} elements; expected {expected}")
            }
            KernelError::Index {
                position,
                index,
                len,
            } => {
                write!(
                    f,
                    "row number {index} at position {position} is outside a column of {len} rows"
                )
            }
        }
    }
}

impl std::error::Error for KernelError {}

pub(crate) fn check_len(
    what: &'static str,
    expected: usize,
    actual: usize,
) -> Result<(), KernelError> {
    if expected == actual {
        Ok(())
    } else {
        Err(KernelError::Length {
            what,
            expected,
            actual,
        })
    }
}

/// The number of `u64` words a bitmask over `rows` rows takes.
pub const fn mask_words(rows: usize) -> usize {
    rows.div_ceil(64)
}

/// The CPU features CrossDB checks, with whether this CPU has each: the raw input of the dispatch report.
pub fn cpu_features() -> Vec<(&'static str, bool)> {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        use std::arch::is_x86_feature_detected as has;
        vec![
            ("sse4.2", has!("sse4.2")),
            ("popcnt", has!("popcnt")),
            ("avx2", has!("avx2")),
            ("bmi1", has!("bmi1")),
            ("bmi2", has!("bmi2")),
            ("avx512f", has!("avx512f")),
            ("avx512bw", has!("avx512bw")),
            ("avx512vl", has!("avx512vl")),
        ]
    }
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    {
        use std::arch::is_aarch64_feature_detected as has;
        vec![("neon", has!("neon")), ("crc", has!("crc"))]
    }
    #[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
    {
        Vec::new()
    }
}

/// One kernel family and the tier it runs on here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelChoice {
    pub kernel: &'static str,
    pub tier: &'static str,
}

/// What this process detected and which tier each kernel family uses: the content of the `prims.dispatch` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchReport {
    pub arch: &'static str,
    pub features: Vec<(&'static str, bool)>,
    pub tiers: Vec<Tier>,
    pub kernels: Vec<KernelChoice>,
}

impl DispatchReport {
    /// The `prims.dispatch` event carrying this report.
    pub fn event(&self) -> crossdb_sys::events::Event {
        crossdb_sys::events::Event::PrimsDispatch {
            arch: self.arch,
            features: self.features.clone(),
            tiers: self.tiers.iter().map(|t| t.label()).collect(),
            kernels: self.kernels.iter().map(|k| (k.kernel, k.tier)).collect(),
        }
    }
}

/// The dispatch report of this process.
pub fn dispatch_report() -> DispatchReport {
    let crc = if crate::crc32c::hardware_available() {
        if cfg!(target_arch = "aarch64") {
            "armv8-crc"
        } else {
            "sse4.2"
        }
    } else {
        "scalar"
    };
    let table = calibrate::calibration();
    let kernels = std::iter::once(("crc32c", crc))
        .chain(
            calibrate::Kernel::ALL
                .iter()
                .map(|&k| (k.label(), table.tier(k).label())),
        )
        .chain(std::iter::once(("prefix_sum_float", "scalar")))
        .collect::<Vec<_>>();
    let kernels = kernels
        .into_iter()
        .map(|(kernel, tier)| KernelChoice { kernel, tier })
        .collect();
    DispatchReport {
        arch: std::env::consts::ARCH,
        features: cpu_features(),
        tiers: Tier::available(),
        kernels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_is_always_available_and_best_is_available() {
        assert!(Tier::Scalar.is_available());
        assert!(Tier::best().is_available());
        assert_eq!(Tier::available()[0], Tier::Scalar);
        assert!(Tier::available().contains(&Tier::best()));
    }

    #[test]
    fn unavailable_tiers_are_refused() {
        for t in ALL_TIERS {
            assert_eq!(t.require().is_ok(), t.is_available(), "{t}");
        }
        #[cfg(target_arch = "x86_64")]
        assert_eq!(Tier::Neon.require(), Err(TierUnavailable(Tier::Neon)));
    }

    #[test]
    fn the_report_names_every_kernel_once() {
        let r = dispatch_report();
        let mut names: Vec<_> = r.kernels.iter().map(|k| k.kernel).collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n);
        assert_eq!(r.arch, std::env::consts::ARCH);
        let line = r.event().kv_line();
        assert!(line.starts_with("event=prims.dispatch arch="), "{line}");
        assert!(line.contains("kernels=crc32c:"), "{line}");
    }
}
