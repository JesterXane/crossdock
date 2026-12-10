//! The hardware fingerprint, the machine class, and the machine's state around a run (DB 9, JAM-736; proof
//! decisions 6 and 7).
//!
//! **Fingerprint and class.** [`Fingerprint::collect`] records the CPU model, physical and logical cores, total
//! memory, the model of the disk holding the benchmark directory, the OS family and architecture, and also the OS
//! build, the compiler and the CPU microcode revision. Only the hardware fields form the machine class
//! ([`Fingerprint::class`]): an OS or compiler update stays in the same class, where it shows up as a change
//! between runs, instead of starting a new class with no baseline (decision 7).
//!
//! **State.** [`MachineState::read`] records the CPU frequency governor and turbo setting (Linux sysfs), the power
//! plan (Windows `powercfg`), the machine's busy fraction over a short window, the load average (Linux) and the
//! hottest thermal zone (Linux, where readable). [`MachineState::noisy`] compares the state before and after a run:
//! a busy machine or a setting that changed marks the run noisy (decision 6).
//!
//! Where a fact can't be read, it is recorded as `unknown` rather than guessed.

use std::path::Path;
#[cfg(windows)]
use std::process::Command;
use std::time::Duration;

use crossdb_prims::xxhash::xxh64;

/// The recorded value of a fact that could not be read.
pub const UNKNOWN: &str = "unknown";

/// The machine's identity (module documentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub cpu_model: String,
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub memory_gib: u64,
    pub disk_model: String,
    pub os_family: &'static str,
    pub arch: &'static str,
    pub os_build: String,
    pub rustc: String,
    pub microcode: String,
}

/// The trimmed standard output of a successful command (Windows only: `reg`, `powershell`, `powercfg`).
#[cfg(windows)]
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The CPU's model name.
fn cpu_model() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        // CPUID leaves 8000_0002h to 8000_0004h hold the 48-byte processor brand string (Intel SDM Vol. 2A,
        // CPUID; AMD documents the same leaves).
        use core::arch::x86_64::__cpuid;
        if __cpuid(0x8000_0000).eax >= 0x8000_0004 {
            let mut bytes = Vec::with_capacity(48);
            for leaf in 0x8000_0002u32..=0x8000_0004 {
                let r = __cpuid(leaf);
                for reg in [r.eax, r.ebx, r.ecx, r.edx] {
                    bytes.extend_from_slice(&reg.to_le_bytes());
                }
            }
            let s = String::from_utf8_lossy(&bytes);
            let s = s.trim_matches(char::from(0)).trim();
            if !s.is_empty() {
                return s.split_whitespace().collect::<Vec<_>>().join(" ");
            }
        }
        UNKNOWN.to_string()
    }
    #[cfg(target_arch = "aarch64")]
    {
        // Linux's /proc/cpuinfo on arm64 gives the implementer and part numbers (from MIDR_EL1), not a name.
        let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let field = |key: &str| {
            info.lines()
                .find(|l| l.starts_with(key))
                .and_then(|l| l.split(':').nth(1))
                .map(|v| v.trim().to_string())
        };
        match (field("CPU implementer"), field("CPU part")) {
            (Some(i), Some(p)) => format!("arm implementer {i} part {p}"),
            _ => UNKNOWN.to_string(),
        }
    }
}

fn microcode() -> String {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("microcode"))
                    .and_then(|l| l.split(':').nth(1))
                    .map(|v| v.trim().to_string())
            })
            .unwrap_or_else(|| UNKNOWN.to_string())
    }
    #[cfg(windows)]
    {
        // The running microcode revision is the registry value "Update Revision" of the first processor.
        command_output(
            "reg",
            &[
                "query",
                r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0",
                "/v",
                "Update Revision",
            ],
        )
        .and_then(|s| {
            s.lines()
                .find(|l| l.contains("Update Revision"))
                .and_then(|l| l.split_whitespace().last())
                .map(str::to_string)
        })
        .unwrap_or_else(|| UNKNOWN.to_string())
    }
}

/// The model of the disk that holds `dir` (or its nearest existing ancestor).
fn disk_model(dir: &Path) -> String {
    // The nearest directory that exists: a directory about to be created is on its parent's disk.
    let Some(dir) = dir.ancestors().find(|d| d.is_dir()) else {
        return UNKNOWN.to_string();
    };
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::metadata(dir) else {
            return UNKNOWN.to_string();
        };
        // glibc's major()/minor() of a dev_t (sys/sysmacros.h).
        let dev = meta.dev();
        let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
        let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
        if major == 0 {
            return "virtual".to_string(); // tmpfs, overlayfs and other file systems with no block device
        }
        let Ok(mut node) = std::fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")) else {
            return UNKNOWN.to_string();
        };
        // A partition's directory sits inside its disk's; the disk has the `device` link.
        for _ in 0..2 {
            if let Ok(model) = std::fs::read_to_string(node.join("device/model")) {
                let model = model.trim();
                if !model.is_empty() {
                    return model.to_string();
                }
            }
            if !node.pop() {
                break;
            }
        }
        UNKNOWN.to_string()
    }
    #[cfg(windows)]
    {
        let Some(letter) = std::fs::canonicalize(dir).ok().and_then(|p| {
            p.to_string_lossy()
                .trim_start_matches(r"\\?\")
                .chars()
                .next()
                .filter(char::is_ascii_alphabetic)
        }) else {
            return UNKNOWN.to_string();
        };
        let script = format!("(Get-Partition -DriveLetter {letter} | Get-Disk).FriendlyName");
        command_output(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
        )
        .unwrap_or_else(|| UNKNOWN.to_string())
    }
}

impl Fingerprint {
    /// Reads this machine's fingerprint; `dir` is the directory the benchmarks keep their files in (the harness
    /// passes the system temporary directory, which always exists, so the class is stable from run to run).
    pub fn collect(dir: &Path) -> Fingerprint {
        // The machine's hardware threads, not `available_parallelism`, which a pinned thread sees as 1 on Linux.
        let logical = crossdb_sys::machine::logical_cores().unwrap_or(0);
        Fingerprint {
            cpu_model: cpu_model(),
            physical_cores: crossdb_sys::machine::physical_cores().unwrap_or(0),
            logical_cores: logical,
            memory_gib: crossdb_sys::machine::total_memory()
                .map(|b| (b + (1 << 29)) >> 30)
                .unwrap_or(0),
            disk_model: disk_model(dir),
            os_family: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            os_build: crossdb_sys::machine::os_build().unwrap_or_else(|_| UNKNOWN.to_string()),
            rustc: env!("CROSSDB_BENCH_RUSTC").to_string(),
            microcode: microcode(),
        }
    }

    /// The fields that define the machine class, in a fixed order.
    pub fn class_fields(&self) -> String {
        format!(
            "cpu={}|cores={}|threads={}|memory_gib={}|disk={}|os={}|arch={}",
            self.cpu_model,
            self.physical_cores,
            self.logical_cores,
            self.memory_gib,
            self.disk_model,
            self.os_family,
            self.arch
        )
    }

    /// The machine class: a readable prefix and the first 8 hex digits of the XXH64 of [`Self::class_fields`]
    /// (seed 0), for example `windows-x86_64-8c16t-32g-1a2b3c4d`. It names a directory on the results branch.
    pub fn class(&self) -> String {
        format!(
            "{}-{}-{}c{}t-{}g-{:08x}",
            self.os_family,
            self.arch,
            self.physical_cores,
            self.logical_cores,
            self.memory_gib,
            xxh64(self.class_fields().as_bytes(), 0) >> 32
        )
    }
}

/// The machine's state at one moment (module documentation).
#[derive(Debug, Clone, PartialEq)]
pub struct MachineState {
    pub governor: String,
    pub turbo: String,
    pub power_plan: String,
    /// Fraction of all CPU time that was busy over the sampling window, 0 to 1.
    pub busy: Option<f64>,
    pub load1: Option<f64>,
    pub temperature_c: Option<f64>,
}

#[cfg(target_os = "linux")]
fn sysfs(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| UNKNOWN.to_string())
}

impl MachineState {
    /// Reads the state, measuring the busy fraction over `window` (the harness is idle meanwhile). `cpu` is the
    /// logical CPU the benchmark is pinned to, whose governor is read.
    pub fn read(cpu: usize, window: Duration) -> MachineState {
        let before = crossdb_sys::machine::cpu_times().ok();
        std::thread::sleep(window);
        let after = crossdb_sys::machine::cpu_times().ok();
        let busy = match (before, after) {
            (Some((i0, t0)), Some((i1, t1))) if t1 > t0 => {
                Some(1.0 - (i1.saturating_sub(i0)) as f64 / (t1 - t0) as f64)
            }
            _ => None,
        };
        #[cfg(target_os = "linux")]
        {
            let _ = cpu;
            let turbo =
                match std::fs::read_to_string("/sys/devices/system/cpu/intel_pstate/no_turbo") {
                    Ok(s) => format!("intel_pstate no_turbo={}", s.trim()),
                    Err(_) => {
                        match std::fs::read_to_string("/sys/devices/system/cpu/cpufreq/boost") {
                            Ok(s) => format!("cpufreq boost={}", s.trim()),
                            Err(_) => UNKNOWN.to_string(),
                        }
                    }
                };
            let load1 = std::fs::read_to_string("/proc/loadavg")
                .ok()
                .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse().ok()));
            let temperature_c = std::fs::read_dir("/sys/class/thermal")
                .ok()
                .into_iter()
                .flatten()
                .filter_map(|e| std::fs::read_to_string(e.ok()?.path().join("temp")).ok())
                .filter_map(|s| s.trim().parse::<f64>().ok())
                .map(|milli| milli / 1000.0)
                .reduce(f64::max);
            MachineState {
                governor: sysfs(&format!(
                    "/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor"
                )),
                turbo,
                power_plan: "n/a".to_string(),
                busy,
                load1,
                temperature_c,
            }
        }
        #[cfg(windows)]
        {
            let _ = cpu;
            // "Power Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced)": keep the name in parentheses.
            let power_plan = command_output("powercfg", &["/getactivescheme"])
                .and_then(|s| {
                    let open = s.rfind('(')?;
                    let close = s.rfind(')')?;
                    (open < close).then(|| s[open + 1..close].to_string())
                })
                .unwrap_or_else(|| UNKNOWN.to_string());
            MachineState {
                governor: "n/a".to_string(),
                turbo: "n/a".to_string(),
                power_plan,
                busy,
                load1: None,
                temperature_c: None,
            }
        }
    }

    /// Why a run between `self` (before) and `after` is noisy, if it is: a busy fraction above `busy_limit` at
    /// either end, or a governor, turbo or power-plan change.
    pub fn noisy(&self, after: &MachineState, busy_limit: f64) -> Option<String> {
        let mut why = Vec::new();
        for (when, s) in [("before", self), ("after", after)] {
            if let Some(b) = s.busy
                && b > busy_limit
            {
                why.push(format!("machine {:.0}% busy {when} the run", b * 100.0));
            }
        }
        for (what, a, b) in [
            ("governor", &self.governor, &after.governor),
            ("turbo", &self.turbo, &after.turbo),
            ("power plan", &self.power_plan, &after.power_plan),
        ] {
            if a != b {
                why.push(format!("{what} changed from {a} to {b}"));
            }
        }
        (!why.is_empty()).then(|| why.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fingerprint_reads_this_machine() {
        let f = Fingerprint::collect(&std::env::temp_dir());
        assert!(f.logical_cores >= 1);
        assert!(f.memory_gib >= 1, "{f:?}");
        assert_ne!(f.cpu_model, "", "{f:?}");
        assert!(f.rustc.starts_with("rustc "), "{f:?}");
        let class = f.class();
        assert!(
            class.starts_with(&format!("{}-{}-", f.os_family, f.arch)),
            "{class}"
        );
        assert!(
            class
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "{class}"
        );
    }

    #[test]
    fn the_class_ignores_os_build_compiler_and_microcode() {
        let f = Fingerprint::collect(&std::env::temp_dir());
        let mut g = f.clone();
        g.os_build = "other".into();
        g.rustc = "rustc 0.0.0".into();
        g.microcode = "0x0".into();
        assert_eq!(f.class(), g.class());
        g.memory_gib += 1;
        assert_ne!(f.class(), g.class());
        let mut h = f.clone();
        h.cpu_model.push('x');
        assert_ne!(f.class(), h.class());
    }

    #[test]
    fn a_busy_machine_or_a_changed_setting_is_noisy() {
        let calm = MachineState {
            governor: "performance".into(),
            turbo: "x".into(),
            power_plan: "High performance".into(),
            busy: Some(0.02),
            load1: None,
            temperature_c: None,
        };
        assert_eq!(calm.noisy(&calm, 0.10), None);
        let busy = MachineState {
            busy: Some(0.5),
            ..calm.clone()
        };
        assert!(calm.noisy(&busy, 0.10).unwrap().contains("50% busy after"));
        let switched = MachineState {
            governor: "powersave".into(),
            ..calm.clone()
        };
        assert!(
            calm.noisy(&switched, 0.10)
                .unwrap()
                .contains("governor changed from performance to powersave")
        );
        let state = MachineState::read(0, Duration::from_millis(20));
        if let Some(b) = state.busy {
            assert!((0.0..=1.0).contains(&b), "{b}");
        }
    }
}
