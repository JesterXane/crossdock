//! `arch-bench`: times `arch_fitness::check` (discovery, parsing and every fitness function) on this repository and
//! on synthetic repositories of 10, 100 and 1,000 modules, against its limit: reading the same files' bytes with
//! `std::fs::read`, measured the same way (JAM-668 decisions 10 and 30). A second floor adds listing the same folders
//! first, which discovery cannot skip: the gap to it is parsing and checking. Run by hand, in release:
//!
//! ```text
//! cd arch && cargo run --release -p arch-bench
//! ```
//!
//! Each case runs 5 warm-up iterations, then 30 measured ones, so the files are in the page cache: the limit is
//! warm reads. It prints the median and a 99% confidence interval of the median (order statistics: the ranks whose
//! binomial(30, 1/2) tails hold at most 0.5% each), and the gap: our median over the limit's.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossdb_policy::scratch::Scratch;

const WARMUP: usize = 5;
const RUNS: usize = 30;

fn main() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    println!(
        "arch-bench: {WARMUP} warm-up runs, {RUNS} measured runs per case; median [99% CI of the median]\n"
    );
    println!(
        "| Case | Files | Bytes | arch-fitness check | Read the same bytes (limit) | Gap | Walk the same folders, then read (I/O floor) | Gap |"
    );
    println!("| -- | -- | -- | -- | -- | -- | -- | -- |");
    case("this repository", &repo);
    for n in [10, 100, 1000] {
        let s = synthetic(n);
        case(&format!("synthetic, {n} modules"), &s.root);
    }
}

fn case(name: &str, root: &Path) {
    let (_, findings) = arch_fitness::check(root);
    assert!(findings.is_empty(), "{name}: {findings:#?}");
    let files = files_read(root);
    let bytes: u64 = files
        .iter()
        .map(|f| fs::metadata(f).map(|m| m.len()).unwrap_or(0))
        .sum();
    let ours = measure(|| {
        let (repo, f) = arch_fitness::check(root);
        assert!(f.is_empty());
        std::hint::black_box(repo);
    });
    let limit = measure(|| {
        for f in &files {
            std::hint::black_box(fs::read(f).unwrap());
        }
    });
    // The folders arch-fitness lists to find the files: src/ and each Rust workspace, skipping the same folders.
    let floor = measure(|| {
        let mut n = 0usize;
        for dir in ["src", "arch", "msg", "orm"] {
            walk(&root.join(dir), &mut |_| n += 1);
        }
        std::hint::black_box(n);
        for f in &files {
            std::hint::black_box(fs::read(f).unwrap());
        }
    });
    let gap =
        |a: &[Duration], b: &[Duration]| a[RUNS / 2].as_secs_f64() / b[RUNS / 2].as_secs_f64();
    println!(
        "| {name} | {} | {bytes} | {} | {} | {:.1}x | {} | {:.1}x |",
        files.len(),
        show(&ours),
        show(&limit),
        gap(&ours, &limit),
        show(&floor),
        gap(&ours, &floor)
    );
}

/// Sorted durations of `RUNS` measured runs after `WARMUP` unmeasured ones.
fn measure(mut f: impl FnMut()) -> Vec<Duration> {
    for _ in 0..WARMUP {
        f();
    }
    let mut times: Vec<Duration> = (0..RUNS)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .collect();
    times.sort();
    times
}

/// The 1-based ranks (lo, hi) bounding a 99% confidence interval of the median of `n` sorted samples: the largest
/// `lo` with P(Binomial(n, 1/2) < lo) <= 0.005, and `hi = n + 1 - lo`.
fn ci_ranks(n: usize) -> (usize, usize) {
    let mut cdf = 0.0;
    let mut lo = 1;
    for k in 0..n {
        let p = binom(n, k) / 2f64.powi(n as i32);
        if cdf + p > 0.005 {
            break;
        }
        cdf += p;
        lo = k + 1;
    }
    (lo.max(1), n + 1 - lo.max(1))
}

fn binom(n: usize, k: usize) -> f64 {
    (0..k).fold(1.0, |acc, i| acc * (n - i) as f64 / (i + 1) as f64)
}

fn show(times: &[Duration]) -> String {
    let (lo, hi) = ci_ranks(times.len());
    format!(
        "{} [{}, {}]",
        fmt(times[times.len() / 2]),
        fmt(times[lo - 1]),
        fmt(times[hi - 1])
    )
}

fn fmt(d: Duration) -> String {
    let us = d.as_secs_f64() * 1e6;
    if us >= 1000.0 {
        format!("{:.2} ms", us / 1000.0)
    } else {
        format!("{us:.0} µs")
    }
}

/// The files `arch_fitness::check` reads: the descriptors and `.csproj` files under `src/` with the
/// `Directory.Build` files above them, and each Rust workspace's root manifest (and, when it loads them, its members'
/// manifests, `Cargo.lock` and `.cargo/config.toml`).
fn files_read(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(&root.join("src"), &mut |p| {
        let n = p.file_name().unwrap().to_string_lossy();
        if n.ends_with(".csproj") || n == "service.cxd" {
            out.push(p.to_path_buf());
        }
    });
    for name in ["Directory.Build.props", "Directory.Build.targets"] {
        let p = root.join(name);
        if p.is_file() {
            out.push(p);
        }
    }
    for ws in ["arch", "msg", "orm"] {
        let dir = root.join(ws);
        if !dir.join("Cargo.toml").is_file() {
            continue;
        }
        // arch-fitness reads the root manifest; it loads the members (never the path-workspaces siblings) only when
        // the workspace lists a deployable layer or holds a descriptor. None of today's workspaces does.
        out.push(dir.join("Cargo.toml"));
        let mut cxd = Vec::new();
        walk(&dir, &mut |p| {
            if p.file_name().is_some_and(|n| n == "service.cxd") {
                cxd.push(p.to_path_buf());
            }
        });
        let text = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        let manifest = crossdb_policy::toml::parse(&text).unwrap();
        let lists = crossdb_policy::toml::lookup(
            &manifest,
            &["workspace", "metadata", "arch", "deployable-layers"],
        )
        .and_then(|e| e.value.as_array())
        .is_some_and(|a| !a.is_empty());
        if lists || !cxd.is_empty() {
            let mut report = crossdb_policy::report::Report::default();
            let w = crossdb_policy::workspace::load_alone(&dir, &mut report).expect("workspace");
            for f in ["Cargo.lock", ".cargo/config.toml"] {
                let p = w.root.join(f);
                if p.is_file() {
                    out.push(p);
                }
            }
            out.extend(w.members.iter().map(|m| m.dir.join("Cargo.toml")));
        }
        out.extend(cxd);
    }
    out
}

fn walk(dir: &Path, f: &mut dyn FnMut(&Path)) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        // The entry's own type, as arch-fitness reads it: no extra system call per entry.
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            if !(name.starts_with('.') || name == "bin" || name == "obj" || name == "target") {
                walk(&p, f);
            }
        } else {
            f(&p);
        }
    }
}

/// A repository of `n` service modules: the three libraries, `n` modules that each reference Contracts, publish an
/// event and consume the previous module's event (a chain, so the cycle check walks every edge), and a host that
/// references every module.
fn synthetic(n: usize) -> Scratch {
    let s = Scratch::empty("arch-bench").unwrap();
    let proj = |refs: &[String]| {
        let mut x = String::from("<Project Sdk=\"Microsoft.NET.Sdk\">\n  <ItemGroup>\n");
        for r in refs {
            x.push_str(&format!("    <ProjectReference Include=\"{r}\" />\n"));
        }
        x + "  </ItemGroup>\n  <PropertyGroup>\n    <TargetFramework>net10.0</TargetFramework>\n  </PropertyGroup>\n</Project>\n"
    };
    let lib = |name: &str, libs: &[&str]| {
        let mut x = format!("format: 1\nkind: library\nname: {name}\nowner: crossdock-core\n");
        if !libs.is_empty() {
            x.push_str("libraries:\n");
            for l in libs {
                x.push_str(&format!("  - {l}\n"));
            }
        }
        x
    };
    s.write(
        "src/Crossdock.Contracts/Crossdock.Contracts.csproj",
        &proj(&[]),
    );
    s.write(
        "src/Crossdock.Contracts/service.cxd",
        &lib("contracts", &[]),
    );
    s.write(
        "src/Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        &proj(&[]),
    );
    s.write(
        "src/Crossdock.Infrastructure/service.cxd",
        &lib("infrastructure", &[]),
    );
    s.write(
        "src/Crossdock.Eventing/Crossdock.Eventing.csproj",
        &proj(&[
            "..\\Crossdock.Contracts\\Crossdock.Contracts.csproj".into(),
            "..\\Crossdock.Infrastructure\\Crossdock.Infrastructure.csproj".into(),
        ]),
    );
    s.write(
        "src/Crossdock.Eventing/service.cxd",
        &lib("eventing", &["contracts", "infrastructure"]),
    );
    let mut host_refs = vec!["..\\Crossdock.Contracts\\Crossdock.Contracts.csproj".to_string()];
    let mut host = String::from(
        "format: 1\nkind: host\nname: app\nowner: crossdock-core\nlibraries:\n  - contracts\nservices:\n",
    );
    for i in 0..n {
        let dir = format!("src/Modules/Crossdock.M{i:04}");
        s.write(
            &format!("{dir}/Crossdock.M{i:04}.csproj"),
            &proj(&["..\\..\\Crossdock.Contracts\\Crossdock.Contracts.csproj".into()]),
        );
        let mut d = format!(
            "format: 1\nkind: service\nname: m{i:04}\ncontext: Module {i}\nowner: crossdock-core\ntier: {}\nlibraries:\n  - contracts\npublishes:\n  - event: M{i:04}Changed v1\n",
            i % 3 + 1
        );
        if i > 0 {
            d.push_str(&format!(
                "consumes:\n  - from: m{p:04}\n    mode: async\n    pattern: conformist\n    events: M{p:04}Changed v1\n",
                p = i - 1
            ));
        }
        s.write(&format!("{dir}/service.cxd"), &d);
        host_refs.push(format!(
            "..\\Modules\\Crossdock.M{i:04}\\Crossdock.M{i:04}.csproj"
        ));
        host.push_str(&format!("  - m{i:04}\n"));
    }
    s.write("src/Crossdock.App/Crossdock.App.csproj", &proj(&host_refs));
    s.write("src/Crossdock.App/service.cxd", &host);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ci_ranks_match_the_binomial_table() {
        // n = 30: P(B < 8) = 0.0026 <= 0.005 < P(B < 9) = 0.0081.
        assert_eq!(ci_ranks(30), (8, 23));
    }

    #[test]
    fn synthetic_repos_pass() {
        let s = synthetic(25);
        let (repo, f) = arch_fitness::check(&s.root);
        assert!(f.is_empty(), "{f:#?}");
        assert_eq!(repo.descriptors.len(), 29);
    }
}
