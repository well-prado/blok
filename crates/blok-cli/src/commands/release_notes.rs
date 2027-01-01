//! BLOK versions and the `CHANGELOG.md` notes between two of them, for `blokctl upgrade`.
//!
//! The changelog is compiled into `blokctl`, so a freshly installed binary knows every release up
//! to its own and can tell a project what changed since the version it was last upgraded with.

use std::cmp::Ordering;
use std::fmt::Write as _;

/// The changelog of this very release.
pub(crate) const CHANGELOG: &str = include_str!("../../../../CHANGELOG.md");

/// The version of this `blokctl`, which is the BLOK version it brings.
pub(crate) const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// Changelog sections a project upgrading through a release must read. `Upgrade` and `Breaking`
/// list what to do and are shown whole; the others are shown by their headline.
const ACTION_SECTIONS: &[&str] = &["Upgrade", "Breaking"];
const HEADLINE_SECTIONS: &[&str] = &["Security", "Changed", "Removed"];

/// A semantic version (`3.0.0-beta.8`, with or without a leading `v`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

impl Version {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().trim_start_matches('v');
        let raw = raw.split('+').next().unwrap_or(raw);
        let (core, pre) = match raw.split_once('-') {
            Some((core, pre)) => (core, pre.split('.').map(str::to_owned).collect()),
            None => (raw, Vec::new()),
        };
        let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
        let version = Self {
            core: [parts.next()??, parts.next()??, parts.next()??],
            pre,
        };
        parts.next().is_none().then_some(version)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [major, minor, patch] = self.core;
        write!(f, "{major}.{minor}.{patch}")?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => cmp_pre(&self.pre, &other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Semver precedence of pre-release identifiers: numbers below words, numbers by value.
fn cmp_pre(a: &[String], b: &[String]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let order = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => x.cmp(y),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

/// One release's notes a project must read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReleaseNotes {
    pub version: Version,
    /// `(section, text)`, in the changelog's order.
    pub items: Vec<(String, String)>,
}

/// The releases after `from` up to `to`, oldest first (only `to` when `from` is unknown).
pub(crate) fn notes_between(
    changelog: &str,
    from: Option<&Version>,
    to: &Version,
) -> Vec<ReleaseNotes> {
    let mut releases: Vec<ReleaseNotes> = parse_changelog(changelog)
        .into_iter()
        .filter(|r| r.version <= *to && from.map_or(r.version == *to, |f| r.version > *f))
        .collect();
    releases.sort_by(|a, b| a.version.cmp(&b.version));
    releases
}

/// Every item of the changelog's `Security` sections, with those of `[Unreleased]`, which count as
/// this release's.
pub(crate) fn security_items(changelog: &str) -> Vec<String> {
    let next = format!("## [{CURRENT}]");
    parse_changelog(&changelog.replacen("## [Unreleased]", &next, 1))
        .into_iter()
        .flat_map(|release| release.items)
        .filter_map(|(section, text)| (section == "Security").then_some(text))
        .collect()
}

/// Every `## [x.y.z]` release of the changelog with the bullets of the sections that matter.
fn parse_changelog(changelog: &str) -> Vec<ReleaseNotes> {
    let mut releases: Vec<ReleaseNotes> = Vec::new();
    let mut section = String::new();
    for line in changelog.lines() {
        if let Some(rest) = line.strip_prefix("## [") {
            let version = rest.split(']').next().and_then(Version::parse);
            if let Some(version) = version {
                releases.push(ReleaseNotes {
                    version,
                    items: Vec::new(),
                });
            }
            section.clear();
        } else if let Some(name) = line.strip_prefix("### ") {
            name.trim().clone_into(&mut section);
        } else if let Some(release) = releases.last_mut() {
            add_line(release, &section, line);
        }
    }
    releases
}

fn add_line(release: &mut ReleaseNotes, section: &str, line: &str) {
    let wanted = ACTION_SECTIONS.contains(&section) || HEADLINE_SECTIONS.contains(&section);
    if !wanted {
        return;
    }
    if let Some(item) = line.strip_prefix("- ") {
        release
            .items
            .push((section.to_owned(), item.trim().to_owned()));
    } else if line.starts_with("  ")
        && let Some((_, text)) = release.items.last_mut()
    {
        text.push(' ');
        text.push_str(line.trim());
    }
}

/// The notes as `blokctl upgrade` prints them.
pub(crate) fn render_notes(releases: &[ReleaseNotes]) -> String {
    let mut out = String::new();
    for release in releases.iter().filter(|r| !r.items.is_empty()) {
        let _ = writeln!(out, "  {}:", release.version);
        for (section, text) in &release.items {
            let shown = if ACTION_SECTIONS.contains(&section.as_str()) {
                text.clone()
            } else {
                headline(text)
            };
            let _ = writeln!(out, "    - [{section}] {shown}");
        }
    }
    out
}

/// A bullet's bold lead (`**...**`), else its first sentence.
pub(crate) fn headline(text: &str) -> String {
    if let Some(rest) = text.strip_prefix("**")
        && let Some((lead, _)) = rest.split_once("**")
    {
        return lead.to_owned();
    }
    text.split_once(". ")
        .map_or_else(|| text.to_owned(), |(first, _)| format!("{first}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(raw: &str) -> Version {
        Version::parse(raw).unwrap()
    }

    #[test]
    fn versions_order_as_semver() {
        assert!(v("3.0.0-beta.8") > v("v3.0.0-beta.7"));
        assert!(v("3.0.0-beta.10") > v("3.0.0-beta.9"));
        assert!(v("3.0.0") > v("3.0.0-beta.10"));
        assert!(v("3.0.0-rc.1") > v("3.0.0-beta.10"));
        assert!(v("3.1.0") > v("3.0.9"));
        assert_eq!(v("v3.0.0-beta.8").to_string(), "3.0.0-beta.8");
        assert!(Version::parse("3.0").is_none());
        assert!(Version::parse("latest").is_none());
    }

    const LOG: &str = "# Changelog\n\n## [Unreleased]\n\n### Upgrade\n\n- not yet\n\n\
        ## [3.0.0-beta.3] — d\n\n### Upgrade\n\n- **Run `deploy init` again.** The image\n  \
        changed.\n\n### Fixed\n\n- **Skipped.**\n\n## [3.0.0-beta.2] — d\n\n### Security\n\n\
        - **Studio takes a scope.** More words. Even more.\n\n## [3.0.0-beta.1] — d\n\n\
        ### Changed\n\n- Older.\n";

    #[test]
    fn notes_between_two_versions_keep_the_sections_that_matter() {
        let notes = notes_between(LOG, Some(&v("3.0.0-beta.1")), &v("3.0.0-beta.3"));
        let versions: Vec<String> = notes.iter().map(|n| n.version.to_string()).collect();
        assert_eq!(versions, ["3.0.0-beta.2", "3.0.0-beta.3"]);
        assert_eq!(
            notes[1].items,
            [(
                "Upgrade".to_owned(),
                "**Run `deploy init` again.** The image changed.".to_owned()
            )]
        );
        let text = render_notes(&notes);
        assert!(
            text.contains("[Security] Studio takes a scope.\n"),
            "{text}"
        );
        assert!(text.contains("[Upgrade] **Run `deploy init` again.** The image changed."));
        assert!(!text.contains("Skipped") && !text.contains("not yet"));
    }

    #[test]
    fn an_unknown_starting_version_shows_only_the_target_release() {
        let notes = notes_between(LOG, None, &v("3.0.0-beta.2"));
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].version, v("3.0.0-beta.2"));
    }

    #[test]
    fn the_compiled_changelog_has_this_release() {
        let current = v(CURRENT);
        assert!(
            parse_changelog(CHANGELOG)
                .iter()
                .any(|r| r.version == current)
        );
    }
}
