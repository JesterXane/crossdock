//! The lazily built DFA that answers "does the pattern match?" (decision 30).
//!
//! RE2's design (Russ Cox, "Regular Expression Matching in the Wild", 2010,
//! <https://swtch.com/~rsc/regexp/regexp3.html>): a DFA state is the set of NFA threads alive at a position, built
//! the first time it is needed and cached with its transitions. Characters are grouped into classes that every
//! character set of the program treats alike, so a state has one transition per class. The assertions `^` and `$`
//! depend on the characters around a position, so a state also records whether it is at the start and the previous
//! character's kinds (newline, ECMA-262 line terminator, word character; [`Kind`]), and the empty-width closure is taken only once the next character (or the
//! end) is known. The cache is cleared when it grows past [`MAX_STATES`], so memory stays bounded.

use std::collections::HashMap;

use super::prog::{Context, Inst, Kind, Prog};

/// The most cached states before the cache is cleared.
pub const MAX_STATES: usize = 4096;

const UNKNOWN: u32 = u32::MAX;
/// The transition reached a match: the closure before the character contained `Match`.
const MATCHED: u32 = u32::MAX - 1;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    /// The threads waiting at a position, before the empty-width closure; sorted.
    pcs: Vec<u32>,
    at_start: bool,
    /// The kinds of the character before the position ([`Kind`]).
    prev: u8,
}

pub struct Dfa {
    /// The first code point of each class after class 0, ascending.
    bounds: Vec<u32>,
    states: Vec<Key>,
    index: HashMap<Key, u32>,
    /// `states.len() × classes` transitions.
    trans: Vec<u32>,
    /// Whether each state matches at the end of the text: 0 unknown, 1 no, 2 yes.
    at_end: Vec<u8>,
    seen: Vec<bool>,
    stack: Vec<u32>,
}

impl Dfa {
    pub fn new(prog: &Prog) -> Dfa {
        let mut bounds = Kind::BOUNDS.to_vec();
        for set in &prog.sets {
            for &(lo, hi) in set.ranges() {
                bounds.push(lo);
                bounds.push(hi + 1);
            }
        }
        bounds.retain(|&b| b > 0 && b <= super::set::MAX);
        bounds.sort_unstable();
        bounds.dedup();
        Dfa {
            bounds,
            states: Vec::new(),
            index: HashMap::new(),
            trans: Vec::new(),
            at_end: Vec::new(),
            seen: vec![false; prog.insts.len()],
            stack: Vec::new(),
        }
    }

    /// The number of cached states.
    pub fn states(&self) -> usize {
        self.states.len()
    }

    fn classes(&self) -> usize {
        self.bounds.len() + 1
    }

    fn class_of(&self, cp: u32) -> usize {
        self.bounds.partition_point(|&b| b <= cp)
    }

    fn representative(&self, class: usize) -> u32 {
        if class == 0 {
            0
        } else {
            self.bounds[class - 1]
        }
    }

    fn intern(&mut self, key: Key) -> u32 {
        if let Some(&id) = self.index.get(&key) {
            return id;
        }
        let id = self.states.len() as u32;
        self.states.push(key.clone());
        self.index.insert(key, id);
        self.trans
            .extend(std::iter::repeat_n(UNKNOWN, self.classes()));
        self.at_end.push(0);
        id
    }

    fn clear(&mut self) {
        self.states.clear();
        self.index.clear();
        self.trans.clear();
        self.at_end.clear();
    }

    /// The empty-width closure of `key`'s threads (plus the start, when a match may begin here) in context `ctx`:
    /// the `Class` and `Match` instructions reached.
    fn closure(&mut self, prog: &Prog, key: &Key, ctx: Context, out: &mut Vec<u32>) {
        out.clear();
        self.stack.clear();
        self.stack.extend(key.pcs.iter().rev());
        if !prog.anchored || key.at_start {
            self.stack.push(0);
        }
        let mut visited = Vec::new();
        while let Some(pc) = self.stack.pop() {
            if self.seen[pc as usize] {
                continue;
            }
            self.seen[pc as usize] = true;
            visited.push(pc);
            match prog.insts[pc as usize] {
                Inst::Class(_) | Inst::Match => out.push(pc),
                Inst::Jmp(t) => self.stack.push(t),
                Inst::Split(a, b) => {
                    self.stack.push(b);
                    self.stack.push(a);
                }
                Inst::Save(_) => self.stack.push(pc + 1),
                Inst::Look(l) => {
                    if ctx.holds(l) {
                        self.stack.push(pc + 1);
                    }
                }
            }
        }
        for pc in visited {
            self.seen[pc as usize] = false;
        }
    }

    /// The transition of `state` on the character class `class`.
    fn step(&mut self, prog: &Prog, state: u32, class: usize) -> u32 {
        let t = self.trans[state as usize * self.classes() + class];
        if t != UNKNOWN {
            return t;
        }
        let key = self.states[state as usize].clone();
        let rep = self.representative(class);
        let kind = char::from_u32(rep).map_or(0, Kind::of);
        let ctx = Context {
            at_start: key.at_start,
            prev: key.prev,
            next: Some(kind),
        };
        let mut reached = Vec::new();
        self.closure(prog, &key, ctx, &mut reached);
        let target = if reached
            .iter()
            .any(|&pc| prog.insts[pc as usize] == Inst::Match)
        {
            MATCHED
        } else {
            let mut pcs: Vec<u32> = reached
                .iter()
                .filter_map(|&pc| match prog.insts[pc as usize] {
                    Inst::Class(s) if prog.sets[s as usize].contains(rep) => Some(pc + 1),
                    _ => None,
                })
                .collect();
            pcs.sort_unstable();
            pcs.dedup();
            if self.states.len() >= MAX_STATES {
                // Keep memory bounded: start over with only the state being left.
                self.clear();
                let id = self.intern(Key {
                    pcs,
                    at_start: false,
                    prev: kind,
                });
                return id;
            }
            self.intern(Key {
                pcs,
                at_start: false,
                prev: kind,
            })
        };
        let at = state as usize * self.classes() + class;
        self.trans[at] = target;
        target
    }

    fn matches_at_end(&mut self, prog: &Prog, state: u32) -> bool {
        match self.at_end[state as usize] {
            1 => false,
            2 => true,
            _ => {
                let key = self.states[state as usize].clone();
                let ctx = Context {
                    at_start: key.at_start,
                    prev: key.prev,
                    next: None,
                };
                let mut reached = Vec::new();
                self.closure(prog, &key, ctx, &mut reached);
                let m = reached
                    .iter()
                    .any(|&pc| prog.insts[pc as usize] == Inst::Match);
                self.at_end[state as usize] = if m { 2 } else { 1 };
                m
            }
        }
    }

    /// Whether `prog` matches somewhere in `text` (anywhere, or from the start for an anchored program).
    pub fn is_match(&mut self, prog: &Prog, text: &str) -> bool {
        let mut state = self.intern(Key {
            pcs: Vec::new(),
            at_start: true,
            prev: 0,
        });
        for c in text.chars() {
            let class = self.class_of(c as u32);
            let next = self.step(prog, state, class);
            if next == MATCHED {
                return true;
            }
            state = next;
            if prog.anchored && self.states[state as usize].pcs.is_empty() {
                return false;
            }
        }
        self.matches_at_end(prog, state)
    }
}
