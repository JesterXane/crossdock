//! Builds the model from a parsed schema and runs rule 5's checks (wiki ORM-Schema-Format, "Compilation", "Rule 5
//! checks"), table by table in file order, each table's checks in the order the wiki lists them.

use crate::deps::{self, Fd};
use crate::model::*;
use crate::{Error, code};
use orm_schema::Pos;
use orm_schema::ast::{Decl, Member, Name, Schema, Table, Type};
use std::collections::{BTreeSet, HashSet};

/// Longest identifier (wiki ORM-Schema-Format, "Lexical rules").
pub const MAX_NAME: usize = 63;

pub fn build(s: &Schema) -> Result<Model, Error> {
    let tables: Vec<&Table> = s
        .decls
        .iter()
        .filter_map(|d| match d {
            Decl::Table(t) => Some(t),
            _ => None,
        })
        .collect();
    // Pass 1: columns and keys of every table, so foreign keys can be checked against their targets.
    let mut models: Vec<TableModel> = tables.iter().map(|t| skeleton(t)).collect();
    // Every name already in the file: declarations and explicit indexes (the parser keeps them unique).
    let mut taken: HashSet<String> = s.decls.iter().map(|d| d.name().text.clone()).collect();
    for t in &tables {
        for m in &t.members {
            if let Member::Index { name, .. } = m {
                taken.insert(name.text.clone());
            }
        }
    }
    for i in 0..tables.len() {
        let t = tables[i];
        delimited_lists(t)?;
        let fks = foreign_keys(t, &models[i], &models)?;
        models[i].foreign_keys = fks;
        dependencies(t, &mut models[i])?;
        models[i].paths = paths(t, &models[i]);
        models[i].subtype_of = subtype(&models[i]);
        indexes(t, &mut models[i], &mut taken)?;
    }
    Ok(Model {
        schema: s.name.text.clone(),
        tables: models,
    })
}

fn at(n: &Name) -> Pos {
    n.loc.0
}

fn cols(m: &TableModel, ns: &[Name]) -> Vec<usize> {
    ns.iter()
        .map(|n| m.column(&n.text).expect("the parser checked the column"))
        .collect()
}

/// Columns, reasons, the primary key and the uniques.
fn skeleton(t: &Table) -> TableModel {
    let mut m = TableModel {
        name: t.name.text.clone(),
        pos: at(&t.name),
        doc: t.lead.doc.join("\n"),
        columns: Vec::new(),
        primary_key: Vec::new(),
        uniques: Vec::new(),
        fds: Vec::new(),
        mvds: Vec::new(),
        jds: Vec::new(),
        foreign_keys: Vec::new(),
        checks: Vec::new(),
        paths: Vec::new(),
        indexes: Vec::new(),
        subtype_of: None,
    };
    for c in t.columns() {
        let atomic = c.ty.needs_reason() || c.is_list_like();
        m.columns.push(ColumnModel {
            name: c.name.text.clone(),
            ty: c.ty,
            nullable: c.nullable,
            collate: c.collate.clone(),
            max: c.max,
            fixed: c.fixed,
            precision: c.precision,
            default: c.default.clone(),
            nullable_reason: c.reason.clone().filter(|_| c.nullable),
            atomic_reason: c.reason.clone().filter(|_| atomic),
        });
    }
    for mem in &t.members {
        match mem {
            Member::Column(c) => {
                let i = m.column(&c.name.text).expect("a column");
                if c.key {
                    m.primary_key = vec![i];
                }
                if c.unique {
                    m.uniques.push(vec![i]);
                }
            }
            Member::Key { columns, .. } => m.primary_key = cols(&m, columns),
            Member::Unique { columns, .. } => {
                let u = cols(&m, columns);
                m.uniques.push(u);
            }
            Member::Check { name, expr, .. } => m.checks.push(CheckModel {
                name: name.text.clone(),
                expr: expr.text.clone(),
            }),
            _ => {}
        }
    }
    m
}

/// Check 1: a list-like column needs an atomic reason.
fn delimited_lists(t: &Table) -> Result<(), Error> {
    for c in t.columns() {
        if c.is_list_like() && c.reason.is_none() {
            return Err(Error::new(
                code::DELIMITED_LIST,
                at(&c.name),
                format!(
                    "'{}' is named like a list in one column; split it into rows, or give the reason it holds one fact",
                    c.name.text
                ),
            ));
        }
    }
    Ok(())
}

/// The truncation rule for generated names (decision 20): over 63 bytes, cut to 54 and add `_` and the 8 hex digits
/// of the full name's 32-bit FNV-1a hash.
pub fn fit_name(full: String) -> String {
    if full.len() <= MAX_NAME {
        return full;
    }
    let mut h: u32 = 0x811c_9dc5;
    for b in full.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{}_{h:08x}", &full[..54])
}

/// Check 2: each foreign key targets the target table's primary key or a unique set, with the same types.
fn foreign_keys(t: &Table, m: &TableModel, all: &[TableModel]) -> Result<Vec<ForeignKey>, Error> {
    let mut out = Vec::new();
    for mem in &t.members {
        let (columns, table, targets, pos) = match mem {
            Member::Column(c) => match &c.references {
                Some((tn, cn)) => (
                    vec![m.column(&c.name.text).expect("a column")],
                    tn,
                    vec![cn.clone()],
                    at(&c.name),
                ),
                None => continue,
            },
            Member::ForeignKey {
                columns,
                table,
                targets,
                loc,
                ..
            } => (cols(m, columns), table, targets.clone(), loc.0),
            _ => continue,
        };
        let target = all
            .iter()
            .find(|x| x.name == table.text)
            .expect("the parser checked the table");
        let tcols: Vec<usize> = targets
            .iter()
            .map(|n| {
                target
                    .column(&n.text)
                    .expect("the parser checked the column")
            })
            .collect();
        let tset: BTreeSet<usize> = tcols.iter().copied().collect();
        let is_key = target
            .candidate_keys()
            .any(|k| k.iter().copied().collect::<BTreeSet<_>>() == tset);
        if !is_key {
            return Err(Error::new(
                code::BAD_FOREIGN_KEY,
                pos,
                format!(
                    "the foreign key ({}) refers to ({}) of '{}', which is not its primary key or a unique set",
                    m.names(&columns).join(", "),
                    target.names(&tcols).join(", "),
                    target.name
                ),
            ));
        }
        for (&c, &tc) in columns.iter().zip(&tcols) {
            let (a, b) = (m.columns[c].ty, target.columns[tc].ty);
            if a != b {
                return Err(Error::new(
                    code::BAD_FOREIGN_KEY,
                    pos,
                    format!(
                        "'{}' is {} but '{}.{}' is {}",
                        m.columns[c].name,
                        a.name(),
                        target.name,
                        target.columns[tc].name,
                        b.name()
                    ),
                ));
            }
        }
        let name = fit_name(format!("fk_{}_{}", m.name, m.names(&columns).join("_")));
        out.push(ForeignKey {
            name,
            columns,
            table: table.text.clone(),
            targets: tcols,
        });
    }
    Ok(out)
}

/// Checks 3, 4 and 5: functional, multi-valued and join dependencies.
fn dependencies(t: &Table, m: &mut TableModel) -> Result<(), Error> {
    let n = m.columns.len();
    let all: Vec<usize> = (0..n).collect();
    let pk_fd = Fd::new(&m.primary_key, &all);
    let mut written = Vec::new();
    for mem in &t.members {
        if let Member::Fd { from, to, .. } = mem {
            written.push(Fd::new(&cols(m, from), &cols(m, to)));
        }
    }
    // Every candidate key (the primary key and each `unique`, decision 4) determines every column.
    let key_fds = m.uniques.iter().map(|u| Fd::new(u, &all));
    let fds: Vec<Fd> = std::iter::once(pk_fd)
        .chain(key_fds)
        .chain(written)
        .collect();
    let keys: Vec<BTreeSet<usize>> = m
        .candidate_keys()
        .map(|k| k.iter().copied().collect())
        .collect();
    let set = |v: &[usize]| -> BTreeSet<usize> { v.iter().copied().collect() };
    let list = |m: &TableModel, s: &BTreeSet<usize>| -> String {
        let v: Vec<usize> = s.iter().copied().collect();
        m.names(&v).join(", ")
    };
    for mem in &t.members {
        match mem {
            Member::Fd { from, to, loc, .. } => {
                let (f, g) = (cols(m, from), cols(m, to));
                let (x, y) = (set(&f), set(&g));
                let text = format!(
                    "fd {} -> {}",
                    m.names(&f).join(", "),
                    m.names(&g).join(", ")
                );
                if y.is_subset(&x) {
                    return Err(Error::new(
                        code::FD_TRIVIAL,
                        loc.0,
                        format!(
                            "{text}: the right side is inside the left side, so it says nothing"
                        ),
                    ));
                }
                if !deps::is_superkey(&x, &fds, n) {
                    let plus = deps::closure(&x, &fds);
                    return Err(Error::new(
                        code::NOT_BCNF,
                        loc.0,
                        format!(
                            "{text}: ({}) is not a superkey of '{}' (it determines only {}), so the same fact would \
                             be stored in many rows; move ({}) and what it determines to their own table",
                            list(m, &x),
                            m.name,
                            list(m, &plus),
                            list(m, &x)
                        ),
                    ));
                }
                if !keys.iter().any(|k| k.is_subset(&x)) {
                    return Err(Error::new(
                        code::UNDECLARED_KEY,
                        loc.0,
                        format!(
                            "{text}: ({}) determines every column of '{}' but holds no declared key; declare its key \
                             with `unique`",
                            list(m, &x),
                            m.name
                        ),
                    ));
                }
                m.fds.push(Dependency { from: f, to: g });
            }
            Member::Mvd { from, to, loc, .. } => {
                let (f, g) = (cols(m, from), cols(m, to));
                let (x, y) = (set(&f), set(&g));
                let text = format!(
                    "mvd {} ->> {}",
                    m.names(&f).join(", "),
                    m.names(&g).join(", ")
                );
                let rest: BTreeSet<usize> = y.difference(&x).copied().collect();
                if rest.is_empty() || x.union(&y).count() == n {
                    return Err(Error::new(
                        code::MVD_TRIVIAL,
                        loc.0,
                        format!("{text}: it is trivial, so it says nothing"),
                    ));
                }
                if !deps::is_superkey(&x, &fds, n) {
                    return Err(Error::new(
                        code::NOT_4NF,
                        loc.0,
                        format!(
                            "{text}: ({}) is not a superkey of '{}', so independent lists would be multiplied \
                             together; move ({}, {}) to its own table",
                            list(m, &x),
                            m.name,
                            list(m, &x),
                            list(m, &rest)
                        ),
                    ));
                }
                m.mvds.push(Dependency { from: f, to: g });
            }
            Member::Jd { parts, loc, .. } => {
                let ps: Vec<Vec<usize>> = parts.iter().map(|p| cols(m, p)).collect();
                let text = format!(
                    "jd {}",
                    ps.iter()
                        .map(|p| format!("({})", m.names(p).join(", ")))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let union: BTreeSet<usize> = ps.iter().flatten().copied().collect();
                if union.len() != n {
                    let missing: BTreeSet<usize> = (0..n).filter(|c| !union.contains(c)).collect();
                    return Err(Error::new(
                        code::JD_COVER,
                        loc.0,
                        format!("{text}: the components don't name {}", list(m, &missing)),
                    ));
                }
                if ps.iter().any(|p| set(p).len() == n) {
                    return Err(Error::new(
                        code::JD_TRIVIAL,
                        loc.0,
                        format!("{text}: a component names every column, so it says nothing"),
                    ));
                }
                let key_lists: Vec<Vec<usize>> = m.candidate_keys().cloned().collect();
                if !deps::jd_implied_by_keys(&ps, &key_lists, n) {
                    return Err(Error::new(
                        code::NOT_5NF,
                        loc.0,
                        format!(
                            "{text}: it is not implied by the candidate keys of '{}', so '{}' is not in 5NF; \
                             store each component as its own table",
                            m.name, m.name
                        ),
                    ));
                }
                m.jds.push(ps);
            }
            _ => {}
        }
    }
    Ok(())
}

fn paths(t: &Table, m: &TableModel) -> Vec<PathModel> {
    t.members
        .iter()
        .filter_map(|mem| match mem {
            Member::Path {
                name,
                columns,
                allow_scan,
                ..
            } => Some(PathModel {
                name: name.text.clone(),
                columns: cols(m, columns),
                allow_scan: allow_scan.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// A table is a subtype of T when its primary key is also a foreign key to T's primary key (decision 9).
fn subtype(m: &TableModel) -> Option<String> {
    let pk: BTreeSet<usize> = m.primary_key.iter().copied().collect();
    m.foreign_keys
        .iter()
        .find(|fk| fk.table != m.name && fk.columns.iter().copied().collect::<BTreeSet<_>>() == pk)
        .map(|fk| fk.table.clone())
}

/// One index the table needs, and where it comes from.
struct Need {
    columns: Vec<usize>,
    kind: IndexKind,
    /// The path's name, for a path's index.
    path: Option<String>,
    pos: Pos,
}

/// Checks 6 and 7: derives the missing indexes and names them.
fn indexes(t: &Table, m: &mut TableModel, taken: &mut HashSet<String>) -> Result<(), Error> {
    for mem in &t.members {
        if let Member::Index { name, columns, .. } = mem {
            let c = cols(m, columns);
            m.indexes.push(IndexModel {
                name: name.text.clone(),
                columns: c,
                unique: false,
                kind: IndexKind::Explicit,
            });
        }
    }
    let mut needs = vec![Need {
        columns: m.primary_key.clone(),
        kind: IndexKind::PrimaryKey,
        path: None,
        pos: m.pos,
    }];
    for u in &m.uniques {
        needs.push(Need {
            columns: u.clone(),
            kind: IndexKind::Unique,
            path: None,
            pos: m.pos,
        });
    }
    for fk in &m.foreign_keys {
        needs.push(Need {
            columns: fk.columns.clone(),
            kind: IndexKind::ForeignKey,
            path: None,
            pos: m.pos,
        });
    }
    for p in &m.paths {
        needs.push(Need {
            columns: p.columns.clone(),
            kind: IndexKind::Path,
            path: Some(p.name.clone()),
            pos: m.pos,
        });
    }
    // Positions: the member that made each need, where the tree has one.
    let mut member_pos = t.members.iter().filter_map(|mem| match mem {
        Member::Path { name, .. } => Some((IndexKind::Path, name.text.clone(), at(name))),
        _ => None,
    });
    for need in &mut needs {
        if let Some(p) = &need.path
            && let Some((_, _, pos)) = member_pos.by_ref().find(|(_, n, _)| n == p)
        {
            need.pos = pos;
        }
    }
    for need in needs {
        let unique = matches!(need.kind, IndexKind::PrimaryKey | IndexKind::Unique);
        if covered(&m.indexes, &need.columns, unique) {
            continue;
        }
        let name = fit_name(match &need.path {
            Some(p) => format!("ix_{}_path_{p}", m.name),
            None => format!(
                "ix_{}_{}_{}",
                m.name,
                need.kind.word(),
                m.names(&need.columns).join("_")
            ),
        });
        if !taken.insert(name.clone()) {
            return Err(Error::new(
                code::INDEX_NAME,
                need.pos,
                format!(
                    "the derived index name '{name}' is already a name in this file; rename the declaration that \
                     has it"
                ),
            ));
        }
        m.indexes.push(IndexModel {
            name,
            columns: need.columns,
            unique,
            kind: need.kind,
        });
    }
    // Foreign key constraint names share the namespace too.
    for fk in &m.foreign_keys {
        if !taken.insert(fk.name.clone()) {
            return Err(Error::new(
                code::INDEX_NAME,
                m.pos,
                format!(
                    "the foreign key name '{}' is already a name in this file; rename the declaration that has it",
                    fk.name
                ),
            ));
        }
    }
    Ok(())
}

/// Whether an existing index serves a need. A key needs a unique index on exactly its columns, in order (a wider
/// unique index would not enforce it). A foreign key or a path needs an index whose leading columns are its columns,
/// in any order.
pub fn covered(indexes: &[IndexModel], need: &[usize], unique: bool) -> bool {
    if unique {
        return indexes.iter().any(|ix| ix.unique && ix.columns == need);
    }
    let want: BTreeSet<usize> = need.iter().copied().collect();
    indexes.iter().any(|ix| {
        ix.columns.len() >= need.len()
            && ix.columns[..need.len()]
                .iter()
                .copied()
                .collect::<BTreeSet<_>>()
                == want
    })
}

/// Whether a column's type can be ordered for a range partition.
pub fn orderable(ty: Type) -> bool {
    matches!(
        ty,
        Type::Int(_)
            | Type::Uint(_)
            | Type::Decimal(..)
            | Type::Float(_)
            | Type::Date
            | Type::Time
            | Type::TimeTz
            | Type::Timestamp
            | Type::TimestampTz
    )
}
