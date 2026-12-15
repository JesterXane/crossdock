//! The object directory (wiki: CrossDB-Storage-Format, "The object directory"; DB 18 decisions 77, 79 to 81): a
//! B+tree of leaf kind 4, rooted at the anchor's field 2, from each object ID to its tree's root page and kind.

use crossdb_page::anchor::AnchorField;
use crossdb_page::btree::{DIRECTORY_KIND_AT, DIRECTORY_VALUE_LEN, directory_value_ok};
use crossdb_page::{LeafKind, PageId};

use crate::anchor;
use crate::error::AccessError;
use crate::pages::{Pages, PagesMut};
use std::ops::Bound;

use crate::scan::Direction;
use crate::tree::Btree;

/// The size class of the directory's nodes: 16 KiB, the default node size (decision 20).
pub const DIRECTORY_CLASS: u8 = 14;

/// What kind of tree an object is (decision 79).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ObjectKind {
    /// A table's primary tree.
    Primary = 1,
    /// A secondary index.
    Secondary = 2,
    /// A co-access tree.
    CoAccess = 3,
    /// A secondary index being built online (decision 124): it becomes [`ObjectKind::Secondary`] when it is ready,
    /// and its pages are freed when the database opens.
    Building = 4,
    /// An adjacency index's delta (decisions 49 and 233).
    AdjacencyDelta = 5,
    /// An adjacency index's directory of `CSR` pages (decisions 57 and 232).
    AdjacencyDirectory = 6,
    /// A key-value table's tree (decisions 53 and 251).
    KeyValue = 7,
}

impl ObjectKind {
    pub fn from_u8(v: u8) -> Option<ObjectKind> {
        match v {
            1 => Some(ObjectKind::Primary),
            2 => Some(ObjectKind::Secondary),
            3 => Some(ObjectKind::CoAccess),
            4 => Some(ObjectKind::Building),
            5 => Some(ObjectKind::AdjacencyDelta),
            6 => Some(ObjectKind::AdjacencyDirectory),
            7 => Some(ObjectKind::KeyValue),
            _ => None,
        }
    }

    /// The leaf kind of the object's tree.
    pub fn leaf_kind(self) -> LeafKind {
        match self {
            ObjectKind::Primary => LeafKind::Primary,
            ObjectKind::Secondary | ObjectKind::Building => LeafKind::Secondary,
            ObjectKind::CoAccess => LeafKind::CoAccess,
            ObjectKind::AdjacencyDelta => LeafKind::AdjacencyDelta,
            ObjectKind::AdjacencyDirectory => LeafKind::AdjacencyDirectory,
            ObjectKind::KeyValue => LeafKind::KeyValue,
        }
    }
}

/// One object: its root page and kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Object {
    pub root: PageId,
    pub kind: ObjectKind,
}

impl Object {
    /// The object's tree.
    pub fn tree(&self) -> Btree {
        Btree::open(self.root, self.kind.leaf_kind())
    }
}

fn encode(o: &Object) -> Vec<u8> {
    let mut v = vec![0u8; DIRECTORY_VALUE_LEN];
    v[..8].copy_from_slice(&o.root.raw().to_le_bytes());
    v[DIRECTORY_KIND_AT] = o.kind as u8;
    v
}

fn decode(at: PageId, v: &[u8]) -> Result<Object, AccessError> {
    let bad = || AccessError::corrupt(at, "an object directory entry is not a valid value");
    if !directory_value_ok(v) {
        return Err(bad());
    }
    let root = PageId::from_raw(u64::from_le_bytes(v[..8].try_into().expect("8 bytes")))
        .ok_or_else(bad)?;
    let kind = ObjectKind::from_u8(v[DIRECTORY_KIND_AT]).ok_or_else(bad)?;
    Ok(Object { root, kind })
}

/// The object directory of a database.
pub struct ObjectDirectory;

impl ObjectDirectory {
    fn tree<P: Pages>(p: &P) -> Result<Option<Btree>, AccessError> {
        Ok(anchor::root(p, AnchorField::ObjectDirectory)?
            .map(|r| Btree::open(r, LeafKind::Directory)))
    }

    /// The directory's tree, created (and named in the anchor) when the database has none yet.
    fn tree_or_create<W: PagesMut>(w: &mut W) -> Result<Btree, AccessError> {
        Ok(match Self::tree(w)? {
            Some(t) => t,
            None => {
                let t = Btree::create(w, DIRECTORY_CLASS, LeafKind::Directory)?;
                anchor::set(w, AnchorField::ObjectDirectory, t.root().raw())?;
                t
            }
        })
    }

    /// Creates an empty tree of `kind` with nodes of size class `class`, gives it a new object ID and records it.
    /// Returns the ID and the object.
    pub fn create<W: PagesMut>(
        w: &mut W,
        kind: ObjectKind,
        class: u8,
    ) -> Result<(u64, Object), AccessError> {
        let dir = Self::tree_or_create(w)?;
        let id = anchor::new_object_id(w)?;
        let tree = Btree::create(w, class, kind.leaf_kind())?;
        let object = Object {
            root: tree.root(),
            kind,
        };
        dir.insert(w, &id.to_be_bytes(), &encode(&object))?;
        Ok((id, object))
    }

    /// Gives an existing tree a new object ID and records it as `object`. Returns the ID.
    pub fn register<W: PagesMut>(w: &mut W, object: Object) -> Result<u64, AccessError> {
        let dir = Self::tree_or_create(w)?;
        let id = anchor::new_object_id(w)?;
        dir.insert(w, &id.to_be_bytes(), &encode(&object))?;
        Ok(id)
    }

    /// Records object `id` as `object` (a new root or kind) and returns what it was; `None`, and no change, when the
    /// directory has no such object.
    pub fn set<W: PagesMut>(
        w: &mut W,
        id: u64,
        object: Object,
    ) -> Result<Option<Object>, AccessError> {
        let Some(dir) = Self::tree(w)? else {
            return Ok(None);
        };
        dir.update(w, &id.to_be_bytes(), &encode(&object))?
            .map(|v| decode(dir.root(), &v))
            .transpose()
    }

    /// Object `id`; `None` when the directory has no such object.
    pub fn get<P: Pages>(p: &P, id: u64) -> Result<Option<Object>, AccessError> {
        let Some(dir) = Self::tree(p)? else {
            return Ok(None);
        };
        dir.get(p, &id.to_be_bytes())?
            .map(|v| decode(dir.root(), &v))
            .transpose()
    }

    /// Removes object `id` from the directory and returns it; `None` when absent. Its tree's pages are the caller's
    /// to free.
    pub fn remove<W: PagesMut>(w: &mut W, id: u64) -> Result<Option<Object>, AccessError> {
        let Some(dir) = Self::tree(w)? else {
            return Ok(None);
        };
        dir.delete(w, &id.to_be_bytes())?
            .map(|v| decode(dir.root(), &v))
            .transpose()
    }

    /// Every object, in ID order.
    pub fn list<P: Pages>(p: &P) -> Result<Vec<(u64, Object)>, AccessError> {
        let Some(dir) = Self::tree(p)? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for item in dir.scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)? {
            let (k, v) = item?;
            let id =
                u64::from_be_bytes(k.as_slice().try_into().map_err(|_| {
                    AccessError::corrupt(dir.root(), "an object ID is not 8 bytes")
                })?);
            out.push((id, decode(dir.root(), &v)?));
        }
        Ok(out)
    }
}
