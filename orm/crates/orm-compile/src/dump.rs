//! The model as indented text, for the golden files (`.model`) and the demo.

use crate::ddl::crossql_type;
use crate::model::*;
use std::fmt::Write;

pub fn dump(m: &Model) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "schema {}", m.schema);
    for t in &m.tables {
        let _ = writeln!(out, "table {} @{}", t.name, t.pos);
        if let Some(s) = &t.subtype_of {
            let _ = writeln!(out, "  subtype of {s}");
        }
        for c in &t.columns {
            let mut l = format!("  column {} {}", c.name, crossql_type(c));
            if c.nullable {
                l.push_str(" nullable");
            }
            if let Some(r) = &c.nullable_reason {
                let _ = write!(l, " nullable-reason {r:?}");
            }
            if let Some(r) = &c.atomic_reason {
                let _ = write!(l, " atomic-reason {r:?}");
            }
            let _ = writeln!(out, "{l}");
        }
        let list = |cols: &[usize]| t.names(cols).join(", ");
        let _ = writeln!(out, "  primary key ({})", list(&t.primary_key));
        for u in &t.uniques {
            let _ = writeln!(out, "  business key ({})", list(u));
        }
        for fk in &t.foreign_keys {
            let target = m.table(&fk.table).expect("a table");
            let _ = writeln!(
                out,
                "  foreign key {} ({}) -> {} ({})",
                fk.name,
                list(&fk.columns),
                fk.table,
                target.names(&fk.targets).join(", ")
            );
        }
        for c in &t.checks {
            let _ = writeln!(out, "  check {} {:?}", c.name, c.expr);
        }
        let _ = writeln!(
            out,
            "  fd ({}) -> (every column) [implied by the primary key]",
            list(&t.primary_key)
        );
        for d in &t.fds {
            let _ = writeln!(out, "  fd ({}) -> ({})", list(&d.from), list(&d.to));
        }
        for d in &t.mvds {
            let _ = writeln!(out, "  mvd ({}) ->> ({})", list(&d.from), list(&d.to));
        }
        for jd in &t.jds {
            let parts: Vec<String> = jd.iter().map(|p| format!("({})", list(p))).collect();
            let _ = writeln!(out, "  jd {}", parts.join(", "));
        }
        for p in &t.paths {
            let exempt = p
                .allow_scan
                .as_ref()
                .map(|r| format!(" allow scan {r:?}"))
                .unwrap_or_default();
            let _ = writeln!(out, "  path {} ({}){exempt}", p.name, list(&p.columns));
        }
        for ix in &t.indexes {
            let _ = writeln!(
                out,
                "  index {} ({}){} [{}]",
                ix.name,
                list(&ix.columns),
                if ix.unique { " unique" } else { "" },
                ix.kind.word()
            );
        }
    }
    out
}
