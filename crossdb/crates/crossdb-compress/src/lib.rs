//! CrossDB platform: std-only compression library. DB 18 (JAM-745) adds its first codec, [`lz4`]: the LZ4 block
//! format (`lz4-block/1`) for cold B+tree leaves. Layer: platform.
#![forbid(unsafe_code)]

pub mod lz4;
