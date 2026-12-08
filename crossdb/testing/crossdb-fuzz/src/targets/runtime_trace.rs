//! `runtime-trace`: the runtime trace format, version 1, from `crossdb-rt` (DB 3, JAM-730; wiki
//! CrossDB-Runtime-Trace-Format).
//!
//! [`read`] must reject or accept every input without panicking, and an accepted trace must encode back to exactly
//! its bytes (the format has no slack: reserved bytes must be zero) and render as text.
//!
//! The layout (spec-driven mutation) follows the wiki: a 64-byte header and 32-byte records, each ending in the
//! CRC32C of its other bytes, which the fix-up recomputes.

use crossdb_fuzz::mutate::{Endian, Field, FieldKind, Layout};
use crossdb_fuzz::target::Target;
use crossdb_prims::crc32c::crc32c;
use crossdb_rt::trace::{HEADER_SIZE, MAGIC, RECORD_SIZE, read, render_text};

/// The target.
pub const TARGET: Target = Target {
    name: "runtime-trace",
    run,
    dictionary: &[MAGIC],
    layout: Some(Layout { fields, fix }),
    seeds,
    max_len: 16 * 1024,
};

/// The golden files of version 1 (rule 14), used as seeds.
pub const GOLDEN: [&[u8]; 3] = [
    include_bytes!(
        "../../../../crates/crossdb-rt/golden/runtime-trace/v1/mixed-seed7-cores2.cdbtrace"
    ),
    include_bytes!(
        "../../../../crates/crossdb-rt/golden/runtime-trace/v1/mixed-seed8-cores4.cdbtrace"
    ),
    include_bytes!(
        "../../../../crates/crossdb-rt/golden/runtime-trace/v1/timers-seed1-cores1.cdbtrace"
    ),
];

fn seeds() -> Vec<Vec<u8>> {
    GOLDEN.iter().map(|g| g.to_vec()).collect()
}

fn run(d: &[u8]) {
    let Ok((header, records)) = read(d) else {
        return;
    };
    let mut again = header.encode().to_vec();
    for r in &records {
        again.extend_from_slice(&r.encode());
    }
    assert_eq!(
        again, d,
        "an accepted trace does not encode back to its bytes"
    );
    let text = render_text(&header, &records);
    assert!(text.lines().count() > records.len(), "every record renders");
}

fn fields(d: &[u8]) -> Vec<Field> {
    let mut f = Vec::new();
    let mut add = |start: usize, end: usize, kind| {
        if end <= d.len() {
            f.push(Field { start, end, kind });
        }
    };
    let int = FieldKind::Int(Endian::Little);
    add(0, 8, FieldKind::Magic);
    add(8, 12, FieldKind::Magic);
    add(12, 16, FieldKind::Magic);
    add(16, 24, int);
    add(24, 28, int);
    add(28, 60, FieldKind::Bytes);
    add(60, 64, FieldKind::Checksum);
    let mut at = HEADER_SIZE;
    while at + RECORD_SIZE <= d.len() {
        add(at, at + 8, int);
        add(at + 8, at + 9, int);
        add(at + 9, at + 10, FieldKind::Bytes);
        add(at + 10, at + 12, int);
        add(at + 12, at + 16, int);
        add(at + 16, at + 24, int);
        add(at + 24, at + 28, int);
        add(at + 28, at + 32, FieldKind::Checksum);
        at += RECORD_SIZE;
    }
    if at < d.len() && at >= HEADER_SIZE {
        add(at, d.len(), FieldKind::Bytes);
    }
    f
}

fn seal(block: &mut [u8]) {
    let n = block.len() - 4;
    let crc = crc32c(&block[..n]);
    block[n..].copy_from_slice(&crc.to_le_bytes());
}

fn fix(d: &mut [u8]) {
    if d.len() >= HEADER_SIZE {
        seal(&mut d[..HEADER_SIZE]);
    }
    for r in d
        .get_mut(HEADER_SIZE..)
        .unwrap_or(&mut [])
        .as_chunks_mut::<RECORD_SIZE>()
        .0
    {
        seal(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets::check_layout;

    #[test]
    fn the_golden_files_are_read_and_the_layout_matches_them() {
        for g in GOLDEN {
            run(g);
            assert!(read(g).is_ok());
            check_layout(&TARGET, g);
        }
    }
}
