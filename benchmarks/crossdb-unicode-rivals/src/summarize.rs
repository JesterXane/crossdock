//! Summarizes `runs.sh`'s raw lines: for each case (mode, workload, property, design), the mean of the per-process
//! medians across runs, its 99% confidence interval (Student t, n - 1 degrees of freedom), and the lookups per
//! second it means. Then, per mode, workload and property, each design's speed-up over the proven design (the
//! faster of our two CodePointTrie variants) and whether it meets rule 18's decision rule: at least 10% faster and
//! non-overlapping 99% intervals.
//!
//! With `--chart <file>`, it also writes the input of TermRecord's `chart` command: million lookups per second
//! (code points times properties, over the time per pass) with their 99% intervals, for the combined lookup on the
//! mixed corpus in both modes and on the ASCII-heavy and uniform corpora over UTF-8.
//!
//! ```text
//! summarize <raw.txt> [--chart <chart.csv>]
//! ```

use std::collections::BTreeMap;

/// Two-sided 99% Student t quantiles (t_{0.995, df}) for df = 1..=30, from the standard table (NIST/SEMATECH
/// e-Handbook of Statistical Methods, section 1.3.6.7.2).
const T995: [f64; 30] = [
    63.657, 9.925, 5.841, 4.604, 4.032, 3.707, 3.499, 3.355, 3.250, 3.169, 3.106, 3.055, 3.012,
    2.977, 2.947, 2.921, 2.898, 2.878, 2.861, 2.845, 2.831, 2.819, 2.807, 2.797, 2.787, 2.779,
    2.771, 2.763, 2.756, 2.750,
];

/// The value of `key=` in a raw line: quoted (`name="..."`), or else everything up to the next ` word=` (the design
/// names in `tier=` contain spaces and are not quoted).
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(&format!(" {key}="))? + key.len() + 2;
    let rest = &line[at..];
    if let Some(r) = rest.strip_prefix('"') {
        return r.split('"').next();
    }
    let b = rest.as_bytes();
    let mut end = rest.len();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b' ' {
            let w = b[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_lowercase() || **c == b'_')
                .count();
            if w > 0 && b.get(i + 1 + w) == Some(&b'=') {
                end = i;
                break;
            }
        }
        i += 1;
    }
    Some(&rest[..end])
}

struct Stat {
    mean: f64,
    lo: f64,
    hi: f64,
    n: usize,
}

fn stat(v: &[f64]) -> Stat {
    let n = v.len();
    let mean = v.iter().sum::<f64>() / n as f64;
    let half = if n > 1 {
        let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
        T995[(n - 2).min(29)] * (var / n as f64).sqrt()
    } else {
        f64::NAN
    };
    Stat {
        mean,
        lo: mean - half,
        hi: mean + half,
        n,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args
        .first()
        .expect("summarize <raw.txt> [--chart <file>]")
        .clone();
    let chart = match args.get(1).map(String::as_str) {
        Some("--chart") => Some(args.get(2).expect("--chart <file>").clone()),
        Some(other) => panic!("unknown argument {other}"),
        None => None,
    };
    let text = std::fs::read_to_string(&path).expect("read raw");
    // (mode, workload, property) -> design -> (ns per run, code points)
    type Key = (String, String, String);
    let mut cases: BTreeMap<Key, BTreeMap<String, (Vec<f64>, f64)>> = BTreeMap::new();
    let mut sizes: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut meta = Vec::new();
    for line in text.lines() {
        if line.starts_with("meta:")
            || line.starts_with("machine:")
            || line.starts_with("workload:")
        {
            meta.push(line.to_string());
        } else if line.starts_with("size:") {
            let k = (
                field(line, "design").unwrap().to_string(),
                field(line, "property").unwrap().to_string(),
            );
            sizes.insert(k, field(line, "bytes").unwrap().to_string());
        } else if line.contains(" bench: ") {
            let g = |k| {
                field(line, k)
                    .unwrap_or_else(|| panic!("{k} in {line}"))
                    .to_string()
            };
            let key = (g("group"), g("size"), g("name"));
            let ns: f64 = g("median_ns").parse().unwrap();
            let cps: f64 = g("elements").parse().unwrap();
            let e = cases
                .entry(key)
                .or_default()
                .entry(g("tier"))
                .or_insert((Vec::new(), cps));
            e.0.push(ns);
        }
    }
    if let Some(out) = chart {
        std::fs::write(&out, chart_csv(&cases)).expect("write the chart CSV");
    }
    let mut seen = std::collections::BTreeSet::new();
    println!("# JAM-942 summary\n");
    for m in &meta {
        if m.starts_with("meta:") || m.starts_with("machine:") || seen.insert(m.clone()) {
            println!("    {m}");
        }
    }
    println!("\n## Table sizes (bytes)\n");
    println!("| design | property | bytes |\n| -- | -- | --: |");
    for ((d, p), b) in &sizes {
        println!("| {d} | {p} | {b} |");
    }
    println!("\n## Results\n");
    println!(
        "Per case: mean of the per-process medians (ns per pass), 99% CI, million code points per second (Mcp/s), and \
         the speed-up over the proven design (the faster CodePointTrie variant of ours on that row). `rule 18` is \
         yes (our new designs only; - for the rest) when the speed-up is at least 1.10 and the 99% intervals do not overlap.\n"
    );
    for ((mode, workload, prop), designs) in &cases {
        println!("### {mode} / {workload} / {prop}\n");
        println!(
            "| design | runs | ns per pass | 99% CI | Mcp/s | vs proven | rule 18 |\n| -- | --: | --: | -- | --: | --: | -- |"
        );
        let stats: Vec<(&String, Stat, f64)> = designs
            .iter()
            .map(|(d, (v, cps))| (d, stat(v), *cps))
            .collect();
        let proven = stats
            .iter()
            .filter(|(d, ..)| d.starts_with("CodePointTrie"))
            .min_by(|a, b| a.1.mean.total_cmp(&b.1.mean));
        let mut sorted: Vec<_> = stats.iter().collect();
        sorted.sort_by(|a, b| a.1.mean.total_cmp(&b.1.mean));
        for (d, s, cps) in sorted {
            let (speed, rule) = match proven {
                Some((_, p, _)) => {
                    let sp = p.mean / s.mean;
                    (
                        format!("{sp:.3}"),
                        // Rule 18's decision applies to our new designs only.
                        match (
                            group(d) == Some("candidates (ours)"),
                            sp >= 1.10 && s.hi < p.lo,
                        ) {
                            (false, _) => "-",
                            (true, true) => "yes",
                            (true, false) => "no",
                        },
                    )
                }
                None => ("-".into(), "-"),
            };
            println!(
                "| {d} | {} | {:.0} | {:.0} to {:.0} | {:.1} | {speed} | {rule} |",
                s.n,
                s.mean,
                s.lo,
                s.hi,
                cps / s.mean * 1e3
            );
        }
        println!();
    }
}

/// The chart's group of a design: ours (candidates), the rivals, our proven design, or a limit. Context rows are left
/// out.
fn group(design: &str) -> Option<&'static str> {
    if design.contains("context") {
        None
    } else if design.starts_with("limit") || design.starts_with("flat") {
        Some("limit")
    } else if design.starts_with("icu4") {
        Some("rivals")
    } else if design.starts_with("CodePointTrie") {
        Some("proven (ours)")
    } else {
        Some("candidates (ours)")
    }
}

type Cases = BTreeMap<(String, String, String), BTreeMap<String, (Vec<f64>, f64)>>;

fn chart_csv(cases: &Cases) -> String {
    let panels = [
        ("utf8", "mixed", "primary: mixed corpus - UTF-8 text"),
        ("cps", "mixed", "mixed corpus - decoded code points"),
        ("utf8", "ascii-heavy", "ASCII-heavy corpus - UTF-8 text"),
        (
            "utf8",
            "uniform-assigned",
            "uniform over assigned code points - UTF-8 text",
        ),
    ];
    let mut out = String::from("panel,label,group,value,low,high\n");
    for (mode, workload, title) in panels {
        let Some(designs) = cases.get(&(
            mode.to_string(),
            workload.to_string(),
            "combined".to_string(),
        )) else {
            continue;
        };
        let mut rows: Vec<(f64, String)> = Vec::new();
        for (design, (ns, cps)) in designs {
            let Some(g) = group(design) else { continue };
            let s = stat(ns);
            // Ten lookups per code point; time per pass in ns, so lookups per ns times 1e3 is millions per second.
            let rate = |t: f64| cps * 10.0 / t * 1e3;
            let (lo, hi) = if s.n > 1 {
                (rate(s.hi), rate(s.lo.max(f64::MIN_POSITIVE)))
            } else {
                (rate(s.mean), rate(s.mean))
            };
            rows.push((
                rate(s.mean),
                format!(
                    "{title},{design},{g},{:.3},{:.3},{:.3}",
                    rate(s.mean),
                    lo,
                    hi
                ),
            ));
        }
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, r) in rows {
            out.push_str(&r);
            out.push('\n');
        }
    }
    out
}
