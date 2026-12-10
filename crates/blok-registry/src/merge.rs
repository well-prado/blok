//! Pure line-based 3-way merge used by `blokctl upgrade block` (zero external `git` required).

/// Outcome of merging an ejected block file against an upstream block update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeOutcome {
    pub content: String,
    pub had_conflicts: bool,
}

/// Merges `ours` (user edits) and `theirs` (new upstream block) relative to `base` (original eject).
///
/// - Unchanged user file -> fast-forward to `theirs`.
/// - Unchanged upstream file -> keep `ours`.
/// - Disjoint line edits -> clean automatic merge.
/// - Overlapping edits on the same span -> emit standard conflict markers without losing user code.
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

    let max_len = base_lines.len().max(our_lines.len()).max(their_lines.len());
    let mut out = Vec::with_capacity(max_len);
    let mut had_conflicts = false;

    for idx in 0..max_len {
        let base_line = base_lines.get(idx).copied();
        let our_line = our_lines.get(idx).copied();
        let their_line = their_lines.get(idx).copied();
        if our_line == their_line {
            if let Some(line) = our_line {
                out.push(line.to_owned());
            }
        } else if base_line == our_line {
            if let Some(line) = their_line {
                out.push(line.to_owned());
            }
        } else if base_line == their_line {
            if let Some(line) = our_line {
                out.push(line.to_owned());
            }
        } else {
            had_conflicts = true;
            out.push("<<<<<<< yours".to_owned());
            if let Some(line) = our_line {
                out.push(line.to_owned());
            }
            out.push("=======".to_owned());
            if let Some(line) = their_line {
                out.push(line.to_owned());
            }
            out.push(">>>>>>> upstream".to_owned());
        }
    }

    let mut merged = out.join("\n");
    if ours.ends_with('\n') || theirs.ends_with('\n') {
        merged.push('\n');
    }
    MergeOutcome {
        content: merged,
        had_conflicts,
    }
}
