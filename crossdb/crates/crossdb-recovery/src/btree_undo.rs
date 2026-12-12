//! Row undo for `BTREE` nodes (DB 18 decisions 91, 93 and 94; wiki: CrossDB-Storage-Format, "Version record
//! (`version-record/2`)"). A commit keeps row undo for a node only when the node's old and new versions have the same
//! shape: kind and level, leaf kind, fences, sibling links, first child and codec 0. Its records are then the keys
//! whose entries differ, each with the value the old version had (or `None`), and a reader rebuilds the old version
//! from a newer one by putting those entries back.

use crossdb_page::{BtreePage, NodeSpec, PageId, PageType};

/// Whether `bytes` is a `BTREE` page.
pub(crate) fn is_btree(bytes: &[u8]) -> bool {
    bytes.len() >= 10 && bytes[8..10] == (PageType::Btree as u16).to_le_bytes()
}

fn spec_of(p: &BtreePage<&[u8]>) -> NodeSpec {
    NodeSpec {
        kind: p.kind(),
        low: p.low_fence().map(<[u8]>::to_vec),
        high: p.high_fence().map(<[u8]>::to_vec),
        left: p.left(),
        right: p.right(),
        first_child: p.first_child(),
    }
}

/// Whether two versions of a node have the same shape and are both uncompressed, so row undo can rebuild one from
/// the other (decision 94).
pub(crate) fn same_shape(old: &[u8], new: &[u8]) -> bool {
    if !is_btree(old) || !is_btree(new) {
        return false;
    }
    let (a, b) = (BtreePage::trusted(old), BtreePage::trusted(new));
    a.codec() == 0 && b.codec() == 0 && spec_of(&a) == spec_of(&b)
}

/// The keys whose entries differ between two same-shaped versions of a node, in key order, each with its value in
/// `old` (`None`: `old` had no entry with the key).
pub(crate) fn changed_entries(old: &[u8], new: &[u8]) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    let (a, b) = (BtreePage::trusted(old), BtreePage::trusted(new));
    let mut x = a.entries().peekable();
    let mut y = b.entries().peekable();
    let mut out = Vec::new();
    loop {
        match (x.peek(), y.peek()) {
            (None, None) => return out,
            (Some(_), None) => {
                let (k, v) = x.next().expect("peeked");
                out.push((k, Some(v.to_vec())));
            }
            (None, Some(_)) => {
                let (k, _) = y.next().expect("peeked");
                out.push((k, None));
            }
            (Some((ka, _)), Some((kb, _))) => match ka.cmp(kb) {
                std::cmp::Ordering::Less => {
                    let (k, v) = x.next().expect("peeked");
                    out.push((k, Some(v.to_vec())));
                }
                std::cmp::Ordering::Greater => {
                    let (k, _) = y.next().expect("peeked");
                    out.push((k, None));
                }
                std::cmp::Ordering::Equal => {
                    let (k, va) = x.next().expect("peeked");
                    let (_, vb) = y.next().expect("peeked");
                    if va != vb {
                        out.push((k, Some(va.to_vec())));
                    }
                }
            },
        }
    }
}

/// Node `id` as it was before the records' commits: `base`'s entries with each record's key removed and, where the
/// record holds a value, put back with it. The result has `base`'s shape and page LSN `lsn`, its entries compacted
/// in key order, and is sealed. `Err` names why the old version does not fit, which a same-shaped history never
/// causes.
pub(crate) fn rebuild(
    base: &[u8],
    id: PageId,
    lsn: u64,
    records: &[(Vec<u8>, Option<Vec<u8>>)],
) -> Result<Vec<u8>, String> {
    let b = BtreePage::trusted(base);
    if b.codec() != 0 {
        return Err("the base version is compressed".into());
    }
    let mut entries: std::collections::BTreeMap<Vec<u8>, Vec<u8>> =
        b.entries().map(|(k, v)| (k, v.to_vec())).collect();
    for (k, before) in records {
        match before {
            Some(v) => entries.insert(k.clone(), v.clone()),
            None => entries.remove(k),
        };
    }
    let spec = spec_of(&b);
    let mut p = BtreePage::init(vec![0u8; id.size()], id, lsn, &spec);
    for (n, (k, v)) in entries.iter().enumerate() {
        p.insert_at(n as u32, k, v)
            .map_err(|e| format!("entry {n} does not fit: {e:?}"))?;
    }
    p.seal();
    Ok(p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_page::LeafKind;

    fn id() -> PageId {
        PageId::new(12, 5).unwrap()
    }

    fn node(lsn: u64, spec: &NodeSpec, entries: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut p = BtreePage::init(vec![0u8; id().size()], id(), lsn, spec);
        for (n, (k, v)) in entries.iter().enumerate() {
            p.insert_at(n as u32, k, v).unwrap();
        }
        p.seal();
        p.into_inner()
    }

    fn uid(n: u8) -> [u8; 8] {
        [n, 0, 0, 0, 0, 0, 0, 0]
    }

    #[test]
    fn a_diff_by_key_rebuilds_the_old_node() {
        let spec = NodeSpec::root_leaf(LeafKind::Secondary);
        let old = node(
            7,
            &spec,
            &[(b"a", &uid(1)), (b"b", &uid(2)), (b"c", &uid(3))],
        );
        let new = node(
            9,
            &spec,
            &[(b"a", &uid(1)), (b"b", &uid(9)), (b"d", &uid(4))],
        );
        assert!(same_shape(&old, &new));
        let records = changed_entries(&old, &new);
        assert_eq!(
            records,
            vec![
                (b"b".to_vec(), Some(uid(2).to_vec())),
                (b"c".to_vec(), Some(uid(3).to_vec())),
                (b"d".to_vec(), None),
            ]
        );
        let rebuilt = rebuild(&new, id(), 7, &records).unwrap();
        assert_eq!(rebuilt, old);
    }

    #[test]
    fn a_changed_shape_is_not_the_same_shape() {
        let leaf = NodeSpec::root_leaf(LeafKind::Secondary);
        let fenced = NodeSpec {
            high: Some(b"m".to_vec()),
            ..leaf.clone()
        };
        let a = node(1, &leaf, &[(b"a", &uid(1))]);
        let b = node(1, &fenced, &[(b"a", &uid(1))]);
        assert!(!same_shape(&a, &b));
        let primary = node(
            1,
            &NodeSpec::root_leaf(LeafKind::Primary),
            &[(b"a", &uid(1))],
        );
        assert!(!same_shape(&a, &primary));
        assert!(!same_shape(&a, &[]));
    }
}
