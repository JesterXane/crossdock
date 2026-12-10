//! Dependency theory for rule 5 (wiki ORM-Schema-Format, "Rule 5 checks"): attribute closure, superkeys, and the
//! chase test for a join dependency.
//!
//! Column sets are sorted, deduplicated `Vec<usize>`s of column indexes. Optimization is deferred (rule 20; ORM 3m,
//! JAM-1029, benchmarks it).

use std::collections::BTreeSet;

/// A functional dependency on column indexes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fd {
    pub from: BTreeSet<usize>,
    pub to: BTreeSet<usize>,
}

impl Fd {
    pub fn new(from: &[usize], to: &[usize]) -> Fd {
        Fd {
            from: from.iter().copied().collect(),
            to: to.iter().copied().collect(),
        }
    }
}

/// The closure X⁺ of `x` under `fds`: every column `x` determines (Armstrong's axioms). Applies the dependencies
/// until nothing changes.
pub fn closure(x: &BTreeSet<usize>, fds: &[Fd]) -> BTreeSet<usize> {
    let mut out = x.clone();
    loop {
        let before = out.len();
        for fd in fds {
            if fd.from.is_subset(&out) {
                out.extend(fd.to.iter().copied());
            }
        }
        if out.len() == before {
            return out;
        }
    }
}

/// Whether `x` determines all `n` columns.
pub fn is_superkey(x: &BTreeSet<usize>, fds: &[Fd], n: usize) -> bool {
    closure(x, fds).len() == n
}

/// Whether the join dependency with components `parts` is implied by the candidate `keys` (each the dependency
/// K → every column), over `n` columns. The chase (Maier, Mendelzon and Sagiv 1979):
///
/// 1. A tableau has one row per component. Its cell in column c holds the shared symbol `c` when c is in the
///    component, and a symbol of its own (`n + row * n + c`) otherwise.
/// 2. While two rows agree on every column of some key, make them equal in every column. Equating two symbols
///    renames the larger to the smaller everywhere in that column, so a shared symbol (`< n`) always survives.
/// 3. The dependency is implied exactly when some row ends with the shared symbol in every column.
pub fn jd_implied_by_keys(parts: &[Vec<usize>], keys: &[Vec<usize>], n: usize) -> bool {
    let rows = parts.len();
    let mut t: Vec<Vec<usize>> = (0..rows)
        .map(|r| {
            (0..n)
                .map(|c| {
                    if parts[r].contains(&c) {
                        c
                    } else {
                        n + r * n + c
                    }
                })
                .collect()
        })
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for key in keys {
            for a in 0..rows {
                for b in a + 1..rows {
                    if key.iter().all(|&c| t[a][c] == t[b][c]) {
                        for c in 0..n {
                            let (x, y) = (t[a][c], t[b][c]);
                            if x != y {
                                let (keep, drop) = (x.min(y), x.max(y));
                                for row in t.iter_mut() {
                                    if row[c] == drop {
                                        row[c] = keep;
                                    }
                                }
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
    }
    t.iter()
        .any(|row| row.iter().enumerate().all(|(c, &v)| v == c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[usize]) -> BTreeSet<usize> {
        v.iter().copied().collect()
    }

    #[test]
    fn closure_follows_chains() {
        // a -> b, b -> c: a⁺ = {a, b, c}.
        let fds = [Fd::new(&[0], &[1]), Fd::new(&[1], &[2])];
        assert_eq!(closure(&set(&[0]), &fds), set(&[0, 1, 2]));
        assert!(is_superkey(&set(&[0]), &fds, 3));
        assert!(!is_superkey(&set(&[1]), &fds, 4));
    }

    #[test]
    fn a_join_dependency_with_a_key_in_two_components_is_implied() {
        // R(k, a, b), key k: jd (k, a), (k, b) is implied (both rows agree on k).
        assert!(jd_implied_by_keys(&[vec![0, 1], vec![0, 2]], &[vec![0]], 3));
    }

    #[test]
    fn the_three_way_join_dependency_of_an_all_key_table_is_not_implied() {
        // R(s, p, j), the only key is all three columns: jd (s, p), (p, j), (s, j) is not implied (the textbook 5NF
        // example).
        let parts = [vec![0, 1], vec![1, 2], vec![0, 2]];
        assert!(!jd_implied_by_keys(&parts, &[vec![0, 1, 2]], 3));
    }

    #[test]
    fn keys_chain_through_rows() {
        // R(a, b, c, d) with keys a and b: jd (a, b), (a, c), (b, d) is implied. Rows 1 and 2 agree on a, so row 1
        // gains c; rows 1 and 3 then agree on b, so row 1 gains d.
        let parts = [vec![0, 1], vec![0, 2], vec![1, 3]];
        assert!(jd_implied_by_keys(&parts, &[vec![0], vec![1]], 4));
    }
}
