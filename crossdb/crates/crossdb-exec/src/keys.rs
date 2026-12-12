//! Keys for hashing, grouping and sorting.
//!
//! - **Equality keys** (hash joins, grouping, `DISTINCT`, set operations): one byte string per row whose equality is
//!   SQL equality: each value's DB 23 `row-key/1` value bytes (equal exactly when SQL says the values are equal),
//!   or for `TEXT` under a collation its collation sort key, so values the collation calls equal group together.
//!   `DOCUMENT` and `JSON` values, which have no `row-key/1` bytes, use their canonical text.
//! - **Sort keys** (decision 19): one memcmp-comparable byte string per row, `row-key/1` with each column's
//!   direction and NULL placement, `TEXT` under a collation by its sort key.

use std::sync::Arc;

use crossdb_prims::xxhash::xxh3_64;
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;

use crate::error::{ExecError, Result};

/// Appends one value's equality bytes.
fn eq_bytes(v: &Value, coll: Option<&Collation>, out: &mut Vec<u8>) -> Result<()> {
    let mut tmp = Vec::new();
    match (v, coll) {
        (Value::Text(s), Some(c)) => match c.sort_key(s) {
            Some(k) => tmp = k,
            None => key::value_key(v, &mut tmp).map_err(|e| ExecError::internal(e.to_string()))?,
        },
        (Value::Document(d), _) => tmp = d.to_text().into_bytes(),
        (Value::Json(t), _) => tmp = t.clone().into_bytes(),
        (Value::Any(a), _) => return eq_bytes(&a.value, coll, out),
        _ => key::value_key(v, &mut tmp).map_err(|e| ExecError::internal(e.to_string()))?,
    }
    out.extend_from_slice(&(tmp.len() as u32).to_le_bytes());
    out.extend_from_slice(&tmp);
    Ok(())
}

/// A row's equality key. With `nulls_equal` (grouping, `DISTINCT`, set operations) NULLs are equal to each other;
/// without it (join keys) a row with a NULL key matches nothing, and `None` is returned.
pub fn eq_key(
    values: &[Option<Value>],
    colls: &[Option<Arc<Collation>>],
    nulls_equal: bool,
) -> Result<Option<Vec<u8>>> {
    let mut out = Vec::with_capacity(values.len() * 9);
    for (i, v) in values.iter().enumerate() {
        match v {
            None if nulls_equal => out.push(0),
            None => return Ok(None),
            Some(v) => {
                out.push(1);
                eq_bytes(v, colls.get(i).and_then(|c| c.as_deref()), &mut out)?;
            }
        }
    }
    Ok(Some(out))
}

/// The hash of a key (radix partitioning and hash tables).
pub fn hash(key: &[u8]) -> u64 {
    xxh3_64(key, 0)
}

/// One sort column: direction, NULL placement and collation.
#[derive(Clone, Debug)]
pub struct SortCol {
    pub ty: Type,
    pub desc: bool,
    pub nulls_first: bool,
    pub coll: Option<Arc<Collation>>,
}

/// A row's memcmp-comparable sort key.
pub fn sort_key(values: &[Option<Value>], cols: &[SortCol]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (v, c) in values.iter().zip(cols) {
        let (ty, v) = match v {
            Some(Value::Any(a)) => (a.ty.clone(), Some((*a.value).clone())),
            _ => (c.ty.clone(), v.clone()),
        };
        let ty = if matches!(ty, Type::Any) {
            v.as_ref()
                .and_then(crate::eval::cast::type_of)
                .unwrap_or(Type::Any)
        } else {
            ty
        };
        let kc = KeyColumn {
            collation: if ty == Type::Text {
                c.coll.as_deref().cloned()
            } else {
                None
            },
            ty,
            descending: c.desc,
            // row-key/1 inverts a descending column's bytes, its NULL marker too.
            nulls_last: c.nulls_first == c.desc,
        };
        let bytes =
            key::encode(std::slice::from_ref(&kc), std::slice::from_ref(&v)).map_err(|e| {
                ExecError::not_supported(format!(
                    "values of type {} can't be sorted: {e}",
                    kc.ty.name()
                ))
            })?;
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equality_keys_follow_sql_and_collations() {
        let ci = Arc::new(Collation::resolve("Latin1_General_CI_AS").unwrap());
        let a = eq_key(
            &[Some(Value::Text("Bolt".into()))],
            &[Some(ci.clone())],
            true,
        )
        .unwrap();
        let b = eq_key(&[Some(Value::Text("BOLT".into()))], &[Some(ci)], true).unwrap();
        assert_eq!(a, b);
        assert_eq!(eq_key(&[None], &[None], false).unwrap(), None);
        assert_ne!(
            eq_key(&[None, Some(Value::Int32(1))], &[None, None], true).unwrap(),
            eq_key(&[Some(Value::Int32(1)), None], &[None, None], true).unwrap()
        );
    }

    #[test]
    fn sort_keys_order_with_direction_and_nulls() {
        let cols = [SortCol {
            ty: Type::Int32,
            desc: true,
            nulls_first: true,
            coll: None,
        }];
        let k = |v: Option<i32>| sort_key(&[v.map(Value::Int32)], &cols).unwrap();
        assert!(k(None) < k(Some(5)));
        assert!(k(Some(5)) < k(Some(-3)));
    }
}
