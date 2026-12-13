//! Recursive graph bisection (DB 18 decisions 37 and 160), after Dhulipala, Kabiljo, Karrer, Ottaviano, Pupyrev and
//! Shalita, "Compressing Graphs and Indexes with Recursive Graph Bisection", KDD 2016.
//!
//! The vertices are ordered so that neighbours sit close together. Each vertex is also a "query" over its neighbours,
//! as the paper does for graph reordering, and over itself, weighted as its strongest edge: without that, the cost
//! only brings together vertices with neighbours in common, and two records joined by one edge could stay apart. A set is split in half, and for up to `iterations` rounds the vertices of
//! each half are ranked by how much moving them to the other half would lower the cost. The cost is
//! `Σ_q d₁ log₂(n₁ / (d₁ + 1)) + d₂ log₂(n₂ / (d₂ + 1))` over the queries, with `d` a query's weighted neighbours in
//! each half. Pairs are swapped while the two gains sum above zero. A vertex is not paired with its own neighbour
//! (the two would trade places and keep their edge cut) but with the next vertex of the other half that is not, among
//! the next 16, and a swap that does not lower the cost as counted after the swaps before it is skipped (two vertices
//! with the same neighbours would only trade places). A round with no swap ends the level. Each half is then ordered the same way, until a part has at most `part_size` vertices. As in the paper, each split starts from a
//! random half: a seeded shuffle (xorshift64*), since a symmetric start makes every gain equal and whole halves swap
//! back and forth. A set with no edges among its vertices is not split but cut into parts of `part_size` in input order, and a final part keeps the input order, so
//! records nothing pulls together stay where they were. Ties go to the smaller vertex: the result depends only on the
//! input and the seed (decision 37).

use std::collections::{BTreeMap, HashMap};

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
    bisect_parts(n, edges, options).0
}

/// [`bisect`]'s order, and where each final part starts in it: a re-placement starts a new leaf at each part, so
/// the records a part holds share a leaf.
pub fn bisect_parts(
    n: usize,
    edges: &[(u32, u32, u64)],
    options: BisectOptions,
) -> (Vec<u32>, Vec<usize>) {
    let mut adj: Vec<Vec<(u32, f64)>> = vec![Vec::new(); n];
    for &(a, b, w) in edges {
        if a == b || a as usize >= n || b as usize >= n || w == 0 {
            continue;
        }
        adj[a as usize].push((b, w as f64));
        adj[b as usize].push((a, w as f64));
    }
    // Each vertex is in its own query, weighted as its strongest edge: the cost then keeps an edge's two ends
    // together, not only vertices with neighbours in common.
    for (v, list) in adj.iter_mut().enumerate() {
        if let Some(top) = list.iter().map(|&(_, w)| w).reduce(f64::max) {
            list.push((v as u32, top));
        }
    }
    let mut ids: Vec<u32> = (0..n as u32).collect();
    let mut side = vec![0u8; n];
    let mut rng = options.seed | 1;
    let mut lens = Vec::new();
    split(&adj, &mut ids, &mut side, options, &mut rng, &mut lens);
    let mut starts = Vec::with_capacity(lens.len());
    let mut at = 0;
    for len in lens {
        starts.push(at);
        at += len;
    }
    (ids, starts)
}

/// The next value of a xorshift64* sequence.
fn next(state: &mut u64) -> u64 {
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    state.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

/// How many vertices of the other half a vertex is tried against for a swap.
const PAIRING: usize = 16;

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
    parts: &mut Vec<usize>,
) {
    if ids.is_empty() {
        return;
    }
    if ids.len() <= options.part_size.max(1) {
        ids.sort_unstable();
        parts.push(ids.len());
        return;
    }
    // Nothing to pull together: keep the input order.
    for &v in ids.iter() {
        side[v as usize] = 3;
    }
    let linked = ids.iter().any(|&v| {
        adj[v as usize]
            .iter()
            .any(|&(q, _)| q != v && side[q as usize] == 3)
    });
    for &v in ids.iter() {
        side[v as usize] = 0;
    }
    if !linked {
        ids.sort_unstable();
        // Nothing pulls these records together or apart: leaf-sized parts in their input order.
        for chunk in ids.chunks(options.part_size.max(1)) {
            parts.push(chunk.len());
        }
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
        // Swap in gain order while the estimated gains sum above zero. A vertex is paired with the first unused
        // vertex of the other half that is not its neighbour, among the next `PAIRING` (two neighbours swapped would
        // keep their edge cut), and the swap is checked against the current counts first: two vertices with the
        // same neighbours would just trade places, so a swap that does not lower the true cost is skipped.
        let mut swaps = 0;
        let mut used = vec![false; right.len()];
        let mut first = 0;
        for slot in left.iter_mut() {
            while first < right.len() && used[first] {
                first += 1;
            }
            if first == right.len() || slot.0 + right[first].0 <= 0.0 {
                break;
            }
            let v = slot.1;
            let mut tried = 0;
            for j in first..right.len() {
                if used[j] {
                    continue;
                }
                if tried == PAIRING || slot.0 + right[j].0 <= 0.0 {
                    break;
                }
                tried += 1;
                let u = right[j].1;
                if adj[v as usize].iter().any(|&(q, _)| q == u) {
                    continue;
                }
                let mut moved: BTreeMap<u32, (f64, f64)> = BTreeMap::new();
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
                let delta: f64 = moved
                    .iter()
                    .map(|(q, &(a1, a2))| {
                        let (b1, b2) = deg[q];
                        cost(b1, b2, n1, n2) - cost(a1, a2, n1, n2)
                    })
                    .sum();
                if delta <= 1e-9 {
                    continue;
                }
                for (q, d) in moved {
                    deg.insert(q, d);
                }
                slot.1 = u;
                right[j].1 = v;
                used[j] = true;
                swaps += 1;
                break;
            }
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
    split(adj, a, side, options, rng, parts);
    split(adj, b, side, options, rng, parts);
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
        let (same, starts) = bisect_parts(32, &edges, options);
        assert_eq!((same, starts), (order.clone(), vec![0, 8, 16, 24]));
    }

    #[test]
    fn a_heavy_pair_shares_a_part_beside_a_large_star() {
        // Vertex 0 with children 1..=5, vertex 6 with children 7..=400, vertex 401 with child 402, and a heavy edge
        // between 0 and 401, which start far apart.
        let mut edges: Vec<(u32, u32, u64)> = (1..=5).map(|c| (0, c, 1)).collect();
        edges.extend((7..=400).map(|c| (6, c, 1)));
        edges.push((401, 402, 1));
        edges.push((0, 401, 10));
        for seed in [0, 7, 99] {
            let options = BisectOptions {
                iterations: 20,
                part_size: 40,
                seed,
            };
            let (order, starts) = bisect_parts(403, &edges, options);
            let part = |v: u32| {
                let at = order.iter().position(|&x| x == v).unwrap();
                starts.partition_point(|&s| s <= at)
            };
            assert_eq!(part(0), part(401), "seed {seed}");
        }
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
        let (_, starts) = bisect_parts(
            10,
            &[],
            BisectOptions {
                iterations: 20,
                part_size: 4,
                seed: 7,
            },
        );
        assert_eq!(starts, vec![0, 4, 8]);
    }
}
