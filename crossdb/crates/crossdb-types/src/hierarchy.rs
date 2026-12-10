//! `HIERARCHY`: ORDPATH labels (P. O'Neil, E. O'Neil, S. Pal, I. Cseri, G. Schaller and N. Westbury, "ORDPATHs:
//! Insert-Friendly XML Node Labels", SIGMOD 2004, <https://doi.org/10.1145/1007568.1007686>), with each component
//! stored as an [`ord-int`](crate::ordint) (CrossDB-Storage-Format, "Hierarchy values").
//!
//! A label is a sequence of signed components. Each level of the tree is zero or more even components (a "caret"
//! that makes room between two siblings) followed by one odd component. The root is the empty label.

use std::fmt;

use crate::error::{DecodeError, ValueError};
use crate::ordint;

/// An ORDPATH label. Ordering is component by component, and a prefix sorts first: that is depth-first order, and
/// it is also the order of the `row-key/1` bytes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Hierarchy(Vec<i64>);

impl Hierarchy {
    /// The root: the empty label.
    pub fn root() -> Hierarchy {
        Hierarchy(Vec::new())
    }

    /// A label from its components; the last component must be odd (or the label empty).
    pub fn new(components: Vec<i64>) -> Result<Hierarchy, ValueError> {
        if components.last().is_some_and(|c| c % 2 == 0) {
            return Err(ValueError::OutOfRange {
                ty: "HIERARCHY",
                reason: "a label's last component must be odd: each level ends with an odd component",
            });
        }
        Ok(Hierarchy(components))
    }

    pub fn components(&self) -> &[i64] {
        &self.0
    }

    /// The levels: each a run of even components ending with an odd one.
    pub fn levels(&self) -> Vec<&[i64]> {
        let mut out = Vec::new();
        let mut start = 0;
        for (i, c) in self.0.iter().enumerate() {
            if c % 2 != 0 {
                out.push(&self.0[start..=i]);
                start = i + 1;
            }
        }
        out
    }

    /// The depth: the root is at level 0.
    pub fn level(&self) -> usize {
        self.0.iter().filter(|c| *c % 2 != 0).count()
    }

    /// The parent, or `None` for the root.
    pub fn parent(&self) -> Option<Hierarchy> {
        let levels = self.levels();
        let last = levels.last()?;
        Some(Hierarchy(self.0[..self.0.len() - last.len()].to_vec()))
    }

    /// Whether `self` is a proper descendant of `ancestor`.
    pub fn is_descendant_of(&self, ancestor: &Hierarchy) -> bool {
        self.0.len() > ancestor.0.len() && self.0.starts_with(&ancestor.0)
    }

    /// The record bytes: the components' `ord-int` codes, back to back.
    pub fn encode(&self, out: &mut Vec<u8>) {
        for &c in &self.0 {
            ordint::encode(c, out);
        }
    }

    /// Decodes record bytes (all of `input`).
    pub fn decode(input: &[u8], base: usize) -> Result<Hierarchy, DecodeError> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < input.len() {
            let (c, n) = ordint::decode(&input[at..], base + at, "HIERARCHY component")?;
            out.push(c);
            at += n;
        }
        if out.last().is_some_and(|c| c % 2 == 0) {
            return Err(DecodeError::new(
                base + input.len(),
                "HIERARCHY component",
                "the last component is even",
            ));
        }
        Ok(Hierarchy(out))
    }

    /// Parses the canonical text: `/` for the root, otherwise `/` + levels separated by `/` + `/`, components within
    /// a level separated by `.` (`/1/4.1/`).
    pub fn parse(text: &str) -> Result<Hierarchy, ValueError> {
        let err = |reason| ValueError::Parse {
            ty: "HIERARCHY",
            text: text.to_owned(),
            reason,
        };
        let inner = text
            .strip_prefix('/')
            .and_then(|t| {
                if t.is_empty() {
                    Some(t)
                } else {
                    t.strip_suffix('/')
                }
            })
            .ok_or_else(|| err("a HIERARCHY starts and ends with '/'"))?;
        let mut out = Vec::new();
        if inner.is_empty() {
            return Ok(Hierarchy(out));
        }
        for level in inner.split('/') {
            let parts: Vec<&str> = level.split('.').collect();
            for (i, part) in parts.iter().enumerate() {
                let c =
                    parse_component(part).ok_or_else(|| err("a component is a decimal integer"))?;
                let last = i + 1 == parts.len();
                if last != (c % 2 != 0) {
                    return Err(err(
                        "each level is even components followed by one odd component",
                    ));
                }
                out.push(c);
            }
        }
        Ok(Hierarchy(out))
    }
}

fn parse_component(s: &str) -> Option<i64> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    let canonical = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'))
        && s != "-0";
    if canonical { s.parse().ok() } else { None }
}

impl fmt::Display for Hierarchy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("/")?;
        for level in self.levels() {
            for (i, c) in level.iter().enumerate() {
                if i > 0 {
                    f.write_str(".")?;
                }
                write!(f, "{c}")?;
            }
            f.write_str("/")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(t: &str) -> Hierarchy {
        Hierarchy::parse(t).unwrap()
    }

    #[test]
    fn text_round_trips_and_levels() {
        for t in ["/", "/1/", "/1/3/", "/1/4.1/", "/-1/", "/1/2.-2.1/5/"] {
            assert_eq!(h(t).to_string(), t);
        }
        assert_eq!(h("/1/4.1/").level(), 2);
        assert_eq!(h("/1/4.1/").parent(), Some(h("/1/")));
        assert_eq!(h("/").parent(), None);
        assert!(h("/1/4.1/").is_descendant_of(&h("/1/")));
        assert!(!h("/1/").is_descendant_of(&h("/1/")));
        for bad in [
            "", "1/", "/1", "/2/", "/3.2.1/", "/1//", "/01/", "/-0.1/", "/a/",
        ] {
            assert!(Hierarchy::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn order_is_depth_first_and_bytes_agree() {
        let sorted = [
            "/", "/-3/", "/1/", "/1/1/", "/1/1/1/", "/1/3/", "/1/4.1/", "/1/5/", "/3/",
        ];
        for w in sorted.windows(2) {
            let (a, b) = (h(w[0]), h(w[1]));
            assert!(a < b, "{a} < {b}");
            let (mut ka, mut kb) = (Vec::new(), Vec::new());
            a.encode(&mut ka);
            b.encode(&mut kb);
            ka.push(0);
            kb.push(0);
            assert!(ka < kb, "{a} < {b} in key bytes");
        }
        for t in sorted {
            let mut b = Vec::new();
            h(t).encode(&mut b);
            assert_eq!(Hierarchy::decode(&b, 0).unwrap(), h(t));
        }
        assert!(Hierarchy::decode(&[0x81, 0x02], 0).is_err()); // ends with 2
    }
}
