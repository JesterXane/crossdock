//! `crossdb-crossql-corpus`: checks the CrossQL grammar and corpus. The `why-*` subcommands explain conflicts while
//! the grammar is edited.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use crossdb_crossql_corpus::{
    analysis, catalogue, check, ebnf, errors_path, functions, functions_path, functions_table_path,
    gates, grammar_path, keywords, wiki_dir, workspace_root,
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

fn read(path: &std::path::Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes the generated regions of the wiki page, or with `check`, fails if the page differs from them.
fn render_grammar(check: bool) -> ExitCode {
    let page_path = wiki_dir().join("CrossDB-CrossQL-Reference.md");
    let result = (|| -> Result<(String, String), String> {
        let page = read(&page_path)?;
        let out = gates::page(
            &read(&grammar_path())?,
            &read(&errors_path())?,
            &read(&functions_path())?,
            &page,
        )?;
        Ok((page, out))
    })();
    match result {
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
        Ok((page, out)) if check => match gates::first_difference(&page, &out) {
            None => {
                println!("{} is up to date", page_path.display());
                ExitCode::SUCCESS
            }
            Some((line, _, _)) => {
                eprintln!(
                    "{} differs from the grammar files from line {line}: run render-grammar",
                    page_path.display()
                );
                ExitCode::FAILURE
            }
        },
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
    let mut problems = Vec::new();
    let source = match read(&grammar_path()) {
        Ok(s) => s,
        Err(e) => return finish(&[e], String::new),
    };
    let catalogue = read_catalogue(&mut problems).unwrap_or_default();
    let files = check::load(&workspace_root().join(check::GOLDEN), &mut problems);
    match gates::grammar(&source, &catalogue, &files) {
        Ok(report) => finish(&problems, || report.summary()),
        Err(p) => {
            problems.extend(p);
            finish(&problems, String::new)
        }
    }
}

/// Writes the binder's overload table from the function list, or with `check`, fails if it differs.
fn gen_functions(check: bool) -> ExitCode {
    let text = match read(&functions_path()) {
        Ok(t) => t,
        Err(e) => return finish(&[e], String::new),
    };
    let overloads = match functions::read(&text) {
        Ok(o) => o,
        Err(p) => return finish(&p, String::new),
    };
    let out = functions::rust(&overloads);
    let path = functions_table_path();
    if check {
        // A Windows checkout may have CRLF line endings; the generated text always has LF (as crossdb-errgen).
        let now = std::fs::read_to_string(&path)
            .map(|s| s.replace("\r\n", "\n"))
            .unwrap_or_default();
        if now == out {
            finish(&[], || {
                format!(
                    "{} is up to date ({} overloads)",
                    path.display(),
                    overloads.len()
                )
            })
        } else {
            finish(
                &[format!(
                    "{} differs from functions-1.txt: run gen-functions",
                    path.display()
                )],
                String::new,
            )
        }
    } else {
        match std::fs::write(&path, out) {
            Ok(()) => finish(&[], || format!("wrote {}", path.display())),
            Err(e) => finish(&[format!("{}: {e}", path.display())], String::new),
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check-grammar") => check_grammar(),
        Some("check-parser") => {
            let mut problems = Vec::new();
            let catalogue = read_catalogue(&mut problems).unwrap_or_default();
            let files = check::load(&workspace_root().join(check::GOLDEN), &mut problems);
            match gates::parser(&catalogue, &files) {
                Ok(run) => finish(&problems, || gates::parser_summary(&run)),
                Err(p) => {
                    problems.extend(p);
                    finish(&problems, String::new)
                }
            }
        }
        Some("check-corpus") => {
            let mut problems = Vec::new();
            let catalogue = read_catalogue(&mut problems);
            let files = check::load(&workspace_root().join(check::GOLDEN), &mut problems);
            let files_v2 = check::load(&workspace_root().join(check::GOLDEN_V2), &mut problems);
            if let Some(c) = &catalogue {
                if let Err(p) = gates::corpus(&files, &wiki_dir(), c) {
                    problems.extend(p);
                }
                if let Err(p) = gates::corpus_v2(&files_v2, &wiki_dir(), c) {
                    problems.extend(p);
                }
            }
            finish(&problems, || {
                format!(
                    "{} files, {} cases; version 2: {} files, {} cases",
                    files.len(),
                    gates::cases(&files),
                    files_v2.len(),
                    gates::cases(&files_v2)
                )
            })
        }
        Some("gen-functions") if args.len() <= 2 => {
            let check = match args.get(1).map(String::as_str) {
                None => false,
                Some("--check") => true,
                Some(_) => return usage(),
            };
            gen_functions(check)
        }
        Some("check-binder") => {
            let mut problems = Vec::new();
            let catalogue = read_catalogue(&mut problems).unwrap_or_default();
            let files = check::load(&workspace_root().join(check::GOLDEN), &mut problems);
            match gates::binder(&catalogue, &files) {
                Ok(run) => finish(&problems, || gates::binder_summary(&run)),
                Err(p) => {
                    problems.extend(p);
                    finish(&problems, String::new)
                }
            }
        }
        Some("check-lower") => {
            let mut problems = Vec::new();
            let catalogue = read_catalogue(&mut problems).unwrap_or_default();
            let files = check::load(&workspace_root().join(check::GOLDEN), &mut problems);
            match gates::lower(&catalogue, &files) {
                Ok(run) => finish(&problems, || gates::lower_summary(&run)),
                Err(p) => {
                    problems.extend(p);
                    finish(&problems, String::new)
                }
            }
        }
        Some("check-results") => {
            let mut problems = Vec::new();
            let files = check::load(&workspace_root().join(check::GOLDEN), &mut problems);
            let scratch =
                std::env::temp_dir().join(format!("crossql-results-{}", std::process::id()));
            let run = crossdb_crossql_corpus::run::against_results(&files, &scratch, &mut problems);
            let _ = std::fs::remove_dir_all(&scratch);
            finish(&problems, || {
                format!(
                    "{} corpus cases ran through the C ABI with the expected outcome; {} equivalence pairs returned the same result",
                    run.matched, run.pairs
                )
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
        "  check-parser            run the corpus through the CrossQL parser (crossdb-crossql): codes and spans",
        "  check-binder            run the corpus through the binder (crossdb-bind): codes, spans and result columns",
        "  check-lower             run the bound corpus through lowering (crossdb-lower): canonical IR or the lower code",
        "  check-results           run every case through the C ABI (crossdb-ffi) and compare its outcome",
        "  gen-functions [--check] write crossdb-bind's overload table from functions-1.txt (or check it)",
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
