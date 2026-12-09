//! `crossdb-crossql-corpus`: checks the CrossQL grammar and corpus. The `why-*` subcommands explain conflicts while
//! the grammar is edited.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use crossdb_crossql_corpus::{analysis, ebnf, keywords, workspace_root};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check-grammar") => {
            let path = workspace_root().join("crates/crossdb-crossql/grammar/crossql-1.ebnf");
            let src = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("{}: {e}", path.display());
                    return ExitCode::FAILURE;
                }
            };
            let g = match ebnf::parse(&src) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("{}: {e}", path.display());
                    return ExitCode::FAILURE;
                }
            };
            let mut a = analysis::analyse(&g);
            if a.problems.is_empty() {
                a.problems.extend(keywords::check(&g));
            }
            for p in &a.problems {
                eprintln!("{p}");
            }
            if a.problems.is_empty() {
                println!(
                    "{} rules, {} conflicts covered by exceptions",
                    g.rules.len(),
                    a.conflicts.len()
                );
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Some("keywords") => {
            // Computes the non-reserved words and prints the NonReservedWord rule for the grammar file.
            let path = workspace_root().join("crates/crossdb-crossql/grammar/crossql-1.ebnf");
            let src = std::fs::read_to_string(&path).unwrap_or_default();
            let Ok(g) = ebnf::parse(&src) else {
                eprintln!("grammar does not parse");
                return ExitCode::FAILURE;
            };
            match keywords::compute(&g) {
                Ok(words) => {
                    let all = keywords::keywords(&g);
                    println!("{}", keywords::render(&words, 118));
                    eprintln!(
                        "{} keywords: {} reserved, {} non-reserved",
                        all.len(),
                        all.len() - words.len(),
                        words.len()
                    );
                    ExitCode::SUCCESS
                }
                Err(problems) => {
                    for p in problems {
                        eprintln!("{p}");
                    }
                    ExitCode::FAILURE
                }
            }
        }
        Some("why-reserved") if args.len() >= 2 => {
            // Development aid: the conflicts that keep words reserved.
            let path = workspace_root().join("crates/crossdb-crossql/grammar/crossql-1.ebnf");
            let src = std::fs::read_to_string(&path).unwrap_or_default();
            let Ok(g) = ebnf::parse(&src) else {
                eprintln!("grammar does not parse");
                return ExitCode::FAILURE;
            };
            for w in &args[1..] {
                for p in keywords::why_reserved(&g, w) {
                    println!("{w}: {p}");
                }
            }
            ExitCode::SUCCESS
        }
        Some("why-conflict") if args.len() == 2 => {
            // Development aid: the token sequences that still predict more than one branch.
            let path = workspace_root().join("crates/crossdb-crossql/grammar/crossql-1.ebnf");
            let src = std::fs::read_to_string(&path).unwrap_or_default();
            let Ok(g) = ebnf::parse(&src) else {
                eprintln!("grammar does not parse");
                return ExitCode::FAILURE;
            };
            let a = analysis::analyse(&g);
            for (id, d) in &a.decisions {
                if a.rule_names[a.node_rule[*id]] != args[1] {
                    continue;
                }
                if let analysis::Decision::Llk(p) = d {
                    for (i, s) in p.iter().enumerate() {
                        for seq in s {
                            let others: Vec<usize> = (0..p.len())
                                .filter(|&j| j != i && p[j].contains(seq))
                                .collect();
                            if !others.is_empty() && others[0] > i {
                                let words: Vec<String> =
                                    seq.iter().map(|&t| a.term(t).to_string()).collect();
                                println!(
                                    "node {id}: branches {} and {others:?}: {}",
                                    i,
                                    words.join(" ")
                                );
                            }
                        }
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Some("why-follow") if args.len() == 3 => {
            // Development aid: where does a token enter a rule's FOLLOW set?
            let path = workspace_root().join("crates/crossdb-crossql/grammar/crossql-1.ebnf");
            let src = std::fs::read_to_string(&path).unwrap_or_default();
            let Ok(g) = ebnf::parse(&src) else {
                eprintln!("grammar does not parse");
                return ExitCode::FAILURE;
            };
            let a = analysis::analyse(&g);
            let rule = &args[1];
            let want = &args[2];
            if !a.rule_names.iter().any(|n| n == rule) {
                eprintln!("no rule {rule}");
                return ExitCode::FAILURE;
            }
            let has = |id: usize| {
                a.follow[id]
                    .iter()
                    .any(|&t| a.term(t).to_string().trim_matches('\'') == want.as_str())
            };
            // Walk up through the rules that pass the token down, and print the references where it starts.
            let mut seen = std::collections::BTreeSet::new();
            let mut todo = vec![(rule.clone(), String::new())];
            while let Some((name, chain)) = todo.pop() {
                if !seen.insert(name.clone()) {
                    continue;
                }
                let r = a.rule_names.iter().position(|n| *n == name).unwrap_or(0);
                for (id, node) in a.nodes.iter().enumerate() {
                    if let analysis::Node::Rule(q) = node
                        && *q == r
                        && has(id)
                    {
                        let parent = a.rule_names[a.node_rule[id]].clone();
                        let path = format!("{chain} <- {name}");
                        if has(a.rule_node[&parent]) {
                            todo.push((parent, path));
                        } else {
                            println!("{parent} (node {id}){path}");
                        }
                    }
                }
            }
            ExitCode::SUCCESS
        }
        _ => {
            const USAGE: &[&str] = &[
                "usage: crossdb-crossql-corpus <command>",
                "",
                "  check-grammar           check the grammar: LL(1) with its exceptions, and the reserved words",
                "  keywords                compute the NonReservedWord rule",
                "  why-conflict RULE       the token sequences that still predict more than one branch",
                "  why-follow RULE TOKEN   where TOKEN enters RULE's FOLLOW set",
                "  why-reserved WORD...    the conflicts that keep words reserved",
            ];
            for line in USAGE {
                eprintln!("{line}");
            }
            ExitCode::from(2)
        }
    }
}
