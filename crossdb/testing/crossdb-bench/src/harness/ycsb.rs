// Copyright (c) 2010 Yahoo! Inc., 2016 YCSB contributors. All rights reserved.
// Copyright (c) 2010-2016 Yahoo! Inc., 2017 YCSB contributors. All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use this file except in compliance
// with the License. You may obtain a copy of the License at http://www.apache.org/licenses/LICENSE-2.0, and in
// `LICENSE-YCSB.txt` beside this crate's `Cargo.toml`.
//
// Unless required by applicable law or agreed to in writing, software distributed under the License is distributed
// on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied. See the License for
// the specific language governing permissions and limitations under the License.

//! YCSB's scrambled-Zipfian key chooser, copied from YCSB (<https://github.com/brianfrankcooper/YCSB>) at commit
//! `ae02b31fa7784b3892f121c06638aa0cd972fa06` for JAM-954 (user decision 2026-12-09: kept as an exact copy with
//! YCSB's notice above; recorded in `docs/allowed-dependencies.md`). Test-only; never ships. The two copyright
//! lines are those of the two files copied from:
//!
//! - `core/src/main/java/site/ycsb/Utils.java`: `fnvhash64` and its two constants;
//! - `core/src/main/java/site/ycsb/generator/ScrambledZipfianGenerator.java`: `ZETAN`, `USED_ZIPFIAN_CONSTANT`,
//!   `ITEM_COUNT` and `nextValue`, with `ZipfianGenerator.java`'s constructor and `nextLong` that it calls.
//!
//! Changes from the original (Apache License 2.0, §4(b)): translated from Java to Rust; the uniform draw is a
//! parameter (the caller passes one from the workload's seeded generator instead of `ThreadLocalRandom`); `eta` is
//! a function instead of a field; the generator's item-count recomputation is left out, because the count never
//! changes here.

/// `ZETAN`: zeta(`ITEM_COUNT`, 0.99), precomputed by YCSB.
pub const ZETAN: f64 = 26.46902820178302;
/// `USED_ZIPFIAN_CONSTANT`.
pub const THETA: f64 = 0.99;
/// `ITEM_COUNT`. The inner `ZipfianGenerator(0, ITEM_COUNT, ...)` has `ITEM_COUNT + 1` items.
pub const ITEM_COUNT: i64 = 10_000_000_000;

/// YCSB's `Utils.fnvhash64` (same file set and commit, `core/src/main/java/site/ycsb/Utils.java`): FNV-1a over
/// the value's eight octets, least significant first, then Java's `Math.abs`, which leaves `i64::MIN` negative.
pub fn fnvhash64(val: i64) -> i64 {
    const FNV_OFFSET_BASIS_64: i64 = 0xCBF2_9CE4_8422_2325_u64 as i64;
    const FNV_PRIME_64: i64 = 1_099_511_628_211;
    let mut val = val;
    let mut hashval = FNV_OFFSET_BASIS_64;
    for _ in 0..8 {
        let octet = val & 0x00ff;
        // Java's `>>` on a `long` is arithmetic, as Rust's on `i64`.
        val >>= 8;
        hashval ^= octet;
        hashval = hashval.wrapping_mul(FNV_PRIME_64);
    }
    hashval.wrapping_abs()
}

/// One key in `0..n` from the uniform draw `u` in `[0, 1)`: `ZipfianGenerator.nextLong` (Gray et al. 1994) over
/// `ITEM_COUNT + 1` items with the precomputed `ZETAN`, then `ScrambledZipfianGenerator.nextValue`'s
/// `min + fnvhash64(ret) % itemcount` with `min = 0`. Java's `%` truncates, as Rust's on `i64`.
pub fn key(u: f64, eta: f64, n: u64) -> u64 {
    let items = ITEM_COUNT + 1;
    let uz = u * ZETAN;
    let ret = if uz < 1.0 {
        0
    } else if uz < 1.0 + 0.5f64.powf(THETA) {
        1
    } else {
        // Java's `(long)` cast of a double truncates toward zero and saturates, as Rust's `as i64`.
        (items as f64 * (eta * u - eta + 1.0).powf(1.0 / (1.0 - THETA))) as i64
    };
    let k = fnvhash64(ret) % n as i64;
    // Only `fnvhash64(i64::MIN)` is negative, and no draw reaches it; YCSB would return the negative key.
    u64::try_from(k).expect("YCSB's scrambled Zipfian produced a negative key")
}

/// The inner generator's `eta`: `(1 - (2 / items)^(1 - theta)) / (1 - zeta(2, theta) / zetan)`.
pub fn eta() -> f64 {
    let items = (ITEM_COUNT + 1) as f64;
    let zeta2 = 1.0 + 0.5f64.powf(THETA);
    (1.0 - (2.0 / items).powf(1.0 - THETA)) / (1.0 - zeta2 / ZETAN)
}
