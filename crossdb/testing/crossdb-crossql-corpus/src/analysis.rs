//! LL(1) analysis of the syntactic part of a grammar (wiki: CrossDB-CrossQL-Reference, "LL(1) and its exceptions").
//!
//! The syntactic rules are compiled into an arena of nodes. For every node the analysis computes whether it can
//! match nothing (nullable), the tokens it can start with (FIRST), and the tokens that can follow it in its context
//! (FOLLOW). A choice point is deterministic with one token of lookahead when the tokens that predict each branch
//! are disjoint. Every choice point that isn't is a **conflict**. A conflict is allowed only inside a rule named by an
//! `/*@ llK Rule: reason */` exception (K is 2 or more), and only if K tokens of lookahead decide it. An exception
//! that covers no conflict, or that asks for more tokens than its conflicts need, is an error too, so the list never
//! goes stale.
//!
//! K-token lookahead is computed on demand, only for the token prefixes two branches share: a walk over grammar
//! positions with a stack of the rules it entered, so a branch's own derivations are exact. Past the end of the
//! decision's rule, the walk continues after every reference to the rule: the global FOLLOW of strong LL(K),
//! FIRST_K(branch FOLLOW_K(rule)).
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
    /// Whether the lookahead the rule is allowed (two tokens when it has no exception) decides it.
    pub resolved: bool,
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
    /// Several tokens of lookahead, inside an exception rule: for each branch, the token sequences that predict it.
    /// A branch is taken when the next tokens start with one of its sequences.
    Llk(Vec<BTreeSet<Vec<TermId>>>),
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
    pub node_rule: Vec<usize>,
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
    /// For the alternation a `-` compiles to: the syntactic rules its sides refer to (for reachability).
    diff_refs: BTreeMap<NodeId, Vec<usize>>,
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
        let mut refs = Vec::new();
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
            // `A - B` over single tokens: the tokens A can be that B can't, as an alternation.
            Expr::Diff(x, y) => {
                let mut seen = BTreeSet::new();
                match (
                    single_tokens(self.g, x, &mut seen),
                    single_tokens(self.g, y, &mut BTreeSet::new()),
                ) {
                    (Some(left), Some(right)) => {
                        refs = rule_refs(x)
                            .into_iter()
                            .chain(rule_refs(y))
                            .filter_map(|n| self.rule_index.get(n.as_str()).copied())
                            .collect();
                        let ids: Vec<NodeId> = left
                            .difference(&right)
                            .cloned()
                            .map(|t| {
                                let term = self.a.intern(t);
                                self.a.nodes.push(Node::Term { term, touch: false });
                                self.a.node_rule.push(rule);
                                self.a.nodes.len() - 1
                            })
                            .collect();
                        Node::Alt(ids)
                    }
                    _ => {
                        self.a.problems.push(Problem {
                            rule: self.a.rule_names[rule].clone(),
                            message:
                                "both sides of '-' in a syntactic rule must match exactly one token"
                                    .into(),
                        });
                        Node::Seq(Vec::new())
                    }
                }
            }
            Expr::Class(_) => {
                self.a.problems.push(Problem {
                    rule: self.a.rule_names[rule].clone(),
                    message: "character classes belong in lexical rules".into(),
                });
                Node::Seq(Vec::new())
            }
        };
        self.a.nodes.push(node);
        self.a.node_rule.push(rule);
        let id = self.a.nodes.len() - 1;
        if !refs.is_empty() {
            self.a.diff_refs.insert(id, refs);
        }
        id
    }
}

/// The rules `e` refers to directly.
fn rule_refs(e: &Expr) -> Vec<String> {
    match e {
        Expr::Ref { name, .. } if !is_lexical_name(name) => vec![name.clone()],
        Expr::Seq(items) | Expr::Alt(items) => items.iter().flat_map(rule_refs).collect(),
        Expr::Opt(b) | Expr::Star(b) | Expr::Plus(b) => rule_refs(b),
        Expr::Diff(x, y) => rule_refs(x).into_iter().chain(rule_refs(y)).collect(),
        _ => Vec::new(),
    }
}

/// The tokens `e` can match, if every match of `e` is exactly one token.
fn single_tokens(g: &Grammar, e: &Expr, seen: &mut BTreeSet<String>) -> Option<BTreeSet<Term>> {
    match e {
        Expr::Lit { text, .. } => Some(BTreeSet::from([literal_term(text)])),
        Expr::Ref { name, .. } if is_lexical_name(name) => {
            Some(BTreeSet::from([Term::Token(name.clone())]))
        }
        Expr::Ref { name, .. } => {
            // A rule that refers back to itself can't be a single token.
            if !seen.insert(name.clone()) {
                return None;
            }
            let r = g.rule(name)?;
            let out = single_tokens(g, &r.expr, seen);
            seen.remove(name);
            out
        }
        Expr::Alt(items) => {
            let mut out = BTreeSet::new();
            for i in items {
                out.extend(single_tokens(g, i, seen)?);
            }
            Some(out)
        }
        Expr::Seq(items) if items.len() == 1 => single_tokens(g, &items[0], seen),
        _ => None,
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
            diff_refs: BTreeMap::new(),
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
            for &r in a.diff_refs.get(&id).into_iter().flatten() {
                seen[r] = true;
                stack.push(bodies[r]);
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

    let mut exceptions: BTreeMap<&str, usize> = BTreeMap::new();
    for e in &g.exceptions {
        if !a.rule_node.contains_key(&e.rule) {
            a.problems.push(Problem {
                rule: e.rule.clone(),
                message: format!("the ll{} exception names no syntactic rule", e.k),
            });
        }
        if exceptions.insert(e.rule.as_str(), e.k).is_some() {
            a.problems.push(Problem {
                rule: e.rule.clone(),
                message: "more than one exception for the rule".into(),
            });
        }
    }
    // The k-token walk enters rules without consuming tokens, so it needs a grammar without left recursion (already
    // reported above).
    let walk = if a.problems.iter().any(|p| p.message == "left-recursive") {
        None
    } else {
        Some(Walk::new(&a, &bodies, start))
    };
    let mut needed: BTreeMap<String, usize> = BTreeMap::new();
    for id in 0..n {
        decide(&mut a, &walk, id, &exceptions, &mut needed);
    }
    for e in &g.exceptions {
        if !a.rule_node.contains_key(&e.rule) {
            continue;
        }
        match needed.get(&e.rule) {
            None => a.problems.push(Problem {
                rule: e.rule.clone(),
                message: format!("the ll{} exception covers no conflict: remove it", e.k),
            }),
            Some(&k) if k < e.k => a.problems.push(Problem {
                rule: e.rule.clone(),
                message: format!(
                    "{k} tokens decide every conflict in the rule: make the exception ll{k}"
                ),
            }),
            Some(_) => {}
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

/// A place in the grammar during the lookahead walk: about to match a node, or just past one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pos {
    At(NodeId),
    After(NodeId),
}

/// The grammar as positions: each node's parent, and each rule's references, so the walk can continue past the end
/// of a node.
struct Walk {
    parent: Vec<Option<(NodeId, usize)>>,
    /// For a rule body node: its rule.
    body_rule: BTreeMap<NodeId, usize>,
    bodies: Vec<NodeId>,
    /// For each rule: the `Node::Rule` nodes that reference it.
    refs: Vec<Vec<NodeId>>,
    start: Option<NodeId>,
}

/// A walk state: a position and the rule references the walk entered to reach it (innermost last).
type State = (Pos, Vec<NodeId>);

/// What can come next from a set of states: each terminal with the states after it. The end of input has none.
type Steps = BTreeMap<TermId, BTreeSet<State>>;

impl Walk {
    fn new(a: &Analysis, bodies: &[NodeId], start: Option<NodeId>) -> Walk {
        let n = a.nodes.len();
        let mut parent = vec![None; n];
        let mut refs = vec![Vec::new(); bodies.len()];
        for (id, node) in a.nodes.iter().enumerate() {
            match node {
                Node::Seq(items) | Node::Alt(items) => {
                    for (i, &c) in items.iter().enumerate() {
                        parent[c] = Some((id, i));
                    }
                }
                Node::Opt(b) | Node::Star(b) | Node::Plus(b) => parent[*b] = Some((id, 0)),
                Node::Rule(r) => refs[*r].push(id),
                Node::Term { .. } => {}
            }
        }
        Walk {
            parent,
            body_rule: bodies.iter().enumerate().map(|(r, &b)| (b, r)).collect(),
            bodies: bodies.to_vec(),
            refs,
            start,
        }
    }

    /// Adds the terminals reachable from a state without consuming a token to `out`.
    fn close(&self, a: &Analysis, st: State, seen: &mut BTreeSet<State>, out: &mut Steps) {
        if !seen.insert(st.clone()) {
            return;
        }
        let (pos, stack) = st;
        match pos {
            Pos::At(id) => match &a.nodes[id] {
                Node::Term { term, .. } => {
                    out.entry(*term)
                        .or_default()
                        .insert((Pos::After(id), stack));
                }
                Node::Seq(items) => match items.first() {
                    Some(&f) => self.close(a, (Pos::At(f), stack), seen, out),
                    None => self.close(a, (Pos::After(id), stack), seen, out),
                },
                // An empty alternation matches nothing.
                Node::Alt(items) => {
                    for &c in items {
                        self.close(a, (Pos::At(c), stack.clone()), seen, out);
                    }
                }
                Node::Opt(b) | Node::Star(b) => {
                    self.close(a, (Pos::At(*b), stack.clone()), seen, out);
                    self.close(a, (Pos::After(id), stack), seen, out);
                }
                Node::Plus(b) => self.close(a, (Pos::At(*b), stack), seen, out),
                Node::Rule(r) => {
                    let mut inner = stack;
                    inner.push(id);
                    self.close(a, (Pos::At(self.bodies[*r]), inner), seen, out);
                }
            },
            Pos::After(id) => {
                if let Some(&r) = self.body_rule.get(&id) {
                    let mut outer = stack;
                    if let Some(site) = outer.pop() {
                        // Back to the reference the walk came through.
                        self.close(a, (Pos::After(site), outer), seen, out);
                        return;
                    }
                    // Past the rule the walk started in: anything that can follow the rule.
                    if self.start == Some(id) {
                        out.entry(a.eof).or_default();
                    }
                    for &site in &self.refs[r] {
                        self.close(a, (Pos::After(site), Vec::new()), seen, out);
                    }
                    return;
                }
                let Some((p, i)) = self.parent[id] else {
                    return;
                };
                match &a.nodes[p] {
                    Node::Seq(items) => match items.get(i + 1) {
                        Some(&next) => self.close(a, (Pos::At(next), stack), seen, out),
                        None => self.close(a, (Pos::After(p), stack), seen, out),
                    },
                    Node::Star(_) | Node::Plus(_) => {
                        self.close(a, (Pos::At(id), stack.clone()), seen, out);
                        self.close(a, (Pos::After(p), stack), seen, out);
                    }
                    _ => self.close(a, (Pos::After(p), stack), seen, out),
                }
            }
        }
    }

    fn steps(&self, a: &Analysis, from: &BTreeSet<State>) -> Steps {
        let mut out = Steps::new();
        let mut seen = BTreeSet::new();
        for st in from {
            self.close(a, st.clone(), &mut seen, &mut out);
        }
        out
    }

    /// Splits branches by up to `k` tokens. Returns, for each branch, the shortest token sequences that predict
    /// it, and the length of the longest shared prefix it needed (`k + 1` when `k` tokens don't decide).
    fn split(
        &self,
        a: &Analysis,
        branches: &[BTreeSet<State>],
        k: usize,
    ) -> (Vec<BTreeSet<Vec<TermId>>>, usize) {
        let mut seqs = vec![BTreeSet::new(); branches.len()];
        let mut need = 1;
        let start: Vec<(usize, BTreeSet<State>)> = branches.iter().cloned().enumerate().collect();
        self.split_at(a, &mut Vec::new(), start, k, &mut seqs, &mut need);
        (seqs, need)
    }

    fn split_at(
        &self,
        a: &Analysis,
        prefix: &mut Vec<TermId>,
        live: Vec<(usize, BTreeSet<State>)>,
        k: usize,
        seqs: &mut [BTreeSet<Vec<TermId>>],
        need: &mut usize,
    ) {
        let mut by_term: BTreeMap<TermId, Vec<(usize, BTreeSet<State>)>> = BTreeMap::new();
        for (b, from) in &live {
            for (t, after) in self.steps(a, from) {
                by_term.entry(t).or_default().push((*b, after));
            }
        }
        for (t, group) in by_term {
            prefix.push(t);
            let distinct: BTreeSet<usize> = group.iter().map(|(b, _)| *b).collect();
            if distinct.len() == 1 {
                *need = (*need).max(prefix.len());
                for (b, _) in &group {
                    seqs[*b].insert(prefix.clone());
                }
            } else if prefix.len() == k || t == a.eof {
                // Undecided within k tokens (or both end the input here).
                *need = k + 1;
                for (b, _) in &group {
                    seqs[*b].insert(prefix.clone());
                }
            } else {
                // Merge the positions of each branch before going one token deeper.
                let mut merged: BTreeMap<usize, BTreeSet<State>> = BTreeMap::new();
                for (b, after) in group {
                    merged.entry(b).or_default().extend(after);
                }
                self.split_at(a, prefix, merged.into_iter().collect(), k, seqs, need);
            }
            prefix.pop();
        }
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

fn decide(
    a: &mut Analysis,
    walk: &Option<Walk>,
    id: NodeId,
    exceptions: &BTreeMap<&str, usize>,
    needed: &mut BTreeMap<String, usize>,
) {
    let rule = a.rule_names[a.node_rule[id]].clone();
    let follow = a.follow[id].clone();
    // The branches as LL(1) predict sets and as starting positions for the k-token walk.
    let (kind, branches, starts): (&'static str, Vec<BTreeSet<TermId>>, Vec<BTreeSet<State>>) =
        match a.nodes[id].clone() {
            Node::Alt(items) => (
                "alternatives",
                items.iter().map(|&i| predict1(a, i, &follow)).collect(),
                items
                    .iter()
                    .map(|&i| BTreeSet::from([(Pos::At(i), Vec::new())]))
                    .collect(),
            ),
            Node::Opt(b) | Node::Star(b) | Node::Plus(b) => {
                if a.nullable[b] {
                    let kind = if matches!(a.nodes[id], Node::Opt(_)) {
                        "optional"
                    } else {
                        "repetition"
                    };
                    a.problems.push(Problem {
                        rule: rule.clone(),
                        message: format!("the body of an {kind} part can match nothing"),
                    });
                }
                (
                    if matches!(a.nodes[id], Node::Opt(_)) {
                        "optional"
                    } else {
                        "repetition"
                    },
                    // For `Plus`, the decision is whether to repeat after the first copy.
                    vec![a.first[b].clone(), follow.clone()],
                    vec![
                        BTreeSet::from([(Pos::At(b), Vec::new())]),
                        BTreeSet::from([(Pos::After(id), Vec::new())]),
                    ],
                )
            }
            _ => return,
        };
    let mut clash = BTreeSet::new();
    let mut involved = BTreeSet::new();
    for i in 0..branches.len() {
        for j in i + 1..branches.len() {
            let both: Vec<TermId> = branches[i].intersection(&branches[j]).copied().collect();
            if !both.is_empty() {
                clash.extend(both);
                involved.insert(i + 1);
                involved.insert(j + 1);
            }
        }
    }
    if clash.is_empty() {
        a.decisions.insert(id, Decision::Ll1(branches));
        return;
    }
    let allowed = exceptions.get(rule.as_str()).copied();
    let k = allowed.unwrap_or(2);
    let (seqs, need) = match walk {
        Some(w) => w.split(a, &starts, k),
        None => (vec![BTreeSet::new(); starts.len()], k + 1),
    };
    let resolved = need <= k;
    let c = Conflict {
        rule: rule.clone(),
        kind,
        tokens: names(a, &clash),
        branches: if kind == "alternatives" {
            involved.into_iter().collect()
        } else {
            Vec::new()
        },
        resolved,
    };
    match allowed {
        None => a.problems.push(Problem {
            rule: rule.clone(),
            message: format!("LL(1) conflict not covered by an exception: {c}"),
        }),
        Some(k) if !resolved => {
            a.problems.push(Problem {
                rule: rule.clone(),
                message: format!("{k} tokens of lookahead don't decide: {c}"),
            });
            needed.insert(rule.clone(), usize::MAX);
        }
        Some(_) => {
            let n = needed.entry(rule.clone()).or_insert(0);
            *n = (*n).max(need);
        }
    }
    a.conflicts.push(c);
    a.decisions.insert(id, Decision::Llk(seqs));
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
        assert!(a.conflicts[0].resolved);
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
    fn two_tokens_can_decide_an_optional_part() {
        // `WITH TIME ZONE` vs a following `WITH ORDINALITY`.
        let src = "/*@ start Top */ /*@ ll2 Ty: WITH TIME vs WITH ORDINALITY */ \
                   Top ::= 'FOR' Ty ('WITH' 'ORDINALITY')? \n Ty ::= 'TIME' ('WITH' 'TIME' 'ZONE')?";
        let p = problems(src);
        assert!(p.is_empty(), "{p:?}");
        let undecidable = "/*@ start Top */ /*@ ll2 Ty: x */ \
                   Top ::= 'FOR' Ty ('WITH' 'TIME')? \n Ty ::= 'TIME' ('WITH' 'TIME' 'ZONE')?";
        let p = problems(undecidable);
        assert!(p.iter().any(|m| m.contains("don't decide")), "{p:?}");
    }

    #[test]
    fn three_tokens_decide_where_two_cannot() {
        let src =
            "/*@ start Top */ /*@ ll3 Top: a b c vs a b d */ Top ::= 'a' 'b' 'c' | 'a' 'b' 'd'";
        let p = problems(src);
        assert!(p.is_empty(), "{p:?}");
        let too_many = "/*@ start Top */ /*@ ll3 Top: x */ Top ::= 'a' 'b' | 'a' 'c'";
        let p = problems(too_many);
        assert!(
            p.iter().any(|m| m.contains("make the exception ll2")),
            "{p:?}"
        );
    }

    #[test]
    fn a_difference_removes_tokens_from_a_single_token_rule() {
        let base = "/*@ start Top */ /*@ tokens ID */ Top ::= 'DROP' ('TYPE' ID | Name) 
                     Name ::= ID | Word 
 Word ::= 'TYPE' | 'KEY' 
 ID ::= [a-z]+";
        assert!(
            problems(base).iter().any(|m| m.contains("TYPE")),
            "{:?}",
            problems(base)
        );
        let fixed = base.replace("| Name)", "| Name - 'TYPE')");
        assert!(problems(&fixed).is_empty(), "{:?}", problems(&fixed));
        let bad = base.replace("| Name)", "| Top - 'TYPE')");
        assert!(
            problems(&bad)
                .iter()
                .any(|m| m.contains("exactly one token")),
            "{:?}",
            problems(&bad)
        );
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
