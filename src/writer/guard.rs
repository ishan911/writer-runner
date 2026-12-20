//! Port of `Services\SentenceGuard` (compare, restored, diff). Reports only
//! since job 006: "Reworked N of M sentences" and the restored warning.

use crate::writer::text;
use serde_json::{Value, json};
use std::collections::HashMap;

pub struct Compare {
    pub rewritten: i64,
    pub total: usize,
    /// `fixes` column: [{sentence, before, after}, …].
    pub fixes: Vec<Value>,
}

struct Diff {
    lcs: usize,
    changes: Vec<(String, String)>,
}

fn diff(a: &[String], b: &[String]) -> Diff {
    let (n, m) = (a.len(), b.len());
    let mut t = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if a[i] == b[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
        }
    }
    let mut changes = vec![];
    let (mut i, mut j) = (0, 0);
    let (mut del, mut ins): (Vec<&str>, Vec<&str>) = (vec![], vec![]);
    let flush = |del: &mut Vec<&str>, ins: &mut Vec<&str>, changes: &mut Vec<(String, String)>| {
        if !del.is_empty() || !ins.is_empty() {
            changes.push((del.join(" "), ins.join(" ")));
            del.clear();
            ins.clear();
        }
    };
    while i < n && j < m {
        if a[i] == b[j] {
            flush(&mut del, &mut ins, &mut changes);
            i += 1;
            j += 1;
        } else if t[i + 1][j] >= t[i][j + 1] {
            del.push(&a[i]);
            i += 1;
        } else {
            ins.push(&b[j]);
            j += 1;
        }
    }
    while i < n {
        del.push(&a[i]);
        i += 1;
    }
    while j < m {
        ins.push(&b[j]);
        j += 1;
    }
    flush(&mut del, &mut ins, &mut changes);
    Diff { lcs: t[0][0], changes }
}

struct Pair {
    bad: i64,
    diff: Diff,
    a: String,
    b: String,
}

/// `SentenceGuard::compare`: sentences aligned by content (1:1, split, join,
/// dropped, added), the fewest rewrites over the alignment.
pub fn compare(before: &str, after: &str, max_words: i64, max_ratio: f64) -> Compare {
    let a = text::sentences(before);
    let b = text::sentences(after);
    let (n, m) = (a.len(), b.len());
    let mut pairs: HashMap<(usize, usize, usize, usize), Pair> = HashMap::new();

    let cost = |i0: usize, i1: usize, j0: usize, j1: usize, pairs: &mut HashMap<_, Pair>| -> i64 {
        if let Some(p) = pairs.get(&(i0, i1, j0, j1)) {
            return p.bad;
        }
        let sa = a[i0..i1].join(" ");
        let sb = b[j0..j1].join(" ");
        let wa = text::words(&sa);
        let wb = text::words(&sb);
        let d = diff(&wa, &wb);
        let changed = wa.len().max(wb.len()) as i64 - d.lcs as i64;
        let limit = if i1 - i0 > 1 || j1 - j0 > 1 {
            let shortest = a[i0..i1].iter().chain(b[j0..j1].iter()).map(|x| text::words(x).len() as i64).min().unwrap_or(0);
            max_words.min((shortest - 1).max(0))
        } else {
            2i64.max((max_ratio * (wa.len().max(1) as f64)).ceil() as i64)
        };
        let bad = if changed > limit { (i1 - i0).max(j1 - j0) as i64 } else { 0 };
        pairs.insert((i0, i1, j0, j1), Pair { bad, diff: d, a: sa, b: sb });
        bad
    };

    const INF: i64 = i64::MAX >> 1;
    let mut dp = vec![vec![INF; m + 1]; n + 1];
    let mut from: HashMap<(usize, usize), (usize, usize)> = HashMap::new();
    dp[0][0] = 0;
    for i in 0..=n {
        for j in 0..=m {
            if dp[i][j] == INF {
                continue;
            }
            for (da, db) in [(1, 1), (1, 2), (2, 1), (1, 0), (0, 1)] {
                let (ni, nj) = (i + da, j + db);
                if ni > n || nj > m {
                    continue;
                }
                let c = if da == 0 || db == 0 { 1 } else { cost(i, ni, j, nj, &mut pairs) };
                if dp[i][j] + c < dp[ni][nj] {
                    dp[ni][nj] = dp[i][j] + c;
                    from.insert((ni, nj), (i, j));
                }
            }
        }
    }

    let mut steps = vec![];
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        let (pi, pj) = from[&(i, j)];
        steps.push((pi, i, pj, j));
        (i, j) = (pi, pj);
    }
    let mut fixes = vec![];
    for (i0, i1, j0, j1) in steps.into_iter().rev() {
        if i0 == i1 || j0 == j1 {
            continue;
        }
        let p = &pairs[&(i0, i1, j0, j1)];
        for (before, after) in &p.diff.changes {
            fixes.push(json!({"sentence": j0 + 1, "before": before, "after": after}));
        }
        if p.diff.changes.is_empty() && crate::php::trim(&p.a) != crate::php::trim(&p.b) {
            fixes.push(json!({"sentence": j0 + 1, "before": crate::php::trim(&p.a), "after": crate::php::trim(&p.b)}));
        }
    }
    Compare { rewritten: dp[n][m], total: n.max(m), fixes }
}

pub struct Restored {
    pub reverted: bool,
    pub restored: usize,
    pub total: usize,
}

/// `SentenceGuard::restored`: did the scrub put the first version back?
pub fn restored(v1: &str, humanized: &str, final_text: &str, revert_share: f64, near_words: i64, near_ratio: f64) -> Restored {
    let v1w: Vec<Vec<String>> = text::sentences(v1).iter().map(|s| text::words(s)).collect();
    let huw: Vec<Vec<String>> = text::sentences(humanized).iter().map(|s| text::words(s)).collect();
    let near = |f: &[String], pool: &[Vec<String>]| -> bool {
        pool.iter().any(|s| {
            let limit = near_words.max((near_ratio * s.len() as f64).ceil() as i64);
            if (s.len() as i64 - f.len() as i64).abs() > limit {
                return false;
            }
            (s.len().max(f.len()) as i64 - diff(s, f).lcs as i64) <= limit
        })
    };
    let (mut total, mut restored) = (0, 0);
    for sentence in text::sentences(final_text) {
        let f = text::words(&sentence);
        total += 1;
        if near(&f, &v1w) && !near(&f, &huw) {
            restored += 1;
        }
    }
    Restored { reverted: total > 0 && restored as f64 / total as f64 > revert_share, restored, total }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_light_fix_is_not_a_rewrite() {
        let c = compare("The dorm is big. You meet roomates.", "The dorm is big. You meet roommates.", 8, 0.4);
        assert_eq!(c.rewritten, 0);
        assert_eq!(c.total, 2);
        assert_eq!(c.fixes, vec![json!({"sentence": 2, "before": "roomates", "after": "roommates"})]);
    }

    #[test]
    fn a_new_sentence_is_a_rewrite() {
        let c = compare("Give it an hour.", "Every single sentence is new.", 8, 0.4);
        assert_eq!(c.rewritten, 1);
    }

    #[test]
    fn restoring_v1_is_caught() {
        let r = restored("Alpha beta gamma delta.", "Zeta eta theta iota.", "Alpha beta gamma delta.", 0.6, 3, 0.2);
        assert!(r.reverted);
    }
}
