//! Spill files, `exec-spill/1` (DB 41 decisions 7 and 27; wiki CrossDB-Storage-Format, "Executor spill files
//! (DB 41)").
//!
//! An operator whose grant runs out writes batches to a spill file and reads them back later. The files live in DB
//! 14's `spill/` directory as `query-<id>.<n>`, so the buffer pool's open and close delete any left behind; a
//! [`SpillDir`] deletes its own files when the query ends, however it ends.
//!
//! A file is a 48-byte header, then blocks, one batch each:
//!
//! - header: DB 10's file prefix (magic `CDBXSPL1`, `crc32c/1`, file version 1, header length 48), the query id
//!   (`u64`), the file number (`u32`) and the column count (`u32`);
//! - block header (24 bytes): the row count (`u32`), the column count (`u32`), the body length (`u64`), the body's
//!   `crc32c/1` (`u32`) and 4 zero bytes;
//! - body: per column, its physical kind (`u8`), the validity bitmask (`⌈rows / 64⌉` little-endian `u64` words, DB
//!   4's layout), then its values in the vector layout (little-endian): fixed-width arrays; `TIMETZ` and
//!   `TIMESTAMPTZ` as the `i64` array then the `i16` array; views as 16-byte views whose out-of-line bytes are at an
//!   offset into the column's data area (buffer 0), then the data length (`u64`) and the data; element indexes as
//!   `u32`s. Then the block's graph elements: their count (`u32`), and each as its graph (`u64`), label (`u32`), key
//!   length (`u32`) and key bytes.
//!
//! No other version is read: a file with another version or magic is an error (decision 7).

use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crossdb_prims::crc32c::crc32c;
use crossdb_prims::format::{CURRENT_EPOCH, Checksum, FilePrefix, Problem};
use crossdb_types::ty::Type;
use crossdb_types::value::GraphElement;

use crate::error::{ExecError, Result};
use crate::vector::{Batch, Data, Elements, INLINE_LEN, Validity, Vector, View, Views};

/// The subdirectory of the data directory that holds spill files (DB 14's `spill/`).
pub const DIR: &str = "spill";
pub const MAGIC: &[u8; 8] = b"CDBXSPL1";
pub const VERSION: u16 = 1;
pub const CHECKSUM: Checksum = Checksum::Crc32c;
pub const HEADER_LEN: u16 = 48;
pub const BLOCK_HEADER_LEN: usize = 24;

fn io_err(what: &str, e: std::io::Error) -> ExecError {
    ExecError::spill_io(format!("{what}: {e}"))
}

fn bad(what: impl Into<String>) -> ExecError {
    ExecError::spill_io(format!("the spill file is damaged: {}", what.into()))
}

/// A query's spill files: created on demand under `<dir>/query-<id>.<n>`, deleted when the last handle is dropped.
#[derive(Clone, Debug)]
pub struct SpillDir(Arc<DirInner>);

#[derive(Debug)]
struct DirInner {
    dir: PathBuf,
    query: u64,
    next: AtomicU32,
    files: Mutex<Vec<PathBuf>>,
    bytes: AtomicU64,
    count: AtomicU64,
}

impl Drop for DirInner {
    fn drop(&mut self) {
        let files = std::mem::take(self.files.get_mut().unwrap_or_else(|p| p.into_inner()));
        for f in files {
            let _ = fs::remove_file(f);
        }
    }
}

impl SpillDir {
    /// The spill files of query `query` in `dir` (normally `<data dir>/spill`), which is created if missing.
    pub fn new(dir: impl Into<PathBuf>, query: u64) -> SpillDir {
        SpillDir(Arc::new(DirInner {
            dir: dir.into(),
            query,
            next: AtomicU32::new(0),
            files: Mutex::new(Vec::new()),
            bytes: AtomicU64::new(0),
            count: AtomicU64::new(0),
        }))
    }

    pub fn dir(&self) -> &Path {
        &self.0.dir
    }

    /// Files created so far (telemetry).
    pub fn files_created(&self) -> u64 {
        self.0.count.load(Ordering::Relaxed)
    }

    /// Bytes written so far (telemetry).
    pub fn bytes_written(&self) -> u64 {
        self.0.bytes.load(Ordering::Relaxed)
    }

    /// The files that exist now.
    pub fn live_files(&self) -> Vec<PathBuf> {
        self.0
            .files
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// A new spill file for batches of `types`.
    pub fn create(&self, types: &[Type]) -> Result<SpillWriter> {
        fs::create_dir_all(&self.0.dir).map_err(|e| io_err("creating the spill directory", e))?;
        let n = self.0.next.fetch_add(1, Ordering::Relaxed);
        let path = self.0.dir.join(format!("query-{}.{n}", self.0.query));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| io_err("creating a spill file", e))?;
        self.0
            .files
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(path.clone());
        self.0.count.fetch_add(1, Ordering::Relaxed);
        let mut w = SpillWriter {
            dir: self.clone(),
            path,
            out: BufWriter::new(file),
            types: types.to_vec(),
            blocks: 0,
            rows: 0,
            bytes: 0,
        };
        let header = encode_header(self.0.query, n, types.len() as u32);
        w.write(&header)?;
        Ok(w)
    }

    fn remove(&self, path: &Path) {
        let _ = fs::remove_file(path);
        self.0
            .files
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|p| p != path);
    }
}

/// The 48-byte header of a spill file.
pub fn encode_header(query: u64, file: u32, columns: u32) -> Vec<u8> {
    let mut out = vec![0u8; usize::from(HEADER_LEN)];
    out[32..40].copy_from_slice(&query.to_le_bytes());
    out[40..44].copy_from_slice(&file.to_le_bytes());
    out[44..48].copy_from_slice(&columns.to_le_bytes());
    FilePrefix {
        magic: *MAGIC,
        version: VERSION,
        header_len: HEADER_LEN,
        write_epoch: CURRENT_EPOCH,
    }
    .write(&mut out, CHECKSUM);
    out
}

/// What a spill file's header says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub query: u64,
    pub file: u32,
    pub columns: u32,
}

/// Checks a header (its first [`HEADER_LEN`] bytes).
pub fn decode_header(bytes: &[u8]) -> Result<Header> {
    let p = FilePrefix::read(bytes, MAGIC, CHECKSUM, 0).map_err(|e| bad(e.to_string()))?;
    if p.version != VERSION {
        return Err(bad(format!(
            "{}",
            Problem::UnknownVersion {
                version: p.version.into(),
                newest: VERSION.into()
            }
        )));
    }
    if p.header_len != HEADER_LEN {
        return Err(bad(format!(
            "the header length is {}, not {HEADER_LEN}",
            p.header_len
        )));
    }
    let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    Ok(Header {
        query: u64::from_le_bytes(bytes[32..40].try_into().unwrap()),
        file: u32_at(40),
        columns: u32_at(44),
    })
}

/// The physical kind byte of a vector's data.
fn kind(d: &Data) -> u8 {
    match d {
        Data::Bool(_) => 1,
        Data::I8(_) => 2,
        Data::I16(_) => 3,
        Data::I32(_) => 4,
        Data::I64(_) => 5,
        Data::U8(_) => 6,
        Data::U16(_) => 7,
        Data::U32(_) => 8,
        Data::U64(_) => 9,
        Data::F16(_) => 10,
        Data::F32(_) => 11,
        Data::F64(_) => 12,
        Data::Date(_) => 13,
        Data::Time(_) => 14,
        Data::TimeTz(..) => 15,
        Data::Timestamp(_) => 16,
        Data::TimestampTz(..) => 17,
        Data::IntervalYm(_) => 18,
        Data::IntervalDs(_) => 19,
        Data::Uuid(_) => 20,
        Data::Views(_) => 21,
        Data::Elements(_) => 22,
    }
}

/// One batch (its live rows) as a block: header and body.
pub fn encode_block(batch: &Batch) -> Result<Vec<u8>> {
    let b = batch.compact()?;
    let rows = b.physical_len();
    let mut body = Vec::with_capacity(b.bytes() + 64);
    for c in &b.columns {
        body.push(kind(&c.data));
        for w in c.validity.words() {
            body.extend_from_slice(&w.to_le_bytes());
        }
        macro_rules! le {
            ($v:expr) => {
                for x in $v {
                    body.extend_from_slice(&x.to_le_bytes());
                }
            };
        }
        match &c.data {
            Data::Bool(v) => body.extend(v.iter().map(|x| *x as u8)),
            Data::I8(v) => le!(v),
            Data::I16(v) => le!(v),
            Data::I32(v) | Data::Date(v) | Data::IntervalYm(v) => le!(v),
            Data::I64(v) | Data::Time(v) | Data::Timestamp(v) | Data::IntervalDs(v) => le!(v),
            Data::TimeTz(a, o) | Data::TimestampTz(a, o) => {
                le!(a);
                le!(o);
            }
            Data::U8(v) => body.extend_from_slice(v),
            Data::U16(v) | Data::F16(v) => le!(v),
            Data::U32(v) | Data::Elements(v) => le!(v),
            Data::U64(v) => le!(v),
            Data::F32(v) => le!(v),
            Data::F64(v) => le!(v),
            Data::Uuid(v) => v.iter().for_each(|u| body.extend_from_slice(u)),
            Data::Views(v) => {
                let mut data = Vec::new();
                for i in 0..rows {
                    let bytes = v.get(i);
                    let mut view = [0u8; 16];
                    view[0..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
                    if bytes.len() <= INLINE_LEN {
                        view[4..4 + bytes.len()].copy_from_slice(bytes);
                    } else {
                        view[4..8].copy_from_slice(&bytes[..4]);
                        view[12..16].copy_from_slice(&(data.len() as u32).to_le_bytes());
                        data.extend_from_slice(bytes);
                    }
                    body.extend_from_slice(&view);
                }
                body.extend_from_slice(&(data.len() as u64).to_le_bytes());
                body.extend_from_slice(&data);
            }
        }
    }
    let els = b.elements.items();
    body.extend_from_slice(&(els.len() as u32).to_le_bytes());
    for e in els {
        body.extend_from_slice(&e.graph.to_le_bytes());
        body.extend_from_slice(&e.label.to_le_bytes());
        body.extend_from_slice(&(e.key.len() as u32).to_le_bytes());
        body.extend_from_slice(&e.key);
    }
    let mut out = Vec::with_capacity(BLOCK_HEADER_LEN + body.len());
    out.extend_from_slice(&(rows as u32).to_le_bytes());
    out.extend_from_slice(&(b.columns.len() as u32).to_le_bytes());
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(&crc32c(&body).to_le_bytes());
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&body);
    Ok(out)
}

/// A cursor over a block body.
struct Cur<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .filter(|e| *e <= self.b.len())
            .ok_or_else(|| bad("a block ends early"))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn arr<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.arr()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.arr()?))
    }

    fn vec<T, const N: usize>(&mut self, n: usize, f: impl Fn([u8; N]) -> T) -> Result<Vec<T>> {
        let s = self.take(n.checked_mul(N).ok_or_else(|| bad("a length overflows"))?)?;
        Ok(s.as_chunks::<N>().0.iter().map(|c| f(*c)).collect())
    }
}

/// Reads a block body of `rows` rows of `types`.
pub fn decode_body(types: &[Type], rows: usize, body: &[u8]) -> Result<Batch> {
    let mut c = Cur { b: body, at: 0 };
    let mut columns = Vec::with_capacity(types.len());
    for ty in types {
        let want = Data::empty(ty, 0);
        let k = c.take(1)?[0];
        if k != kind(&want) {
            return Err(bad(format!(
                "a column has kind {k} where a {} column has kind {}",
                ty.name(),
                kind(&want)
            )));
        }
        let words = c.vec(rows.div_ceil(64), u64::from_le_bytes)?;
        let validity = Validity::from_words(words, rows)
            .ok_or_else(|| bad("a validity bitmask has bits past its rows"))?;
        let data = match want {
            Data::Bool(_) => Data::Bool(
                c.take(rows)?
                    .iter()
                    .map(|b| match b {
                        0 => Ok(false),
                        1 => Ok(true),
                        _ => Err(bad("a BOOLEAN byte is not 0 or 1")),
                    })
                    .collect::<Result<_>>()?,
            ),
            Data::I8(_) => Data::I8(c.vec(rows, i8::from_le_bytes)?),
            Data::I16(_) => Data::I16(c.vec(rows, i16::from_le_bytes)?),
            Data::I32(_) => Data::I32(c.vec(rows, i32::from_le_bytes)?),
            Data::I64(_) => Data::I64(c.vec(rows, i64::from_le_bytes)?),
            Data::U8(_) => Data::U8(c.take(rows)?.to_vec()),
            Data::U16(_) => Data::U16(c.vec(rows, u16::from_le_bytes)?),
            Data::U32(_) => Data::U32(c.vec(rows, u32::from_le_bytes)?),
            Data::U64(_) => Data::U64(c.vec(rows, u64::from_le_bytes)?),
            Data::F16(_) => Data::F16(c.vec(rows, u16::from_le_bytes)?),
            Data::F32(_) => Data::F32(c.vec(rows, f32::from_le_bytes)?),
            Data::F64(_) => Data::F64(c.vec(rows, f64::from_le_bytes)?),
            Data::Date(_) => Data::Date(c.vec(rows, i32::from_le_bytes)?),
            Data::Time(_) => Data::Time(c.vec(rows, i64::from_le_bytes)?),
            Data::TimeTz(..) => {
                let a = c.vec(rows, i64::from_le_bytes)?;
                Data::TimeTz(a, c.vec(rows, i16::from_le_bytes)?)
            }
            Data::Timestamp(_) => Data::Timestamp(c.vec(rows, i64::from_le_bytes)?),
            Data::TimestampTz(..) => {
                let a = c.vec(rows, i64::from_le_bytes)?;
                Data::TimestampTz(a, c.vec(rows, i16::from_le_bytes)?)
            }
            Data::IntervalYm(_) => Data::IntervalYm(c.vec(rows, i32::from_le_bytes)?),
            Data::IntervalDs(_) => Data::IntervalDs(c.vec(rows, i64::from_le_bytes)?),
            Data::Uuid(_) => Data::Uuid(c.vec(rows, |b: [u8; 16]| b)?),
            Data::Elements(_) => Data::Elements(c.vec(rows, u32::from_le_bytes)?),
            Data::Views(_) => {
                let views: Vec<[u8; 16]> = c.vec(rows, |b: [u8; 16]| b)?;
                let len = usize::try_from(c.u64()?).map_err(|_| bad("a data length overflows"))?;
                let data = c.take(len)?;
                let mut out = Views::default();
                for v in views {
                    let v = View(v);
                    let n = v.len();
                    if n <= INLINE_LEN {
                        if v.0[4 + n..].iter().any(|b| *b != 0) {
                            return Err(bad("an inline view has bytes past its length"));
                        }
                        out.push(&v.0[4..4 + n]);
                    } else {
                        let off = u32::from_le_bytes(v.0[12..16].try_into().unwrap()) as usize;
                        let bytes = off
                            .checked_add(n)
                            .and_then(|e| data.get(off..e))
                            .ok_or_else(|| bad("a view points past its data"))?;
                        if bytes[..4] != v.0[4..8] || v.0[8..12] != [0; 4] {
                            return Err(bad("a view's prefix or buffer doesn't match"));
                        }
                        out.push(bytes);
                    }
                }
                Data::Views(out)
            }
        };
        if data.len() != rows {
            return Err(bad("a column has the wrong length"));
        }
        columns.push(Vector {
            ty: ty.clone(),
            data,
            validity,
        });
    }
    let n = c.u32()? as usize;
    let mut elements = Elements::default();
    for _ in 0..n {
        let graph = c.u64()?;
        let label = c.u32()?;
        let len = c.u32()? as usize;
        let key = c.take(len)?.to_vec();
        let i = elements.intern(&GraphElement { graph, label, key });
        if i as usize != elements.len() - 1 {
            return Err(bad("a graph element is repeated"));
        }
    }
    for col in &columns {
        if let Data::Elements(ix) = &col.data
            && ix
                .iter()
                .enumerate()
                .any(|(r, i)| col.validity.get(r) && *i as usize >= n)
        {
            return Err(bad("an element index is past the element table"));
        }
    }
    if c.at != body.len() {
        return Err(bad("a block has bytes past its last column"));
    }
    Ok(Batch::new(columns, elements, rows))
}

/// Writes batches to a spill file.
#[derive(Debug)]
pub struct SpillWriter {
    dir: SpillDir,
    path: PathBuf,
    out: BufWriter<File>,
    types: Vec<Type>,
    blocks: u64,
    rows: u64,
    bytes: u64,
}

impl SpillWriter {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.out
            .write_all(bytes)
            .map_err(|e| io_err("writing a spill file", e))?;
        self.bytes += bytes.len() as u64;
        self.dir
            .0
            .bytes
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Appends a batch's live rows as one block (nothing for an empty batch).
    pub fn push(&mut self, batch: &Batch) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let block = encode_block(batch)?;
        self.write(&block)?;
        self.blocks += 1;
        self.rows += batch.len() as u64;
        Ok(())
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Finishes writing; the file can then be read back.
    pub fn finish(mut self) -> Result<SpillFile> {
        self.out
            .flush()
            .map_err(|e| io_err("writing a spill file", e))?;
        Ok(SpillFile {
            dir: self.dir.clone(),
            path: std::mem::take(&mut self.path),
            types: std::mem::take(&mut self.types),
            rows: self.rows,
            bytes: self.bytes,
        })
    }
}

impl Drop for SpillWriter {
    fn drop(&mut self) {
        // A writer dropped without `finish` (an error or a cancelled query) deletes its file now.
        if !self.path.as_os_str().is_empty() {
            self.dir.remove(&self.path);
        }
    }
}

/// A finished spill file. Dropping it deletes the file.
#[derive(Debug)]
pub struct SpillFile {
    dir: SpillDir,
    path: PathBuf,
    types: Vec<Type>,
    rows: u64,
    bytes: u64,
}

impl SpillFile {
    pub fn rows(&self) -> u64 {
        self.rows
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the batches back, one block at a time.
    pub fn reader(&self) -> Result<SpillReader> {
        let f = File::open(&self.path).map_err(|e| io_err("opening a spill file", e))?;
        let mut r = BufReader::new(f);
        let mut h = vec![0u8; usize::from(HEADER_LEN)];
        r.read_exact(&mut h)
            .map_err(|e| io_err("reading a spill file", e))?;
        let header = decode_header(&h)?;
        if header.columns as usize != self.types.len() {
            return Err(bad("the header's column count differs from the operator's"));
        }
        Ok(SpillReader {
            r,
            types: self.types.clone(),
        })
    }
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        self.dir.remove(&self.path);
    }
}

/// Reads a spill file's batches.
pub struct SpillReader {
    r: BufReader<File>,
    types: Vec<Type>,
}

impl SpillReader {
    /// The next batch, or `None` at the end of the file.
    pub fn next_batch(&mut self) -> Result<Option<Batch>> {
        let mut h = [0u8; BLOCK_HEADER_LEN];
        let mut got = 0;
        while got < h.len() {
            let n = self
                .r
                .read(&mut h[got..])
                .map_err(|e| io_err("reading a spill file", e))?;
            if n == 0 {
                break;
            }
            got += n;
        }
        if got == 0 {
            return Ok(None);
        }
        if got < h.len() {
            return Err(bad("a block header ends early"));
        }
        read_block(&self.types, &h, &mut self.r).map(Some)
    }
}

fn read_block(types: &[Type], h: &[u8; BLOCK_HEADER_LEN], r: &mut impl Read) -> Result<Batch> {
    let rows = u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize;
    let cols = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
    let len = u64::from_le_bytes(h[8..16].try_into().unwrap());
    let crc = u32::from_le_bytes(h[16..20].try_into().unwrap());
    if h[20..24] != [0; 4] {
        return Err(bad("a block header's reserved bytes are not zero"));
    }
    if cols != types.len() {
        return Err(bad("a block's column count differs from the file's"));
    }
    if rows == 0 || rows > crate::vector::VECTOR_SIZE {
        return Err(bad(format!("a block has {rows} rows")));
    }
    // A body is at most a few megabytes: VECTOR_SIZE rows of bounded values; refuse absurd lengths before reading.
    let len = usize::try_from(len)
        .ok()
        .filter(|l| *l <= 1 << 31)
        .ok_or_else(|| bad("a block's length is too large"))?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)
        .map_err(|_| bad("a block ends early"))?;
    if crc32c(&body) != crc {
        return Err(bad("a block's checksum doesn't match"));
    }
    decode_body(types, rows, &body)
}

/// Reads a whole spill file's bytes (header and blocks) as batches of `types` (golden files and tests).
pub fn decode_file(types: &[Type], bytes: &[u8]) -> Result<(Header, Vec<Batch>)> {
    if bytes.len() < usize::from(HEADER_LEN) {
        return Err(bad("the file is shorter than its header"));
    }
    let header = decode_header(&bytes[..usize::from(HEADER_LEN)])?;
    if header.columns as usize != types.len() {
        return Err(bad("the header's column count differs from the operator's"));
    }
    let mut r = &bytes[usize::from(HEADER_LEN)..];
    let mut out = Vec::new();
    while !r.is_empty() {
        if r.len() < BLOCK_HEADER_LEN {
            return Err(bad("a block header ends early"));
        }
        let h: [u8; BLOCK_HEADER_LEN] = r[..BLOCK_HEADER_LEN].try_into().unwrap();
        r = &r[BLOCK_HEADER_LEN..];
        out.push(read_block(types, &h, &mut r)?);
    }
    Ok((header, out))
}

/// A whole spill file's bytes for `batches` (golden files and tests).
pub fn encode_file(query: u64, file: u32, types: &[Type], batches: &[Batch]) -> Result<Vec<u8>> {
    let mut out = encode_header(query, file, types.len() as u32);
    for b in batches {
        if !b.is_empty() {
            out.extend(encode_block(b)?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vector::BatchBuilder;
    use crossdb_types::num::Decimal;
    use crossdb_types::time::TimestampTz;
    use crossdb_types::value::Value;

    fn sample() -> (Vec<Type>, Batch) {
        let types = vec![
            Type::Int32,
            Type::Text,
            Type::Decimal {
                precision: 10,
                scale: 2,
            },
            Type::TimestampTz,
            Type::Node,
            Type::Boolean,
        ];
        let mut b = BatchBuilder::new(&types);
        let node = |k: u8| {
            Value::Node(GraphElement {
                graph: 7,
                label: 2,
                key: vec![k],
            })
        };
        for i in 0..100 {
            b.push_values(&[
                Some(Value::Int32(i)),
                if i % 7 == 0 {
                    None
                } else {
                    Some(Value::Text(format!("row {i} with a longer text")))
                },
                Some(Value::Decimal(Decimal::parse(&format!("{i}.25")).unwrap())),
                Some(Value::TimestampTz(
                    TimestampTz::new(i64::from(i) * 10_000_000, 60).unwrap(),
                )),
                Some(node((i % 3) as u8)),
                Some(Value::Boolean(i % 2 == 0)),
            ])
            .unwrap();
        }
        let mut batch = b.finish();
        batch.select(|r| r % 5 != 0);
        (types, batch)
    }

    #[test]
    fn blocks_round_trip_live_rows() {
        let (types, batch) = sample();
        let bytes = encode_file(9, 3, &types, std::slice::from_ref(&batch)).unwrap();
        let (h, back) = decode_file(&types, &bytes).unwrap();
        assert_eq!(
            h,
            Header {
                query: 9,
                file: 3,
                columns: 6
            }
        );
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].rows().unwrap(), batch.rows().unwrap());
    }

    #[test]
    fn damage_is_detected() {
        let (types, batch) = sample();
        let bytes = encode_file(1, 0, &types, &[batch]).unwrap();
        let mut flipped = bytes.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 1;
        assert_eq!(
            decode_file(&types, &flipped).unwrap_err().code,
            "CQ-EXEC-0004"
        );
        let mut v2 = bytes.clone();
        v2[16] = 2;
        assert!(decode_file(&types, &v2).is_err());
        assert!(decode_file(&types, &bytes[..bytes.len() - 3]).is_err());
        assert!(decode_file(&types[..5], &bytes).is_err());
    }

    #[test]
    fn files_are_deleted_when_dropped() {
        let dir = std::env::temp_dir().join(format!("crossdb-exec-spill-{}", std::process::id()));
        let (types, batch) = sample();
        let spill = SpillDir::new(&dir, 42);
        let mut w = spill.create(&types).unwrap();
        w.push(&batch).unwrap();
        w.push(&batch).unwrap();
        let f = w.finish().unwrap();
        assert!(f.path().ends_with("query-42.0"));
        let mut r = f.reader().unwrap();
        let mut rows = 0;
        while let Some(b) = r.next_batch().unwrap() {
            rows += b.len();
        }
        assert_eq!(rows, 2 * batch.len());
        let abandoned = spill.create(&types).unwrap();
        assert_eq!(spill.live_files().len(), 2);
        drop(abandoned);
        drop(f);
        assert!(spill.live_files().is_empty());
        drop(spill);
        let _ = fs::remove_dir_all(dir);
    }
}
