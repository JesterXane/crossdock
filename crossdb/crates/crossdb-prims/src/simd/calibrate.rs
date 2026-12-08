//! Measured dispatch (DB 4, JAM-731; CLAUDE.md rule 17): each kernel family runs on the tier that was fastest on
//! this machine, not on the widest tier the CPU has. The widest tier is not always the fastest: on the machine the
//! ticket was measured on, for example, the AVX2 hardware gather is slower than a scalar loop for rows spread over
//! memory, and a hybrid CPU can run 256-bit code slower than 128-bit code on some cores.
//!
//! The first kernel call measures every available tier of every family on a small, cache-resident workload,
//! interleaving the tiers round by round so frequency changes affect them equally, and keeps the tier with the lowest
//! minimum time. The results never depend on the tier (the differential tests prove every tier equal to the scalar
//! one), so the choice changes only speed. Under Miri nothing is measured and every family uses the scalar tier.

use std::sync::OnceLock;
use std::time::Instant;

use super::compare::{between_with, compare_const_with};
use super::gather::gather_with;
use super::prefix::{Scan, prefix_sum_with};
use super::select::{filter_const_with, select_with};
use super::{FloatOrder, Op, Tier};
use crate::bitpack::{fastlanes, seq};

/// A kernel family with its own measured tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kernel {
    Compare,
    Between,
    Select,
    Filter,
    Gather,
    PrefixSum,
    FastLanesPack,
    FastLanesUnpack,
    SeqUnpack,
}

impl Kernel {
    pub const ALL: [Kernel; 9] = [
        Kernel::Compare,
        Kernel::Between,
        Kernel::Select,
        Kernel::Filter,
        Kernel::Gather,
        Kernel::PrefixSum,
        Kernel::FastLanesPack,
        Kernel::FastLanesUnpack,
        Kernel::SeqUnpack,
    ];

    /// The name used in the `prims.dispatch` event.
    pub fn label(self) -> &'static str {
        match self {
            Kernel::Compare => "compare",
            Kernel::Between => "between",
            Kernel::Select => "select",
            Kernel::Filter => "filter",
            Kernel::Gather => "gather",
            Kernel::PrefixSum => "prefix_sum_int",
            Kernel::FastLanesPack => "fastlanes_pack",
            Kernel::FastLanesUnpack => "fastlanes_unpack",
            Kernel::SeqUnpack => "seq_unpack",
        }
    }
}

/// One tier's measured time for one family: the minimum over the rounds of the mean time of one run of the workload,
/// in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measurement {
    pub kernel: Kernel,
    pub tier: Tier,
    pub min_ns: f64,
}

/// The measured table: the chosen tier of each family and every measurement behind it.
#[derive(Debug, Clone)]
pub struct Calibration {
    chosen: [Tier; Kernel::ALL.len()],
    pub measurements: Vec<Measurement>,
}

impl Calibration {
    /// The tier `kernel` runs on.
    pub fn tier(&self, kernel: Kernel) -> Tier {
        self.chosen[kernel as usize]
    }
}

/// Rounds per family; each round takes one sample of every tier, starting at a rotating tier.
const ROUNDS: usize = 7;
/// The target length of one sample, in nanoseconds. With 9 families, 7 rounds and up to 4 tiers, the whole
/// calibration takes about 9 * 7 * 4 * 20 us = 5 ms, once per process.
const SAMPLE_NS: f64 = 20_000.0;
/// Elements in each workload: 16 KiB of `u32`, resident in L1.
const ROWS: usize = 4096;

/// The process's measured table, measured on first use.
pub fn calibration() -> &'static Calibration {
    static TABLE: OnceLock<Calibration> = OnceLock::new();
    TABLE.get_or_init(measure)
}

/// The tier `kernel` runs on in this process.
pub fn tier_for(kernel: Kernel) -> Tier {
    calibration().tier(kernel)
}

fn measure() -> Calibration {
    let mut chosen = [Tier::Scalar; Kernel::ALL.len()];
    let mut measurements = Vec::new();
    if cfg!(miri) {
        return Calibration {
            chosen,
            measurements,
        };
    }
    let w = Workloads::new();
    let tiers = Tier::available();
    for kernel in Kernel::ALL {
        // Repetitions per sample, so one sample of the scalar tier (usually the slowest) takes about SAMPLE_NS: a
        // single run of a microsecond is too short to time reliably, above all inside a virtual machine.
        w.run(kernel, Tier::Scalar);
        let start = Instant::now();
        for _ in 0..3 {
            w.run(kernel, Tier::Scalar);
        }
        let one = (start.elapsed().as_nanos() as f64 / 3.0).max(1.0);
        let reps = ((SAMPLE_NS / one) as usize).clamp(1, 1000);
        let mut best = vec![f64::INFINITY; tiers.len()];
        for round in 0..ROUNDS {
            for k in 0..tiers.len() {
                let i = (round + k) % tiers.len();
                let start = Instant::now();
                for _ in 0..reps {
                    w.run(kernel, tiers[i]);
                }
                best[i] = best[i].min(start.elapsed().as_nanos() as f64 / reps as f64);
            }
        }
        let fastest = (0..tiers.len())
            .min_by(|&a, &b| best[a].total_cmp(&best[b]))
            .expect("the scalar tier is always available");
        chosen[kernel as usize] = tiers[fastest];
        measurements.extend(tiers.iter().zip(&best).map(|(&tier, &min_ns)| Measurement {
            kernel,
            tier,
            min_ns,
        }));
    }
    Calibration {
        chosen,
        measurements,
    }
}

/// The inputs and outputs of one representative call per family.
struct Workloads {
    col: Vec<i32>,
    mask: Vec<u64>,
    sel: Vec<u32>,
    rows: Vec<u32>,
    values: Vec<u32>,
    prefix: Vec<u32>,
    plain: Box<[u32; fastlanes::VECTOR]>,
    fl_packed: Vec<u32>,
    seq_packed: Vec<u8>,
    // Outputs, reused by every run.
    bits: std::cell::RefCell<Vec<u64>>,
    ids: std::cell::RefCell<Vec<u32>>,
    out32: std::cell::RefCell<Vec<u32>>,
    vector: std::cell::RefCell<Box<[u32; fastlanes::VECTOR]>>,
    out64: std::cell::RefCell<Vec<u64>>,
}

/// The fixed width of the bit-packing workloads.
const WIDTH: u32 = 10;
/// Values spread over 256 KiB, past L1, for the gather workload.
const GATHER_VALUES: usize = 1 << 16;

impl Workloads {
    fn new() -> Workloads {
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        let col: Vec<i32> = (0..ROWS).map(|_| next() as i32).collect();
        let mask: Vec<u64> = (0..ROWS / 64).map(|_| next()).collect();
        let sel: Vec<u32> = (0..ROWS as u32)
            .filter(|i| mask[*i as usize / 64] >> (i % 64) & 1 == 1)
            .collect();
        let rows: Vec<u32> = (0..ROWS)
            .map(|_| (next() % GATHER_VALUES as u64) as u32)
            .collect();
        let values: Vec<u32> = (0..GATHER_VALUES).map(|_| next() as u32).collect();
        let prefix: Vec<u32> = (0..ROWS).map(|_| next() as u32).collect();
        let mut plain = Box::new([0u32; fastlanes::VECTOR]);
        for v in plain.iter_mut() {
            *v = (next() & ((1 << WIDTH) - 1)) as u32;
        }
        let mut fl_packed = vec![0u32; fastlanes::packed_len::<u32>(WIDTH)];
        fastlanes::pack_with(Tier::Scalar, &plain, WIDTH, &mut fl_packed)
            .expect("scalar is available")
            .expect("the values fit the width");
        let seq_values: Vec<u64> = (0..ROWS).map(|_| next() & ((1 << WIDTH) - 1)).collect();
        let mut seq_packed = Vec::new();
        seq::pack(&seq_values, WIDTH, &mut seq_packed).expect("the values fit the width");
        Workloads {
            col,
            mask,
            sel,
            rows,
            values,
            prefix,
            plain,
            fl_packed,
            seq_packed,
            bits: std::cell::RefCell::new(vec![0; ROWS / 64]),
            ids: std::cell::RefCell::new(Vec::with_capacity(ROWS + 64)),
            out32: std::cell::RefCell::new(vec![0; ROWS]),
            vector: std::cell::RefCell::new(Box::new([0; fastlanes::VECTOR])),
            out64: std::cell::RefCell::new(vec![0; ROWS]),
        }
    }

    /// Runs `kernel`'s workload once on `tier`, which is available. Errors cannot happen with these inputs; they
    /// are ignored so a calibration run never panics.
    fn run(&self, kernel: Kernel, tier: Tier) {
        let c = self.col[ROWS / 2];
        match kernel {
            Kernel::Compare => {
                let _ = compare_const_with(
                    tier,
                    &self.col,
                    Op::Lt,
                    c,
                    FloatOrder::Ieee,
                    &mut self.bits.borrow_mut(),
                );
            }
            Kernel::Between => {
                let _ = between_with(
                    tier,
                    &self.col,
                    c,
                    c.saturating_add(i32::MAX / 2),
                    FloatOrder::Ieee,
                    &mut self.bits.borrow_mut(),
                );
            }
            Kernel::Select => {
                let _ = select_with(tier, &self.mask, ROWS, &mut self.ids.borrow_mut());
            }
            Kernel::Filter => {
                let _ = filter_const_with(
                    tier,
                    &self.col,
                    &self.sel,
                    Op::Ge,
                    c,
                    FloatOrder::Ieee,
                    &mut self.ids.borrow_mut(),
                );
            }
            Kernel::Gather => {
                let _ = gather_with(tier, &self.values, &self.rows, &mut self.out32.borrow_mut());
            }
            Kernel::PrefixSum => {
                let _ = prefix_sum_with(
                    tier,
                    &self.prefix,
                    &mut self.out32.borrow_mut(),
                    Scan::Inclusive,
                );
            }
            Kernel::FastLanesPack => {
                let mut out = self.out32.borrow_mut();
                for _ in 0..ROWS / fastlanes::VECTOR {
                    let _ = fastlanes::pack_with(
                        tier,
                        &self.plain,
                        WIDTH,
                        &mut out[..fastlanes::packed_len::<u32>(WIDTH)],
                    );
                }
            }
            Kernel::FastLanesUnpack => {
                let mut out = self.vector.borrow_mut();
                for _ in 0..ROWS / fastlanes::VECTOR {
                    let _ = fastlanes::unpack_with(tier, &self.fl_packed, WIDTH, &mut out);
                }
            }
            Kernel::SeqUnpack => {
                let _ =
                    seq::unpack_with(tier, &self.seq_packed, WIDTH, &mut self.out64.borrow_mut());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_family_has_an_available_tier_and_a_measurement_per_tier() {
        let c = calibration();
        for k in Kernel::ALL {
            assert!(c.tier(k).is_available(), "{k:?}");
        }
        if cfg!(miri) {
            assert!(c.measurements.is_empty());
            assert!(Kernel::ALL.iter().all(|&k| c.tier(k) == Tier::Scalar));
        } else {
            assert_eq!(
                c.measurements.len(),
                Kernel::ALL.len() * Tier::available().len()
            );
            for k in Kernel::ALL {
                let fastest = c
                    .measurements
                    .iter()
                    .filter(|m| m.kernel == k)
                    .min_by(|a, b| a.min_ns.total_cmp(&b.min_ns))
                    .unwrap();
                assert_eq!(fastest.tier, c.tier(k), "{k:?}");
                assert!(fastest.min_ns.is_finite() && fastest.min_ns >= 0.0);
            }
        }
    }

    #[test]
    fn labels_are_unique() {
        let mut l: Vec<_> = Kernel::ALL.iter().map(|k| k.label()).collect();
        l.sort();
        l.dedup();
        assert_eq!(l.len(), Kernel::ALL.len());
    }
}
