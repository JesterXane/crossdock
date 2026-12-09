//! `crossdb-crossql-corpus`: checks the CrossQL grammar and corpus. The `why-*` subcommands explain conflicts while
//! the grammar is edited.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use crossdb_crossql_corpus::lex::{Lexer, Props};
use crossdb_crossql_corpus::{
    analysis, catalogue, check, corpus, ebnf, errors_path, grammar_path, keywords, render,
    wiki_dir, workspace_root,
};

fn read_catalogue(problems: &mut Vec<String>) -> Option<catalogue::Catalogue> {
    let path = errors_path();
    match std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|t| catalogue::read(&t))
    {
        Ok(c) => Some(c),
        Err(e) => {
            problems.push(format!("{}: {e}", path.display()));
            None
        }
    }
}

fn finish(problems: &[String], summary: impl FnOnce() -> String) -> ExitCode {
    for p in problems {
        eprintln!("{p}");
    }
    if problems.is_empty() {
        println!("{}", summary());
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Writes the generated regions of the wiki page, or with `check`, fails if the page differs from them.
fn render_grammar(check: bool) -> ExitCode {
    let page_path = wiki_dir().join("CrossDB-CrossQL-Reference.md");
    let result = (|| -> Result<(String, String), String> {
        let source = std::fs::read_to_string(grammar_path())
            .map_err(|e| format!("{}: {e}", grammar_path().display()))?;
        let g = ebnf::parse(&source).map_err(|e| format!("{}: {e}", grammar_path().display()))?;
        let errors = std::fs::read_to_string(errors_path())
            .map_err(|e| format!("{}: {e}", errors_path().display()))?;
        let c =
            catalogue::read(&errors).map_err(|e| format!("{}: {e}", errors_path().display()))?;
        let page = std::fs::read_to_string(&page_path)
            .map_err(|e| format!("{}: {e}", page_path.display()))?;
        let regions = render::regions(&source, &g, &c)?;
        let out =
            render::apply(&page, &regions).map_err(|e| format!("{}: {e}", page_path.display()))?;
        Ok((page, out))
    })();
    match result {
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
        Ok((page, out)) if check => {
            if page == out {
                println!("{} is up to date", page_path.display());
                ExitCode::SUCCESS
            } else {
                eprintln!(
                    "{} differs from the grammar files: run render-grammar",
                    page_path.display()
                );
                ExitCode::FAILURE
            }
        }
        Ok((_, out)) => match std::fs::write(&page_path, out) {
            Ok(()) => {
                println!("wrote {}", page_path.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{}: {e}", page_path.display());
                ExitCode::FAILURE
            }
        },
    }
}

/// The grammar's own checks (LL(1) with its exceptions, reserved words), then every corpus query through the
/// lexer and the recognizer.
fn check_grammar() -> ExitCode {
    let path = grammar_path();
    let g = match std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|s| ebnf::parse(&s).map_err(|e| e.to_string()))
    {
        Ok(g) => g,
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let a = analysis::analyse(&g);
    let mut problems: Vec<String> = a.problems.iter().map(ToString::to_string).collect();
    if !problems.is_empty() {
        return finish(&problems, String::new);
    }
    problems.extend(keywords::check(&g).iter().map(ToString::to_string));
    let lexer = match Lexer::new(&g, &a, Props::pinned()) {
        Ok(l) => l,
        Err(e) => {
            problems.push(format!("{}: {e}", path.display()));
            return finish(&problems, String::new);
        }
    };
    let catalogue = read_catalogue(&mut problems).unwrap_or_default();
    let files = check::load(&workspace_root().join(check::GOLDEN), &mut problems);
    let run = check::against_grammar(&files, &lexer, &a, &catalogue, &mut problems);
    let words = keywords::keywords(&g);
    let free = keywords::non_reserved(&g);
    finish(&problems, || {
        format!(
            "{} rules, {} conflicts covered by exceptions; {} keywords ({} reserved); {} corpus queries accepted or rejected as expected, {} T-SQL cases wait for DB 50",
            g.rules.len(),
            a.conflicts.len(),
            words.len(),
            words.len() - free.len(),
            run.checked,
            run.skipped
        )
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check-grammar") => check_grammar(),
        Some("check-corpus") => {
            let mut problems = Vec::new();
            let catalogue = read_catalogue(&mut problems);
            let files = check::load(&workspace_root().join(check::GOLDEN), &mut problems);
            if let Some(c) = &catalogue {
                check::structure(&files, &wiki_dir(), c, &mut problems);
            }
            finish(&problems, || {
                let cases: usize = files
                    .iter()
                    .flat_map(|f| &f.file.items)
                    .filter(|i| matches!(i, corpus::Item::Case(_)))
                    .count();
                format!("{} files, {cases} cases", files.len())
            })
        }
        Some("render-grammar") if args.len() <= 2 => {
            let check = match args.get(1).map(String::as_str) {
                None => false,
                Some("--check") => true,
                Some(_) => return usage(),
            };
            render_grammar(check)
        }
        Some("keywords") => {
            // Computes the non-reserved words and prints the NonReservedWord rule for the grammar file.
            let path = grammar_path();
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
            let path = grammar_path();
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
            let path = grammar_path();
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
            let path = grammar_path();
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
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    const USAGE: &[&str] = &[
        "usage: crossdb-crossql-corpus <command>",
        "",
        "  check-corpus            check the corpus files: names, ids, references, spec anchors, error codes",
        "  check-grammar           check the grammar (LL(1), reserved words) and run the corpus through it",
        "  render-grammar [--check]  write the generated regions of CrossDB-CrossQL-Reference (or check them)",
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
