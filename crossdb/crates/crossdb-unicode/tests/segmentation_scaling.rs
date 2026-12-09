//! Segmentation runs in linear time on the inputs that made the first version quadratic (JAM-947's independent
//! review, findings 1 and 2): a period followed by a long run of spaces or closing punctuation (SB8 to SB11), and a
//! long run of regional indicators (GB12/GB13, WB15/WB16).
//!
//! Each input is 200,000 characters. Quadratic code took 1.72 s on 40,001 characters in a release build, so it
//! would take minutes here; the linear code takes well under a second in a debug build. The time bound is
//! deliberately loose, so a slow CI runner does not fail it, while a quadratic regression does.
#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use crossdb_unicode::segment::{grapheme_boundaries, sentence_boundaries, word_boundaries};

const N: usize = 200_000;
const BOUND: Duration = Duration::from_secs(20);

fn timed<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = f();
    let took = start.elapsed();
    assert!(took < BOUND, "{what} took {took:?} on {N} characters");
    out
}

#[test]
fn a_period_then_a_long_run_of_spaces_or_closes() {
    for filler in [" ", ")"] {
        let s = format!(".{}", filler.repeat(N));
        let b = timed(&format!("sentences of '.' + {N} × {filler:?}"), || {
            sentence_boundaries(&s)
        });
        // SB9 and SB10 keep the run with the period: one sentence.
        assert_eq!(b, vec![0, s.len()]);
        // A lowercase letter after the run continues the sentence (SB8); an uppercase one starts a new one (SB11).
        let lower = format!("{s}a");
        assert_eq!(
            timed("SB8", || sentence_boundaries(&lower)),
            vec![0, lower.len()]
        );
        let upper = format!("{s}A");
        assert_eq!(
            timed("SB11", || sentence_boundaries(&upper)),
            vec![0, s.len(), upper.len()]
        );
    }
}

#[test]
fn a_long_run_of_regional_indicators() {
    let s = "\u{1F1E6}".repeat(N);
    // Each regional indicator is 4 bytes; they pair up, so there is a boundary every 8 bytes.
    let pairs: Vec<usize> = (0..=N / 2).map(|k| k * 8).collect();
    assert_eq!(timed("graphemes", || grapheme_boundaries(&s)), pairs);
    assert_eq!(timed("words", || word_boundaries(&s)), pairs);
}
