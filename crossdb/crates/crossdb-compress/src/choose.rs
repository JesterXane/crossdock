//! The cascade chooser (wiki: CrossDB-Storage-Format, "The chooser"), after BtrBlocks (Kuschewski et al., SIGMOD
//! 2023, §3.1 and §3.2): statistics exclude codecs that cannot win, each remaining codec codes a sample of 10 runs
//! of 64 values with its children chosen the same way, and the smallest estimate wins; ties go to the faster
//! decoder. The chosen codec then codes the whole column, and each child column is chosen for one level down, to
//! depth 3.

use std::collections::HashSet;

use crossdb_prims::rng::SplitMix64;

use crate::block::{Codec, Data, MAX_DEPTH, ValueType, encode_plain};
use crate::stats::{Choice, Reason};

/// Sample runs (BtrBlocks §3.1: 10 runs of 64 values).
pub const SAMPLE_RUNS: usize = 10;
/// Values per sample run.
pub const SAMPLE_RUN_LEN: usize = 64;
/// The seed of the sample positions.
pub const SAMPLE_SEED: u64 = 79;

/// The encoder's state: whether choices are recorded, and the choices so far.
pub(crate) struct Ctx {
    record: bool,
    pub(crate) choices: Vec<Choice>,
}

impl Ctx {
    pub(crate) fn new(record: bool) -> Ctx {
        Ctx {
            record,
            choices: Vec::new(),
        }
    }

    /// Codes a child column at `depth`, the chooser picking its codec.
    pub(crate) fn child(&mut self, data: &Data, depth: u8) -> Vec<u8> {
        encode_column(data, depth, None, self).expect("the chooser always finds a codec")
    }

    fn push(
        &mut self,
        data: &Data,
        depth: u8,
        codec: Codec,
        estimates: Vec<(Codec, u64)>,
        reason: Reason,
    ) {
        if self.record {
            self.choices.push(Choice {
                depth,
                value_type: data.ty(),
                values: data.len(),
                codec,
                estimates,
                reason,
            });
        }
    }
}

/// The codecs the chooser tries for a type (wiki, "The chooser"), before the statistics exclude any.
pub fn candidates(ty: ValueType) -> &'static [Codec] {
    use Codec::*;
    if ty.is_int() {
        &[For, Delta, Dict, FlRle, Rle, Frequency]
    } else if ty.is_float() {
        &[Dict, FlRle, Rle, Frequency, Alp, AlpRd, Plain]
    } else {
        &[Dict, FlRle, Rle, Frequency, Fsst, Plain]
    }
}

/// The statistics the chooser excludes codecs with: distinct values and the average run length.
pub(crate) struct Statistics {
    pub(crate) distinct: usize,
    pub(crate) average_run: f64,
}

pub(crate) fn statistics(data: &Data) -> Statistics {
    let (distinct, runs) = match data {
        Data::Fixed { bits, .. } => (
            bits.iter().collect::<HashSet<_>>().len(),
            1 + bits.windows(2).filter(|w| w[0] != w[1]).count(),
        ),
        Data::Bytes(s) => (
            s.iter().collect::<HashSet<_>>().len(),
            1 + s.windows(2).filter(|w| w[0] != w[1]).count(),
        ),
    };
    Statistics {
        distinct,
        average_run: data.len() as f64 / runs as f64,
    }
}

/// The sample: the whole column up to 640 values; otherwise one run of 64 from each tenth, at a seeded position.
pub(crate) fn sample(data: &Data) -> Data {
    let n = data.len();
    if n <= SAMPLE_RUNS * SAMPLE_RUN_LEN {
        return data.clone();
    }
    let mut rng = SplitMix64::new(SAMPLE_SEED);
    let parts = (0..SAMPLE_RUNS)
        .map(|k| {
            let (lo, hi) = (k * n / SAMPLE_RUNS, (k + 1) * n / SAMPLE_RUNS);
            let room = (hi - lo - SAMPLE_RUN_LEN) as u64 + 1;
            let start = lo + (rng.next_u64() % room) as usize;
            data.slice(start, start + SAMPLE_RUN_LEN)
        })
        .collect();
    Data::concat(data.ty(), parts)
}

/// Codes `data` with `codec`, or `None` if the codec does not code it.
pub(crate) fn encode_with(codec: Codec, data: &Data, depth: u8, ctx: &mut Ctx) -> Option<Vec<u8>> {
    if !codec.allows(data.ty())
        || data.len() == 0 && codec != Codec::Plain
        || depth >= MAX_DEPTH && codec.has_children()
    {
        return None;
    }
    match codec {
        Codec::Constant => crate::constant::encode_node(data, depth),
        Codec::Dict => crate::dict::encode_node(data, depth, ctx),
        Codec::Rle => crate::rle::encode_node(data, depth, ctx),
        Codec::FlRle => crate::rle::encode_fl_node(data, depth, ctx),
        Codec::Frequency => crate::frequency::encode_node(data, depth, ctx),
        Codec::For => crate::for_::encode_node(data, depth),
        Codec::Delta => crate::delta::encode_node(data, depth, ctx),
        Codec::Fsst => crate::fsst::encode_node(data, depth, ctx),
        Codec::Alp => crate::alp::encode_node(data, depth, ctx),
        Codec::AlpRd => crate::alp::encode_rd_node(data, depth, ctx),
        Codec::Plain => Some(encode_plain(data, depth)),
    }
}

/// Codes `data` at `depth` with `forced`, or with the codec the chooser picks. `None` only when a forced codec does
/// not code the column.
pub(crate) fn encode_column(
    data: &Data,
    depth: u8,
    forced: Option<Codec>,
    ctx: &mut Ctx,
) -> Option<Vec<u8>> {
    if let Some(codec) = forced {
        let bytes = encode_with(codec, data, depth, ctx)?;
        ctx.push(data, depth, codec, Vec::new(), Reason::Forced);
        return Some(bytes);
    }
    if data.len() == 0 {
        ctx.push(data, depth, Codec::Plain, Vec::new(), Reason::Empty);
        return Some(encode_plain(data, depth));
    }
    let stats = statistics(data);
    if stats.distinct == 1 {
        ctx.push(data, depth, Codec::Constant, Vec::new(), Reason::OneValue);
        return crate::constant::encode_node(data, depth);
    }
    if depth >= MAX_DEPTH {
        let codec = if data.ty().is_int() {
            Codec::For
        } else {
            Codec::Plain
        };
        ctx.push(data, depth, codec, Vec::new(), Reason::MaxDepth);
        return encode_with(codec, data, depth, ctx);
    }
    let tried: Vec<Codec> = candidates(data.ty())
        .iter()
        .copied()
        .filter(|c| match c {
            Codec::Rle | Codec::FlRle => stats.average_run >= 2.0,
            Codec::Frequency => stats.distinct * 2 < data.len(),
            _ => true,
        })
        .collect();
    let s = sample(data);
    let mut quiet = Ctx::new(false);
    let mut estimates: Vec<(Codec, u64)> = tried
        .iter()
        .filter_map(|&c| encode_with(c, &s, depth, &mut quiet).map(|b| (c, b.len() as u64)))
        .collect();
    let mut ranked = estimates.clone();
    ranked.sort_by_key(|&(c, size)| (size, c.speed_rank()));
    let tie = ranked.len() > 1 && ranked[0].1 == ranked[1].1;
    for (i, &(codec, _)) in ranked.iter().enumerate() {
        let at = ctx.choices.len();
        ctx.push(
            data,
            depth,
            codec,
            std::mem::take(&mut estimates),
            match (i, tie) {
                (0, true) => Reason::TieFasterDecode,
                (0, false) => Reason::SmallestEstimate,
                _ => Reason::Fallback,
            },
        );
        if let Some(bytes) = encode_with(codec, data, depth, ctx) {
            return Some(bytes);
        }
        if ctx.record {
            estimates = ctx.choices[at].estimates.clone();
            ctx.choices.truncate(at);
        }
    }
    let codec = if data.ty().is_int() {
        Codec::For
    } else {
        Codec::Plain
    };
    ctx.push(data, depth, codec, estimates, Reason::Fallback);
    encode_with(codec, data, depth, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sample_is_ten_runs_of_64_and_deterministic() {
        let data = Data::Fixed {
            ty: ValueType::U32,
            bits: (0..65_536).collect(),
        };
        let s = sample(&data);
        assert_eq!(s.len(), 640);
        assert_eq!(s, sample(&data));
        let bits = crate::block::fixed_bits(&s);
        for (k, run) in bits.chunks(64).enumerate() {
            assert!(
                run.windows(2).all(|w| w[1] == w[0] + 1),
                "run {k} is consecutive"
            );
            assert!(
                run[0] >= (k * 6553) as u64 && run[63] < ((k + 1) * 6554) as u64,
                "run {k} is in its tenth"
            );
        }
        let small = Data::Bytes(vec![b"a".to_vec(); 100]);
        assert_eq!(sample(&small), small);
    }

    #[test]
    fn statistics_exclude_rle_and_frequency() {
        let st = statistics(&Data::Fixed {
            ty: ValueType::U8,
            bits: vec![1, 1, 2, 2, 3, 3],
        });
        assert_eq!(st.distinct, 3);
        assert!((st.average_run - 2.0).abs() < 1e-12);
    }
}
