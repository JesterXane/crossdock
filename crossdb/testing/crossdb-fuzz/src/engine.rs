//! The fuzz loop of one process (DB 6, JAM-733).
//!
//! Pick an input with the Entropic schedule, mutate it, run the target, collect the coverage features, and keep the
//! mutant if it reached a feature never seen before. The loop is single-threaded: a fuzz process runs one target on
//! one core, and several processes share the corpus folder ([`Options::corpus_dir`]), importing each other's new
//! files every [`Options::sync_every`].
//!
//! A crash ends the run. With [`Options::catch_panics`] the loop catches a panic and returns it as
//! [`Outcome::Crashed`]; without it (the supervised child, `crate::supervise`) the panic ends the process and the
//! parent records the input from the shared slot that [`Fuzzer::set_before_exec`] fills before every execution.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossdb_sys::events::{Event, EventSink};

use crate::corpus::{self, Corpus};
use crate::coverage::{CounterMap, Hits};
use crate::mutate::Mutator;
use crate::prop::quietly;
use crate::schedule::Entropic;
use crate::target::Target;

/// How a fuzz run behaves.
#[derive(Debug, Clone)]
pub struct Options {
    pub seed: u64,
    /// Stop after this many executions.
    pub runs: Option<u64>,
    /// Stop after this long.
    pub duration: Option<Duration>,
    /// The shared corpus folder: loaded at start, new inputs saved to it, other processes' files imported.
    pub corpus_dir: Option<PathBuf>,
    /// How often to emit `fuzz.progress`.
    pub progress_every: Duration,
    /// How often to import new files from the corpus folder.
    pub sync_every: Duration,
    /// Catch panics in this process (tests, `replay`); otherwise a panic ends the process.
    pub catch_panics: bool,
    /// Learn from coverage. False gives blind random mutation of the starting inputs (a baseline for tests).
    pub guided: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            seed: 0,
            runs: None,
            duration: None,
            corpus_dir: None,
            progress_every: Duration::from_secs(1),
            sync_every: Duration::from_secs(5),
            catch_panics: true,
            guided: true,
        }
    }
}

/// Counts from a run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub execs: u64,
    pub corpus_size: u64,
    pub new_inputs: u64,
    pub edges_hit: u64,
    pub edges_total: u64,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The time or run budget ran out.
    Finished(Stats),
    /// The target panicked on `input` (only with [`Options::catch_panics`]).
    Crashed {
        input: Vec<u8>,
        message: String,
        stats: Stats,
    },
}

/// A function called with every input just before it runs.
pub type ExecHook<'a> = &'a dyn Fn(&[u8]);

/// One fuzz process's state.
pub struct Fuzzer<'a> {
    target: &'a Target,
    options: Options,
    sink: &'a dyn EventSink,
    map: CounterMap,
    entropic: Entropic,
    corpus: Corpus,
    mutator: Mutator,
    hits: Hits,
    stats: Stats,
    before_exec: Option<ExecHook<'a>>,
}

impl<'a> Fuzzer<'a> {
    pub fn new(target: &'a Target, options: Options, sink: &'a dyn EventSink) -> Fuzzer<'a> {
        let map = CounterMap::new();
        let entropic = Entropic::new(map.len() * 8, options.seed ^ 0x5EED);
        let mutator = Mutator::new(
            options.seed,
            target.max_len,
            target.dictionary,
            target.layout,
        );
        Fuzzer {
            target,
            options,
            sink,
            stats: Stats {
                edges_total: map.len() as u64,
                ..Stats::default()
            },
            map,
            entropic,
            corpus: Corpus::new(),
            mutator,
            hits: Hits::default(),
            before_exec: None,
        }
    }

    /// Called with every input just before it runs (the supervised child copies it into the shared slot).
    pub fn set_before_exec(&mut self, hook: ExecHook<'a>) {
        self.before_exec = Some(hook);
    }

    pub fn corpus(&self) -> &Corpus {
        &self.corpus
    }

    pub fn map(&self) -> &CounterMap {
        &self.map
    }

    /// Runs one input and collects its features into `self.hits`. `Err` holds a caught panic's message.
    fn exec(&mut self, data: &[u8]) -> Result<(), String> {
        if let Some(hook) = self.before_exec {
            hook(data);
        }
        // Counters the engine's own calls into instrumented crates bumped since the last run are not the input's.
        self.map.discard();
        let run = self.target.run;
        let result = if self.options.catch_panics {
            quietly(|| run(data))
        } else {
            run(data);
            Ok(())
        };
        self.map.collect(&mut self.hits);
        self.stats.execs += 1;
        result
    }

    /// Adds `data` to the corpus if its last execution reached new features (or unconditionally, for starting inputs
    /// in an uninstrumented build). Saves it to the corpus folder and emits `fuzz.new_input`.
    fn learn(&mut self, data: &[u8], force: bool) {
        let fresh = self.hits.fresh.clone();
        if self.options.guided {
            for &f in &fresh {
                self.entropic.add_rare(f, &mut self.corpus.stats);
            }
        }
        if fresh.is_empty() && !force {
            return;
        }
        let stats = self.entropic.new_seed(self.hits.features.len().max(1));
        if self.corpus.add(data.to_vec(), stats) {
            self.stats.new_inputs += 1;
            if let Some(dir) = &self.options.corpus_dir {
                let _ = corpus::save(dir, data);
            }
            if !fresh.is_empty() {
                self.sink.emit(&Event::FuzzNewInput {
                    target: self.target.name,
                    edges_new: fresh.len() as u64,
                    size: data.len() as u64,
                });
            }
        }
    }

    /// Imports files from the corpus folder that this process has not seen.
    fn sync(&mut self) -> Result<(), (Vec<u8>, String)> {
        let Some(dir) = self.options.corpus_dir.clone() else {
            return Ok(());
        };
        for path in corpus::list(&dir).unwrap_or_default() {
            // Files are named by their hash, so a known file is skipped without reading it.
            let named = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| u64::from_str_radix(n, 16).ok());
            if named.is_some_and(|h| self.corpus.knows(h)) {
                continue;
            }
            let Ok(data) = std::fs::read(&path) else {
                continue;
            };
            let hash = corpus::input_hash(&data);
            if self.corpus.knows(hash) {
                continue;
            }
            self.corpus.mark_known(hash);
            if let Err(m) = self.exec(&data) {
                return Err((data, m));
            }
            if self.options.guided && !self.hits.fresh.is_empty() {
                // Re-learn under a fresh hash entry: `mark_known` above must not block the add.
                let stats = self.entropic.new_seed(self.hits.features.len().max(1));
                for &f in &self.hits.fresh.clone() {
                    self.entropic.add_rare(f, &mut self.corpus.stats);
                }
                self.corpus.data.push(data);
                self.corpus.stats.push(stats);
            }
        }
        Ok(())
    }

    fn progress(&mut self, rate: u64) {
        self.stats.corpus_size = self.corpus.len() as u64;
        self.stats.edges_hit = self.map.reached() as u64;
        self.sink.emit(&Event::FuzzProgress {
            target: self.target.name,
            execs: self.stats.execs,
            execs_per_sec: rate,
            edges_hit: self.stats.edges_hit,
            edges_total: self.stats.edges_total,
            corpus_size: self.stats.corpus_size,
        });
    }

    fn finish_stats(&mut self) -> Stats {
        self.stats.corpus_size = self.corpus.len() as u64;
        self.stats.edges_hit = self.map.reached() as u64;
        self.stats
    }

    /// Allows `n` more executions than have run so far, so the next [`Fuzzer::run`] continues the same fuzzer for
    /// `n` executions (the benchmarks drive one fuzzer in batches this way). Starting inputs already run are skipped.
    pub fn extend_runs(&mut self, n: u64) {
        self.options.runs = Some(self.stats.execs + n);
    }

    /// Runs the fuzz loop until the budget runs out or the target crashes.
    pub fn run(&mut self) -> Outcome {
        // Whatever ran before (start-up code, the CLI) may have touched counters.
        self.map.clear();

        let mut starting: Vec<Vec<u8>> = Vec::new();
        if let Some(dir) = &self.options.corpus_dir {
            for path in corpus::list(dir).unwrap_or_default() {
                if let Ok(d) = std::fs::read(path) {
                    starting.push(d);
                }
            }
        }
        starting.extend((self.target.seeds)());
        starting.push(Vec::new());
        for data in starting {
            if self.corpus.knows(corpus::input_hash(&data)) {
                continue;
            }
            if let Err(message) = self.exec(&data) {
                return Outcome::Crashed {
                    input: data,
                    message,
                    stats: self.finish_stats(),
                };
            }
            // Starting inputs are kept even without new coverage when the build is not instrumented, so blind
            // fuzzing has something to mutate.
            let force = !self.map.instrumented() || !self.options.guided;
            self.learn(&data, force);
        }
        if self.corpus.is_empty() {
            let stats = self.entropic.new_seed(1);
            self.corpus.add(Vec::new(), stats);
        }

        let started = Instant::now();
        let mut last_progress = started;
        let mut last_sync = started;
        let mut execs_at_progress = self.stats.execs;
        let mut data = Vec::with_capacity(self.target.max_len);
        loop {
            if self.options.runs.is_some_and(|r| self.stats.execs >= r) {
                break;
            }
            if self.stats.execs.is_multiple_of(256) {
                let now = Instant::now();
                if self.options.duration.is_some_and(|d| now - started >= d) {
                    break;
                }
                if now - last_progress >= self.options.progress_every {
                    let secs = (now - last_progress).as_secs_f64();
                    let rate = ((self.stats.execs - execs_at_progress) as f64 / secs) as u64;
                    self.progress(rate);
                    last_progress = now;
                    execs_at_progress = self.stats.execs;
                }
                if now - last_sync >= self.options.sync_every {
                    if let Err((input, message)) = self.sync() {
                        return Outcome::Crashed {
                            input,
                            message,
                            stats: self.finish_stats(),
                        };
                    }
                    last_sync = now;
                }
            }

            let i = self.entropic.choose(&mut self.corpus.stats);
            data.clear();
            data.extend_from_slice(&self.corpus.data[i]);
            let other = if self.corpus.len() > 1 {
                Some(self.mutator.below(self.corpus.len()))
            } else {
                None
            };
            {
                let other = other.map(|j| self.corpus.data[j].as_slice());
                self.mutator.mutate(&mut data, other);
            }
            let input = std::mem::take(&mut data);
            let result = self.exec(&input);
            self.corpus.stats[i].executed += 1;
            if let Err(message) = result {
                return Outcome::Crashed {
                    input,
                    message,
                    stats: self.finish_stats(),
                };
            }
            if self.options.guided {
                for &f in &self.hits.fresh {
                    self.entropic.add_rare(f, &mut self.corpus.stats);
                }
                for &f in &self.hits.features {
                    self.entropic.hit(Some(&mut self.corpus.stats[i]), f);
                }
                if !self.hits.fresh.is_empty() {
                    // `learn` adds the rare features again; `add_rare` ignores ones already rare.
                    self.learn(&input, false);
                    self.entropic.invalidate();
                }
            }
            data = input;
        }
        Outcome::Finished(self.finish_stats())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coverage::{SOFT_LOCK, soft_hit};
    use crate::target::no_seeds;
    use crossdb_sys::events::RecordingSink;

    /// A planted bug behind four nested byte checks, each reporting a software counter, so coverage guidance can climb
    /// one byte at a time while blind mutation must guess all four at once.
    fn staircase(data: &[u8]) {
        soft_hit(100);
        if data.first() == Some(&0x5A) {
            soft_hit(101);
            if data.get(1) == Some(&0xC3) {
                soft_hit(102);
                if data.get(2) == Some(&0x0F) {
                    soft_hit(103);
                    if data.get(3) == Some(&0x99) {
                        panic!("planted staircase bug");
                    }
                }
            }
        }
    }

    const STAIRCASE: Target = Target {
        name: "staircase",
        run: staircase,
        dictionary: &[],
        layout: None,
        seeds: no_seeds,
        max_len: 64,
    };

    fn fuzz(guided: bool, runs: u64, sink: &RecordingSink) -> Outcome {
        let options = Options {
            seed: 11,
            runs: Some(runs),
            guided,
            ..Options::default()
        };
        Fuzzer::new(&STAIRCASE, options, sink).run()
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri: millions of executions")]
    fn guidance_finds_the_staircase_bug_and_blind_mutation_does_not() {
        let _g = SOFT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sink = RecordingSink::new();
        let guided = fuzz(true, 2_000_000, &sink);
        let Outcome::Crashed {
            input,
            message,
            stats,
        } = guided
        else {
            panic!("guided fuzzing missed the bug: {guided:?}");
        };
        assert_eq!(&input[..4], &[0x5A, 0xC3, 0x0F, 0x99]);
        assert!(message.contains("planted staircase bug"));
        let budget = stats.execs;
        assert!(
            sink.events()
                .iter()
                .any(|e| matches!(e, Event::FuzzNewInput { .. })),
            "new inputs are reported"
        );
        // Blind mutation of the empty starting input, given 4x the executions guidance needed, does not find it.
        let blind = fuzz(false, budget * 4, &RecordingSink::new());
        assert!(
            matches!(blind, Outcome::Finished(_)),
            "blind mutation found it: {blind:?}"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri: it uses the file system")]
    fn new_inputs_are_saved_to_the_corpus_folder_and_reloaded() {
        let _g = SOFT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("crossdb-fuzz-engine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sink = RecordingSink::new();
        let options = Options {
            seed: 3,
            runs: Some(20_000),
            corpus_dir: Some(dir.clone()),
            ..Options::default()
        };
        let _ = Fuzzer::new(&STAIRCASE, options.clone(), &sink).run();
        let saved = corpus::list(&dir).unwrap();
        assert!(saved.len() >= 2, "{saved:?}");
        let mut again = Fuzzer::new(
            &STAIRCASE,
            Options {
                runs: Some(0),
                ..options
            },
            &sink,
        );
        let _ = again.run();
        assert!(again.corpus().len() >= saved.len().min(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri: it depends on wall-clock progress intervals")]
    fn progress_is_reported() {
        let _g = SOFT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        fn quiet(_: &[u8]) {}
        let target = Target {
            name: "quiet",
            run: quiet,
            ..STAIRCASE
        };
        let sink = RecordingSink::new();
        let options = Options {
            duration: Some(Duration::from_millis(300)),
            progress_every: Duration::from_millis(50),
            ..Options::default()
        };
        let outcome = Fuzzer::new(&target, options, &sink).run();
        assert!(matches!(outcome, Outcome::Finished(s) if s.execs > 0));
        assert!(sink.events().iter().any(|e| matches!(
            e,
            Event::FuzzProgress {
                target: "quiet",
                ..
            }
        )));
    }
}
