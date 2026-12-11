//! The seccomp allow-list compiler (JAM-727 decisions 15, 73 and 74): system call names in, a classic BPF program
//! out, built by us from `linux/seccomp.h`, `linux/filter.h` and `linux/audit.h`.
//!
//! The program checks the architecture first, then compares the call number with each allowed number:
//!
//! ```text
//!   ld  [4]                  ; seccomp_data.arch
//!   jeq AUDIT_ARCH, 0, deny  ; another architecture's calling convention: deny
//!   ld  [0]                  ; seccomp_data.nr
//!   jge 0x40000000, deny     ; x86_64 only: the x32 ABI's numbers
//!   jeq nr1, 0, 1 ; ret ALLOW
//!   jeq nr2, 0, 1 ; ret ALLOW
//!   ...
//! deny:
//!   ret ERRNO(EPERM)         ; logged: the runner installs the filter with SECCOMP_FILTER_FLAG_LOG
//! ```
//!
//! Each allowed number takes two instructions, so no jump ever needs an offset over 1 (classic BPF offsets are 8
//! bits). Decision 15: anything not allowed returns EPERM and is logged.

use crate::handoff::Insn;
use std::collections::BTreeMap;

/// `BPF_LD | BPF_W | BPF_ABS`.
const BPF_LD_W_ABS: u16 = 0x20;
/// `BPF_JMP | BPF_JEQ | BPF_K`.
const BPF_JEQ_K: u16 = 0x15;
/// `BPF_JMP | BPF_JGE | BPF_K`.
const BPF_JGE_K: u16 = 0x35;
/// `BPF_RET | BPF_K`.
const BPF_RET_K: u16 = 0x06;

pub const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
pub const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
const EPERM: u32 = 1;
/// `__X32_SYSCALL_BIT` (`arch/x86/include/uapi/asm/unistd.h`).
const X32_SYSCALL_BIT: u32 = 0x4000_0000;
/// The kernel's limit on a filter's length (`BPF_MAXINSNS`).
pub const MAX_INSNS: usize = 4096;

/// A CPU architecture the runner filters for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Aarch64,
}

/// Every architecture the runner filters for. Each has its own allow-list per runtime profile, naming only calls its
/// own table has (decisions 74 and 122).
pub const ARCHES: [Arch; 2] = [Arch::X86_64, Arch::Aarch64];

impl Arch {
    /// `AUDIT_ARCH_X86_64` and `AUDIT_ARCH_AARCH64` (`linux/audit.h`): `EM_X86_64` (62) and `EM_AARCH64` (183,
    /// `linux/elf-em.h`), each with `__AUDIT_ARCH_64BIT` (0x80000000) and `__AUDIT_ARCH_LE` (0x40000000).
    pub fn audit(self) -> u32 {
        match self {
            Arch::X86_64 => 0xC000_003E,
            Arch::Aarch64 => 0xC000_00B7,
        }
    }

    /// The name in file names and messages, as the kernel's tables spell it: `x86_64` or `aarch64`.
    pub fn name(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
        }
    }

    /// The architecture this binary was built for, if the runner supports it.
    pub fn native() -> Option<Arch> {
        if cfg!(target_arch = "x86_64") {
            Some(Arch::X86_64)
        } else if cfg!(target_arch = "aarch64") {
            Some(Arch::Aarch64)
        } else {
            None
        }
    }

    /// The name-to-number table.
    pub fn table(self) -> &'static Table {
        static X86_64: std::sync::OnceLock<Table> = std::sync::OnceLock::new();
        static AARCH64: std::sync::OnceLock<Table> = std::sync::OnceLock::new();
        match self {
            Arch::X86_64 => X86_64.get_or_init(|| {
                Table::parse(include_str!("../seccomp/x86_64.tbl")).expect("x86_64.tbl")
            }),
            Arch::Aarch64 => AARCH64.get_or_init(|| {
                Table::parse(include_str!("../seccomp/aarch64.tbl")).expect("aarch64.tbl")
            }),
        }
    }
}

/// A system call table: name to number.
#[derive(Debug)]
pub struct Table(BTreeMap<String, u32>);

impl Table {
    /// Reads `<name> <number>` lines; `#` lines are comments.
    pub fn parse(text: &str) -> Result<Table, String> {
        let mut m = BTreeMap::new();
        for (i, line) in text.lines().enumerate() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let (name, nr) = line
                .split_once(' ')
                .ok_or_else(|| format!("line {}: expected '<name> <number>'", i + 1))?;
            let nr: u32 = nr
                .parse()
                .map_err(|_| format!("line {}: bad number", i + 1))?;
            if m.insert(name.to_string(), nr).is_some() {
                return Err(format!("line {}: {name} listed twice", i + 1));
            }
        }
        Ok(Table(m))
    }

    pub fn number(&self, name: &str) -> Option<u32> {
        self.0.get(name).copied()
    }

    /// The name of a call number, if the table has it.
    pub fn name(&self, nr: u32) -> Option<&str> {
        self.0
            .iter()
            .find(|(_, n)| **n == nr)
            .map(|(k, _)| k.as_str())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn insn(code: u16, jt: u8, jf: u8, k: u32) -> Insn {
    Insn { code, jt, jf, k }
}

/// Reads an allow-list file: one system call name per line; `#` starts a comment line.
pub fn parse_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// Compiles the allowed names into a filter for `arch`. Fails on a name the architecture does not have, or a
/// program over the kernel's limit.
pub fn compile<'a>(
    arch: Arch,
    allowed: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<Insn>, String> {
    let table = arch.table();
    let mut numbers = Vec::new();
    for name in allowed {
        numbers.push(
            table
                .number(name)
                .ok_or_else(|| format!("{name}: no such system call on {arch:?}"))?,
        );
    }
    numbers.sort_unstable();
    numbers.dedup();
    let deny = SECCOMP_RET_ERRNO | EPERM;
    let mut p = vec![insn(BPF_LD_W_ABS, 0, 0, 4)];
    // The body can exceed 255 instructions, so the arch check skips over its own "ret deny" rather than jumping to
    // the end.
    p.push(insn(BPF_JEQ_K, 1, 0, arch.audit()));
    p.push(insn(BPF_RET_K, 0, 0, deny));
    p.push(insn(BPF_LD_W_ABS, 0, 0, 0));
    if arch == Arch::X86_64 {
        p.push(insn(BPF_JGE_K, 0, 1, X32_SYSCALL_BIT));
        p.push(insn(BPF_RET_K, 0, 0, deny));
    }
    for n in numbers {
        p.push(insn(BPF_JEQ_K, 0, 1, n));
        p.push(insn(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW));
    }
    p.push(insn(BPF_RET_K, 0, 0, deny));
    if p.len() > MAX_INSNS {
        return Err(format!(
            "the filter has {} instructions; the kernel allows {MAX_INSNS}",
            p.len()
        ));
    }
    Ok(p)
}

/// Runs a filter the way the kernel does, on a call's architecture and number: a test interpreter for the few
/// instructions [`compile`] emits.
pub fn evaluate(p: &[Insn], arch: u32, nr: u32) -> Result<u32, &'static str> {
    let (mut pc, mut a) = (0usize, 0u32);
    loop {
        let i = p.get(pc).ok_or("ran off the end")?;
        pc += 1;
        match i.code {
            BPF_LD_W_ABS => {
                a = match i.k {
                    0 => nr,
                    4 => arch,
                    _ => return Err("load from an unknown offset"),
                }
            }
            BPF_JEQ_K => pc += if a == i.k { i.jt } else { i.jf } as usize,
            BPF_JGE_K => pc += if a >= i.k { i.jt } else { i.jf } as usize,
            BPF_RET_K => return Ok(i.k),
            _ => return Err("unknown instruction"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const X86: u32 = 0xC000_003E;

    #[test]
    fn the_x86_64_table_has_the_well_known_numbers() {
        let t = Arch::X86_64.table();
        // arch/x86/entry/syscalls/syscall_64.tbl
        for (name, nr) in [
            ("read", 0),
            ("write", 1),
            ("execve", 59),
            ("exit_group", 231),
            ("clone3", 435),
        ] {
            assert_eq!(t.number(name), Some(nr), "{name}");
        }
        assert!(t.len() > 360);
    }

    #[test]
    fn the_aarch64_table_has_the_well_known_numbers() {
        let t = Arch::Aarch64.table();
        // include/uapi/asm-generic/unistd.h with arm64's __ARCH_WANT_* (arch/arm64/include/uapi/asm/unistd.h)
        for (name, nr) in [
            ("io_setup", 0),
            ("openat", 56),
            ("read", 63),
            ("write", 64),
            ("exit_group", 94),
            ("rt_sigprocmask", 135),
            ("execve", 221),
            ("seccomp", 277),
            ("clone3", 435),
        ] {
            assert_eq!(t.number(name), Some(nr), "{name}");
        }
        for legacy in ["open", "fork", "stat", "fcntl64"] {
            assert_eq!(t.number(legacy), None, "{legacy} is not an arm64 call");
        }
        assert!(t.len() > 310);
    }

    #[test]
    fn an_aarch64_filter_checks_its_own_architecture_and_has_no_x32_test() {
        let p = compile(Arch::Aarch64, ["read", "exit_group"]).unwrap();
        let deny = SECCOMP_RET_ERRNO | EPERM;
        assert_eq!(evaluate(&p, 0xC000_00B7, 63), Ok(SECCOMP_RET_ALLOW));
        assert_eq!(evaluate(&p, 0xC000_00B7, 64), Ok(deny));
        assert_eq!(
            evaluate(&p, X86, 63),
            Ok(deny),
            "x86_64 numbers mean other calls"
        );
        assert_eq!(p.len(), 4 + 2 * 2 + 1, "no x32 check on arm64");
    }

    #[test]
    fn allowed_calls_pass_and_everything_else_is_eperm() {
        let p = compile(Arch::X86_64, ["read", "write", "exit_group"]).unwrap();
        let deny = SECCOMP_RET_ERRNO | EPERM;
        assert_eq!(evaluate(&p, X86, 0), Ok(SECCOMP_RET_ALLOW));
        assert_eq!(evaluate(&p, X86, 231), Ok(SECCOMP_RET_ALLOW));
        assert_eq!(evaluate(&p, X86, 59), Ok(deny), "execve is not listed");
        assert_eq!(evaluate(&p, X86, X32_SYSCALL_BIT), Ok(deny), "x32 read");
        assert_eq!(
            evaluate(&p, 0x4000_0003, 0),
            Ok(deny),
            "i386 read: another architecture"
        );
    }

    #[test]
    fn every_number_of_a_full_table_compiles_and_is_allowed() {
        let t = Arch::X86_64.table();
        let names: Vec<&str> = t.0.keys().map(String::as_str).collect();
        let p = compile(Arch::X86_64, names.iter().copied()).unwrap();
        assert!(p.len() <= MAX_INSNS);
        for &nr in t.0.values() {
            assert_eq!(evaluate(&p, X86, nr), Ok(SECCOMP_RET_ALLOW));
        }
        assert_eq!(evaluate(&p, X86, 9999), Ok(SECCOMP_RET_ERRNO | EPERM));
    }

    #[test]
    fn an_unknown_name_is_refused_and_lists_are_read() {
        assert!(
            compile(Arch::X86_64, ["read", "no_such_call"])
                .unwrap_err()
                .contains("no_such_call")
        );
        assert_eq!(
            parse_list("# a comment\nread\n\n  write  \n"),
            ["read", "write"]
        );
        assert!(Table::parse("read 0\nread 1\n").is_err());
    }
}
