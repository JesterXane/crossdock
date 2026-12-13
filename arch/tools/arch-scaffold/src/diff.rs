//! Line diffs for the drift report: Myers' O(ND) shortest edit script (E. W. Myers, "An O(ND) Difference Algorithm
//! and Its Variations", Algorithmica 1(2), 1986, pp. 251–266), printed as unified-diff hunks with three lines of
//! context, in the layout GNU diff uses
//! (<https://www.gnu.org/software/diffutils/manual/html_node/Detailed-Unified.html>).

/// One line of an edit script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit<'a> {
    Same(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

/// The shortest edit script from `a` to `b` (Myers 1986, section 2, the greedy forward algorithm, with the trace of
/// each round's furthest-reaching paths kept to recover the script).
pub fn edits<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<Edit<'a>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = (n + m) as usize;
    let off = max as isize;
    let mut v = vec![0isize; 2 * max + 2];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    'outer: for d in 0..=max as isize {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let i = (k + off) as usize;
            let mut x = if k == -d || (k != d && v[i - 1] < v[i + 1]) {
                v[i + 1]
            } else {
                v[i - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[i] = x;
            if x >= n && y >= m {
                trace.push(v.clone());
                break 'outer;
            }
            k += 2;
        }
    }
    // Walk back from (n, m). trace[d] holds the furthest x on each diagonal before round d; the last entry is
    // after the final round, so rounds run from trace.len() - 2 down to 0.
    let mut out = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..trace.len() as isize - 1).rev() {
        let v = &trace[d as usize];
        let k = x - y;
        let i = (k + off) as usize;
        let prev_k = if k == -d || (k != d && v[i - 1] < v[i + 1]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = v[(prev_k + off) as usize];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            out.push(Edit::Same(a[x as usize - 1]));
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            if x == prev_x {
                out.push(Edit::Insert(b[y as usize - 1]));
            } else {
                out.push(Edit::Delete(a[x as usize - 1]));
            }
            x = prev_x;
            y = prev_y;
        }
    }
    out.reverse();
    out
}

/// A unified diff of `old` (labelled `old_name`) against `new` (`new_name`), or `None` when they are equal. Lines are
/// compared after their line endings are removed, so a CRLF checkout of an LF template is not drift.
pub fn unified(old_name: &str, old: &str, new_name: &str, new: &str) -> Option<String> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a == b {
        return None;
    }
    let script = edits(&a, &b);
    const CONTEXT: usize = 3;
    // Line numbers before each edit, 1-based.
    let mut pos = Vec::with_capacity(script.len());
    let (mut i, mut j) = (1usize, 1usize);
    for e in &script {
        pos.push((i, j));
        match e {
            Edit::Same(_) => {
                i += 1;
                j += 1;
            }
            Edit::Delete(_) => i += 1,
            Edit::Insert(_) => j += 1,
        }
    }
    let changed: Vec<usize> = (0..script.len())
        .filter(|&k| !matches!(script[k], Edit::Same(_)))
        .collect();
    let mut out = format!("--- {old_name}\n+++ {new_name}\n");
    let mut c = 0;
    while c < changed.len() {
        let start = changed[c].saturating_sub(CONTEXT);
        let mut end = changed[c];
        while c + 1 < changed.len() && changed[c + 1] <= end + 2 * CONTEXT + 1 {
            c += 1;
            end = changed[c];
        }
        let end = (end + CONTEXT).min(script.len() - 1);
        let (a_start, b_start) = pos[start];
        let a_len = script[start..=end]
            .iter()
            .filter(|e| !matches!(e, Edit::Insert(_)))
            .count();
        let b_len = script[start..=end]
            .iter()
            .filter(|e| !matches!(e, Edit::Delete(_)))
            .count();
        // GNU diff writes the line before an empty range: "-0,0" for an empty old file.
        let range = |s: usize, l: usize| match l {
            1 => format!("{s}"),
            0 => format!("{},0", s - 1),
            _ => format!("{s},{l}"),
        };
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            range(a_start, a_len),
            range(b_start, b_len)
        ));
        for e in &script[start..=end] {
            match e {
                Edit::Same(l) => out.push_str(&format!(" {l}\n")),
                Edit::Delete(l) => out.push_str(&format!("-{l}\n")),
                Edit::Insert(l) => out.push_str(&format!("+{l}\n")),
            }
        }
        c += 1;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply<'a>(script: &[Edit<'a>]) -> (Vec<&'a str>, Vec<&'a str>) {
        let mut a = Vec::new();
        let mut b = Vec::new();
        for e in script {
            match e {
                Edit::Same(l) => {
                    a.push(*l);
                    b.push(*l);
                }
                Edit::Delete(l) => a.push(*l),
                Edit::Insert(l) => b.push(*l),
            }
        }
        (a, b)
    }

    #[test]
    fn the_script_rebuilds_both_sides_and_is_shortest_for_the_papers_example() {
        // Myers 1986, figure 1: A = abcabba, B = cbabac, D = 5.
        let a: Vec<&str> = "a b c a b b a".split(' ').collect();
        let b: Vec<&str> = "c b a b a c".split(' ').collect();
        let s = edits(&a, &b);
        assert_eq!(apply(&s), (a.clone(), b.clone()));
        assert_eq!(s.iter().filter(|e| !matches!(e, Edit::Same(_))).count(), 5);
    }

    #[test]
    fn edge_cases_rebuild_both_sides() {
        let cases: [(&[&str], &[&str]); 5] = [
            (&[], &[]),
            (&[], &["x"]),
            (&["x"], &[]),
            (&["a", "b"], &["a", "b"]),
            (&["a", "b", "c"], &["x", "y"]),
        ];
        for (a, b) in cases {
            let s = edits(a, b);
            assert_eq!(apply(&s), (a.to_vec(), b.to_vec()), "{a:?} -> {b:?}");
        }
    }

    #[test]
    fn a_pseudo_random_sweep_rebuilds_both_sides() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        const WORDS: [&str; 4] = ["a", "b", "c", "d"];
        for _ in 0..500 {
            let la = (next() % 12) as usize;
            let lb = (next() % 12) as usize;
            let a: Vec<&str> = (0..la).map(|_| WORDS[(next() % 4) as usize]).collect();
            let b: Vec<&str> = (0..lb).map(|_| WORDS[(next() % 4) as usize]).collect();
            let s = edits(&a, &b);
            assert_eq!(apply(&s), (a.clone(), b.clone()), "{a:?} -> {b:?}");
        }
    }

    #[test]
    fn unified_hunks_have_context_and_ranges() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        let new = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n10\n";
        assert_eq!(
            unified("a", old, "b", new).unwrap(),
            "--- a\n+++ b\n@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n"
        );
        assert_eq!(unified("a", "x\r\ny\r\n", "b", "x\ny\n"), None);
        assert_eq!(
            unified("a", "", "b", "x\n").unwrap(),
            "--- a\n+++ b\n@@ -0,0 +1 @@\n+x\n"
        );
    }
}
