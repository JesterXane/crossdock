//! The compiled program (a Thompson NFA, as in RE2) and the Pike VM that runs it.
//!
//! Russ Cox, "Regular Expression Matching: the Virtual Machine Approach" (2009,
//! <https://swtch.com/~rsc/regexp/regexp2.html>) describes both: the program's instructions, and the Pike VM, which
//! runs every thread in lock step over the text, so a search takes time linear in the text for a fixed program.

use super::hir::{Hir, Look};
use super::set::CharSet;
use crate::error::{ExecError, Result};

/// The most instructions a program may have; a larger pattern (usually from large repetition counts) is refused.
pub const MAX_INSTS: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inst {
    /// Consume one character in the set `sets[i]`.
    Class(u32),
    /// Continue at both, preferring the first.
    Split(u32, u32),
    Jmp(u32),
    /// Record the position in a capture slot.
    Save(u32),
    Look(Look),
    Match,
}

/// A compiled regular expression.
#[derive(Clone, Debug)]
pub struct Prog {
    pub insts: Vec<Inst>,
    pub sets: Vec<CharSet>,
    /// Two slots per group, group 0 being the whole match.
    pub slots: usize,
    /// Whether a match must start at the start of the text.
    pub anchored: bool,
}

impl Prog {
    /// Compiles `hir`, which has `groups` capturing groups.
    pub fn compile(hir: &Hir, groups: u32, anchored: bool) -> Result<Prog> {
        let mut c = Compiler {
            insts: Vec::new(),
            sets: Vec::new(),
        };
        c.push(Inst::Save(0))?;
        c.emit(hir)?;
        c.push(Inst::Save(1))?;
        c.push(Inst::Match)?;
        Ok(Prog {
            insts: c.insts,
            sets: c.sets,
            slots: 2 * (groups as usize + 1),
            anchored,
        })
    }
}

struct Compiler {
    insts: Vec<Inst>,
    sets: Vec<CharSet>,
}

impl Compiler {
    fn push(&mut self, inst: Inst) -> Result<u32> {
        if self.insts.len() >= MAX_INSTS {
            return Err(ExecError::invalid_regex(format!(
                "the regular expression is too large (more than {MAX_INSTS} instructions)"
            )));
        }
        self.insts.push(inst);
        Ok(self.insts.len() as u32 - 1)
    }

    fn pc(&self) -> u32 {
        self.insts.len() as u32
    }

    fn emit(&mut self, hir: &Hir) -> Result<()> {
        match hir {
            Hir::Empty => {}
            Hir::Class(set) => {
                let i = match self.sets.iter().position(|s| s == set) {
                    Some(i) => i,
                    None => {
                        self.sets.push(set.clone());
                        self.sets.len() - 1
                    }
                };
                self.push(Inst::Class(i as u32))?;
            }
            Hir::Concat(items) => {
                for h in items {
                    self.emit(h)?;
                }
            }
            Hir::Alt(alts) => {
                let mut jumps = Vec::new();
                for (k, alt) in alts.iter().enumerate() {
                    if k + 1 == alts.len() {
                        self.emit(alt)?;
                    } else {
                        let split = self.push(Inst::Split(0, 0))?;
                        self.emit(alt)?;
                        jumps.push(self.push(Inst::Jmp(0))?);
                        self.insts[split as usize] = Inst::Split(split + 1, self.pc());
                    }
                }
                let end = self.pc();
                for j in jumps {
                    self.insts[j as usize] = Inst::Jmp(end);
                }
            }
            Hir::Repeat {
                hir,
                min,
                max,
                greedy,
            } => {
                for _ in 0..*min {
                    self.emit(hir)?;
                }
                let split = |body: u32, out: u32| {
                    if *greedy {
                        Inst::Split(body, out)
                    } else {
                        Inst::Split(out, body)
                    }
                };
                match max {
                    None => {
                        let top = self.push(Inst::Split(0, 0))?;
                        self.emit(hir)?;
                        self.push(Inst::Jmp(top))?;
                        self.insts[top as usize] = split(top + 1, self.pc());
                    }
                    Some(max) => {
                        let mut holes = Vec::new();
                        for _ in *min..*max {
                            holes.push(self.push(Inst::Split(0, 0))?);
                            self.emit(hir)?;
                        }
                        let end = self.pc();
                        for h in holes {
                            self.insts[h as usize] = split(h + 1, end);
                        }
                    }
                }
            }
            Hir::Group { hir, index } => match index {
                Some(n) => {
                    self.push(Inst::Save(2 * n))?;
                    self.emit(hir)?;
                    self.push(Inst::Save(2 * n + 1))?;
                }
                None => self.emit(hir)?,
            },
            Hir::Look(l) => {
                self.push(Inst::Look(*l))?;
            }
        }
        Ok(())
    }
}

/// A character's kinds, as the assertions see them: bits of [`Kind`].
pub struct Kind;

impl Kind {
    /// U+000A, the newline of XQuery's `^` and `$`.
    pub const NEWLINE: u8 = 1;
    /// An ECMA-262 line terminator: U+000A, U+000D, U+2028 or U+2029 (ECMA-262 2026, section 12.3).
    pub const LINE_TERMINATOR: u8 = 2;
    /// An ASCII word character: `[A-Za-z0-9_]` (ECMA-262 2026, section 22.2.2.6.1 WordCharacters).
    pub const WORD: u8 = 4;
    /// A word character under case folding: also U+017F and U+212A, whose simple case foldings are `s` and `k`.
    pub const WORD_ICASE: u8 = 8;

    /// The kinds of `c`.
    pub fn of(c: char) -> u8 {
        let mut k = 0;
        match c {
            '\n' => k |= Kind::NEWLINE | Kind::LINE_TERMINATOR,
            '\r' | '\u{2028}' | '\u{2029}' => k |= Kind::LINE_TERMINATOR,
            'A'..='Z' | 'a'..='z' | '0'..='9' | '_' => k |= Kind::WORD | Kind::WORD_ICASE,
            '\u{17F}' | '\u{212A}' => k |= Kind::WORD_ICASE,
            _ => {}
        }
        k
    }

    /// The code points where a character's kinds change: every class of a program's DFA starts at one of them.
    pub const BOUNDS: &[u32] = &[
        0x0A, 0x0B, 0x0D, 0x0E, 0x30, 0x3A, 0x41, 0x5B, 0x5F, 0x60, 0x61, 0x7B, 0x17F, 0x180,
        0x2028, 0x202A, 0x212A, 0x212B,
    ];
}

/// The text around a position, as the assertions see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Context {
    pub at_start: bool,
    /// The kinds of the character before the position (0 at the start).
    pub prev: u8,
    /// `None` at the end of the text, else the kinds of the next character.
    pub next: Option<u8>,
}

impl Context {
    pub fn holds(self, look: Look) -> bool {
        let newline = |k: u8| k & Kind::NEWLINE != 0;
        let terminator = |k: u8| k & Kind::LINE_TERMINATOR != 0;
        let word = |k: u8, icase: bool| k & if icase { Kind::WORD_ICASE } else { Kind::WORD } != 0;
        match look {
            Look::Start => self.at_start,
            Look::End => self.next.is_none(),
            // After a newline that is not the text's last character (F&O 3.1 section 5.6.2, flag `m`).
            Look::LineStart => self.at_start || (newline(self.prev) && self.next.is_some()),
            // Before a newline, or the end of a text that does not end with a newline.
            Look::LineEnd => match self.next {
                Some(k) => newline(k),
                None => !newline(self.prev),
            },
            Look::EcmaLineStart => self.at_start || terminator(self.prev),
            Look::EcmaLineEnd => self.next.is_none_or(terminator),
            Look::WordBoundary { icase } => {
                word(self.prev, icase) != self.next.is_some_and(|k| word(k, icase))
            }
            Look::NotWordBoundary { icase } => {
                word(self.prev, icase) == self.next.is_some_and(|k| word(k, icase))
            }
        }
    }

    pub fn at(text: &str, pos: usize) -> Context {
        Context {
            at_start: pos == 0,
            prev: text[..pos].chars().next_back().map_or(0, Kind::of),
            next: text[pos..].chars().next().map(Kind::of),
        }
    }
}

/// A set of program counters with insertion order and constant-time membership (Briggs and Torczon's sparse
/// set), each with its capture slots.
struct Threads {
    dense: Vec<u32>,
    sparse: Vec<u32>,
    slots: Vec<Vec<Option<usize>>>,
}

impl Threads {
    fn new(n: usize) -> Threads {
        Threads {
            dense: Vec::with_capacity(n),
            sparse: vec![0; n],
            slots: Vec::with_capacity(n),
        }
    }

    fn contains(&self, pc: u32) -> bool {
        let i = self.sparse[pc as usize] as usize;
        i < self.dense.len() && self.dense[i] == pc
    }

    fn insert(&mut self, pc: u32, slots: Vec<Option<usize>>) {
        self.sparse[pc as usize] = self.dense.len() as u32;
        self.dense.push(pc);
        self.slots.push(slots);
    }

    fn clear(&mut self) {
        self.dense.clear();
        self.slots.clear();
    }
}

/// The leftmost match and its capture slots, with leftmost-first (Perl-like) priority: greedy quantifiers prefer
/// more, reluctant ones less, and earlier alternatives win.
pub fn pike(prog: &Prog, text: &str) -> Option<Vec<Option<usize>>> {
    let n = prog.insts.len();
    let mut clist = Threads::new(n);
    let mut nlist = Threads::new(n);
    let mut matched: Option<Vec<Option<usize>>> = None;
    let mut pos = 0;
    loop {
        let ctx = Context::at(text, pos);
        if matched.is_none() && (!prog.anchored || pos == 0) {
            add(prog, &mut clist, 0, pos, ctx, vec![None; prog.slots]);
        }
        if clist.dense.is_empty() {
            break;
        }
        let c = text[pos..].chars().next();
        let next = pos + c.map_or(0, char::len_utf8);
        let next_ctx = Context::at(text, next);
        for k in 0..clist.dense.len() {
            let pc = clist.dense[k];
            match prog.insts[pc as usize] {
                Inst::Class(s) => {
                    if let Some(c) = c
                        && prog.sets[s as usize].contains(c as u32)
                    {
                        let slots = std::mem::take(&mut clist.slots[k]);
                        add(prog, &mut nlist, pc + 1, next, next_ctx, slots);
                    }
                }
                Inst::Match => {
                    matched = Some(std::mem::take(&mut clist.slots[k]));
                    // Lower-priority threads can't win any more.
                    break;
                }
                _ => {}
            }
        }
        std::mem::swap(&mut clist, &mut nlist);
        nlist.clear();
        if c.is_none() {
            break;
        }
        pos = next;
    }
    matched
}

/// Adds the thread at `pc` and every thread its empty-width instructions reach, in priority order.
fn add(
    prog: &Prog,
    list: &mut Threads,
    pc: u32,
    pos: usize,
    ctx: Context,
    slots: Vec<Option<usize>>,
) {
    // An explicit stack instead of recursion: a pattern's nesting can be deep.
    let mut stack = vec![(pc, slots)];
    while let Some((pc, mut slots)) = stack.pop() {
        if list.contains(pc) {
            continue;
        }
        match prog.insts[pc as usize] {
            Inst::Jmp(t) => {
                list.insert(pc, Vec::new());
                stack.push((t, slots));
            }
            Inst::Split(a, b) => {
                list.insert(pc, Vec::new());
                stack.push((b, slots.clone()));
                stack.push((a, slots));
            }
            Inst::Save(s) => {
                list.insert(pc, Vec::new());
                if let Some(slot) = slots.get_mut(s as usize) {
                    *slot = Some(pos);
                }
                stack.push((pc + 1, slots));
            }
            Inst::Look(l) => {
                list.insert(pc, Vec::new());
                if ctx.holds(l) {
                    stack.push((pc + 1, slots));
                }
            }
            Inst::Class(_) | Inst::Match => list.insert(pc, slots),
        }
    }
}
