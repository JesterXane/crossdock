//! Multilevel recursive bisection (DB 18 decisions 37, 160 and 275 to 277), after Karypis and Kumar, "A Fast and
//! High Quality Multilevel Scheme for Partitioning Irregular Graphs" (SIAM J. Sci. Comput. 20(1), 1998).
//!
//! The vertices are ordered so that records read together share a part, and a part is the records of one leaf. A
//! set is split in two halves that minimise the weighted edge cut between them (decision 275), then each half is
//! split the same way, until a part has at most `part_size` vertices. Nested halves keep related parts near each
//! other. One split has three phases:
//!
//! 1. **Coarsening** (decision 276). Heavy-edge matching: each pass visits the vertices in a seeded random order
//!    (xorshift64*) and matches each unmatched vertex with its unmatched neighbour on the heaviest edge, so long as
//!    the merged vertex weighs at most `part_size` and always fits one leaf. Matched pairs become one vertex whose
//!    weight is the sum of theirs, with their edges merged. Passes stop at [`COARSEST`] vertices or fewer, or when a
//!    pass shrinks the graph by less than 5%.
//! 2. **Initial split** (decision 277). Greedy graph growing on the coarsest graph from [`TRIES`] seeded start
//!    vertices: a half grows by the vertex whose move lowers the cut most, until it holds half the weight. Each try
//!    is refined (below) and the lowest cut is kept; ties go to the earlier try.
//! 3. **Refinement** (decision 277). The split is projected to each finer graph in turn, back up to the records, and
//!    refined there with Fiduccia-Mattheyses passes (at most `iterations` per level): the vertex whose move lowers
//!    the cut most, among those whose move keeps the balance, moves and is locked; after the pass, the moves are
//!    rolled back to the prefix with the lowest cut. A pass that lowers nothing ends the level.
//!
//! Each half holds at most half the weight plus 3%, or plus the heaviest coarsest vertex if that is more, and never
//! all of it, so recursion still ends. A set with no edges among its vertices is not split but cut into parts of
//! `part_size` in input order, and a final part keeps the input order, so records nothing pulls together stay where
//! they were. Ties go to the smaller vertex: the result depends only on the input and the seed (decision 37).

use std::collections::BTreeSet;

/// The bisection's parameters (decisions 160 and 277).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BisectOptions {
    /// Fiduccia-Mattheyses passes per level, at most. Default 20.
    pub iterations: u32,
    /// A part this small is not split further: the records of one leaf. No coarse vertex weighs more.
    pub part_size: usize,
    /// The seed of the shuffles that order coarsening and pick the growing's start vertices.
    pub seed: u64,
}

/// Coarsening stops at this many vertices or fewer (decision 276).
pub const COARSEST: usize = 64;

/// Start vertices tried by graph growing (decision 277).
pub const TRIES: usize = 4;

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
    let mut adj: Vec<Vec<(u32, u64)>> = vec![Vec::new(); n];
    for &(a, b, w) in edges {
        if a == b || a as usize >= n || b as usize >= n || w == 0 {
            continue;
        }
        adj[a as usize].push((b, w));
        adj[b as usize].push((a, w));
    }
    let mut ids: Vec<u32> = (0..n as u32).collect();
    let mut local = vec![u32::MAX; n];
    let mut rng = options.seed | 1;
    let mut lens = Vec::new();
    split(&adj, &mut ids, &mut local, options, &mut rng, &mut lens);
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

/// A seeded Fisher-Yates permutation of `0..n`.
fn shuffled(n: usize, rng: &mut u64) -> Vec<u32> {
    let mut order: Vec<u32> = (0..n as u32).collect();
    for i in (1..n).rev() {
        let j = (next(rng) % (i as u64 + 1)) as usize;
        order.swap(i, j);
    }
    order
}

/// One level of a split: vertex weights and merged, sorted adjacency lists.
struct Graph {
    weight: Vec<u64>,
    adj: Vec<Vec<(u32, u64)>>,
}

impl Graph {
    fn len(&self) -> usize {
        self.weight.len()
    }

    /// The weighted edge cut of a split.
    fn cut(&self, side: &[bool]) -> u64 {
        let mut cut = 0;
        for (v, list) in self.adj.iter().enumerate() {
            for &(u, w) in list {
                if (u as usize) > v && side[u as usize] != side[v] {
                    cut += w;
                }
            }
        }
        cut
    }
}

/// Sums the weights of repeated neighbours in each list, sorted by neighbour.
fn merged(mut list: Vec<(u32, u64)>) -> Vec<(u32, u64)> {
    list.sort_unstable();
    let mut out: Vec<(u32, u64)> = Vec::with_capacity(list.len());
    for (u, w) in list {
        match out.last_mut() {
            Some(last) if last.0 == u => last.1 += w,
            _ => out.push((u, w)),
        }
    }
    out
}

/// One heavy-edge matching pass: the coarser graph and each vertex's coarse vertex, or `None` when the pass would
/// shrink the graph by less than 5%.
fn coarsen(g: &Graph, cap: u64, rng: &mut u64) -> Option<(Graph, Vec<u32>)> {
    let n = g.len();
    let mut map = vec![u32::MAX; n];
    let mut count = 0u32;
    for v in shuffled(n, rng) {
        let v = v as usize;
        if map[v] != u32::MAX {
            continue;
        }
        let mut best: Option<(u64, u32)> = None;
        for &(u, w) in &g.adj[v] {
            if map[u as usize] != u32::MAX || g.weight[v] + g.weight[u as usize] > cap {
                continue;
            }
            if best.is_none_or(|(bw, bu)| w > bw || (w == bw && u < bu)) {
                best = Some((w, u));
            }
        }
        map[v] = count;
        if let Some((_, u)) = best {
            map[u as usize] = count;
        }
        count += 1;
    }
    let m = count as usize;
    if m * 20 > n * 19 {
        return None;
    }
    let mut weight = vec![0u64; m];
    let mut lists: Vec<Vec<(u32, u64)>> = vec![Vec::new(); m];
    for v in 0..n {
        let c = map[v];
        weight[c as usize] += g.weight[v];
        for &(u, w) in &g.adj[v] {
            let cu = map[u as usize];
            if cu != c {
                lists[c as usize].push((cu, w));
            }
        }
    }
    let adj = lists.into_iter().map(merged).collect();
    Some((Graph { weight, adj }, map))
}

/// The cut lowered by moving `v` to the other half: its edges across minus its edges within.
fn gain(g: &Graph, side: &[bool], v: usize) -> i64 {
    g.adj[v]
        .iter()
        .map(|&(u, w)| {
            if side[u as usize] != side[v] {
                w as i64
            } else {
                -(w as i64)
            }
        })
        .sum()
}

/// Fiduccia-Mattheyses refinement of `side` (true is the second half), keeping each half at most `limit` in weight.
fn refine(g: &Graph, side: &mut [bool], limit: u64, passes: u32) {
    let n = g.len();
    let total: u64 = g.weight.iter().sum();
    for _ in 0..passes {
        let mut second: u64 = (0..n).filter(|&v| side[v]).map(|v| g.weight[v]).sum();
        let mut gains: Vec<i64> = (0..n).map(|v| gain(g, side, v)).collect();
        // Ordered by highest gain, then smallest vertex.
        let mut queue: BTreeSet<(i64, u32)> = (0..n).map(|v| (-gains[v], v as u32)).collect();
        let mut locked = vec![false; n];
        let mut moves: Vec<u32> = Vec::new();
        let (mut sum, mut best, mut best_at) = (0i64, 0i64, 0usize);
        loop {
            // The best vertex whose move keeps the balance; vertices that cannot move now are passed over.
            let pick = queue.iter().copied().find(|&(_, v)| {
                let w = g.weight[v as usize];
                if side[v as usize] {
                    total - second + w <= limit
                } else {
                    second + w <= limit
                }
            });
            let Some((neg, v)) = pick else { break };
            queue.remove(&(neg, v));
            let v = v as usize;
            locked[v] = true;
            side[v] = !side[v];
            if side[v] {
                second += g.weight[v];
            } else {
                second -= g.weight[v];
            }
            sum -= neg;
            moves.push(v as u32);
            if sum > best {
                best = sum;
                best_at = moves.len();
            }
            for &(u, w) in &g.adj[v] {
                let u = u as usize;
                if locked[u] {
                    continue;
                }
                queue.remove(&(-gains[u], u as u32));
                // `u` and `v` were on the same side before the move if they are on different sides now.
                let delta = 2 * w as i64;
                gains[u] += if side[u] != side[v] { delta } else { -delta };
                queue.insert((-gains[u], u as u32));
            }
        }
        for &v in &moves[best_at..] {
            side[v as usize] = !side[v as usize];
        }
        if best <= 0 {
            break;
        }
    }
}

/// Greedy graph growing: the first half starts at `start` and takes the boundary vertex that lowers the cut most,
/// while it fits, until it holds half the weight. When no boundary vertex is left, the next vertex in index order
/// that fits is taken.
fn grow(g: &Graph, start: usize, limit: u64) -> Vec<bool> {
    let n = g.len();
    let total: u64 = g.weight.iter().sum();
    let half = total.div_ceil(2);
    let fits = |first: u64, w: u64| first + w <= limit && first + w < total;
    // `true` is the second half: everything starts there.
    let mut side = vec![true; n];
    let mut gains: Vec<i64> = (0..n).map(|v| gain(g, &side, v)).collect();
    let mut frontier: BTreeSet<(i64, u32)> = BTreeSet::new();
    frontier.insert((-gains[start], start as u32));
    let mut first = 0u64;
    let mut scan = 0usize;
    while first < half {
        let pick = match frontier
            .iter()
            .copied()
            .find(|&(_, v)| fits(first, g.weight[v as usize]))
        {
            Some((_, v)) => Some(v as usize),
            None => {
                while scan < n && !(side[scan] && fits(first, g.weight[scan])) {
                    scan += 1;
                }
                (scan < n).then_some(scan)
            }
        };
        let Some(v) = pick else { break };
        frontier.remove(&(-gains[v], v as u32));
        side[v] = false;
        first += g.weight[v];
        for &(u, w) in &g.adj[v] {
            let u = u as usize;
            if !side[u] {
                continue;
            }
            frontier.remove(&(-gains[u], u as u32));
            gains[u] += 2 * w as i64;
            frontier.insert((-gains[u], u as u32));
        }
    }
    side
}

fn split(
    adj: &[Vec<(u32, u64)>],
    ids: &mut [u32],
    local: &mut [u32],
    options: BisectOptions,
    rng: &mut u64,
    parts: &mut Vec<usize>,
) {
    if ids.is_empty() {
        return;
    }
    let size = options.part_size.max(1);
    if ids.len() <= size {
        ids.sort_unstable();
        parts.push(ids.len());
        return;
    }
    // The set's own graph: vertex i is ids[i], with only the edges inside the set.
    for (i, &v) in ids.iter().enumerate() {
        local[v as usize] = i as u32;
    }
    let lists: Vec<Vec<(u32, u64)>> = ids
        .iter()
        .map(|&v| {
            adj[v as usize]
                .iter()
                .filter(|&&(u, _)| local[u as usize] != u32::MAX)
                .map(|&(u, w)| (local[u as usize], w))
                .collect()
        })
        .collect();
    for &v in ids.iter() {
        local[v as usize] = u32::MAX;
    }
    if lists.iter().all(Vec::is_empty) {
        ids.sort_unstable();
        // Nothing pulls these records together or apart: leaf-sized parts in their input order.
        for chunk in ids.chunks(size) {
            parts.push(chunk.len());
        }
        return;
    }
    let mut levels = vec![Graph {
        weight: vec![1; ids.len()],
        adj: lists.into_iter().map(merged).collect(),
    }];
    let mut maps: Vec<Vec<u32>> = Vec::new();
    while levels.last().map_or(0, Graph::len) > COARSEST {
        let Some((coarse, map)) = coarsen(levels.last().expect("a level"), size as u64, rng) else {
            break;
        };
        levels.push(coarse);
        maps.push(map);
    }
    let total = ids.len() as u64;
    let coarsest = levels.last().expect("a level");
    let heaviest = coarsest.weight.iter().copied().max().unwrap_or(1);
    let slack = (total * 3).div_ceil(200).max(heaviest);
    let limit = (total.div_ceil(2) + slack).min(total - 1);
    let mut best: Option<(u64, Vec<bool>)> = None;
    let starts = shuffled(coarsest.len(), rng);
    for &start in starts.iter().take(TRIES) {
        let mut side = grow(coarsest, start as usize, limit);
        refine(coarsest, &mut side, limit, options.iterations);
        let cut = coarsest.cut(&side);
        if best.as_ref().is_none_or(|(c, _)| cut < *c) {
            best = Some((cut, side));
        }
    }
    let mut side = best.expect("a try").1;
    for level in (0..maps.len()).rev() {
        let map = &maps[level];
        side = map.iter().map(|&c| side[c as usize]).collect();
        refine(&levels[level], &mut side, limit, options.iterations);
    }
    // Each half keeps the set's relative order.
    let first: Vec<u32> = (0..ids.len())
        .filter(|&i| !side[i])
        .map(|i| ids[i])
        .collect();
    let second: Vec<u32> = (0..ids.len())
        .filter(|&i| side[i])
        .map(|i| ids[i])
        .collect();
    let mid = first.len();
    ids[..mid].copy_from_slice(&first);
    ids[mid..].copy_from_slice(&second);
    let (a, b) = ids.split_at_mut(mid);
    split(adj, a, local, options, rng, parts);
    split(adj, b, local, options, rng, parts);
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

    #[test]
    fn heavy_pairs_of_families_far_apart_share_a_part() {
        // 600 families of 6 vertices (a parent and 5 children, weight 1), in input order. Families 7i and 7i + 300
        // (i = 1 to 40) are joined by an edge of weight 8 between every vertex of one and every vertex of the other,
        // so each of the 40 pairs starts across the first split. Decision 275: no part cuts a pair.
        const FAMILY: u32 = 6;
        let mut edges = Vec::new();
        for f in 0..600u32 {
            for k in 1..FAMILY {
                edges.push((f * FAMILY + k, f * FAMILY, 1));
            }
        }
        let pairs: Vec<(u32, u32)> = (1..=40).map(|i| (7 * i - 1, 7 * i + 299)).collect();
        for &(a, b) in &pairs {
            for x in 0..FAMILY {
                for y in 0..FAMILY {
                    edges.push((a * FAMILY + x, b * FAMILY + y, 8));
                }
            }
        }
        let n = (600 * FAMILY) as usize;
        for part_size in [36, 57, 1800] {
            let options = BisectOptions {
                iterations: 20,
                part_size,
                seed: 7,
            };
            let (order, starts) = bisect_parts(n, &edges, options);
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, (0..n as u32).collect::<Vec<_>>());
            let mut part = vec![0usize; n];
            let mut bounds = starts.clone();
            bounds.push(n);
            for (i, w) in bounds.windows(2).enumerate() {
                assert!(w[1] > w[0] && w[1] - w[0] <= part_size, "part {i}: {w:?}");
                for &v in &order[w[0]..w[1]] {
                    part[v as usize] = i;
                }
            }
            for &(a, b) in &pairs {
                let p = part[(a * FAMILY) as usize];
                assert!(
                    (0..FAMILY).all(|x| part[(a * FAMILY + x) as usize] == p
                        && part[(b * FAMILY + x) as usize] == p),
                    "part_size {part_size}: families {a} and {b} are apart"
                );
            }
            assert_eq!(
                bisect_parts(n, &edges, options),
                (order, starts),
                "deterministic"
            );
        }
    }
}
