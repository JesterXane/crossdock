//! `arch-run-probe`: the program the process runner's isolation tests and demo start inside an instance (JAM-727
//! decision 19). Built statically for `x86_64-unknown-linux-musl`, it needs nothing in its root but itself.
//!
//! It runs its arguments as a list of steps, in order:
//!
//! | Step | Does |
//! | -- | -- |
//! | `say <text>` / `err <text>` | prints a line on standard output / standard error |
//! | `lines <n>` | prints `line 1` to `line <n>` on standard output |
//! | `sleep <ms>` | sleeps |
//! | `alloc <MiB>` | allocates and touches that much memory, and keeps it |
//! | `exit <code>` | exits with that code |
//! | `crash` | aborts (SIGABRT) |
//! | `whoami` | prints `uid <real> gid <real>` from `/proc/self/status` |
//! | `hostname` | prints the host name from `/proc/sys/kernel/hostname` |
//! | `pid` | prints its own pid as its pid namespace numbers it |
//! | `procs` | prints how many processes `/proc` lists |
//! | `links` | prints the network interfaces `/proc/net/dev` lists |
//! | `ls <path>` | prints a directory's entries, sorted |
//! | `read <path>` | prints a file, or `denied <error kind>` |
//!
//! An unknown step or a bad argument exits 2.
#![forbid(unsafe_code)]

use std::io::Write;

fn bad(msg: &str) -> ! {
    eprintln!("arch-run-probe: {msg}");
    std::process::exit(2)
}

fn status_field(name: &str) -> String {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines()
        .find_map(|l| l.strip_prefix(name))
        .and_then(|v| v.split_whitespace().next())
        .unwrap_or("?")
        .to_string()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut kept: Vec<Vec<u8>> = Vec::new();
    let mut i = 0;
    let arg = |i: &mut usize| -> String {
        *i += 1;
        args.get(*i)
            .cloned()
            .unwrap_or_else(|| bad("missing argument"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "say" => println!("{}", arg(&mut i)),
            "err" => eprintln!("{}", arg(&mut i)),
            "lines" => {
                let n: u64 = arg(&mut i)
                    .parse()
                    .unwrap_or_else(|_| bad("lines: not a number"));
                let out = std::io::stdout();
                let mut out = out.lock();
                for k in 1..=n {
                    let _ = writeln!(out, "line {k}");
                }
            }
            "sleep" => {
                let ms: u64 = arg(&mut i)
                    .parse()
                    .unwrap_or_else(|_| bad("sleep: not a number"));
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            "alloc" => {
                let mib: usize = arg(&mut i)
                    .parse()
                    .unwrap_or_else(|_| bad("alloc: not a number"));
                for _ in 0..mib {
                    // Touch every page so it counts against memory.max.
                    kept.push(vec![1u8; 1 << 20]);
                }
                println!("allocated {mib} MiB");
            }
            "exit" => {
                let code: i32 = arg(&mut i)
                    .parse()
                    .unwrap_or_else(|_| bad("exit: not a number"));
                std::process::exit(code)
            }
            "crash" => std::process::abort(),
            "whoami" => println!("uid {} gid {}", status_field("Uid:"), status_field("Gid:")),
            "hostname" => println!(
                "{}",
                std::fs::read_to_string("/proc/sys/kernel/hostname")
                    .unwrap_or_default()
                    .trim()
            ),
            "pid" => println!("{}", std::process::id()),
            "procs" => {
                let n = std::fs::read_dir("/proc")
                    .map(|d| {
                        d.filter_map(Result::ok)
                            .filter(|e| {
                                e.file_name()
                                    .to_string_lossy()
                                    .bytes()
                                    .all(|b| b.is_ascii_digit())
                            })
                            .count()
                    })
                    .unwrap_or(0);
                println!("{n}");
            }
            "links" => {
                let s = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
                let mut names: Vec<&str> = s
                    .lines()
                    .skip(2)
                    .filter_map(|l| l.split(':').next())
                    .map(str::trim)
                    .collect();
                names.sort_unstable();
                println!("{}", names.join(" "));
            }
            "ls" => {
                let p = arg(&mut i);
                match std::fs::read_dir(&p) {
                    Ok(d) => {
                        let mut n: Vec<String> = d
                            .filter_map(Result::ok)
                            .map(|e| e.file_name().to_string_lossy().into_owned())
                            .collect();
                        n.sort();
                        println!("{}", n.join(" "));
                    }
                    Err(e) => println!("denied {:?}", e.kind()),
                }
            }
            "read" => match std::fs::read_to_string(arg(&mut i)) {
                Ok(s) => print!("{s}"),
                Err(e) => println!("denied {:?}", e.kind()),
            },
            other => bad(&format!("unknown step {other:?}")),
        }
        i += 1;
    }
    let _ = std::io::stdout().flush();
    drop(kept);
}
