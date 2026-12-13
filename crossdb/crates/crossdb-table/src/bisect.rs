//! Recursive graph bisection (DB 18 decisions 37 and 160), after Dhulipala, Kabiljo, Karrer, Ottaviano, Pupyrev and
//! Shalita, "Compressing Graphs and Indexes with Recursive Graph Bisection", KDD 2016.
//!
//! The vertices are ordered so that neighbours sit close together. Each vertex is also a "query" over its neighbours,
//! as the paper does for graph reordering. A set is split in half, and for up to `iterations` rounds the vertices of
//! each half are ranked by how much moving them to the other half would lower the cost. The cost is
//! `Σ_q d₁ log₂(n₁ / (d₁ + 1)) + d₂ log₂(n₂ / (d₂ + 1))` over the queries, with `d` a query's weighted neighbours in
//! each half. Pairs are swapped while the two gains sum above zero, skipping a swap that does not lower the cost as
//! counted after the swaps before it (two vertices with the same neighbours would only trade places); a round with no
//! swap ends the level. Each half is then ordered the same way, until a part has at most `part_size` vertices. As in the paper, each split starts from a
//! random half: a seeded shuffle (xorshift64*), since a symmetric start makes every gain equal and whole halves swap
//! back and forth. A set with no edges among its vertices is not split, and a final part keeps the input order, so
//! records nothing pulls together stay where they were. Ties go to the smaller vertex: the result depends only on the
//! input and the seed (decision 37).

use std::collections::HashMap;

/// The bisection's parameters (decision 160).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BisectOptions {
    /// Swap rounds per level, at most. Default 20.
    pub iterations: u32,
    /// A part this small is not split further: the records of one leaf.
    pub part_size: usize,
    /// The seed of the shuffles that start each split.
    pub seed: u64,
}

/// An order of vertices `0..n` (the vertex at each position) for undirected weighted `edges`.
pub fn bisect(n: usize, edges: &[(u32, u32, u64)], options: BisectOptions) -> Vec<u32> {
    let mut adj: Vec<Vec<(u32, f64)>> = vec![Vec::new(); n];
    for &(a, b, w) in edges {
        if a == b || a as usize >= n || b as usize >= n || w == 0 {
            continue;
        }
        adj[a as usize].push((b, w as f64));
        adj[b as usize].push((a, w as f64));
    }
    let mut ids: Vec<u32> = (0..n as u32).collect();
    let mut side = vec![0u8; n];
    let mut rng = options.seed | 1;
    split(&adj, &mut ids, &mut side, options, &mut rng);
    ids
}

/// The next value of a xorshift64* sequence.
fn next(state: &mut u64) -> u64 {
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    state.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

fn cost(d1: f64, d2: f64, n1: f64, n2: f64) -> f64 {
    let part = |d: f64, n: f64| {
        if d <= 0.0 {
            0.0
        } else {
            d * (n / (d + 1.0)).log2()
        }
    };
    part(d1, n1) + part(d2, n2)
}

fn split(
    adj: &[Vec<(u32, f64)>],
    ids: &mut [u32],
    side: &mut [u8],
    options: BisectOptions,
    rng: &mut u64,
) {
    if ids.len() <= options.part_size.max(1) {
        ids.sort_unstable();
        return;
    }
    // Nothing to pull together: keep the input order.
    for &v in ids.iter() {
        side[v as usize] = 3;
    }
    let linked = ids
        .iter()
        .any(|&v| adj[v as usize].iter().any(|&(q, _)| side[q as usize] == 3));
    for &v in ids.iter() {
        side[v as usize] = 0;
    }
    if !linked {
        ids.sort_unstable();
        return;
    }
    // A random starting half (Fisher-Yates with the seeded sequence).
    for i in (1..ids.len()).rev() {
        let j = (next(rng) % (i as u64 + 1)) as usize;
        ids.swap(i, j);
    }
    let mid = ids.len() / 2;
    let (n1, n2) = (mid as f64, (ids.len() - mid) as f64);
    for _ in 0..options.iterations {
        for (i, &v) in ids.iter().enumerate() {
            side[v as usize] = if i < mid { 1 } else { 2 };
        }
        // Each query's weighted neighbours in either half.
        let mut deg: HashMap<u32, (f64, f64)> = HashMap::new();
        for &v in ids.iter() {
            for &(q, w) in &adj[v as usize] {
                let d = deg.entry(q).or_insert((0.0, 0.0));
                if side[v as usize] == 1 {
                    d.0 += w;
                } else {
                    d.1 += w;
                }
            }
        }
        let gain = |v: u32| -> f64 {
            let left = side[v as usize] == 1;
            adj[v as usize]
                .iter()
                .map(|&(q, w)| {
                    let (d1, d2) = deg[&q];
                    let before = cost(d1, d2, n1, n2);
                    let after = if left {
                        cost(d1 - w, d2 + w, n1, n2)
                    } else {
                        cost(d1 + w, d2 - w, n1, n2)
                    };
                    before - after
                })
                .sum()
        };
        let mut left: Vec<(f64, u32)> = ids[..mid].iter().map(|&v| (gain(v), v)).collect();
        let mut right: Vec<(f64, u32)> = ids[mid..].iter().map(|&v| (gain(v), v)).collect();
        let by_gain = |a: &(f64, u32), b: &(f64, u32)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
        left.sort_by(by_gain);
        right.sort_by(by_gain);
        // Swap in gain order while the estimated gains sum above zero. Each swap is checked against the current
        // counts first: two vertices with the same neighbours would just trade places, so a swap that does not
        // lower the true cost is skipped.
        let mut swaps = 0;
        for i in 0..left.len().min(right.len()) {
            if left[i].0 + right[i].0 <= 0.0 {
                break;
            }
            let (v, u) = (left[i].1, right[i].1);
            let mut touched: Vec<u32> = adj[v as usize]
                .iter()
                .chain(adj[u as usize].iter())
                .map(|&(q, _)| q)
                .collect();
            touched.sort_unstable();
            touched.dedup();
            let mut moved: HashMap<u32, (f64, f64)> = HashMap::new();
            for &(q, w) in &adj[v as usize] {
                let d = moved.entry(q).or_insert(deg[&q]);
                d.0 -= w;
                d.1 += w;
            }
            for &(q, w) in &adj[u as usize] {
                let d = moved.entry(q).or_insert(deg[&q]);
                d.0 += w;
                d.1 -= w;
            }
            let delta: f64 = touched
                .iter()
                .map(|q| {
                    let (b1, b2) = deg[q];
                    let (a1, a2) = moved[q];
                    cost(b1, b2, n1, n2) - cost(a1, a2, n1, n2)
                })
                .sum();
            if delta <= 1e-9 {
                continue;
            }
            for (q, d) in moved {
                deg.insert(q, d);
            }
            std::mem::swap(&mut left[i].1, &mut right[i].1);
            swaps += 1;
        }
        // Keep each half in its previous relative order, with the swapped-in vertices where the others left.
        let keep = |half: &[u32], now: &[(f64, u32)]| -> Vec<u32> {
            let mut members: Vec<u32> = now.iter().map(|x| x.1).collect();
            let rank: HashMap<u32, usize> = half.iter().enumerate().map(|(i, &v)| (v, i)).collect();
            members.sort_by_key(|v| (rank.get(v).copied().unwrap_or(usize::MAX), *v));
            members
        };
        let l = keep(&ids[..mid], &left);
        let r = keep(&ids[mid..], &right);
        ids[..mid].copy_from_slice(&l);
        ids[mid..].copy_from_slice(&r);
        if swaps == 0 {
            break;
        }
    }
    let (a, b) = ids.split_at_mut(mid);
    split(adj, a, side, options, rng);
    split(adj, b, side, options, rng);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sum over edges of the distance between their ends in `order`.
    fn spread(order: &[u32], edges: &[(u32, u32, u64)]) -> u64 {
        let mut pos = vec![0usize; order.len()];
        for (i, &v) in order.iter().enumerate() {
            pos[v as usize] = i;
        }
        edges
            .iter()
            .map(|&(a, b, w)| w * pos[a as usize].abs_diff(pos[b as usize]) as u64)
            .sum()
    }

    #[test]
    fn interleaved_clusters_come_out_together() {
        // Four clusters of 8 vertices, interleaved in the input: vertex v is in cluster v % 4.
        let mut edges = Vec::new();
        for a in 0..32u32 {
            for b in (a + 1)..32 {
                if a % 4 == b % 4 {
                    edges.push((a, b, 1));
                }
            }
        }
        let options = BisectOptions {
            iterations: 20,
            part_size: 8,
            seed: 7,
        };
        let order = bisect(32, &edges, options);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..32).collect::<Vec<_>>());
        for part in order.chunks(8) {
            assert!(part.iter().all(|v| v % 4 == part[0] % 4), "{order:?}");
        }
        let identity: Vec<u32> = (0..32).collect();
        assert!(spread(&order, &edges) < spread(&identity, &edges));
        assert_eq!(bisect(32, &edges, options), order, "deterministic");
    }

    #[test]
    fn no_edges_keep_the_input_order() {
        let order = bisect(
            10,
            &[],
            BisectOptions {
                iterations: 20,
                part_size: 2,
                seed: 7,
            },
        );
        assert_eq!(order, (0..10).collect::<Vec<_>>());
    }
}
