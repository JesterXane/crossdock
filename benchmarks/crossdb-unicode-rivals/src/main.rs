//! The JAM-942 head-to-head (CLAUDE.md rules 17 and 18): CrossDB's code-point table designs against ICU4C 79.1 and
//! ICU4X 2.4, on the same property values (built from the pinned UCD 18.0.0 data by `crossdb-unicode-tables`), the
//! same corpora, in one process, on DB 9's runner (`crossdb_bench::harness::runner`): warm-up to steady state, rounds
//! in a seeded shuffled order, and the clock's own cost subtracted.
//!
//! - ICU's tries are built by ICU4C's own builder from our values; ICU4X reads the very same arrays (its format is
//!   ICU4C's), so the two rivals differ only in their lookup code.
//! - Before anything is timed, every rival trie is checked against the values for all 1,114,112 code points, and
//!   every fold of every corpus is checked equal to the flat array's: a design that computes something else is not
//!   measured.
//! - Two modes: `utf8` (the primary metric: valid UTF-8 text, decoding included) and `cps` (decoded code points).
//! - Two limits: `limit: read` (decoding the text, or reading the code points, alone) and `flat (limit)`.
//!
//! ```text
//! crossdb-unicode-rivals [--cpu 0] [--quick] [--seed N] [--run K] [--out <file to append the bench lines to>]
//! ```
#![allow(clippy::too_many_arguments)]

mod ffi;

use std::ffi::{CStr, c_void};
use std::hint::black_box;
use std::io::Write;
use std::rc::Rc;
use std::time::Duration;

use crossdb_bench::harness::{clock, runner};
use crossdb_bench::prims::Case;
use crossdb_unicode_tables::corpus::{self, Exemplars};
use crossdb_unicode_tables::designs::{
    BlockCached, Combined, CpTrieFast, CpTrieSmall, Design, Flat, MultiStage, PROPERTY_NAMES,
    Record, SimdBatched, Table, Utf8Driven,
};
use crossdb_unicode_tables::props::{self, CODE_POINTS, Property};
use icu_collections::codepointtrie::{
    CodePointTrie, CodePointTrieHeader, TrieType, TrieValue, Typed, TypedCodePointTrie,
};
use zerovec::ZeroVec;

/// The value width of each property, in [`PROPERTY_NAMES`] order: the element types of [`Combined`]'s tables, used
/// for ICU's tries too.
const WIDTHS: [u32; 10] = [8, 8, 8, 8, 8, 16, 8, 16, 8, 32];

/// The default seed of the corpora ("JAM942" in ASCII).
const SEED: u64 = 0x4A41_4D39_3432;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Utf8,
    Cps,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Utf8 => "utf8",
            Mode::Cps => "cps",
        }
    }
}

/// One workload's text and its decoded code points.
struct Input {
    text: String,
    cps: Vec<u32>,
}

/// A measured fold: the wrapping sum of the selected property values of every code point of the input.
type Fold = Rc<dyn Fn(Mode, &Input) -> u64>;

// ---------------------------------------------------------------------------------------------------------------
// ICU4C

/// One ICU4C trie (never freed: the process measures until it exits).
#[derive(Clone, Copy)]
struct IcuTrie(*const c_void);

fn icu_tries(props: &[Property], fast: bool) -> Vec<IcuTrie> {
    props
        .iter()
        .zip(WIDTHS)
        .map(|(p, w)| {
            // SAFETY: `values` is 0x110000 values, as the shim requires.
            let t = unsafe { ffi::rv_icu_build(p.values.as_ptr(), i32::from(fast), w as i32) };
            assert!(!t.is_null(), "ICU4C could not build {}", p.name);
            for (c, &v) in p.values.iter().enumerate() {
                // SAFETY: `t` is a trie the shim built.
                let got = unsafe { ffi::rv_icu_get(t, c as u32) };
                assert_eq!(
                    got,
                    v,
                    "ICU4C {} trie, {}: U+{c:04X}",
                    if fast { "fast" } else { "small" },
                    p.name
                );
            }
            IcuTrie(t)
        })
        .collect()
}

fn icu_bytes(tries: &[IcuTrie]) -> Vec<usize> {
    // SAFETY: each is a trie the shim built.
    tries
        .iter()
        .map(|t| unsafe { ffi::rv_icu_size(t.0) } as usize)
        .collect()
}

fn icu_property(t: IcuTrie, fast: bool, width: u32) -> Fold {
    let (cps_fold, utf8_fold) = ffi::folds(fast, width);
    Rc::new(move |mode, i: &Input| match mode {
        // SAFETY: `t` matches the fold's type and width; the slices are valid for their lengths, and the text is
        // valid UTF-8.
        Mode::Utf8 => unsafe { utf8_fold(t.0, i.text.as_ptr(), i.text.len()) },
        Mode::Cps => unsafe { cps_fold(t.0, i.cps.as_ptr(), i.cps.len()) },
    })
}

fn icu_combined(tries: &[IcuTrie], fast: bool) -> Fold {
    let ptrs: Vec<*const c_void> = tries.iter().map(|t| t.0).collect();
    Rc::new(move |mode, i: &Input| match mode {
        // SAFETY: ten tries of the shim's widths, all fast or all small; valid slices; valid UTF-8.
        Mode::Utf8 => unsafe {
            ffi::rv_icu_combined_utf8(
                ptrs.as_ptr(),
                i32::from(fast),
                i.text.as_ptr(),
                i.text.len(),
            )
        },
        Mode::Cps => unsafe {
            ffi::rv_icu_combined_cps(ptrs.as_ptr(), i32::from(fast), i.cps.as_ptr(), i.cps.len())
        },
    })
}

// ---------------------------------------------------------------------------------------------------------------
// ICU4X

/// ICU4X's trie over the very arrays ICU4C built (copied into owned `ZeroVec`s).
fn icu4x_trie<T: TrieValue + zerovec::ule::AsULE + Copy>(t: IcuTrie) -> CodePointTrie<'static, T> {
    let mut p = std::mem::MaybeUninit::<ffi::Parts>::uninit();
    // SAFETY: `t` is a trie the shim built; the shim fills every field.
    let p = unsafe {
        ffi::rv_icu_parts_of(t.0, p.as_mut_ptr());
        p.assume_init()
    };
    // SAFETY: ICU4C's index and data arrays, of the lengths it reports, live as long as the trie (forever here); the
    // data's element type is the trie's value width, which the caller chose to match.
    let (index, data) = unsafe {
        (
            std::slice::from_raw_parts(p.index, p.index_length as usize),
            std::slice::from_raw_parts(p.data as *const T, p.data_length as usize),
        )
    };
    let header = CodePointTrieHeader {
        high_start: p.high_start,
        shifted12_high_start: p.shifted12_high_start,
        index3_null_offset: p.index3_null_offset,
        data_null_offset: p.data_null_offset,
        null_value: p.null_value,
        trie_type: if p.trie_type == 0 {
            TrieType::Fast
        } else {
            TrieType::Small
        },
    };
    CodePointTrie::try_new(
        header,
        ZeroVec::alloc_from_slice(index),
        ZeroVec::alloc_from_slice(data),
    )
    .expect("ICU4X accepts ICU4C's trie")
}

/// The ten ICU4X tries of one type (`F8`, `F16` and `F32` are all fast or all small).
struct X<F8, F16, F32> {
    t8: [F8; 7],   // gcb, wb, sb, incb, extpict, ccc, quick_check
    t16: [F16; 2], // case, decomposition
    t32: F32,      // ducet
}

impl<F8, F16, F32> X<F8, F16, F32>
where
    F8: TypedCodePointTrie<'static, u8>,
    F16: TypedCodePointTrie<'static, u16>,
    F32: TypedCodePointTrie<'static, u32>,
{
    #[inline(always)]
    fn all_char(&self, c: char) -> u64 {
        let [a, b, cc, d, e, f, g] = &self.t8;
        let [h, i] = &self.t16;
        u64::from(a.get(c))
            + u64::from(b.get(c))
            + u64::from(cc.get(c))
            + u64::from(d.get(c))
            + u64::from(e.get(c))
            + u64::from(f.get(c))
            + u64::from(g.get(c))
            + u64::from(h.get(c))
            + u64::from(i.get(c))
            + u64::from(self.t32.get(c))
    }

    #[inline(always)]
    fn all_u32(&self, c: u32) -> u64 {
        let [a, b, cc, d, e, f, g] = &self.t8;
        let [h, i] = &self.t16;
        u64::from(a.get32(c))
            + u64::from(b.get32(c))
            + u64::from(cc.get32(c))
            + u64::from(d.get32(c))
            + u64::from(e.get32(c))
            + u64::from(f.get32(c))
            + u64::from(g.get32(c))
            + u64::from(h.get32(c))
            + u64::from(i.get32(c))
            + u64::from(self.t32.get32(c))
    }

    #[inline(never)]
    fn fold(&self, mode: Mode, i: &Input) -> u64 {
        match mode {
            Mode::Utf8 => i
                .text
                .chars()
                .fold(0u64, |a, c| a.wrapping_add(self.all_char(c))),
            Mode::Cps => i
                .cps
                .iter()
                .fold(0u64, |a, &c| a.wrapping_add(self.all_u32(c))),
        }
    }
}

#[inline(never)]
fn x_fold_one<T: TrieValue + Into<u32>, F: TypedCodePointTrie<'static, T>>(
    t: &F,
    mode: Mode,
    i: &Input,
) -> u64 {
    match mode {
        Mode::Utf8 => i
            .text
            .chars()
            .fold(0u64, |a, c| a.wrapping_add(u64::from(t.get(c).into()))),
        Mode::Cps => i
            .cps
            .iter()
            .fold(0u64, |a, &c| a.wrapping_add(u64::from(t.get32(c).into()))),
    }
}

fn fast<T: TrieValue>(
    t: CodePointTrie<'static, T>,
) -> icu_collections::codepointtrie::FastCodePointTrie<'static, T> {
    match t.to_typed() {
        Typed::Fast(f) => f,
        Typed::Small(_) => panic!("expected a fast trie"),
    }
}

fn small<T: TrieValue>(
    t: CodePointTrie<'static, T>,
) -> icu_collections::codepointtrie::SmallCodePointTrie<'static, T> {
    match t.to_typed() {
        Typed::Small(s) => s,
        Typed::Fast(_) => panic!("expected a small trie"),
    }
}

/// ICU4X's combined fold and its ten per-property folds, over ICU4C's tries of one type.
fn icu4x(tries: &[IcuTrie], is_fast: bool) -> (Fold, Vec<Fold>) {
    macro_rules! build {
        ($typed:ident) => {{
            let t8 = [0, 1, 2, 3, 4, 6, 8].map(|i| $typed(icu4x_trie::<u8>(tries[i])));
            let t16 = [5, 7].map(|i| $typed(icu4x_trie::<u16>(tries[i])));
            let t32 = $typed(icu4x_trie::<u32>(tries[9]));
            let x = Rc::new(X { t8, t16, t32 });
            let mut per: Vec<Fold> = Vec::new();
            for p in 0..10 {
                let x = Rc::clone(&x);
                per.push(match p {
                    5 => Rc::new(move |m, i: &Input| x_fold_one(&x.t16[0], m, i)),
                    7 => Rc::new(move |m, i: &Input| x_fold_one(&x.t16[1], m, i)),
                    9 => Rc::new(move |m, i: &Input| x_fold_one(&x.t32, m, i)),
                    _ => {
                        let k = [0, 1, 2, 3, 4, usize::MAX, 5, usize::MAX, 6][p];
                        Rc::new(move |m, i: &Input| x_fold_one(&x.t8[k], m, i))
                    }
                });
            }
            let all: Fold = Rc::new(move |m, i: &Input| x.fold(m, i));
            (all, per)
        }};
    }
    if is_fast { build!(fast) } else { build!(small) }
}

// ---------------------------------------------------------------------------------------------------------------
// CrossDB's designs

/// The combined fold and per-property folds of design `D`, with `utf8` the combined UTF-8 fold to use.
fn ours<D: Design + 'static>(
    props: &[Property],
    utf8: fn(&Combined<D>, &str) -> u64,
    cps: fn(&Combined<D>, &[u32]) -> u64,
) -> (Fold, Vec<Fold>, Vec<usize>, Rc<Combined<D>>) {
    let c = Rc::new(Combined::<D>::build(props));
    let bytes = c.tables().iter().map(|t| t.bytes()).collect();
    let per = (0..10)
        .map(|p| {
            let c = Rc::clone(&c);
            Rc::new(move |m, i: &Input| {
                let t = c.tables()[p];
                match m {
                    Mode::Utf8 => t.fold_text(&i.text),
                    Mode::Cps => t.fold_cps(&i.cps),
                }
            }) as Fold
        })
        .collect();
    let cc = Rc::clone(&c);
    let all: Fold = Rc::new(move |m, i: &Input| match m {
        Mode::Utf8 => utf8(&cc, &i.text),
        Mode::Cps => cps(&cc, &i.cps),
    });
    (all, per, bytes, c)
}

fn record(props: &[Property]) -> (Fold, Vec<Fold>, usize, usize) {
    let r = Rc::new(Record::build(props));
    let mut per: Vec<Fold> = Vec::new();
    macro_rules! each {
        ($($i:literal)*) => {$({
            let r = Rc::clone(&r);
            per.push(Rc::new(move |m, i: &Input| {
                let t = r.property::<$i>();
                match m {
                    Mode::Utf8 => t.fold_text(&i.text),
                    Mode::Cps => t.fold_cps(&i.cps),
                }
            }));
        })*};
    }
    each!(0 1 2 3 4 5 6 7 8 9);
    let (bytes, records) = (r.bytes(), r.records());
    let all: Fold = Rc::new(move |m, i: &Input| match m {
        Mode::Utf8 => r.fold_text(&i.text),
        Mode::Cps => r.fold_cps(&i.cps),
    });
    (all, per, bytes, records)
}

// ---------------------------------------------------------------------------------------------------------------

struct Entry {
    tier: &'static str,
    all: Fold,
    per: Option<Vec<Fold>>,
}

fn limit_read() -> Fold {
    Rc::new(|m, i: &Input| match m {
        Mode::Utf8 => i
            .text
            .chars()
            .fold(0u64, |a, c| a.wrapping_add(u64::from(c))),
        Mode::Cps => i
            .cps
            .iter()
            .fold(0u64, |a, &c| a.wrapping_add(u64::from(c))),
    })
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn main() {
    let mut cpu = 0usize;
    let mut quick = false;
    let mut seed = SEED;
    let mut run_label = String::from("1");
    let mut out: Option<String> = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--cpu" => cpu = it.next().and_then(|v| v.parse().ok()).expect("--cpu <n>"),
            "--quick" => quick = true,
            "--seed" => seed = it.next().and_then(|v| v.parse().ok()).expect("--seed <n>"),
            "--run" => run_label = it.next().expect("--run <k>"),
            "--out" => out = Some(it.next().expect("--out <file>")),
            _ => {
                eprintln!(
                    "usage: crossdb-unicode-rivals [--cpu 0] [--quick] [--seed N] [--run K] [--out <file>]"
                );
                std::process::exit(2);
            }
        }
    }
    crossdb_sys::thread::pin_current_thread(cpu).expect("pin to the CPU");
    let target = if quick { 1 << 20 } else { 64 << 20 };
    // The spike's protocol (rounds per process, round length) on DB 9's runner; warm-up and the rest are DB 9's
    // defaults. The round-order shuffle is seeded with the corpus seed and the run number, so each process differs.
    let cfg = runner::Config {
        round: Duration::from_millis(if quick { 1 } else { 4 }),
        rounds: if quick { 3 } else { 7 },
        seed: seed ^ run_label.parse::<u64>().unwrap_or(0),
        ..runner::Config::default()
    };
    let (clk, clock_report) = clock::choose(Duration::from_millis(50));
    // SAFETY: the shim returns a static C string.
    let icu_version = unsafe { CStr::from_ptr(ffi::rv_icu_version()) }.to_string_lossy();
    let log = |line: String| {
        println!("{line}");
        if let Some(path) = &out {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .expect("open --out");
            writeln!(f, "{line}").expect("write --out");
        }
    };
    log(format!(
        "meta: run={run_label} cpu={cpu} seed={seed} generator={} target_bytes={target} rounds={} icu4c={icu_version} \
         icu4x=2.4.0 runner=db9 round_ms={} shuffle_seed={} {}",
        corpus::GENERATOR_VERSION,
        cfg.rounds,
        cfg.round.as_millis(),
        cfg.seed,
        clock_report.chosen_measure().kv()
    ));

    let props = props::all().expect("pinned UCD data");
    assert!(props.iter().all(|p| p.values.len() == CODE_POINTS));

    // The designs, each checked against the values for every code point by crossdb-unicode-tables' differential
    // tests; the rivals are checked here.
    let mut entries: Vec<Entry> = Vec::new();
    let mut sizes: Vec<(&'static str, Vec<usize>)> = Vec::new();
    macro_rules! design {
        ($d:ty, $utf8:expr, $cps:expr) => {{
            let (all, per, bytes, c) = ours::<$d>(&props, $utf8, $cps);
            sizes.push((<$d as Design>::NAME, bytes));
            entries.push(Entry {
                tier: <$d as Design>::NAME,
                all,
                per: Some(per),
            });
            c
        }};
    }
    design!(
        Flat,
        Combined::<Flat>::fold_text,
        Combined::<Flat>::fold_cps
    );
    design!(
        CpTrieFast,
        Combined::<CpTrieFast>::fold_text,
        Combined::<CpTrieFast>::fold_cps
    );
    design!(
        CpTrieSmall,
        Combined::<CpTrieSmall>::fold_text,
        Combined::<CpTrieSmall>::fold_cps
    );
    let ms = design!(
        MultiStage,
        Combined::<MultiStage>::fold_text,
        Combined::<MultiStage>::fold_cps
    );
    let bc = design!(
        BlockCached,
        Combined::<BlockCached>::fold_text,
        Combined::<BlockCached>::fold_cps
    );
    design!(
        Utf8Driven,
        Combined::<Utf8Driven>::fold_utf8,
        Combined::<Utf8Driven>::fold_cps
    );
    design!(
        SimdBatched,
        Combined::<SimdBatched>::fold_batched,
        Combined::<SimdBatched>::fold_cps_batched
    );
    {
        let (all, per, bytes, records) = record(&props);
        log(format!(
            "size: design=\"{}\" property=all bytes={bytes} records={records}",
            Record::NAME
        ));
        entries.push(Entry {
            tier: Record::NAME,
            all,
            per: Some(per),
        });
    }
    for (name, (t, shape)) in PROPERTY_NAMES.iter().zip(ms.tables().iter().zip([
        &ms.gcb.shape(),
        &ms.wb.shape(),
        &ms.sb.shape(),
        &ms.incb.shape(),
        &ms.extpict.shape(),
        &ms.case.shape(),
        &ms.ccc.shape(),
        &ms.decomposition.shape(),
        &ms.quick_check.shape(),
        &ms.ducet.shape(),
    ])) {
        log(format!(
            "shape: design=\"{}\" property={name} shape=\"{shape}\" bytes={}",
            MultiStage::NAME,
            t.bytes()
        ));
    }
    for (fast, tier, xtier) in [
        (true, "icu4c fast", "icu4x fast"),
        (false, "icu4c small", "icu4x small"),
    ] {
        let tries = icu_tries(&props, fast);
        sizes.push((tier, icu_bytes(&tries)));
        let per = tries
            .iter()
            .zip(WIDTHS)
            .map(|(&t, w)| icu_property(t, fast, w))
            .collect();
        entries.push(Entry {
            tier,
            all: icu_combined(&tries, fast),
            per: Some(per),
        });
        let (all, per) = icu4x(&tries, fast);
        entries.push(Entry {
            tier: xtier,
            all,
            per: Some(per),
        });
    }
    for (design, bytes) in &sizes {
        for (name, b) in PROPERTY_NAMES.iter().zip(bytes) {
            log(format!(
                "size: design=\"{design}\" property={name} bytes={b}"
            ));
        }
        log(format!(
            "size: design=\"{design}\" property=all bytes={}",
            bytes.iter().sum::<usize>()
        ));
    }
    entries.push(Entry {
        tier: "limit: read",
        all: limit_read(),
        per: None,
    });

    let exemplars = corpus::modern_exemplars().expect("CLDR 49 exemplars");
    type Gen = Box<dyn Fn(&[(String, Exemplars)]) -> String>;
    let mut workloads: Vec<(&'static str, Gen)> = vec![
        ("mixed", Box::new(move |e| corpus::mixed(seed, target, e))),
        (
            "ascii-heavy",
            Box::new(move |e| corpus::ascii_heavy(seed, target, e)),
        ),
        (
            "uniform-assigned",
            Box::new(move |_| corpus::uniform_assigned(seed, target).expect("UnicodeData.txt")),
        ),
    ];
    for (script, locale) in corpus::SCRIPTS {
        workloads.push((
            leak(format!("script:{script}")),
            Box::new(move |e| corpus::single(seed, target, e, locale)),
        ));
    }

    for (k, (workload, generate)) in workloads.iter().enumerate() {
        let text = generate(&exemplars);
        let input = Rc::new(Input {
            cps: corpus::code_points(&text),
            text,
        });
        let n = input.cps.len();
        log(format!(
            "workload: name={workload} bytes={} code_points={n} block_cache_hit_rate={:.4}",
            input.text.len(),
            bc.gcb.hit_rate(&input.cps)
        ));
        // Per-property rows on the primary workload only; the others measure the combined lookup.
        let per_property = k == 0;
        let mut cases = Vec::new();
        for mode in [Mode::Utf8, Mode::Cps] {
            let mut push =
                |name: &'static str, tier: &'static str, f: &Fold, check: Option<u64>| {
                    let got = f(mode, &input);
                    if let Some(want) = check {
                        assert_eq!(
                            got,
                            want,
                            "{tier} {name} {} on {workload}: wrong result",
                            mode.name()
                        );
                    }
                    let (f, input) = (Rc::clone(f), Rc::clone(&input));
                    cases.push(Case::new(
                        mode.name(),
                        name,
                        tier,
                        workload,
                        n,
                        input.text.len(),
                        move || {
                            black_box(f(mode, black_box(&input)));
                        },
                    ));
                };
            let want_all = entries[0].all.as_ref()(mode, &input);
            for e in &entries {
                let check = (e.tier != "limit: read").then_some(want_all);
                push("combined", e.tier, &e.all, check);
            }
            if per_property {
                for p in 0..10 {
                    let want = entries[0].per.as_ref().expect("flat")[p](mode, &input);
                    for e in &entries {
                        if let Some(per) = &e.per {
                            push(PROPERTY_NAMES[p], e.tier, &per[p], Some(want));
                        }
                    }
                }
            }
            if mode == Mode::Utf8 && per_property {
                // Context only: ICU's public API on ICU's own data (4 properties), not comparable value for value.
                let f: Fold = Rc::new(|_, i: &Input| {
                    // SAFETY: valid UTF-8 of the given length.
                    unsafe { ffi::rv_icu_api_utf8(i.text.as_ptr(), i.text.len()) }
                });
                push("api: gcb+wb+sb+ccc", "icu4c api (context)", &f, None);
            }
        }
        let ids: Vec<_> = cases
            .iter()
            .map(|c| (c.group, c.name.clone(), c.tier, c.size, c.elements, c.bytes))
            .collect();
        let suite = runner::Suite {
            name: "unicode",
            benchmarks: cases.into_iter().map(Case::into_benchmark).collect(),
        };
        let result = runner::run(vec![suite], clk, clock_report.clone(), &cfg);
        assert_eq!(
            result.results.len(),
            ids.len(),
            "one result per case, in order"
        );
        for ((group, name, tier, size, elements, bytes), m) in ids.into_iter().zip(&result.results)
        {
            let min_ns = m.samples.iter().copied().fold(f64::INFINITY, f64::min);
            log(format!(
                "run={run_label} bench: group={group} name=\"{name}\" tier={tier} size={size} elements={elements} \
                 bytes={bytes} median_ns={:.1} min_ns={min_ns:.1} elements_per_s={:.3e} gb_per_s={:.3} steady={} \
                 warmup_ms={}",
                m.median_ns,
                elements as f64 / m.median_ns * 1e9,
                bytes as f64 / m.median_ns,
                m.steady,
                m.warmup.as_millis()
            ));
        }
    }
}
