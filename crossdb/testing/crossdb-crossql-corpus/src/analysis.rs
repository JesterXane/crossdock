//! LL(1) analysis of the syntactic part of a grammar (wiki: CrossDB-CrossQL-Reference, "LL(1) and its exceptions").
//!
//! The syntactic rules are compiled into an arena of nodes. For every node the analysis computes whether it can
//! match nothing (nullable), the tokens it can start with (FIRST), and the tokens that can follow it in its context
//! (FOLLOW). A choice point is deterministic with one token of lookahead when the tokens that predict each branch
//! are disjoint. Every choice point that isn't is a **conflict**. A conflict is allowed only inside a rule named by an
//! `/*@ ll2 Rule: reason */` exception, and only if two tokens of lookahead decide it. An exception that covers no
//! conflict is an error too, so the list never goes stale.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::ebnf::{Expr, Grammar, is_lexical_name};

/// A terminal of the syntactic grammar.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Term {
    /// A keyword: an alphabetic literal, kept in capitals. Keywords match case-insensitively.
    Kw(String),
    /// A punctuation literal, such as `|>` or `(`.
    Punct(String),
    /// A token named by a lexical rule, such as `IDENTIFIER`.
    Token(String),
    /// The end of the input.
    Eof,
}

impl fmt::Display for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Term::Kw(k) => f.write_str(k),
            Term::Punct(p) => write!(f, "'{p}'"),
            Term::Token(t) => f.write_str(t),
            Term::Eof => f.write_str("end of input"),
        }
    }
}

/// Classifies a literal of a syntactic rule.
pub fn literal_term(text: &str) -> Term {
    let word = text
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if word {
        Term::Kw(text.to_ascii_uppercase())
    } else {
        Term::Punct(text.to_string())
    }
}

pub type TermId = u32;
pub type NodeId = usize;

#[derive(Debug, Clone)]
pub enum Node {
    Seq(Vec<NodeId>),
    Alt(Vec<NodeId>),
    Opt(NodeId),
    Star(NodeId),
    Plus(NodeId),
    Term { term: TermId, touch: bool },
    Rule(usize),
}

/// A conflict at a choice point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub rule: String,
    /// What kind of choice: `alternatives`, `optional`, `repetition`.
    pub kind: &'static str,
    /// The tokens that predict more than one branch.
    pub tokens: Vec<String>,
    /// For an alternation: the 1-based branch numbers involved.
    pub branches: Vec<usize>,
    /// Whether two tokens of lookahead decide it.
    pub ll2_resolves: bool,
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} conflict on {}",
            self.rule,
            self.kind,
            self.tokens.join(", ")
        )?;
        if !self.branches.is_empty() {
            write!(
                f,
                " (branches {})",
                self.branches
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )?;
        }
        Ok(())
    }
}

/// A grammar problem the analysis finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub rule: String,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.rule, self.message)
    }
}

/// How a choice point is decided.
#[derive(Debug, Clone)]
pub enum Decision {
    /// One token of lookahead: the predict set of each branch (for `Opt`, `Star` and `Plus`: branch 0 is "enter the
    /// body").
    Ll1(Vec<BTreeSet<TermId>>),
    /// Two tokens of lookahead, inside an exception rule.
    Ll2(Vec<BTreeSet<(TermId, TermId)>>),
}

/// The compiled syntactic grammar and its analysis.
pub struct Analysis {
    pub terms: Vec<Term>,
    term_ids: BTreeMap<Term, TermId>,
    pub nodes: Vec<Node>,
    /// The node of each syntactic rule's body, by rule name.
    pub rule_node: BTreeMap<String, NodeId>,
    /// Rule names in node order of `Node::Rule(i)`.
    pub rule_names: Vec<String>,
    /// The rule each node belongs to.
    node_rule: Vec<usize>,
    pub nullable: Vec<bool>,
    pub first: Vec<BTreeSet<TermId>>,
    /// FOLLOW of each node in its context.
    pub follow: Vec<BTreeSet<TermId>>,
    /// The decision at each choice node (`Alt`, `Opt`, `Star`, `Plus`).
    pub decisions: BTreeMap<NodeId, Decision>,
    pub conflicts: Vec<Conflict>,
    pub problems: Vec<Problem>,
    pub start: Option<NodeId>,
    pub eof: TermId,
}

impl Analysis {
    pub fn term(&self, t: TermId) -> &Term {
        &self.terms[t as usize]
    }

    pub fn term_id(&self, t: &Term) -> Option<TermId> {
        self.term_ids.get(t).copied()
    }

    /// Every keyword of the syntactic grammar: the reserved words.
    pub fn keywords(&self) -> BTreeSet<String> {
        self.terms
            .iter()
            .filter_map(|t| match t {
                Term::Kw(k) => Some(k.clone()),
                _ => None,
            })
            .collect()
    }

    /// Every punctuation literal of the syntactic grammar.
    pub fn punctuation(&self) -> BTreeSet<String> {
        self.terms
            .iter()
            .filter_map(|t| match t {
                Term::Punct(p) => Some(p.clone()),
                _ => None,
            })
            .collect()
    }

    /// Every lexical rule the syntactic grammar uses as a token.
    pub fn token_rules(&self) -> BTreeSet<String> {
        self.terms
            .iter()
            .filter_map(|t| match t {
                Term::Token(p) => Some(p.clone()),
                _ => None,
            })
            .collect()
    }

    fn intern(&mut self, t: Term) -> TermId {
        if let Some(&id) = self.term_ids.get(&t) {
            return id;
        }
        let id = self.terms.len() as TermId;
        self.terms.push(t.clone());
        self.term_ids.insert(t, id);
        id
    }
}

struct Compiler<'g> {
    g: &'g Grammar,
    a: Analysis,
    rule_index: BTreeMap<&'g str, usize>,
}

impl Compiler<'_> {
    fn compile(&mut self, e: &Expr, rule: usize) -> NodeId {
        let node = match e {
            Expr::Seq(items) => {
                let ids = items.iter().map(|i| self.compile(i, rule)).collect();
                Node::Seq(ids)
            }
            Expr::Alt(items) => {
                let ids = items.iter().map(|i| self.compile(i, rule)).collect();
                Node::Alt(ids)
            }
            Expr::Opt(b) => Node::Opt(self.compile(b, rule)),
            Expr::Star(b) => Node::Star(self.compile(b, rule)),
            Expr::Plus(b) => Node::Plus(self.compile(b, rule)),
            Expr::Lit { text, touch } => Node::Term {
                term: self.a.intern(literal_term(text)),
                touch: *touch,
            },
            Expr::Ref { name, touch } => {
                if is_lexical_name(name) {
                    if self.g.rule(name).is_none() {
                        self.a.problems.push(Problem {
                            rule: self.a.rule_names[rule].clone(),
                            message: format!("token {name} is not defined"),
                        });
                    }
                    Node::Term {
                        term: self.a.intern(Term::Token(name.clone())),
                        touch: *touch,
                    }
                } else if let Some(&i) = self.rule_index.get(name.as_str()) {
                    if *touch {
                        self.a.problems.push(Problem {
                            rule: self.a.rule_names[rule].clone(),
                            message: format!("'^' on the rule {name}: only terminals can touch"),
                        });
                    }
                    Node::Rule(i)
                } else {
                    self.a.problems.push(Problem {
                        rule: self.a.rule_names[rule].clone(),
                        message: format!("rule {name} is not defined"),
                    });
                    Node::Seq(Vec::new())
                }
            }
            Expr::Diff(..) | Expr::Class(_) => {
                self.a.problems.push(Problem {
                    rule: self.a.rule_names[rule].clone(),
                    message: "character classes and '-' belong in lexical rules".into(),
                });
                Node::Seq(Vec::new())
            }
        };
        self.a.nodes.push(node);
        self.a.node_rule.push(rule);
        self.a.nodes.len() - 1
    }
}

fn first_of_seq(a: &Analysis, items: &[NodeId], tail: &BTreeSet<TermId>) -> BTreeSet<TermId> {
    let mut out = BTreeSet::new();
    for &i in items {
        out.extend(a.first[i].iter().copied());
        if !a.nullable[i] {
            return out;
        }
    }
    out.extend(tail.iter().copied());
    out
}

/// Analyses the syntactic rules of `g`.
pub fn analyse(g: &Grammar) -> Analysis {
    let syntactic: Vec<&crate::ebnf::Rule> = g.rules.iter().filter(|r| !r.is_lexical()).collect();
    let mut c = Compiler {
        g,
        a: Analysis {
            terms: Vec::new(),
            term_ids: BTreeMap::new(),
            nodes: Vec::new(),
            rule_node: BTreeMap::new(),
            rule_names: syntactic.iter().map(|r| r.name.clone()).collect(),
            node_rule: Vec::new(),
            nullable: Vec::new(),
            first: Vec::new(),
            follow: Vec::new(),
            decisions: BTreeMap::new(),
            conflicts: Vec::new(),
            problems: Vec::new(),
            start: None,
            eof: 0,
        },
        rule_index: syntactic
            .iter()
            .enumerate()
            .map(|(i, r)| (r.name.as_str(), i))
            .collect(),
    };
    c.a.eof = c.a.intern(Term::Eof);
    let mut bodies = Vec::new();
    for (i, r) in syntactic.iter().enumerate() {
        let n = c.compile(&r.expr, i);
        bodies.push(n);
        c.a.rule_node.insert(r.name.clone(), n);
    }
    let mut a = c.a;
    let n = a.nodes.len();
    a.nullable = vec![false; n];
    a.first = vec![BTreeSet::new(); n];
    a.follow = vec![BTreeSet::new(); n];

    // Nullable and FIRST, to a fixed point. Children always have lower ids than their parent, except rule
    // references, so one pass in id order per round converges quickly.
    loop {
        let mut changed = false;
        for id in 0..n {
            let (nl, fi) = match &a.nodes[id] {
                Node::Seq(items) => (
                    items.iter().all(|&i| a.nullable[i]),
                    first_of_seq(&a, items, &BTreeSet::new()),
                ),
                Node::Alt(items) => (
                    items.iter().any(|&i| a.nullable[i]),
                    items
                        .iter()
                        .flat_map(|&i| a.first[i].iter().copied())
                        .collect(),
                ),
                Node::Opt(b) | Node::Star(b) => (true, a.first[*b].clone()),
                Node::Plus(b) => (a.nullable[*b], a.first[*b].clone()),
                Node::Term { term, .. } => (false, BTreeSet::from([*term])),
                Node::Rule(r) => {
                    let body = bodies[*r];
                    (a.nullable[body], a.first[body].clone())
                }
            };
            if nl != a.nullable[id] || fi.len() != a.first[id].len() {
                a.nullable[id] = nl;
                a.first[id] = fi;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // FOLLOW: rule bodies get their rule's FOLLOW; children get it from their context.
    let start = g.start.as_ref().and_then(|s| a.rule_node.get(s).copied());
    if g.start.is_none() {
        a.problems.push(Problem {
            rule: "(grammar)".into(),
            message: "no /*@ start Rule */ directive".into(),
        });
    } else if start.is_none() {
        a.problems.push(Problem {
            rule: "(grammar)".into(),
            message: match g.start.as_deref() {
                Some(name) if crate::ebnf::is_lexical_name(name) => {
                    format!("the start rule {name} has an ALL_CAPS (lexical) name: syntactic rules use mixed case")
                }
                Some(name) => format!("the start rule {name} is not defined"),
                None => unreachable!("checked above"),
            },
        });
    }
    a.start = start;
    let mut rule_follow: Vec<BTreeSet<TermId>> = vec![BTreeSet::new(); bodies.len()];
    if let Some(s) = start {
        let r = bodies.iter().position(|&b| b == s).unwrap_or(0);
        rule_follow[r].insert(a.eof);
    }
    loop {
        let mut changed = false;
        let mut follow = vec![BTreeSet::new(); n];
        for (r, &body) in bodies.iter().enumerate() {
            follow[body] = rule_follow[r].clone();
        }
        // Parents have higher ids than children; walk down from the top.
        for id in (0..n).rev() {
            let after = follow[id].clone();
            match a.nodes[id].clone() {
                Node::Seq(items) => {
                    for (k, &i) in items.iter().enumerate() {
                        let f = first_of_seq(&a, &items[k + 1..], &after);
                        follow[i].extend(f);
                    }
                }
                Node::Alt(items) => {
                    for i in items {
                        follow[i].extend(after.iter().copied());
                    }
                }
                Node::Opt(b) => follow[b].extend(after.iter().copied()),
                Node::Star(b) | Node::Plus(b) => {
                    let mut f = after.clone();
                    f.extend(a.first[b].iter().copied());
                    follow[b].extend(f);
                }
                Node::Rule(r) => {
                    let before = rule_follow[r].len();
                    rule_follow[r].extend(after.iter().copied());
                    if rule_follow[r].len() != before {
                        changed = true;
                    }
                }
                Node::Term { .. } => {}
            }
        }
        a.follow = follow;
        if !changed {
            break;
        }
    }

    // Reachability from the start rule.
    if let Some(s) = start {
        let mut seen = vec![false; bodies.len()];
        let mut stack = vec![s];
        let mut visited = vec![false; n];
        while let Some(id) = stack.pop() {
            if visited[id] {
                continue;
            }
            visited[id] = true;
            match &a.nodes[id] {
                Node::Seq(items) | Node::Alt(items) => stack.extend(items.iter().copied()),
                Node::Opt(b) | Node::Star(b) | Node::Plus(b) => stack.push(*b),
                Node::Rule(r) => {
                    seen[*r] = true;
                    stack.push(bodies[*r]);
                }
                Node::Term { .. } => {}
            }
        }
        for (r, name) in a.rule_names.clone().iter().enumerate() {
            if !seen[r] && bodies[r] != s {
                a.problems.push(Problem {
                    rule: name.clone(),
                    message: "not reachable from the start rule".into(),
                });
            }
        }
    }

    // Left recursion makes a predictive recognizer loop: report it.
    for (r, name) in a.rule_names.clone().iter().enumerate() {
        if left_recursive(&a, &bodies, r) {
            a.problems.push(Problem {
                rule: name.clone(),
                message: "left-recursive".into(),
            });
        }
    }

    let exceptions: BTreeSet<&str> = g.exceptions.iter().map(|e| e.rule.as_str()).collect();
    for e in &g.exceptions {
        if !a.rule_node.contains_key(&e.rule) {
            a.problems.push(Problem {
                rule: e.rule.clone(),
                message: "the ll2 exception names no syntactic rule".into(),
            });
        }
    }
    let first2 = First2::compute(&a, &bodies);
    for id in 0..n {
        decide(&mut a, &first2, id, &exceptions);
    }
    for e in &g.exceptions {
        if a.rule_node.contains_key(&e.rule) && !a.conflicts.iter().any(|c| c.rule == e.rule) {
            a.problems.push(Problem {
                rule: e.rule.clone(),
                message: "the ll2 exception covers no conflict: remove it".into(),
            });
        }
    }
    a
}

fn left_recursive(a: &Analysis, bodies: &[NodeId], r: usize) -> bool {
    // Rules reachable at the left edge of rule r's body, without consuming a token.
    let mut seen = BTreeSet::new();
    let mut stack = vec![bodies[r]];
    let mut visited = BTreeSet::new();
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        match &a.nodes[id] {
            Node::Seq(items) => {
                for &i in items {
                    stack.push(i);
                    if !a.nullable[i] {
                        break;
                    }
                }
            }
            Node::Alt(items) => stack.extend(items.iter().copied()),
            Node::Opt(b) | Node::Star(b) | Node::Plus(b) => stack.push(*b),
            Node::Rule(q) => {
                if *q == r {
                    return true;
                }
                if seen.insert(*q) {
                    stack.push(bodies[*q]);
                }
            }
            Node::Term { .. } => {}
        }
    }
    false
}

/// Two-token prefixes. In a predict set, `(t, NONE)` means "`t`, then any token".
pub const NONE: TermId = TermId::MAX;

/// Whether two two-token predict sets share a window, with `NONE` as a wildcard.
pub fn pairs_overlap(p: &BTreeSet<(TermId, TermId)>, q: &BTreeSet<(TermId, TermId)>) -> bool {
    p.iter().any(|&(x, y)| {
        q.range((x, 0)..=(x, NONE))
            .any(|&(_, z)| y == NONE || z == NONE || y == z)
    })
}

struct First2 {
    /// For each node: the set of prefixes of length 1 or 2 of its derivations (empty derivations are tracked by
    /// `nullable`).
    sets: Vec<BTreeSet<(TermId, TermId)>>,
}

fn concat2(
    a: &BTreeSet<(TermId, TermId)>,
    a_nullable: bool,
    b: &BTreeSet<(TermId, TermId)>,
) -> BTreeSet<(TermId, TermId)> {
    let mut out = BTreeSet::new();
    for &(x, y) in a {
        if y != NONE {
            out.insert((x, y));
        } else {
            for &(z, _) in b {
                out.insert((x, z));
            }
            if b.is_empty() {
                out.insert((x, NONE));
            }
        }
    }
    if a_nullable {
        out.extend(b.iter().copied());
    }
    out
}

impl First2 {
    fn compute(a: &Analysis, bodies: &[NodeId]) -> First2 {
        let n = a.nodes.len();
        let mut sets: Vec<BTreeSet<(TermId, TermId)>> = vec![BTreeSet::new(); n];
        loop {
            let mut changed = false;
            for id in 0..n {
                let s = match &a.nodes[id] {
                    Node::Term { term, .. } => BTreeSet::from([(*term, NONE)]),
                    Node::Rule(r) => sets[bodies[*r]].clone(),
                    Node::Alt(items) => items
                        .iter()
                        .flat_map(|&i| sets[i].iter().copied())
                        .collect(),
                    Node::Opt(b) => sets[*b].clone(),
                    Node::Seq(items) => {
                        let mut acc: BTreeSet<(TermId, TermId)> = BTreeSet::new();
                        let mut acc_nullable = true;
                        for &i in items {
                            acc = concat2(&acc, acc_nullable, &sets[i]);
                            acc_nullable = acc_nullable && a.nullable[i];
                        }
                        acc
                    }
                    Node::Star(b) | Node::Plus(b) => {
                        // body, or body body: two tokens never need more than two copies.
                        let once = sets[*b].clone();
                        let mut twice = concat2(&once, a.nullable[*b], &once);
                        twice.extend(once);
                        twice
                    }
                };
                if s.len() != sets[id].len() {
                    sets[id] = s;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        First2 { sets }
    }

    /// The two-token predict set of node `id` followed by its context FOLLOW (one token).
    fn predict(
        &self,
        a: &Analysis,
        id: NodeId,
        follow: &BTreeSet<TermId>,
    ) -> BTreeSet<(TermId, TermId)> {
        let mut out = BTreeSet::new();
        for &(x, y) in &self.sets[id] {
            if y != NONE {
                out.insert((x, y));
            } else {
                for &f in follow {
                    out.insert((x, f));
                }
            }
        }
        if a.nullable[id] {
            for &f in follow {
                out.insert((f, NONE));
            }
        }
        out
    }
}

fn predict1(a: &Analysis, id: NodeId, follow: &BTreeSet<TermId>) -> BTreeSet<TermId> {
    let mut p = a.first[id].clone();
    if a.nullable[id] {
        p.extend(follow.iter().copied());
    }
    p
}

fn names(a: &Analysis, set: &BTreeSet<TermId>) -> Vec<String> {
    set.iter().map(|&t| a.term(t).to_string()).collect()
}

fn decide(a: &mut Analysis, f2: &First2, id: NodeId, exceptions: &BTreeSet<&str>) {
    let rule = a.rule_names[a.node_rule[id]].clone();
    let follow = a.follow[id].clone();
    match a.nodes[id].clone() {
        Node::Alt(items) => {
            let predicts: Vec<BTreeSet<TermId>> =
                items.iter().map(|&i| predict1(a, i, &follow)).collect();
            let mut clash = BTreeSet::new();
            let mut branches = BTreeSet::new();
            for i in 0..items.len() {
                for j in i + 1..items.len() {
                    let both: BTreeSet<TermId> =
                        predicts[i].intersection(&predicts[j]).copied().collect();
                    if !both.is_empty() {
                        clash.extend(both);
                        branches.insert(i + 1);
                        branches.insert(j + 1);
                    }
                }
            }
            if clash.is_empty() {
                a.decisions.insert(id, Decision::Ll1(predicts));
                return;
            }
            let p2: Vec<BTreeSet<(TermId, TermId)>> =
                items.iter().map(|&i| f2.predict(a, i, &follow)).collect();
            let mut resolves = true;
            for i in 0..items.len() {
                for j in i + 1..items.len() {
                    if pairs_overlap(&p2[i], &p2[j]) {
                        resolves = false;
                    }
                }
            }
            a.conflicts.push(Conflict {
                rule: rule.clone(),
                kind: "alternatives",
                tokens: names(a, &clash),
                branches: branches.into_iter().collect(),
                ll2_resolves: resolves,
            });
            a.decisions.insert(id, Decision::Ll2(p2));
        }
        Node::Opt(b) | Node::Star(b) | Node::Plus(b) => {
            // For `Plus`, the decision is whether to repeat after the first copy: body vs what follows the node.
            let enter = a.first[b].clone();
            let leave = follow.clone();
            let clash: BTreeSet<TermId> = enter.intersection(&leave).copied().collect();
            let kind = if matches!(a.nodes[id], Node::Opt(_)) {
                "optional"
            } else {
                "repetition"
            };
            if a.nullable[b] {
                a.problems.push(Problem {
                    rule: rule.clone(),
                    message: format!("the body of an {kind} part can match nothing"),
                });
            }
            if clash.is_empty() {
                a.decisions.insert(id, Decision::Ll1(vec![enter, leave]));
                return;
            }
            a.conflicts.push(Conflict {
                rule: rule.clone(),
                kind,
                tokens: names(a, &clash),
                branches: Vec::new(),
                // Deciding whether to enter an optional or repeated part with two tokens needs the two-token
                // FOLLOW of the part, which the analysis doesn't compute: such conflicts are never allowed, and the
                // grammar must be factored instead. Exceptions cover alternatives only.
                ll2_resolves: false,
            });
            a.decisions.insert(id, Decision::Ll1(vec![enter, leave]));
        }
        _ => return,
    }
    if let Some(c) = a.conflicts.last() {
        let allowed = exceptions.contains(rule.as_str());
        if !allowed {
            a.problems.push(Problem {
                rule: rule.clone(),
                message: format!("LL(1) conflict not covered by an ll2 exception: {c}"),
            });
        } else if !c.ll2_resolves {
            a.problems.push(Problem {
                rule: rule.clone(),
                message: format!("two tokens of lookahead don't decide: {c}"),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ebnf::parse;

    fn problems(src: &str) -> Vec<String> {
        let g = parse(src).unwrap();
        analyse(&g).problems.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn an_ll1_grammar_has_no_problems() {
        let p = problems(
            "/*@ start Top */ Top ::= 'SELECT' List ('FROM' IDENTIFIER)? \n List ::= Item (',' Item)* \n Item ::= IDENTIFIER | '*' \n IDENTIFIER ::= [a-z]+",
        );
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn a_first_first_conflict_is_reported_with_its_branches() {
        let g = parse("/*@ start Top */ Top ::= 'a' 'b' | 'a' 'c'").unwrap();
        let a = analyse(&g);
        assert_eq!(a.conflicts.len(), 1);
        assert_eq!(a.conflicts[0].branches, vec![1, 2]);
        assert!(a.conflicts[0].ll2_resolves);
        assert!(a.problems[0].message.contains("not covered"));
    }

    #[test]
    fn an_exception_allows_a_conflict_two_tokens_decide() {
        let p = problems("/*@ start Top */ /*@ ll2 Top: test */ Top ::= 'a' 'b' | 'a' 'c'");
        assert!(p.is_empty(), "{p:?}");
    }

    #[test]
    fn an_exception_cannot_hide_a_conflict_two_tokens_cannot_decide() {
        let p = problems("/*@ start Top */ /*@ ll2 Top: test */ Top ::= 'a' 'b' 'c' | 'a' 'b' 'd'");
        assert!(p.iter().any(|m| m.contains("don't decide")), "{p:?}");
    }

    #[test]
    fn a_stale_exception_is_an_error() {
        let p = problems("/*@ start Top */ /*@ ll2 Top: test */ Top ::= 'a' | 'b'");
        assert!(p.iter().any(|m| m.contains("covers no conflict")), "{p:?}");
    }

    #[test]
    fn a_nullable_branch_is_a_wildcard_in_two_token_checks() {
        // Branch 2 can be `a` followed by the `b` after the group: two tokens see `a b` both ways.
        let p = problems(
            "/*@ start Top */ /*@ ll2 Top: test */ Top ::= ('a' 'b' | Maybe) 'b' \n Maybe ::= 'a'?",
        );
        assert!(p.iter().any(|m| m.contains("don't decide")), "{p:?}");
    }

    #[test]
    fn a_first_follow_conflict_is_reported() {
        let p = problems("/*@ start Top */ Top ::= Maybe 'x' \n Maybe ::= 'x'?");
        assert!(p.iter().any(|m| m.contains("optional conflict")), "{p:?}");
    }

    #[test]
    fn undefined_unreachable_and_left_recursive_rules_are_reported() {
        let p = problems(
            "/*@ start Top */ Top ::= Missing | Left \n Left ::= Left 'x' | 'y' \n Lonely ::= 'z'",
        );
        let all = p.join("\n");
        assert!(all.contains("Missing is not defined"), "{all}");
        assert!(all.contains("Lonely: not reachable"), "{all}");
        assert!(all.contains("Left: left-recursive"), "{all}");
    }

    #[test]
    fn keywords_and_punctuation_are_collected() {
        let g = parse("/*@ start Top */ Top ::= 'select' '|>' 'From'").unwrap();
        let a = analyse(&g);
        assert_eq!(
            a.keywords().into_iter().collect::<Vec<_>>(),
            vec!["FROM", "SELECT"]
        );
        assert_eq!(a.punctuation().into_iter().collect::<Vec<_>>(), vec!["|>"]);
    }
}
