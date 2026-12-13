//! Compressed leaves, codec 1 (wiki: CrossDB-Storage-Format, "Compressed leaves"; DB 18 decisions 41, 42 and 134
//! to 139). The page's bytes `136..136 + z` are one `lz4-block/1` block that decodes to bytes `136..V` of a
//! **virtual node**: an uncompressed leaf of `V` bytes, `page_len ≤ V ≤ 4 · page_len`, whose header fields are the
//! page's own. The **deltas** after the block are changes made since the leaf was compressed; a reader applies them
//! in order.

use std::collections::BTreeMap;

use crossdb_compress::lz4;
use crossdb_prims::format::{FormatError, Problem};

use super::{
    BtreePage, CODEC_AT, CODEC_LZ4, CODEC_NONE, COMPRESSED_AT, DELTAS_AT, IMAGE_AT, LeafKind,
    NodeError, NodeKind, NodeSpec, PageId, SLOT_LEN, SLOTS_AT, check_body, check_value,
    common_prefix, entry_len, round8,
};
use crate::header::{fail, u32_at, zero};

/// The length of a delta's fixed part: operation, reserved, key length, value length, reserved.
pub const DELTA_HEADER_LEN: usize = 16;
/// A compressed leaf's virtual node is at most this many pages long (decision 134).
pub const MAX_IMAGE_PAGES: usize = 4;
/// The largest virtual node length the image-length field allows: `2^32 − 8`.
const MAX_IMAGE_LEN: u64 = (1 << 32) - 8;

const PUT: u8 = 1;
const DELETE: u8 = 2;

/// A change made to a compressed leaf after it was compressed (decision 42). Keys are whole, prefix included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delta {
    /// Insert the entry, or replace the entry with the same key.
    Put { key: Vec<u8>, value: Vec<u8> },
    /// Remove the entry with this key, which must exist.
    Delete { key: Vec<u8> },
}

impl Delta {
    pub fn key(&self) -> &[u8] {
        match self {
            Delta::Put { key, .. } | Delta::Delete { key } => key,
        }
    }

    /// The delta's bytes, as the page and the log's append-delta operation hold them.
    pub fn encode(&self) -> Vec<u8> {
        let (op, key, value): (u8, &[u8], &[u8]) = match self {
            Delta::Put { key, value } => (PUT, key, value),
            Delta::Delete { key } => (DELETE, key, &[]),
        };
        let mut b = vec![0u8; DELTA_HEADER_LEN + round8(key.len()) + round8(value.len())];
        b[0] = op;
        b[4..8].copy_from_slice(&(key.len() as u32).to_le_bytes());
        b[8..12].copy_from_slice(&(value.len() as u32).to_le_bytes());
        b[DELTA_HEADER_LEN..DELTA_HEADER_LEN + key.len()].copy_from_slice(key);
        let at = DELTA_HEADER_LEN + round8(key.len());
        b[at..at + value.len()].copy_from_slice(value);
        b
    }

    /// Decodes the delta at the start of `b`, read from byte `base`, and its length. Checks its own fields only.
    pub fn decode(b: &[u8], base: u64) -> Result<(Delta, usize), FormatError> {
        if b.len() < DELTA_HEADER_LEN {
            return Err(fail(
                base,
                0,
                "delta",
                Problem::Truncated {
                    needed: DELTA_HEADER_LEN as u64,
                    available: b.len() as u64,
                },
            ));
        }
        let op = b[0];
        if op != PUT && op != DELETE {
            return Err(fail(
                base,
                0,
                "delta operation",
                Problem::NotAllowed { value: op.into() },
            ));
        }
        zero(b, 1, 4, base, "delta reserved")?;
        zero(b, 12, 16, base, "delta reserved")?;
        let k = u32_at(b, 4) as usize;
        let v = u32_at(b, 8) as usize;
        if op == DELETE && v != 0 {
            return Err(fail(
                base,
                8,
                "delta value length",
                Problem::NotAllowed { value: v as u64 },
            ));
        }
        let len = DELTA_HEADER_LEN as u64 + round8(k) as u64 + round8(v) as u64;
        if len > b.len() as u64 {
            return Err(fail(
                base,
                4,
                "delta",
                Problem::Truncated {
                    needed: len,
                    available: b.len() as u64,
                },
            ));
        }
        let len = len as usize;
        let key_end = DELTA_HEADER_LEN + k;
        let value_at = DELTA_HEADER_LEN + round8(k);
        zero(b, key_end, value_at, base, "delta padding")?;
        zero(b, value_at + v, len, base, "delta padding")?;
        let key = b[DELTA_HEADER_LEN..key_end].to_vec();
        let delta = if op == PUT {
            Delta::Put {
                key,
                value: b[value_at..value_at + v].to_vec(),
            }
        } else {
            Delta::Delete { key }
        };
        Ok((delta, len))
    }
}

/// The virtual node of a compressed page: the page's bytes `0..136` with codec 0 and the codec fields zeroed, then
/// the decoded image.
fn virtual_node(page: &[u8], image: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(SLOTS_AT + image.len());
    v.extend_from_slice(&page[..SLOTS_AT]);
    v[CODEC_AT] = CODEC_NONE;
    v[COMPRESSED_AT..SLOTS_AT].fill(0);
    v.extend_from_slice(image);
    v
}

/// The header of an uncompressed node, as a spec.
fn spec_of<B: AsRef<[u8]>>(p: &BtreePage<B>) -> NodeSpec {
    NodeSpec {
        kind: p.kind(),
        low: p.low_fence().map(<[u8]>::to_vec),
        high: p.high_fence().map(<[u8]>::to_vec),
        left: p.left(),
        right: p.right(),
        first_child: p.first_child(),
    }
}

/// Applies one delta to a leaf's entries; `false` if it is a delete of a key the entries lack.
fn apply(entries: &mut BTreeMap<Vec<u8>, Vec<u8>>, d: &Delta) -> bool {
    match d {
        Delta::Put { key, value } => {
            entries.insert(key.clone(), value.clone());
            true
        }
        Delta::Delete { key } => entries.remove(key).is_some(),
    }
}

/// Builds an uncompressed node of at least `min` bytes holding `entries` (key order, within the spec's fences).
fn node_with(
    id: PageId,
    lsn: u64,
    spec: &NodeSpec,
    entries: &[(Vec<u8>, Vec<u8>)],
    min: usize,
) -> BtreePage<Vec<u8>> {
    let len = min.max(round8(node_len(spec, entries)));
    let mut n = BtreePage::init_len(vec![0u8; len], id, lsn, spec);
    for (i, (k, v)) in entries.iter().enumerate() {
        n.insert_at(i as u32, k, v)
            .expect("entries in key order, within the fences, and room for them");
    }
    n
}

/// The bytes an uncompressed node with this spec and these entries needs: header, slots, entries and fences.
fn node_len(spec: &NodeSpec, entries: &[(Vec<u8>, Vec<u8>)]) -> usize {
    let low = spec.low.as_deref().map_or(0, <[u8]>::len);
    let high = spec.high.as_deref().map_or(0, <[u8]>::len);
    let p = match (&spec.low, &spec.high) {
        (Some(l), Some(h)) => common_prefix(l, h),
        _ => 0,
    };
    SLOTS_AT
        + entries
            .iter()
            .map(|(k, v)| SLOT_LEN + entry_len(k.len() - p, v.len()))
            .sum::<usize>()
        + round8(low)
        + round8(high)
}

/// Builds compressed leaf `id` holding `entries` (whole keys, in key order, within the spec's fences), with no
/// deltas, keeping at least `reserve` bytes free for them (decision 137). `None` when the virtual node would pass
/// [`MAX_IMAGE_PAGES`] pages or the compressed image and the reserve would not fit the page. Seal it before writing
/// it.
///
/// Panics if the spec is not a leaf's, or the entries are out of order or outside the fences.
pub fn build_compressed(
    id: PageId,
    lsn: u64,
    spec: &NodeSpec,
    entries: &[(Vec<u8>, Vec<u8>)],
    reserve: usize,
) -> Option<BtreePage<Vec<u8>>> {
    assert!(
        matches!(spec.kind, NodeKind::Leaf(_)),
        "only a leaf is compressed"
    );
    let page_len = id.size();
    let v = page_len.max(round8(node_len(spec, entries)));
    if v > MAX_IMAGE_PAGES * page_len || v as u64 > MAX_IMAGE_LEN {
        return None;
    }
    let node = node_with(id, lsn, spec, entries, v);
    let block = lz4::compress(&node.bytes()[SLOTS_AT..]);
    if SLOTS_AT + round8(block.len()) + reserve > page_len {
        return None;
    }
    let mut page = vec![0u8; page_len];
    page[..SLOTS_AT].copy_from_slice(&node.bytes()[..SLOTS_AT]);
    page[CODEC_AT] = CODEC_LZ4;
    page[COMPRESSED_AT..COMPRESSED_AT + 4].copy_from_slice(&(block.len() as u32).to_le_bytes());
    page[DELTAS_AT..DELTAS_AT + 4].copy_from_slice(&0u32.to_le_bytes());
    page[IMAGE_AT..IMAGE_AT + 4].copy_from_slice(&(v as u32).to_le_bytes());
    page[SLOTS_AT..SLOTS_AT + block.len()].copy_from_slice(&block);
    Some(BtreePage { buf: page })
}

impl<B: AsRef<[u8]>> BtreePage<B> {
    /// The virtual node's length `V` of a compressed leaf; the page's length for an uncompressed node.
    pub fn image_len(&self) -> usize {
        match self.codec() {
            CODEC_LZ4 => u32_at(self.bytes(), IMAGE_AT) as usize,
            _ => self.bytes().len(),
        }
    }

    /// The compressed image's length `z`; zero for an uncompressed node.
    pub fn compressed_len(&self) -> usize {
        u32_at(self.bytes(), COMPRESSED_AT) as usize
    }

    pub fn delta_count(&self) -> u32 {
        u32_at(self.bytes(), DELTAS_AT)
    }

    /// The offset of each delta, and the end of the delta area.
    fn delta_offsets(&self) -> (Vec<usize>, usize) {
        let mut at = SLOTS_AT + round8(self.compressed_len());
        let b = self.bytes();
        let offsets = (0..self.delta_count())
            .map(|_| {
                let here = at;
                at += DELTA_HEADER_LEN
                    + round8(u32_at(b, at + 4) as usize)
                    + round8(u32_at(b, at + 8) as usize);
                here
            })
            .collect();
        (offsets, at)
    }

    /// The deltas of a compressed leaf, in order; none for an uncompressed node.
    pub fn deltas(&self) -> Vec<Delta> {
        let (offsets, _) = self.delta_offsets();
        offsets
            .into_iter()
            .map(|at| {
                Delta::decode(&self.bytes()[at..], at as u64)
                    .expect("a checked delta")
                    .0
            })
            .collect()
    }

    /// Bytes a compressed leaf's deltas take, headers included; 0 for an uncompressed node.
    pub fn delta_used(&self) -> usize {
        self.delta_offsets().1 - (SLOTS_AT + round8(self.compressed_len()))
    }

    /// Bytes free after a compressed leaf's delta area: the longest delta it can still take.
    pub fn delta_free(&self) -> usize {
        self.bytes().len() - self.delta_offsets().1
    }

    /// A compressed leaf's virtual node, without its deltas, as an uncompressed node of `V` bytes; a copy of the
    /// node itself when it is uncompressed.
    pub fn image(&self) -> BtreePage<Vec<u8>> {
        if self.codec() != CODEC_LZ4 {
            return BtreePage {
                buf: self.bytes().to_vec(),
            };
        }
        let z = self.compressed_len();
        let image = lz4::decompress(
            &self.bytes()[SLOTS_AT..SLOTS_AT + z],
            self.image_len() - SLOTS_AT,
        )
        .expect("a checked compressed image");
        BtreePage {
            buf: virtual_node(self.bytes(), &image),
        }
    }

    /// The node as an uncompressed node: for a compressed leaf, its virtual node with the deltas applied, at least
    /// `V` bytes long (longer when the deltas need it). Its ID, LSN, header and entries are the leaf's; it is for
    /// reading only and is never written.
    pub fn decoded(&self) -> BtreePage<Vec<u8>> {
        let image = self.image();
        if self.delta_count() == 0 {
            return image;
        }
        let entries = self.leaf_entries();
        node_with(
            self.id(),
            self.header().lsn,
            &spec_of(&image),
            &entries,
            image.bytes().len(),
        )
    }

    /// Every entry's whole key and value in key order, deltas applied for a compressed leaf.
    pub fn leaf_entries(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        if self.codec() != CODEC_LZ4 {
            return self.entries().map(|(k, v)| (k, v.to_vec())).collect();
        }
        let mut entries: BTreeMap<Vec<u8>, Vec<u8>> = self
            .image()
            .entries()
            .map(|(k, v)| (k, v.to_vec()))
            .collect();
        for d in self.deltas() {
            apply(&mut entries, &d);
        }
        entries.into_iter().collect()
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> BtreePage<B> {
    /// Appends `delta` to a compressed leaf: how a write changes it, and how the log redoes an append-delta
    /// (decision 135). Refused, leaving the page unchanged, when the node is uncompressed, the key or value does not
    /// fit the leaf's kind, the key is outside the fences, a delete's key is absent, or there is no room.
    pub fn append_delta(&mut self, delta: &Delta) -> Result<(), NodeError> {
        if self.codec() != CODEC_LZ4 {
            return Err(NodeError::Plain);
        }
        match delta {
            Delta::Put { key, value } => self.check_kind_entry(key, value)?,
            Delta::Delete { key } => {
                if let NodeKind::Leaf(k) = self.kind()
                    && k.key_len().is_some_and(|n| key.len() != n)
                {
                    return Err(NodeError::Key { len: key.len() });
                }
            }
        }
        let decoded = self.decoded();
        if !decoded.covers(delta.key()) {
            return Err(NodeError::Order { slot: 0 });
        }
        if matches!(delta, Delta::Delete { .. }) && decoded.search(delta.key()).is_err() {
            return Err(NodeError::Absent);
        }
        let bytes = delta.encode();
        let end = self.delta_offsets().1;
        let available = self.bytes().len() - end;
        if bytes.len() > available {
            return Err(NodeError::Full {
                needed: bytes.len(),
                available,
            });
        }
        let count = self.delta_count();
        self.b()[end..end + bytes.len()].copy_from_slice(&bytes);
        self.set_u32(DELTAS_AT, count + 1);
        Ok(())
    }

    /// Removes a compressed leaf's last delta, which must be `delta`: how the log undoes an append-delta.
    pub fn remove_last_delta(&mut self, delta: &Delta) -> Result<(), NodeError> {
        if self.codec() != CODEC_LZ4 {
            return Err(NodeError::Plain);
        }
        let (offsets, end) = self.delta_offsets();
        let Some(&last) = offsets.last() else {
            return Err(NodeError::LastDelta);
        };
        if self.bytes()[last..end] != delta.encode()[..] {
            return Err(NodeError::LastDelta);
        }
        let count = self.delta_count();
        self.b()[last..end].fill(0);
        self.set_u32(DELTAS_AT, count - 1);
        Ok(())
    }
}

/// Checks a compressed leaf (codec 1, level 0) whose common header has passed, read from byte `base`. Errors in the
/// virtual node's bytes `136..V` are reported at the compressed image's first byte, with the virtual node's field.
pub(super) fn check(page: &[u8], id: PageId, base: u64) -> Result<(), FormatError> {
    let len = page.len();
    let v = u32_at(page, IMAGE_AT) as u64;
    if v < len as u64
        || v > (MAX_IMAGE_PAGES * len) as u64
        || v > MAX_IMAGE_LEN
        || !v.is_multiple_of(8)
    {
        return Err(fail(
            base,
            IMAGE_AT,
            "image length",
            Problem::NotAllowed { value: v },
        ));
    }
    let v = v as usize;
    zero(page, IMAGE_AT + 4, SLOTS_AT, base, "reserved")?;
    let z = u32_at(page, COMPRESSED_AT) as usize;
    if z == 0 || (SLOTS_AT + round8(z)) as u64 > len as u64 {
        return Err(fail(
            base,
            COMPRESSED_AT,
            "compressed length",
            Problem::NotAllowed { value: z as u64 },
        ));
    }
    zero(page, SLOTS_AT + z, SLOTS_AT + round8(z), base, "padding")?;
    let image = lz4::decompress(&page[SLOTS_AT..SLOTS_AT + z], v - SLOTS_AT).map_err(|e| {
        fail(
            base,
            SLOTS_AT + e.offset,
            "compressed image",
            Problem::NotAllowed {
                value: e.offset as u64,
            },
        )
    })?;
    let node = virtual_node(page, &image);
    check_body(&node, id, base).map_err(|mut e| {
        if e.offset >= base + SLOTS_AT as u64 {
            e.offset = base + SLOTS_AT as u64;
        }
        e
    })?;
    let node = BtreePage::trusted(&node[..]);
    let NodeKind::Leaf(kind) = node.kind() else {
        unreachable!("a level-0 node is a leaf");
    };
    let mut entries: BTreeMap<Vec<u8>, Vec<u8>> =
        node.entries().map(|(k, v)| (k, v.to_vec())).collect();
    let mut at = SLOTS_AT + round8(z);
    for n in 0..u32_at(page, DELTAS_AT) {
        let (delta, dlen) = Delta::decode(&page[at..], base + at as u64)?;
        let key = delta.key();
        let bad_key = !node.covers(key)
            || (kind == LeafKind::Directory || kind == LeafKind::CoAccess)
                && kind.key_len().is_some_and(|k| k != key.len());
        if bad_key {
            return Err(fail(
                base,
                at + DELTA_HEADER_LEN,
                "delta key",
                Problem::NotAllowed { value: n.into() },
            ));
        }
        if let Delta::Put { value, .. } = &delta {
            check_value(
                NodeKind::Leaf(kind),
                id.class(),
                key.len(),
                value,
                base + (at + DELTA_HEADER_LEN + round8(key.len())) as u64,
            )?;
        }
        if !apply(&mut entries, &delta) {
            return Err(fail(
                base,
                at + DELTA_HEADER_LEN,
                "delta key",
                Problem::NotAllowed { value: n.into() },
            ));
        }
        at += dlen;
    }
    zero(page, at, len, base, "free space")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::PageError;
    use crate::header::seal;

    fn id() -> PageId {
        PageId::new(12, 5).unwrap()
    }

    fn spec() -> NodeSpec {
        NodeSpec {
            kind: NodeKind::Leaf(LeafKind::Secondary),
            low: Some(b"key 0".to_vec()),
            high: Some(b"key 9".to_vec()),
            left: Some(PageId::new(12, 4).unwrap()),
            right: Some(PageId::new(12, 6).unwrap()),
            first_child: None,
        }
    }

    fn key(n: u32) -> Vec<u8> {
        format!("key 1{n:06}").into_bytes()
    }

    /// `n` entries with compressible values: the UID, then 24 bytes of a repeated pattern.
    fn entries(n: u32) -> Vec<(Vec<u8>, Vec<u8>)> {
        (0..n)
            .map(|i| {
                let mut v = u64::from(i).to_le_bytes().to_vec();
                v.extend_from_slice(&[0xAB; 24]);
                (key(i), v)
            })
            .collect()
    }

    fn sealed(mut p: BtreePage<Vec<u8>>) -> Vec<u8> {
        p.seal();
        p.into_inner()
    }

    fn open(b: Vec<u8>) -> BtreePage<Vec<u8>> {
        BtreePage::open(b, id(), 0).unwrap()
    }

    fn field(b: Vec<u8>) -> (u64, &'static str) {
        match BtreePage::open(b, id(), 0) {
            Err(PageError::Format { error, .. }) => (error.offset, error.field),
            other => panic!("{other:?}"),
        }
    }

    fn put(i: u32, tag: u8) -> Delta {
        Delta::Put {
            key: key(i),
            value: vec![tag; 8],
        }
    }

    #[test]
    fn a_compressed_leaf_holds_more_than_a_page_and_reads_back() {
        // 4 KiB pages; 250 entries of 56 bytes each (slot 8, entry header 8, 7-byte suffix padded to 8, value 32)
        // need 14,152 bytes with the header and fences: more than three pages. They compress to about 3 KiB.
        let all = entries(250);
        let p = build_compressed(id(), 7, &spec(), &all, 512).expect("fits");
        assert_eq!(p.codec(), CODEC_LZ4);
        assert!(p.image_len() > 3 * 4096 && p.image_len() <= 4 * 4096);
        assert!(p.delta_free() >= 512);
        let p = open(sealed(p));
        assert_eq!(p.entry_count(), 250);
        assert_eq!(p.leaf_entries(), all);
        let d = p.decoded();
        assert_eq!(d.low_fence(), Some(&b"key 0"[..]));
        assert_eq!(d.search(&key(150)), Ok(150));
        assert_eq!(d.left(), Some(PageId::new(12, 4).unwrap()));
        assert_eq!(d.id(), id());
        assert_eq!(d.header().lsn, 7);
    }

    #[test]
    fn build_refuses_more_than_four_pages_and_incompressible_entries() {
        assert!(build_compressed(id(), 0, &spec(), &entries(400), 0).is_none());
        // Pseudo-random values do not compress, so they and the reserve do not fit one page.
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let random: Vec<_> = (0..100)
            .map(|i| {
                let v: Vec<u8> = (0..48)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        x as u8
                    })
                    .collect();
                (key(i), v)
            })
            .collect();
        assert!(build_compressed(id(), 0, &spec(), &random, 512).is_none());
        // A small leaf's virtual node is the page's length.
        let p = build_compressed(id(), 0, &spec(), &entries(3), 0).unwrap();
        assert_eq!(p.image_len(), 4096);
    }

    #[test]
    fn deltas_put_replace_and_delete_and_their_undo_restores_the_bytes() {
        let all = entries(200);
        let base = sealed(build_compressed(id(), 1, &spec(), &all, 1024).unwrap());
        let mut p = BtreePage::trusted(base.clone());
        let new_key = Delta::Put {
            key: b"key 1000050x".to_vec(),
            value: vec![1; 8],
        };
        let steps = [
            new_key.clone(),
            put(3, 2),
            Delta::Delete { key: key(4) },
            Delta::Delete {
                key: b"key 1000050x".to_vec(),
            },
        ];
        let mut before = Vec::new();
        for d in &steps {
            before.push(p.bytes().to_vec());
            p.append_delta(d).unwrap();
        }
        assert_eq!(p.delta_count(), 4);
        assert_eq!(p.deltas(), steps);
        let mut want: BTreeMap<_, _> = all.iter().cloned().collect();
        want.insert(key(3), vec![2; 8]);
        want.remove(&key(4));
        let reread = open(sealed(p.clone()));
        assert_eq!(reread.leaf_entries(), want.into_iter().collect::<Vec<_>>());
        assert_eq!(reread.decoded().search(&key(4)), Err(4));
        for d in steps.iter().rev() {
            p.remove_last_delta(d).unwrap();
            assert_eq!(p.bytes()[72..], before.pop().unwrap()[72..]);
        }
        assert_eq!(p.bytes()[72..], base[72..]);
    }

    #[test]
    fn delta_refusals_leave_the_page_unchanged() {
        let mut p = build_compressed(id(), 1, &spec(), &entries(10), 64).unwrap();
        let mut plain = BtreePage::init(vec![0u8; 4096], id(), 0, &spec());
        assert_eq!(plain.append_delta(&put(1, 1)), Err(NodeError::Plain));
        assert_eq!(plain.remove_last_delta(&put(1, 1)), Err(NodeError::Plain));
        let before = p.bytes().to_vec();
        assert_eq!(
            p.append_delta(&Delta::Delete { key: key(99) }),
            Err(NodeError::Absent)
        );
        assert_eq!(
            p.append_delta(&Delta::Put {
                key: b"key 9".to_vec(),
                value: vec![0; 8]
            }),
            Err(NodeError::Order { slot: 0 })
        );
        assert_eq!(
            p.append_delta(&Delta::Put {
                key: key(1),
                value: vec![0; 3]
            }),
            Err(NodeError::Value { len: 3 })
        );
        assert_eq!(p.remove_last_delta(&put(1, 1)), Err(NodeError::LastDelta));
        assert_eq!(p.bytes(), &before[..]);
        // Fill the delta area until a put no longer fits.
        let mut n = 0;
        let full = loop {
            match p.append_delta(&put(n % 10, n as u8)) {
                Ok(()) => n += 1,
                Err(e) => break e,
            }
        };
        assert!(matches!(full, NodeError::Full { needed: 40, available } if available < 40));
        assert!(n > 1);
        assert_eq!(p.remove_last_delta(&put(0, 0)), Err(NodeError::LastDelta));
        let last = n - 1;
        assert_eq!(p.remove_last_delta(&put(last % 10, last as u8)), Ok(()));
    }

    #[test]
    fn every_compressed_leaf_rule_is_checked_with_its_offset_and_field() {
        let good = || {
            let mut p = build_compressed(id(), 1, &spec(), &entries(50), 256).unwrap();
            p.append_delta(&Delta::Delete { key: key(2) }).unwrap();
            p
        };
        let delta_at = SLOTS_AT + round8(good().compressed_len());
        let with = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = good().into_inner();
            f(&mut b);
            seal(&mut b);
            b
        };
        assert!(BtreePage::open(with(&|_| {}), id(), 0).is_ok());
        let set =
            |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        assert_eq!(field(with(&|b| set(b, 128, 4088))), (128, "image length"));
        assert_eq!(
            field(with(&|b| set(b, 128, 5 * 4096))),
            (128, "image length")
        );
        assert_eq!(field(with(&|b| set(b, 128, 4100))), (128, "image length"));
        assert_eq!(field(with(&|b| b[134] = 1)), (134, "reserved"));
        assert_eq!(field(with(&|b| set(b, 120, 0))), (120, "compressed length"));
        assert_eq!(
            field(with(&|b| set(b, 120, 4096))),
            (120, "compressed length")
        );
        // A codec-1 inner node is refused.
        assert_eq!(field(with(&|b| b[72] = 1)), (73, "leaf kind"));
        // A wrong image length makes the block decode to the wrong size.
        assert_eq!(
            field(with(&|b| set(b, 128, 4 * 4096))).1,
            "compressed image"
        );
        // A corrupt literal inside the image fails the virtual node's checks, reported at the image's first byte.
        let p = good();
        let mut image = p.image().into_inner();
        image[SLOTS_AT] ^= 0x40;
        let mut bad = p.into_inner();
        let block = lz4::compress(&image[SLOTS_AT..]);
        bad[SLOTS_AT..].fill(0);
        bad[SLOTS_AT..SLOTS_AT + block.len()].copy_from_slice(&block);
        bad[120..124].copy_from_slice(&(block.len() as u32).to_le_bytes());
        bad[124..128].fill(0);
        seal(&mut bad);
        assert_eq!(field(bad), (SLOTS_AT as u64, "suffix length"));
        assert_eq!(
            field(with(&|b| b[delta_at] = 3)),
            (delta_at as u64, "delta operation")
        );
        assert_eq!(
            field(with(&|b| b[delta_at + 1] = 1)),
            (delta_at as u64 + 1, "delta reserved")
        );
        assert_eq!(
            field(with(&|b| b[delta_at + 16] = b'z')),
            (delta_at as u64 + 16, "delta key")
        );
        // A second delete of the same key names a key no longer there.
        let twice = {
            let mut p = good();
            let d = Delta::Delete { key: key(2) };
            let at = p.delta_offsets().1;
            let bytes = d.encode();
            p.b()[at..at + bytes.len()].copy_from_slice(&bytes);
            p.set_u32(DELTAS_AT, 2);
            (p.into_inner(), at)
        };
        let (mut b, at) = twice;
        seal(&mut b);
        assert_eq!(field(b), (at as u64 + 16, "delta key"));
        assert_eq!(field(with(&|b| b[4090] = 1)), (4090, "free space"));
        assert_eq!(field(with(&|b| set(b, 124, 2))).1, "delta operation");
    }

    #[test]
    fn same_node_compares_entries_after_deltas() {
        let all = entries(20);
        let a = build_compressed(id(), 1, &spec(), &all, 256).unwrap();
        let mut changed = all.clone();
        changed[3].1 = vec![9; 8];
        let mut b = build_compressed(id(), 1, &spec(), &changed, 256).unwrap();
        assert!(!super::super::same_node(id(), a.body(), b.body()));
        b.append_delta(&Delta::Put {
            key: all[3].0.clone(),
            value: all[3].1.clone(),
        })
        .unwrap();
        assert!(super::super::same_node(id(), a.body(), b.body()));
        let plain = BtreePage::init(vec![0u8; 4096], id(), 1, &spec());
        assert!(!super::super::same_node(id(), a.body(), plain.body()));
    }
}
