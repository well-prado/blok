//! Pure line-based diff3 merge used by `blokctl upgrade block` (zero external `git` required).
//!
//! Each side is aligned with the base through a longest common subsequence, then the three
//! files are walked chunk by chunk (Khanna, Kunal & Pierce, "A Formal Investigation of
//! Diff3"): lines kept by both sides are copied, a chunk changed on one side only takes that
//! side, identical changes merge, and only different edits to the same base span conflict.
//! Inserting or deleting lines therefore never shifts the rest of the file into a conflict.

/// The lines around a conflict that [`merge_three_way`] leaves for the developer.
const MARKER_YOURS: &str = "<<<<<<< yours";
const MARKER_UPSTREAM: &str = ">>>>>>> upstream";

/// Whether `content` still has a conflict that [`merge_three_way`] left in it.
pub fn has_conflict_markers(content: &str) -> bool {
    content
        .lines()
        .any(|line| line == MARKER_YOURS || line == MARKER_UPSTREAM)
}

/// Outcome of merging an ejected block file against an upstream block update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeOutcome {
    pub content: String,
    pub had_conflicts: bool,
}

/// Largest LCS table (cells) computed for the differing middle of two files. Beyond it the
/// middle is treated as fully rewritten, which keeps memory bounded on huge files.
const MAX_LCS_CELLS: usize = 4_000_000;

/// Merges `ours` (user edits) and `theirs` (new upstream block) relative to `base` (original eject).
///
/// - Unchanged user file -> fast-forward to `theirs`.
/// - Unchanged upstream file -> keep `ours`.
/// - Disjoint edits, including inserted or deleted lines -> clean automatic merge.
/// - Different edits to the same base span -> standard conflict markers without losing user code.
pub fn merge_three_way(base: &str, ours: &str, theirs: &str) -> MergeOutcome {
    if ours == base {
        return MergeOutcome {
            content: theirs.to_owned(),
            had_conflicts: false,
        };
    }
    if theirs == base || ours == theirs {
        return MergeOutcome {
            content: ours.to_owned(),
            had_conflicts: false,
        };
    }

    let base_lines: Vec<&str> = base.lines().collect();
    let our_lines: Vec<&str> = ours.lines().collect();
    let their_lines: Vec<&str> = theirs.lines().collect();
    let sides = Sides {
        base: &base_lines,
        ours: &our_lines,
        theirs: &their_lines,
        ours_at: match_lines(&base_lines, &our_lines),
        theirs_at: match_lines(&base_lines, &their_lines),
    };
    let mut merged = MergedLines::default();
    sides.walk(&mut merged);

    let mut content = merged.lines.join("\n");
    if ours.ends_with('\n') || theirs.ends_with('\n') {
        content.push('\n');
    }
    MergeOutcome {
        content,
        had_conflicts: merged.had_conflicts,
    }
}

/// The three files plus, for every base line, the line it is matched to in each side.
struct Sides<'a> {
    base: &'a [&'a str],
    ours: &'a [&'a str],
    theirs: &'a [&'a str],
    ours_at: Vec<Option<usize>>,
    theirs_at: Vec<Option<usize>>,
}

impl Sides<'_> {
    /// Walks stable chunks (base lines kept in place by both sides) and the unstable
    /// chunks between them, handing each to `merged`.
    fn walk(&self, merged: &mut MergedLines) {
        let (mut b, mut o, mut t) = (0, 0, 0);
        loop {
            let run = self.stable_run(b, o, t);
            if run > 0 {
                merged.push(slice(self.base, b, b + run));
                (b, o, t) = (b + run, o + run, t + run);
                continue;
            }
            let anchor = self.next_anchor(b, o, t);
            let (nb, no, nt) =
                anchor.unwrap_or((self.base.len(), self.ours.len(), self.theirs.len()));
            merged.resolve(
                slice(self.base, b, nb),
                slice(self.ours, o, no),
                slice(self.theirs, t, nt),
            );
            if anchor.is_none() {
                return;
            }
            (b, o, t) = (nb, no, nt);
        }
    }

    /// How many base lines from `b` both sides keep, in order, from `o` and `t`.
    fn stable_run(&self, b: usize, o: usize, t: usize) -> usize {
        (0..self.base.len().saturating_sub(b))
            .take_while(|k| {
                self.ours_at.get(b + k) == Some(&Some(o + k))
                    && self.theirs_at.get(b + k) == Some(&Some(t + k))
            })
            .count()
    }

    /// The next base line at or after `b` that both sides kept (past `o` and `t`).
    fn next_anchor(&self, b: usize, o: usize, t: usize) -> Option<(usize, usize, usize)> {
        (b..self.base.len()).find_map(|j| {
            match (
                self.ours_at.get(j).copied()?,
                self.theirs_at.get(j).copied()?,
            ) {
                (Some(oj), Some(tj)) if oj >= o && tj >= t => Some((j, oj, tj)),
                _ => None,
            }
        })
    }
}

/// Merged output lines and whether any chunk conflicted.
#[derive(Default)]
struct MergedLines {
    lines: Vec<String>,
    had_conflicts: bool,
}

impl MergedLines {
    fn push(&mut self, lines: &[&str]) {
        self.lines.extend(lines.iter().map(|l| (*l).to_owned()));
    }

    /// Resolves one unstable chunk: a one-sided or identical change merges cleanly.
    fn resolve(&mut self, base: &[&str], ours: &[&str], theirs: &[&str]) {
        if ours == base {
            self.push(theirs);
        } else if theirs == base || ours == theirs {
            self.push(ours);
        } else {
            self.had_conflicts = true;
            self.lines.push(MARKER_YOURS.to_owned());
            self.push(ours);
            self.lines.push("=======".to_owned());
            self.push(theirs);
            self.lines.push(MARKER_UPSTREAM.to_owned());
        }
    }
}

fn slice<'a>(lines: &'a [&'a str], from: usize, to: usize) -> &'a [&'a str] {
    lines.get(from..to).unwrap_or_default()
}

/// For every `base` line, the index of the `other` line it is matched to (LCS), if any.
fn match_lines(base: &[&str], other: &[&str]) -> Vec<Option<usize>> {
    let mut at = vec![None; base.len()];
    let prefix = base.iter().zip(other).take_while(|(a, b)| a == b).count();
    let room = base.len().min(other.len()) - prefix;
    let suffix = base
        .iter()
        .rev()
        .zip(other.iter().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    for (i, slot) in at.iter_mut().enumerate().take(prefix) {
        *slot = Some(i);
    }
    for k in 1..=suffix {
        if let Some(slot) = at.get_mut(base.len() - k) {
            *slot = Some(other.len() - k);
        }
    }
    let base_mid = slice(base, prefix, base.len() - suffix);
    let other_mid = slice(other, prefix, other.len() - suffix);
    for (i, j) in lcs_pairs(base_mid, other_mid) {
        if let Some(slot) = at.get_mut(prefix + i) {
            *slot = Some(prefix + j);
        }
    }
    at
}

/// Index pairs of one longest common subsequence of `left` and `right` (classic dynamic
/// programming).
fn lcs_pairs(left: &[&str], right: &[&str]) -> Vec<(usize, usize)> {
    let (rows, cols) = (left.len(), right.len());
    if rows == 0 || cols == 0 || rows.saturating_mul(cols) > MAX_LCS_CELLS {
        return Vec::new();
    }
    // `len[row * width + col]` = LCS length of `left[row..]` and `right[col..]`.
    let width = cols + 1;
    let mut len = vec![0_u32; (rows + 1) * width];
    for row in (0..rows).rev() {
        for col in (0..cols).rev() {
            let here = row * width + col;
            len[here] = if left[row] == right[col] {
                len[here + width + 1] + 1
            } else {
                len[here + width].max(len[here + 1])
            };
        }
    }
    let (mut row, mut col) = (0, 0);
    let mut pairs = Vec::new();
    while row < rows && col < cols {
        let here = row * width + col;
        if left[row] == right[col] {
            pairs.push((row, col));
            (row, col) = (row + 1, col + 1);
        } else if len[here + width] >= len[here + 1] {
            row += 1;
        } else {
            col += 1;
        }
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::{has_conflict_markers, merge_three_way};

    fn clean(base: &str, ours: &str, theirs: &str) -> String {
        let out = merge_three_way(base, ours, theirs);
        assert!(!out.had_conflicts, "unexpected conflict:\n{}", out.content);
        out.content
    }

    #[test]
    fn conflict_markers_are_found_until_resolved() {
        let merged = merge_three_way("a\nb\nc\n", "a\nX\nc\n", "a\nZ\nc\n");
        assert!(merged.had_conflicts && has_conflict_markers(&merged.content));
        assert!(!has_conflict_markers("a\nX\nc\n"));
        assert!(!has_conflict_markers("say(\"<<<<<<< yours\")\n=======\n"));
    }

    #[test]
    fn inserted_line_does_not_shift_later_edits_into_conflicts() {
        let base = "a\nb\nc\nd\ne\n";
        let ours = "a\nINSERTED\nb\nc\nd\ne\n";
        let theirs = "a\nb\nc\nd\nE\n";
        assert_eq!(clean(base, ours, theirs), "a\nINSERTED\nb\nc\nd\nE\n");
        assert_eq!(clean(base, theirs, ours), "a\nINSERTED\nb\nc\nd\nE\n");
    }

    #[test]
    fn deletions_and_insertions_on_both_sides_merge_cleanly() {
        let base = "1\n2\n3\n4\n5\n6\n";
        let ours = "1\n3\n4\n5\n6\n7\n";
        let theirs = "0\n1\n2\n3\n4\n6\n";
        assert_eq!(clean(base, ours, theirs), "0\n1\n3\n4\n6\n7\n");
    }

    #[test]
    fn identical_edits_on_both_sides_merge_once() {
        let base = "a\nb\nc\n";
        let both = "a\nB\nc\nd\n";
        let ours = "x\na\nB\nc\nd\n";
        assert_eq!(clean(base, ours, both), "x\na\nB\nc\nd\n");
    }

    #[test]
    fn overlapping_different_edits_conflict_and_keep_both_sides() {
        let out = merge_three_way("a\nb\nc\nd\n", "a\nX\nY\nc\nd\n", "a\nZ\nc\nd\n");
        assert!(out.had_conflicts);
        assert_eq!(
            out.content,
            "a\n<<<<<<< yours\nX\nY\n=======\nZ\n>>>>>>> upstream\nc\nd\n"
        );
    }

    #[test]
    fn different_appends_at_end_of_file_conflict() {
        let out = merge_three_way("a\n", "a\nours\n", "a\ntheirs\n");
        assert!(out.had_conflicts);
        assert!(
            out.content
                .starts_with("a\n<<<<<<< yours\nours\n=======\ntheirs\n")
        );
    }

    #[test]
    fn ejected_workflow_with_added_step_takes_an_upstream_version_bump() {
        let base = "{\n  \"name\": \"Login\",\n  \"version\": \"1.0.0\",\n  \"steps\": [\n    { \"name\": \"session\" }\n  ]\n}\n";
        let ours = base.replace(
            "    { \"name\": \"session\" }\n",
            "    { \"name\": \"audit\" },\n    { \"name\": \"session\" }\n",
        );
        let theirs = base.replace("1.0.0", "1.1.0");
        let merged = clean(base, &ours, &theirs);
        assert!(merged.contains("\"1.1.0\""));
        assert!(merged.contains("{ \"name\": \"audit\" },\n    { \"name\": \"session\" }"));
    }
}
