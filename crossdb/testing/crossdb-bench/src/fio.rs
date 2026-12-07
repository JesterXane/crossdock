//! fio's side of the gate: the same job, run by fio, read from its terse output.
//!
//! fio documentation: <https://fio.readthedocs.io/en/latest/fio_doc.html>. The job uses `rw=randread`, `bs`,
//! `direct=1`, `iodepth`, `numjobs=1`, `size`, `time_based`, `runtime`, `ramp_time` and `ioengine` (`io_uring` on
//! Linux, `windowsaio` on Windows: "Windows native asynchronous I/O"). The output is terse version 3, whose fields
//! begin `terse_version_3;fio_version;jobname;groupid;error;read_kb;read_bandwidth_kb;read_iops;read_runtime_ms`
//! (section "Terse output"), so read IOPS is field 7, counting from 0.

use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// The fio job, matching [`crate::randread::RandRead`].
#[derive(Debug, Clone)]
pub struct FioJob {
    pub block: usize,
    pub depth: usize,
    pub size: u64,
    pub ramp: Duration,
    pub runtime: Duration,
    pub engine: &'static str,
}

impl FioJob {
    pub fn new(size: u64) -> FioJob {
        FioJob {
            block: 4096,
            depth: 32,
            size,
            ramp: Duration::from_secs(5),
            runtime: Duration::from_secs(30),
            engine: if cfg!(windows) {
                "windowsaio"
            } else {
                "io_uring"
            },
        }
    }

    /// The command-line arguments. `file` is escaped as the `filename` option requires: "Each colon in the wanted
    /// path must be escaped with a \ character."
    pub fn args(&self, file: &Path) -> Vec<String> {
        let filename = file.display().to_string().replace(':', "\\:");
        vec![
            "--name=randread".into(),
            format!("--filename={filename}"),
            "--rw=randread".into(),
            format!("--bs={}", self.block),
            "--direct=1".into(),
            format!("--iodepth={}", self.depth),
            "--numjobs=1".into(),
            format!("--size={}", self.size),
            "--time_based".into(),
            format!("--runtime={}", self.runtime.as_secs().max(1)),
            format!("--ramp_time={}", self.ramp.as_secs()),
            format!("--ioengine={}", self.engine),
            "--output-format=terse".into(),
            "--terse-version=3".into(),
            "--group_reporting".into(),
        ]
    }
}

/// What fio reported.
#[derive(Debug, Clone, PartialEq)]
pub struct FioResult {
    pub version: String,
    pub iops: f64,
    pub read_kib: u64,
    pub runtime_ms: u64,
}

/// Reads the read-side figures from a terse version 3 line.
pub fn parse_terse(output: &str) -> Result<FioResult, String> {
    let line = output
        .lines()
        .find(|l| l.starts_with("3;"))
        .ok_or_else(|| format!("no terse version 3 line in fio's output: {output:?}"))?;
    let f: Vec<&str> = line.split(';').collect();
    if f.len() < 9 {
        return Err(format!("a terse line with {} fields: {line}", f.len()));
    }
    if f[4] != "0" {
        return Err(format!("fio reported error {}", f[4]));
    }
    let num = |i: usize| {
        f[i].parse::<f64>()
            .map_err(|_| format!("field {i} is not a number: {:?}", f[i]))
    };
    Ok(FioResult {
        version: f[1].to_string(),
        read_kib: num(5)? as u64,
        iops: num(7)?,
        runtime_ms: num(8)? as u64,
    })
}

/// `fio --version`.
pub fn version(fio: &Path) -> io::Result<String> {
    let out = Command::new(fio).arg("--version").output()?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Runs `job` on `file` with the fio executable `fio`.
pub fn run(fio: &Path, job: &FioJob, file: &Path) -> io::Result<FioResult> {
    let out = Command::new(fio).args(job.args(file)).output()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "fio exited with {}: {}{}",
            out.status,
            stdout,
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    parse_terse(&stdout).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_matches_the_approved_parameters() {
        let job = FioJob::new(1 << 30);
        let args = job.args(Path::new("C:\\data\\bench.dat"));
        for want in [
            "--rw=randread",
            "--bs=4096",
            "--direct=1",
            "--iodepth=32",
            "--numjobs=1",
            "--size=1073741824",
            "--time_based",
            "--runtime=30",
            "--ramp_time=5",
            "--output-format=terse",
            "--terse-version=3",
        ] {
            assert!(
                args.iter().any(|a| a == want),
                "{want} missing from {args:?}"
            );
        }
        assert!(
            args.contains(&"--filename=C\\:\\data\\bench.dat".to_string()),
            "{args:?}"
        );
        assert!(
            args.iter()
                .any(|a| a == "--ioengine=io_uring" || a == "--ioengine=windowsaio")
        );
    }

    #[test]
    fn terse_lines_parse() {
        // A real line from fio 3.36 (WSL2, 64 MiB file, 2 s), cut after the read runtime field.
        let line = "3;fio-3.36;probe;0;0;942820;471174;117778;2001;0;72;1.283479";
        let r = parse_terse(&format!("noise\n{line}\n")).unwrap();
        assert_eq!(r.version, "fio-3.36");
        assert_eq!(r.iops, 117778.0);
        assert_eq!(r.read_kib, 942820);
        assert_eq!(r.runtime_ms, 2001);
        assert!(parse_terse("nothing").is_err());
        assert!(
            parse_terse("3;fio;x;0;5;1;2;3;4")
                .unwrap_err()
                .contains("error 5")
        );
        assert!(parse_terse("3;a;b").is_err());
        assert!(parse_terse("3;fio;x;0;0;1;2;zz;4").is_err());
    }
}
