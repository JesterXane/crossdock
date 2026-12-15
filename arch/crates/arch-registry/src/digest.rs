//! The registry digest (wiki ARCH-Registry-Format, "The digest"): XXH3-64, seed 0, over one canonical line per record
//! in id byte order.

use crate::model::Instance;

/// The canonical line of a record: `<id> <incarnation> <revision> <effective status>` and LF.
pub fn line(i: &Instance) -> String {
    format!(
        "{} {} {} {}\n",
        i.id,
        i.incarnation,
        i.revision,
        i.effective().name()
    )
}

/// The digest of `records`, which must be in id byte order.
pub fn digest<'a>(records: impl IntoIterator<Item = &'a Instance>) -> u64 {
    let mut text = String::new();
    for r in records {
        text.push_str(&line(r));
    }
    crossdb_prims::xxhash::xxh3_64(text.as_bytes(), 0)
}

/// `0x` and 16 lower-case hex digits.
pub fn show(d: u64) -> String {
    format!("0x{d:016x}")
}
