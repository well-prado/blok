//! The lines a draft changes, as a person reads them in a pull request.

use std::fmt::Write as _;

/// Lines shown around a change.
const AROUND: usize = 3;
/// Past this many line pairs, the changed middle is shown as removed and added whole.
const MAX_PAIRS: usize = 4_000_000;

enum Line<'a> {
    Same(&'a str),
    Gone(&'a str),
    New(&'a str),
}

/// The unified diff of one file; empty when nothing changed.
pub(super) fn unified(path: &str, before: Option<&str>, after: Option<&str>) -> String {
    if before == after {
        return String::new();
    }
    let side = |text: Option<&str>, letter: &str| {
        text.map_or_else(|| "/dev/null".to_owned(), |_| format!("{letter}/{path}"))
    };
    let mut out = format!("--- {}\n+++ {}\n", side(before, "a"), side(after, "b"));
    let (old, new): (Vec<&str>, Vec<&str>) = (
        before.unwrap_or_default().lines().collect(),
        after.unwrap_or_default().lines().collect(),
    );
    hunks(&compare(&old, &new), &mut out);
    out
}

fn compare<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Line<'a>> {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (rest_old, rest_new) = (&old[head..], &new[head..]);
    let tails = rest_old.iter().rev().zip(rest_new.iter().rev());
    let tail = tails.take_while(|(a, b)| a == b).count();
    let mid_old = &rest_old[..rest_old.len() - tail];
    let mid_new = &rest_new[..rest_new.len() - tail];
    let mut lines: Vec<Line<'a>> = old[..head].iter().map(|l| Line::Same(l)).collect();
    if mid_old.len() * mid_new.len() > MAX_PAIRS {
        lines.extend(mid_old.iter().map(|l| Line::Gone(l)));
        lines.extend(mid_new.iter().map(|l| Line::New(l)));
    } else {
        longest_common(mid_old, mid_new, &mut lines);
    }
    lines.extend(old[old.len() - tail..].iter().map(|l| Line::Same(l)));
    lines
}

fn longest_common<'a>(old: &[&'a str], new: &[&'a str], lines: &mut Vec<Line<'a>>) {
    let wide = new.len() + 1;
    let mut common = vec![0_u32; (old.len() + 1) * wide];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i * wide + j] = if old[i] == new[j] {
                common[(i + 1) * wide + j + 1] + 1
            } else {
                common[(i + 1) * wide + j].max(common[i * wide + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            lines.push(Line::Same(old[i]));
            (i, j) = (i + 1, j + 1);
        } else if common[(i + 1) * wide + j] >= common[i * wide + j + 1] {
            lines.push(Line::Gone(old[i]));
            i += 1;
        } else {
            lines.push(Line::New(new[j]));
            j += 1;
        }
    }
    lines.extend(old[i..].iter().map(|l| Line::Gone(l)));
    lines.extend(new[j..].iter().map(|l| Line::New(l)));
}

fn hunks(lines: &[Line<'_>], out: &mut String) {
    let changed = |i: usize| !matches!(lines[i], Line::Same(_));
    let near =
        |i: usize| (i.saturating_sub(AROUND)..(i + AROUND + 1).min(lines.len())).any(changed);
    let (mut old_line, mut new_line, mut i) = (1, 1, 0);
    while i < lines.len() {
        if !near(i) {
            (old_line, new_line, i) = (old_line + 1, new_line + 1, i + 1);
            continue;
        }
        let end = (i..lines.len()).find(|k| !near(*k)).unwrap_or(lines.len());
        let (mut body, mut gone, mut added) = (String::new(), 0, 0);
        for line in &lines[i..end] {
            let (mark, text, in_old, in_new) = match line {
                Line::Same(text) => (' ', text, 1, 1),
                Line::Gone(text) => ('-', text, 1, 0),
                Line::New(text) => ('+', text, 0, 1),
            };
            let _ = writeln!(body, "{mark}{text}");
            (gone, added) = (gone + in_old, added + in_new);
        }
        let first = |line: usize, count: usize| if count == 0 { line - 1 } else { line };
        let _ = write!(
            out,
            "@@ -{},{gone} +{},{added} @@\n{body}",
            first(old_line, gone),
            first(new_line, added)
        );
        (old_line, new_line, i) = (old_line + gone, new_line + added, end);
    }
}

#[cfg(test)]
mod tests {
    use super::unified;

    #[test]
    fn a_change_shows_with_the_lines_around_it() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let after = "a\nb\nc\nd\nE\nf\ng\nh\ni\n";
        let want = "--- a/x\n+++ b/x\n@@ -2,7 +2,8 @@\n b\n c\n d\n-e\n+E\n f\n g\n h\n+i\n";
        assert_eq!(unified("x", Some(before), Some(after)), want);
        assert_eq!(unified("x", Some("a"), Some("a")), "");
        let new = "--- /dev/null\n+++ b/x\n@@ -0,0 +1,1 @@\n+a\n";
        assert_eq!(unified("x", None, Some("a\n")), new);
        let gone = "--- a/x\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-a\n";
        assert_eq!(unified("x", Some("a\n"), None), gone);
    }
}
