//! The withdrawn list of version 1's golden corpus (DB 46b, JAM-1057; wiki CrossDB-CrossQL-Corpus-Format,
//! "Withdrawn cases"). CrossQL's redesign (decisions 24 and 25) removed the syntax most version 1 cases were written
//! in. Committed corpus files are frozen, so a withdrawn case stays in its file and is left out when the directory is
//! loaded. Its replacement is the case with the same id in a later file of the same family (decision 25ap), or, where
//! the case's behaviour no longer exists, a named successor (decision 25av).
#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use crate::check::{FAMILIES, FAMILIES_V2, Loaded, family_in};
use crate::corpus::Item;

/// Cases and setups of one file, withdrawn for one reason.
pub struct Withdrawn {
    /// The file that holds the originals.
    pub file: &'static str,
    pub reason: &'static str,
    /// `None`: each id is replaced by the case or setup with the same id in a later file of the same family.
    /// `Some(id)`: the originals have no same-id replacement; `id` is the live case that took over their subject.
    pub successor: Option<&'static str>,
    pub ids: &'static [&'static str],
}

/// The withdrawn list, in file order.
pub const WITHDRAWN: &[Withdrawn] = &[
    Withdrawn {
        file: "ddl-01.cqc",
        reason: "written in syntax CrossQL no longer accepts: the INSERT statement and GQL's graph type syntax (decisions 24 and 25)",
        successor: None,
        ids: &[
            "ddl-schema",
            "ddl-temporary-hides-permanent",
            "ddl-property-graph",
            "ddl-gql-create-graph-rejected",
            "ddl-graph-named-type-quoted",
        ],
    },
    Withdrawn {
        file: "ddl-04.cqc",
        reason: "written with the INSERT statement and the SELECT-FROM block, which became pipe steps (decision 24); DB 18's key-value tables are unchanged",
        successor: None,
        ids: &["kv-create-get", "kv-key-range"],
    },
    Withdrawn {
        file: "ddl-05.cqc",
        reason: "written with the INSERT statement, which became a pipe change step (decision 24); DB 18's wide-column tables and VERSIONS are unchanged",
        successor: None,
        ids: &[
            "wc-versions-newest",
            "wc-versions-after-where",
            "wc-max-versions",
        ],
    },
    Withdrawn {
        file: "ddl-06.cqc",
        reason: "a path key part is written with a NAVIGATE path, not an SQL/JSON path (decisions 250 and 25dh), and INSERT and SELECT-FROM became pipe steps (decision 24)",
        successor: None,
        ids: &[
            "path-index",
            "inverted-index",
            "path-index-needs-a-document-column",
            "path-index-has-one-path-part",
            "path-index-needs-a-keyable-type",
            "path-index-path-is-checked-at-bind",
        ],
    },
    Withdrawn {
        file: "dialect-01.cqc",
        reason: "DIALECT and GQL statements are gone: the parser accepts CrossQL syntax only (decision 25)",
        successor: None,
        ids: &[
            "dialect-header-crossql-1",
            "dialect-header-gql",
            "dialect-gql-statement-applies-to-one-statement",
            "dialect-session-default",
            "dialect-case-gql-from-the-corpus",
            "dialect-gql-backslash-escape",
            "dialect-unknown-version",
        ],
    },
    Withdrawn {
        file: "dml-01.cqc",
        reason: "the INSERT, UPDATE, DELETE and MERGE statements became pipe change steps (decision 24)",
        successor: None,
        ids: &[
            "dml-insert-values",
            "dml-insert-query",
            "dml-insert-with-query",
            "dml-insert-default-values",
            "dml-update",
            "dml-delete",
            "dml-merge",
            "dml-insert-arity",
            "dml-not-null",
            "dml-duplicate-key",
            "dml-foreign-key",
            "dml-check-constraint",
            "dml-merge-one-target-twice",
        ],
    },
    Withdrawn {
        file: "document-01.cqc",
        reason: "SQL/JSON is gone: documents come from CAST, DOCUMENT(x), document literals and two aggregates, and NAVIGATE reads them (decisions 25 and 25aq to 25au)",
        successor: None,
        ids: &[
            "document-navigate-member",
            "document-navigate-json-value",
            "document-navigate-filter",
            "document-navigate-current-item",
            "document-navigate-steps",
            "document-missing-and-null",
            "document-cast-typed-path",
            "document-unnest",
            "document-outer-unnest",
            "document-unnest-in-from",
            "document-equality",
            "document-sqljson-functions",
            "document-sqljson-aggregates-and-table",
            "document-strict-missing-member",
            "document-strict-index-out-of-range",
            "document-more-than-one-item",
            "document-object-where-scalar",
            "document-item-not-convertible",
            "document-navigate-needs-document",
            "document-at-outside-filter",
            "document-order-by-document",
            "document-invalid-json",
            "document-duplicate-key",
        ],
    },
    Withdrawn {
        file: "error-01.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &[
            "error-syn-unexpected-token",
            "error-syn-missing-close-paren",
            "error-syn-arrow-must-touch",
            "error-syn-reserved-word-as-alias",
            "error-syn-adjacent-strings",
        ],
    },
    Withdrawn {
        file: "expr-01.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &[
            "expr-precedence",
            "expr-three-valued-logic",
            "expr-predicates",
            "expr-case",
            "expr-cast",
            "expr-string-functions",
            "expr-datetime",
            "expr-aggregates-with-modifiers",
            "expr-row-and-collection-values",
            "expr-untyped-literal-takes-context-type",
            "expr-number-widens",
            "expr-no-implicit-cross-family",
            "expr-malformed-untyped-literal",
            "expr-division-by-zero",
            "expr-out-of-range",
            "expr-bad-date",
            "expr-unknown-function",
            "expr-unknown-column",
            "expr-untyped-parameter",
            "expr-missing-parameter-value",
            "expr-bad-regex",
            "expr-bad-like-escape",
            "expr-bad-date-format",
        ],
    },
    Withdrawn {
        file: "expr-02.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &[
            "expr-aggregates-with-window",
            "expr-window-reads-ungrouped-column",
            "expr-aggregate-in-where",
            "expr-collation-explicit-conflict",
            "expr-collation-implicit-conflict",
            "expr-collation-implicit-and-explicit",
        ],
    },
    Withdrawn {
        file: "fixture-01.cqc",
        reason: "the setups used the INSERT statement; they now feed VALUES into a pipe INSERT INTO step (decision 24)",
        successor: None,
        ids: &["orders-basic", "supply-tables", "customer-orders"],
    },
    Withdrawn {
        file: "fixture-02.cqc",
        reason: "customer-orders references customers but never created it, so its rows referenced a table that \
                 doesn't exist (decisions 25cy and 25db); the replacement creates customers if it isn't there",
        successor: None,
        ids: &["customer-orders"],
    },
    Withdrawn {
        file: "gql-01.cqc",
        reason: "GQL's path patterns and statements are gone: CrossQL's own graph steps (MATCH, FOLLOW, REACH and the graph writes) replace them (decision 25)",
        successor: None,
        ids: &[
            "gql-match-return",
            "gql-return-nodes",
            "gql-path-variable",
            "gql-label-expressions-and-quantifiers",
            "gql-arrow-kinds",
            "gql-optional-let-filter-limit",
            "gql-next-and-union",
            "gql-group-by",
            "gql-insert-set-remove-delete",
            "gql-session-graph",
            "gql-no-graph",
            "gql-unknown-graph",
            "gql-node-used-as-edge",
            "gql-arrow-with-space",
        ],
    },
    Withdrawn {
        file: "gql-02.cqc",
        reason: "GQL's path patterns and statements are gone: CrossQL's own graph steps (MATCH, FOLLOW, REACH and the graph writes) replace them (decision 25)",
        successor: None,
        ids: &["gql-insert-unknown-label"],
    },
    Withdrawn {
        file: "hierarchy-01.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &[
            "hierarchy-predicates-and-level",
            "hierarchy-level-as-a-name",
        ],
    },
    Withdrawn {
        file: "lexical-01.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &[
            "lexical-keywords-ignore-case",
            "lexical-unquoted-names-ignore-case",
            "lexical-quoted-names-are-exact",
            "lexical-reserved-word-as-name",
            "lexical-quoted-reserved-word",
            "lexical-non-reserved-words-as-names",
            "lexical-unicode-identifier",
            "lexical-unicode-delimited-identifier",
            "lexical-backslash-is-ordinary",
            "lexical-doubled-quote",
            "lexical-strings-joined-across-lines",
            "lexical-strings-on-one-line",
            "lexical-national-unicode-binary-strings",
            "lexical-numbers",
            "lexical-typed-literals",
            "lexical-comments",
            "lexical-unterminated-string",
            "lexical-unterminated-delimited-identifier",
            "lexical-no-token-starts-here",
            "lexical-parameters-named",
            "lexical-parameters-numbered",
            "lexical-parameters-positional",
            "lexical-parameters-mixed",
            "lexical-less-than-minus",
        ],
    },
    Withdrawn {
        file: "lexical-02.cqc",
        reason: "the cases started with SELECT; a query with no table now starts with VALUES (decisions 24 and 25as)",
        successor: None,
        ids: &[
            "lexical-unicode-escapes",
            "lexical-unicode-escape-surrogate",
            "lexical-unicode-escape-character",
            "lexical-unicode-name-escape",
            "lexical-binary-string",
            "lexical-binary-odd-digits",
        ],
    },
    Withdrawn {
        file: "match-01.cqc",
        reason: "GQL's path patterns and statements are gone: CrossQL's own graph steps (MATCH, FOLLOW, REACH and the graph writes) replace them (decision 25)",
        successor: None,
        ids: &[
            "match-step-equals-gql",
            "match-correlated",
            "match-output-columns",
            "match-no-match-drops-row",
            "match-optional-keeps-row",
            "match-use-sets-graph",
            "match-name-clash",
            "match-no-graph",
            "match-unknown-graph",
        ],
    },
    Withdrawn {
        file: "match-02.cqc",
        reason: "GQL's path patterns and statements are gone: CrossQL's own graph steps (MATCH, FOLLOW, REACH and the graph writes) replace them (decision 25)",
        successor: None,
        ids: &[
            "match-simplified-equals-full",
            "match-simplified-override-and-quantifier",
            "match-simplified-negated-group",
            "match-simplified-bad-override",
            "match-simplified-bad-conjunction",
            "match-union-mix",
            "match-quantifier-bounds",
            "match-shortest-without-count",
            "match-path-count-parameter",
        ],
    },
    Withdrawn {
        file: "match-03.cqc",
        reason: "GQL's path patterns are gone (decision 24): REACH's repetition rule takes over DB 18 decision 246's unbounded-quantifier check (decisions 24k and 25be)",
        successor: None,
        ids: &[
            "match-unbounded-needs-prefix",
            "match-unbounded-all-is-not-selective",
            "match-unbounded-any-shortest",
            "match-unbounded-trail",
            "match-unbounded-restrictive-group",
            "match-unbounded-repeated-group",
            "match-unbounded-keep",
        ],
    },
    Withdrawn {
        file: "pgq-01.cqc",
        reason: "GQL's path patterns and statements are gone: CrossQL's own graph steps (MATCH, FOLLOW, REACH and the graph writes) replace them (decision 25)",
        successor: None,
        ids: &[
            "pgq-graph-table-equals-gql",
            "pgq-graph-table-join",
            "pgq-graph-table-pipe",
            "pgq-unknown-graph",
        ],
    },
    Withdrawn {
        file: "pipe-01.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &[
            "pipe-where-select-sql",
            "pipe-aggregate-sql",
            "pipe-set-operations",
            "pipe-recursive-union",
            "pipe-recursive-union-query",
            "pipe-tablesample-with",
            "pipe-after-any-query",
            "pipe-terminal-in-subquery",
            "pipe-insert-sql",
            "pipe-set-operation-arity",
        ],
    },
    Withdrawn {
        file: "plan-01.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &[
            "plan-explain-select",
            "plan-explain-change",
            "plan-explain-match",
            "plan-explain-explain",
            "plan-words-are-names",
        ],
    },
    Withdrawn {
        file: "query-01.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &[
            "query-select-where-order",
            "query-table-statement",
            "query-joins",
            "query-outer-cross-natural-joins",
            "query-join-using",
            "query-lateral",
            "query-group-by-having",
            "query-grouping-sets",
            "query-union-intersect-except",
            "query-union-by-name",
            "query-subqueries",
            "query-with",
            "query-with-recursive",
            "query-window-functions",
            "query-paging",
            "query-limit-offset",
            "query-fetch-with-ties",
            "query-values",
            "query-tablesample",
            "query-match-recognize",
            "query-ungrouped-column",
            "query-set-operation-arity",
            "query-order-by-position-out-of-range",
            "query-window-in-where",
            "query-recursive-without-union",
            "query-unknown-table",
            "query-ambiguous-column",
            "query-scalar-subquery-many-rows",
            "query-end-of-input",
            "query-unexpected-token",
        ],
    },
    Withdrawn {
        file: "query-02.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &["query-column-list-too-long", "query-column-list-shorter"],
    },
    Withdrawn {
        file: "result-01.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &[
            "result-mixed-models",
            "result-node-identity",
            "result-document-only-query",
            "result-gql-returns-a-relation",
            "result-empty-relation",
        ],
    },
    Withdrawn {
        file: "txn-01.cqc",
        reason: "the SELECT-FROM block and the statement forms other than pipe queries are gone: CrossQL is pipe only (decision 24)",
        successor: None,
        ids: &["txn-start-commit", "txn-savepoints", "txn-read-only"],
    },
    Withdrawn {
        file: "plan-01.cqc",
        reason: "EXPLAIN ANALYZE is built (DB 46b), so the 0A000 refusal it checked is gone",
        successor: Some("plan-explain-analyze"),
        ids: &["plan-explain-analyze-not-yet"],
    },
];

/// The id of a case or setup item.
fn item_id(item: &Item) -> Option<&str> {
    match item {
        Item::Case(c) => Some(&c.id),
        Item::Setup(s) => Some(&s.id),
        Item::Blank | Item::Comment(_) => None,
    }
}

fn holds(file: &Loaded, id: &str) -> bool {
    file.file.items.iter().any(|i| item_id(i) == Some(id))
}

/// Checks `list` against `files` and removes each withdrawn original. Problems: an entry whose original isn't in its
/// file, a same-id original with no replacement in a later file of its family, a successor that isn't live, an id
/// listed twice for one file, and a live case with a `dialect` line (decision 25: there are no dialects).
pub fn apply_list(list: &[Withdrawn], files: &mut [Loaded], problems: &mut Vec<String>) {
    apply_in(list, &FAMILIES, files, problems);
}

/// [`apply_list`] over a directory whose file families are `families`.
pub fn apply_in(
    list: &[Withdrawn],
    families: &[&'static str],
    files: &mut [Loaded],
    problems: &mut Vec<String>,
) {
    let family = |name: &str| family_in(name, families);
    let mut seen = BTreeSet::new();
    let mut remove: Vec<(usize, &str)> = Vec::new();
    for w in list {
        let Some(at) = files.iter().position(|f| f.name == w.file) else {
            problems.push(format!("withdrawn list: there is no file {}", w.file));
            continue;
        };
        for id in w.ids {
            // A replacement may itself be withdrawn from its own file later (decision 25db).
            if !seen.insert((w.file, *id)) {
                problems.push(format!(
                    "withdrawn list: {id} is listed twice for {}",
                    w.file
                ));
                continue;
            }
            if !holds(&files[at], id) {
                problems.push(format!(
                    "withdrawn list: {} has no case or setup {id}",
                    w.file
                ));
                continue;
            }
            match w.successor {
                None => {
                    let fam = family(w.file);
                    let replaced = files.iter().any(|f| {
                        f.name.as_str() > w.file
                            && fam.is_some()
                            && family(&f.name) == fam
                            && holds(f, id)
                    });
                    if !replaced {
                        problems.push(format!(
                            "withdrawn list: {id} in {} has no replacement with the same id in a later {} file",
                            w.file,
                            fam.unwrap_or("?")
                        ));
                    }
                }
                Some(s) => {
                    if !files.iter().any(|f| holds(f, s)) {
                        problems.push(format!(
                            "withdrawn list: {id}'s successor {s} isn't a live case"
                        ));
                    }
                }
            }
            remove.push((at, id));
        }
    }
    for (at, id) in remove {
        let items = &mut files[at].file.items;
        if let Some(i) = items.iter().position(|it| item_id(it) == Some(id)) {
            items.remove(i);
        }
    }
    for f in files.iter() {
        for item in &f.file.items {
            if let Item::Case(c) = item
                && c.dialect.is_some()
            {
                problems.push(format!(
                    "{}:{}: case {} has a dialect line; CrossQL has no dialects",
                    f.name, c.line, c.id
                ));
            }
        }
    }
}

/// [`apply_list`] with [`WITHDRAWN`].
pub fn apply(files: &mut [Loaded], problems: &mut Vec<String>) {
    apply_list(WITHDRAWN, files, problems);
}

/// The withdrawn list of version 2's golden corpus: the C ABI cases written in SQL-form CrossQL.
pub const WITHDRAWN_V2: &[Withdrawn] = &[Withdrawn {
    file: "abi-01.cqc",
    reason: "written in SQL-form CrossQL, which the parser no longer accepts (decision 24)",
    successor: None,
    ids: &["abi-crossql-not-run-yet", "abi-crossql-full-scan"],
}];

/// [`apply_list`] with [`WITHDRAWN_V2`].
pub fn apply_v2(files: &mut [Loaded], problems: &mut Vec<String>) {
    apply_in(WITHDRAWN_V2, &FAMILIES_V2, files, problems);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus;

    fn file(name: &str, text: &str) -> Loaded {
        Loaded {
            name: name.to_string(),
            file: corpus::read(text.as_bytes()).expect("reads"),
        }
    }

    fn case(id: &str) -> String {
        format!(
            "case {id}\nspec CrossDB-CrossQL-Reference#queries\nexpect valid\nVALUES (1 AS x)\n====\n"
        )
    }

    fn files() -> Vec<Loaded> {
        vec![
            file(
                "query-01.cqc",
                &format!("crossql-corpus 1\n{}\n{}", case("a"), case("b")),
            ),
            file("query-02.cqc", &format!("crossql-corpus 1\n{}", case("a"))),
        ]
    }

    fn ids(f: &Loaded) -> Vec<&str> {
        f.file.items.iter().filter_map(item_id).collect()
    }

    #[test]
    fn same_id_replacement_removes_the_original() {
        let mut fs = files();
        let mut problems = Vec::new();
        let list = [Withdrawn {
            file: "query-01.cqc",
            reason: "r",
            successor: None,
            ids: &["a"],
        }];
        apply_list(&list, &mut fs, &mut problems);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(ids(&fs[0]), ["b"]);
        assert_eq!(ids(&fs[1]), ["a"]);
    }

    #[test]
    fn a_replacement_can_be_withdrawn_in_turn() {
        let mut fs = files();
        let mut problems = Vec::new();
        let list = [
            Withdrawn {
                file: "query-01.cqc",
                reason: "r",
                successor: None,
                ids: &["a"],
            },
            Withdrawn {
                file: "query-02.cqc",
                reason: "r",
                successor: None,
                ids: &["a"],
            },
        ];
        fs.push(file(
            "query-03.cqc",
            &format!("crossql-corpus 1\n{}", case("a")),
        ));
        apply_list(&list, &mut fs, &mut problems);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(ids(&fs[0]).iter().all(|i| *i != "a"));
        assert!(ids(&fs[1]).iter().all(|i| *i != "a"));
        assert_eq!(ids(&fs[2]), ["a"]);
    }

    #[test]
    fn missing_replacement_original_and_duplicates_are_problems() {
        let mut fs = files();
        let mut problems = Vec::new();
        let list = [
            Withdrawn {
                file: "query-01.cqc",
                reason: "r",
                successor: None,
                ids: &["b", "c", "b"],
            },
            Withdrawn {
                file: "query-09.cqc",
                reason: "r",
                successor: None,
                ids: &["d"],
            },
        ];
        apply_list(&list, &mut fs, &mut problems);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(problems[0].contains("b in query-01.cqc has no replacement"));
        assert!(problems[1].contains("has no case or setup c"));
        assert!(problems[2].contains("b is listed twice"));
        assert!(problems[3].contains("there is no file query-09.cqc"));
    }

    #[test]
    fn a_successor_must_be_live() {
        let mut fs = files();
        let mut problems = Vec::new();
        let list = [Withdrawn {
            file: "query-01.cqc",
            reason: "r",
            successor: Some("zz"),
            ids: &["b"],
        }];
        apply_list(&list, &mut fs, &mut problems);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("successor zz isn't a live case"));
        let mut fs = files();
        let mut problems = Vec::new();
        let list = [Withdrawn {
            file: "query-01.cqc",
            reason: "r",
            successor: Some("a"),
            ids: &["b"],
        }];
        apply_list(&list, &mut fs, &mut problems);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(ids(&fs[0]), ["a"]);
    }

    #[test]
    fn a_live_dialect_line_is_a_problem() {
        let text = "crossql-corpus 1\ncase g\nspec CrossDB-CrossQL-Reference#queries\ndialect gql\nexpect valid\nVALUES (1 AS x)\n====\n";
        let mut fs = vec![file("query-01.cqc", text)];
        let mut problems = Vec::new();
        apply_list(&[], &mut fs, &mut problems);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("has a dialect line"));
    }
}
