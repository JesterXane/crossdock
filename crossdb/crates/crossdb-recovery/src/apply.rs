//! Applying a logged `ROW`, `BTREE`, `ALLOC`, `LOCATOR`, `ANCHOR`, `DOC` or `CSR` change to a page, and its inverse (wiki: CrossDB-Storage-Format, "Records"): redo applies
//! a change or a CLR's change; undo applies a change's inverse and logs it as a CLR.

use crossdb_page::anchor::{AnchorField, anchor_id};
use crossdb_page::csr::CsrPage;
use crossdb_page::doc::DocPage;
use crossdb_page::row::{HAS_OLDER_VERSIONS, RowPage};
use crossdb_page::{
    AllocPage, AnchorPage, BtreePage, LocatorPage, NodeError, PageId, PageType, PutError,
};
use crossdb_wal::{AllocOp, AnchorOp, BtreeOp, CsrOp, DocOp, LocatorOp, PageChange, PageOp, RowOp};

/// `tuple` (header included) with its has-older-versions flag clear. The flag is an in-memory hint of DB 28's version
/// store (decision 8): it is never logged, and a page read from its data file has it cleared, so logged images and
/// the comparisons below ignore it.
pub fn clear_version_flag(tuple: &[u8]) -> Vec<u8> {
    let mut t = tuple.to_vec();
    if t.len() >= 2 {
        let flags = u16::from_le_bytes([t[0], t[1]]) & !HAS_OLDER_VERSIONS;
        t[..2].copy_from_slice(&flags.to_le_bytes());
    }
    t
}

/// Whether two whole tuples are the same once their has-older-versions flags are ignored.
pub(crate) fn same_tuple(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.len() >= 2
        && (a[0] & !(HAS_OLDER_VERSIONS as u8)) == (b[0] & !(HAS_OLDER_VERSIONS as u8))
        && a[1..] == b[1..]
}

/// Applies `change` to page `id`'s bytes (`bytes` is empty for a page that does not exist yet). The page LSN is left
/// for the caller to set. On error the bytes are unchanged.
pub(crate) fn apply(id: PageId, bytes: &mut Vec<u8>, change: &PageChange) -> Result<(), String> {
    match &change.op {
        PageOp::Row(op) => apply_row(id, bytes, change.slot, op),
        PageOp::Btree(op) => apply_btree(id, bytes, change.slot, op),
        PageOp::Alloc(op) => apply_alloc(id, bytes, change.slot, *op),
        PageOp::Locator(op) => apply_locator(id, bytes, change.slot, *op),
        PageOp::Anchor(op) => apply_anchor(id, bytes, change.slot, *op),
        PageOp::Doc(op) => apply_doc(id, bytes, op),
        PageOp::Csr(op) => apply_csr(id, bytes, op),
    }
}

/// The page type ID stored in a page's header.
fn stored_type(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[8], bytes[9]])
}

fn apply_row(id: PageId, bytes: &mut Vec<u8>, slot: u32, op: &RowOp) -> Result<(), String> {
    if let RowOp::Format = op {
        let mut fresh = vec![0u8; id.size()];
        RowPage::init(&mut fresh[..], id, 0);
        *bytes = fresh;
        return Ok(());
    }
    if bytes.is_empty() {
        return Err("the page does not exist and this is not its format record".into());
    }
    if stored_type(bytes) != PageType::Row as u16 {
        return Err(format!("page {id} is not a ROW page"));
    }
    let mut page = RowPage::trusted(&mut bytes[..]);
    let put = |e: PutError| format!("{e:?}");
    match op {
        RowOp::Format => unreachable!("handled above"),
        RowOp::Insert { new } => page.put(slot, new).map_err(put),
        RowOp::Delete { old } => {
            if !page.tuple_bytes(slot).is_some_and(|t| same_tuple(t, old)) {
                return Err(format!(
                    "slot {slot} does not hold the tuple the record deletes"
                ));
            }
            page.delete(slot);
            Ok(())
        }
        RowOp::Replace { old, new } => {
            if !page.tuple_bytes(slot).is_some_and(|t| same_tuple(t, old)) {
                return Err(format!(
                    "slot {slot} does not hold the tuple the record replaces"
                ));
            }
            page.replace(slot, new).map_err(put)
        }
    }
}

/// Applies a `BTREE` operation (wiki: "BTREE operations (DB 18)"). A delete or replace first checks that the slot
/// holds the logged entry, so a record applied to the wrong page state is refused, not misapplied.
fn apply_btree(id: PageId, bytes: &mut Vec<u8>, slot: u32, op: &BtreeOp) -> Result<(), String> {
    if let BtreeOp::Format { spec } = op {
        let mut fresh = vec![0u8; id.size()];
        BtreePage::init(&mut fresh[..], id, 0, spec);
        *bytes = fresh;
        return Ok(());
    }
    if bytes.is_empty() {
        return Err("the page does not exist and this is not its format record".into());
    }
    if stored_type(bytes) != PageType::Btree as u16 {
        return Err(format!("page {id} is not a BTREE page"));
    }
    let mut page = BtreePage::trusted(&mut bytes[..]);
    let holds = |page: &BtreePage<&mut [u8]>, key: &[u8], value: &[u8]| {
        slot < page.entry_count() && page.key(slot) == key && page.value(slot) == value
    };
    let node = |e: NodeError| format!("{e:?}");
    let in_page = matches!(
        op,
        BtreeOp::Insert { .. } | BtreeOp::Delete { .. } | BtreeOp::Replace { .. }
    );
    if in_page && page.codec() != crossdb_page::btree::CODEC_NONE {
        return Err(format!("{} on a compressed leaf", op.name()));
    }
    match op {
        BtreeOp::Format { .. } => unreachable!("handled above"),
        BtreeOp::Insert { key, value } => page.insert_at(slot, key, value).map_err(node),
        BtreeOp::Delete { key, value } => {
            if !holds(&page, key, value) {
                return Err(format!(
                    "slot {slot} does not hold the entry the record deletes"
                ));
            }
            page.delete_at(slot).map_err(node)
        }
        BtreeOp::Replace { key, old, new } => {
            if !holds(&page, key, old) {
                return Err(format!(
                    "slot {slot} does not hold the entry the record replaces"
                ));
            }
            page.replace_value(slot, new).map_err(node)
        }
        BtreeOp::Rewrite { old, new } => {
            if !crossdb_page::btree::same_node(id, page.body(), old) {
                return Err("the page's body is not the one the record rewrites".into());
            }
            page.set_body(new);
            Ok(())
        }
        BtreeOp::AppendDelta { delta } => page.append_delta(delta).map_err(node),
        BtreeOp::RemoveDelta { delta } => page.remove_last_delta(delta).map_err(node),
    }
}

/// Applies an `ALLOC` operation (wiki: "ALLOC operations (DB 18)"): a set needs a clear bit, a clear a set one.
fn apply_alloc(id: PageId, bytes: &mut Vec<u8>, slot: u32, op: AllocOp) -> Result<(), String> {
    if op == AllocOp::Format {
        let mut fresh = vec![0u8; id.size()];
        AllocPage::init(&mut fresh[..], id, 0);
        *bytes = fresh;
        return Ok(());
    }
    if bytes.is_empty() {
        return Err("the page does not exist and this is not its format record".into());
    }
    if stored_type(bytes) != PageType::Alloc as u16 {
        return Err(format!("page {id} is not an ALLOC page"));
    }
    let mut page = AllocPage::trusted(&mut bytes[..]);
    let bit = u64::from(slot);
    match op {
        AllocOp::Format => unreachable!("handled above"),
        AllocOp::Set => page.set(bit),
        AllocOp::Clear => page.clear(bit),
    }
    .map_err(|e| e.to_string())
}

/// Applies a `LOCATOR` operation (wiki: "LOCATOR operations (DB 18)"): a set or clear first checks the entry holds
/// the logged old value.
fn apply_locator(id: PageId, bytes: &mut Vec<u8>, slot: u32, op: LocatorOp) -> Result<(), String> {
    if let LocatorOp::Format { level, first } = op {
        let mut fresh = vec![0u8; id.size()];
        LocatorPage::init(&mut fresh[..], id, 0, level, first);
        *bytes = fresh;
        return Ok(());
    }
    if bytes.is_empty() {
        return Err("the page does not exist and this is not its format record".into());
    }
    if stored_type(bytes) != PageType::Locator as u16 {
        return Err(format!("page {id} is not a LOCATOR page"));
    }
    let mut page = LocatorPage::trusted(&mut bytes[..]);
    let slot = slot as usize;
    match op {
        LocatorOp::Format { .. } => unreachable!("handled above"),
        LocatorOp::Set { old, new } => page.set(slot, old, new),
        LocatorOp::Clear { old } => page.clear(slot, old),
    }
    .map_err(|e| e.to_string())
}

/// Applies an `ANCHOR` operation (wiki: "ANCHOR operations (DB 18)"): a set field first checks the field holds the
/// logged old value.
fn apply_anchor(id: PageId, bytes: &mut Vec<u8>, slot: u32, op: AnchorOp) -> Result<(), String> {
    if id != anchor_id() {
        return Err(format!("page {id} is not the anchor's place"));
    }
    if op == AnchorOp::Format {
        let mut fresh = vec![0u8; id.size()];
        AnchorPage::init(&mut fresh[..], 0);
        *bytes = fresh;
        return Ok(());
    }
    if bytes.is_empty() {
        return Err("the page does not exist and this is not its format record".into());
    }
    if stored_type(bytes) != PageType::Anchor as u16 {
        return Err(format!("page {id} is not the ANCHOR page"));
    }
    let field = AnchorField::from_slot(slot).ok_or_else(|| format!("no anchor field {slot}"))?;
    let mut page = AnchorPage::trusted(&mut bytes[..]);
    match op {
        AnchorOp::Format => unreachable!("handled above"),
        AnchorOp::Set { old, new } => page.set(field, old, new),
    }
    .map_err(|e| e.to_string())
}

/// Applies a `DOC` operation (wiki: "DOC operations (DB 18)"): a rewrite first checks the page holds the logged old
/// body. The decoder has checked both bodies against the page's ID.
fn apply_doc(id: PageId, bytes: &mut Vec<u8>, op: &DocOp) -> Result<(), String> {
    match op {
        DocOp::Format { body } => {
            let mut fresh = vec![0u8; id.size()];
            DocPage::init(&mut fresh[..], id, 0, body);
            *bytes = fresh;
            Ok(())
        }
        DocOp::Rewrite { old, new } => {
            if bytes.is_empty() {
                return Err("the page does not exist and this is not its format record".into());
            }
            if stored_type(bytes) != PageType::Doc as u16 {
                return Err(format!("page {id} is not a DOC page"));
            }
            DocPage::trusted(&mut bytes[..]).rewrite(old, new)
        }
    }
}

/// Applies a `CSR` operation (wiki: "CSR operations (DB 18)"): a replace first checks the page holds the logged old
/// body. The decoder has checked both bodies against the page's ID.
fn apply_csr(id: PageId, bytes: &mut Vec<u8>, op: &CsrOp) -> Result<(), String> {
    match op {
        CsrOp::Format { body } => {
            let mut fresh = vec![0u8; id.size()];
            CsrPage::init(&mut fresh[..], id, 0, body);
            *bytes = fresh;
            Ok(())
        }
        CsrOp::ReplaceBody { old, new } => {
            if bytes.is_empty() {
                return Err("the page does not exist and this is not its format record".into());
            }
            if stored_type(bytes) != PageType::Csr as u16 {
                return Err(format!("page {id} is not a CSR page"));
            }
            CsrPage::trusted(&mut bytes[..]).replace_body(old, new)
        }
    }
}

/// The change that undoes `change`, or `None` for a format record: undoing a format changes nothing and logs no CLR
/// (the formatted page is left empty and unreferenced). For a `LOCATOR` change, `locator_empty` is the empty entry
/// of the page's level ([`locator_empty`]): a record does not name the level, so a set from empty and its undo, a
/// clear, are told apart by the page.
pub(crate) fn inverse(change: &PageChange, locator_empty: Option<u64>) -> Option<PageChange> {
    let op: PageOp = match &change.op {
        PageOp::Row(op) => match op {
            RowOp::Format => return None,
            RowOp::Insert { new } => RowOp::Delete { old: new.clone() },
            RowOp::Delete { old } => RowOp::Insert { new: old.clone() },
            RowOp::Replace { old, new } => RowOp::Replace {
                old: new.clone(),
                new: old.clone(),
            },
        }
        .into(),
        PageOp::Btree(op) => match op {
            BtreeOp::Format { .. } => return None,
            BtreeOp::Insert { key, value } => BtreeOp::Delete {
                key: key.clone(),
                value: value.clone(),
            },
            BtreeOp::Delete { key, value } => BtreeOp::Insert {
                key: key.clone(),
                value: value.clone(),
            },
            BtreeOp::Replace { key, old, new } => BtreeOp::Replace {
                key: key.clone(),
                old: new.clone(),
                new: old.clone(),
            },
            BtreeOp::Rewrite { old, new } => BtreeOp::Rewrite {
                old: new.clone(),
                new: old.clone(),
            },
            BtreeOp::AppendDelta { delta } => BtreeOp::RemoveDelta {
                delta: delta.clone(),
            },
            BtreeOp::RemoveDelta { delta } => BtreeOp::AppendDelta {
                delta: delta.clone(),
            },
        }
        .into(),
        PageOp::Alloc(op) => match op {
            AllocOp::Format => return None,
            AllocOp::Set => AllocOp::Clear,
            AllocOp::Clear => AllocOp::Set,
        }
        .into(),
        PageOp::Locator(op) => {
            let empty = locator_empty.expect("the caller reads the page's empty entry");
            match *op {
                LocatorOp::Format { .. } => return None,
                // A set from empty is undone by a clear; any other set is set back.
                LocatorOp::Set { old, new } if old == empty => LocatorOp::Clear { old: new },
                LocatorOp::Set { old, new } => LocatorOp::Set { old: new, new: old },
                LocatorOp::Clear { old } => LocatorOp::Set {
                    old: empty,
                    new: old,
                },
            }
            .into()
        }
        PageOp::Anchor(op) => match *op {
            AnchorOp::Format => return None,
            AnchorOp::Set { old, new } => AnchorOp::Set { old: new, new: old }.into(),
        },
        PageOp::Doc(op) => match op {
            DocOp::Format { .. } => return None,
            DocOp::Rewrite { old, new } => DocOp::Rewrite {
                old: new.clone(),
                new: old.clone(),
            }
            .into(),
        },
        PageOp::Csr(op) => match op {
            CsrOp::Format { .. } => return None,
            CsrOp::ReplaceBody { old, new } => CsrOp::ReplaceBody {
                old: new.clone(),
                new: old.clone(),
            }
            .into(),
        },
    };
    Some(PageChange {
        page: change.page,
        slot: change.slot,
        op,
    })
}

/// The empty entry of `LOCATOR` page bytes `bytes` (wiki: "LOCATOR pages"), if they are one.
pub(crate) fn locator_empty(bytes: &[u8]) -> Option<u64> {
    (!bytes.is_empty() && stored_type(bytes) == PageType::Locator as u16)
        .then(|| crossdb_page::locator::empty_entry(LocatorPage::trusted(bytes).level()))
}

/// The page LSN of a page's bytes; 0 for a page that does not exist.
pub(crate) fn page_lsn(bytes: &[u8]) -> u64 {
    if bytes.is_empty() {
        0
    } else {
        // Bytes 16..24 of every page's common header, whatever its type.
        u64::from_le_bytes(bytes[16..24].try_into().expect("8 bytes"))
    }
}

pub(crate) fn set_lsn(bytes: &mut [u8], lsn: u64) {
    crossdb_page::header::set_lsn(bytes, lsn);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_page::doc::{DocFields, encode_body};

    #[test]
    fn doc_changes_redo_and_undo() {
        let id = PageId::new(12, 7).unwrap();
        let fields = DocFields {
            next: None,
            first: id,
            sequence: 0,
        };
        let (a, b) = (
            encode_body(&fields, b"abc"),
            encode_body(&fields, b"longer"),
        );
        let change = |op: DocOp| PageChange {
            page: id,
            slot: 0,
            op: op.into(),
        };
        let format = change(DocOp::Format { body: a.clone() });
        let mut bytes = Vec::new();
        // A rewrite of a page that does not exist is refused.
        let rewrite = change(DocOp::Rewrite {
            old: a.clone(),
            new: b.clone(),
        });
        assert!(apply(id, &mut bytes, &rewrite).is_err());
        apply(id, &mut bytes, &format).unwrap();
        assert_eq!(DocPage::trusted(&bytes[..]).chunk(), b"abc");
        apply(id, &mut bytes, &rewrite).unwrap();
        assert_eq!(DocPage::trusted(&bytes[..]).chunk(), b"longer");
        // Redoing it again finds the wrong old body.
        assert!(apply(id, &mut bytes, &rewrite).is_err());
        let undo = inverse(&rewrite, None).unwrap();
        apply(id, &mut bytes, &undo).unwrap();
        let mut sealed = bytes.clone();
        crossdb_page::header::seal(&mut sealed);
        let p = DocPage::open(&sealed[..], id, 0).unwrap();
        assert_eq!(p.chunk(), b"abc");
        assert_eq!(inverse(&format, None), None);
    }

    #[test]
    fn csr_changes_redo_and_undo() {
        use crossdb_page::csr::{CsrHead, Direction, Neighbour, encode_body};
        let id = PageId::new(12, 8).unwrap();
        let head = CsrHead {
            first_source: 5,
            first_index: 0,
            edge_table: 3,
            direction: Direction::In,
            continues: false,
        };
        let nb = |target, edge| Neighbour { target, edge };
        let a = encode_body(&head, &[vec![nb(1, 10)]]);
        let b = encode_body(&head, &[vec![nb(1, 10), nb(2, 11)], vec![nb(3, 12)]]);
        let change = |op: CsrOp| PageChange {
            page: id,
            slot: 0,
            op: op.into(),
        };
        let format = change(CsrOp::Format { body: a.clone() });
        let replace = change(CsrOp::ReplaceBody {
            old: a.clone(),
            new: b.clone(),
        });
        let mut bytes = Vec::new();
        assert!(apply(id, &mut bytes, &replace).is_err());
        apply(id, &mut bytes, &format).unwrap();
        apply(id, &mut bytes, &replace).unwrap();
        assert_eq!(CsrPage::trusted(&bytes[..]).neighbour_count(), 3);
        assert!(apply(id, &mut bytes, &replace).is_err());
        apply(id, &mut bytes, &inverse(&replace, None).unwrap()).unwrap();
        let mut sealed = bytes.clone();
        crossdb_page::header::seal(&mut sealed);
        let p = CsrPage::open(&sealed[..], id, 0).unwrap();
        assert_eq!(p.lists(), vec![vec![nb(1, 10)]]);
        assert_eq!(inverse(&format, None), None);
        // A replace on a page of another type is refused.
        let mut doc = Vec::new();
        let fields = crossdb_page::doc::DocFields {
            next: None,
            first: id,
            sequence: 0,
        };
        apply(
            id,
            &mut doc,
            &change_doc(id, crossdb_page::doc::encode_body(&fields, b"x")),
        )
        .unwrap();
        assert!(apply(id, &mut doc, &replace).is_err());
    }

    fn change_doc(id: PageId, body: Vec<u8>) -> PageChange {
        PageChange {
            page: id,
            slot: 0,
            op: DocOp::Format { body }.into(),
        }
    }
}
