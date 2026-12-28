//! Tags somebody put in the head of `client/index.html`, where Vite's own guides say a favicon
//! goes, and that no page gets: BLOK answers pages with `templates/app.html`, or a default shell.

use std::path::Path;
use std::sync::LazyLock;

use blok_domain::Workflow;
use regex::Regex;

#[allow(clippy::expect_used)]
static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<!--.*?-->|<(link|meta|title|base|style|script)\b([^>]*)>")
        .expect("static head tag regex is valid")
});
#[allow(clippy::expect_used)]
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)([a-z:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#)
        .expect("static attribute regex is valid")
});

/// A tag as written, and what it is about: two icons are the same thing at two addresses.
struct Tag {
    written: String,
    about: String,
}

/// The tags of `client/index.html` that the shell of the project's pages has none of.
pub(super) fn lost(project_dir: &Path, workflows: &[(String, Workflow)]) -> Vec<String> {
    let is_page = |wf: &Workflow| wf.response.as_ref().is_some_and(|r| r.page.is_some());
    if !workflows.iter().any(|(_, wf)| is_page(wf)) {
        return Vec::new();
    }
    let Ok(client) = std::fs::read_to_string(project_dir.join("client/index.html")) else {
        return Vec::new();
    };
    let shell = std::fs::read_to_string(project_dir.join("templates/app.html"));
    not_in(
        &client,
        shell
            .as_deref()
            .unwrap_or(blok_http::inertia::DEFAULT_SHELL),
    )
}

fn not_in(client: &str, shell: &str) -> Vec<String> {
    let has = tags(shell);
    let lost = tags(client)
        .into_iter()
        .filter(|tag| !has.iter().any(|own| own.about == tag.about));
    lost.map(|tag| tag.written).collect()
}

fn tags(html: &str) -> Vec<Tag> {
    let head = html.split("<body").next().unwrap_or(html);
    TAG.captures_iter(head)
        .filter_map(|found| {
            let kind = found.get(1)?.as_str().to_lowercase();
            let attributes = found.get(2).map_or("", |m| m.as_str());
            let of = |name: &str| {
                ATTRIBUTE
                    .captures_iter(attributes)
                    .find(|a| a[1].eq_ignore_ascii_case(name))
                    .and_then(|a| a.get(2).or(a.get(3)).or(a.get(4)))
                    .map(|value| value.as_str().to_lowercase())
            };
            let about = match kind.as_str() {
                "meta" => of("name").or_else(|| of("property"))?,
                "link" => of("rel")?,
                // The client's own entry, which Vite reads here.
                "script" if of("src").is_some_and(|src| src.starts_with("/src/")) => return None,
                "script" => of("src").unwrap_or_default(),
                _ => String::new(),
            };
            Some(Tag {
                written: found[0].split_whitespace().collect::<Vec<_>>().join(" "),
                about: format!("{kind} {about}"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: &str = r#"<!doctype html><html><head>
    <meta charset="utf-8" /><meta name="viewport" content="width=device-width" />
    <!-- <link rel="apple-touch-icon" href="/old.png"> -->
    <link rel="icon"
      href="/favicon.svg" /><meta name='theme-color' content='#111'>
    <title>Shop</title><script type="module" src="/src/main.tsx"></script>
    </head><body><script src="/other.js"></script></body></html>"#;

    #[test]
    fn a_tag_that_no_page_gets_is_told() {
        let lost = not_in(CLIENT, blok_http::inertia::DEFAULT_SHELL);
        assert_eq!(
            lost,
            [
                r#"<link rel="icon" href="/favicon.svg" />"#,
                "<meta name='theme-color' content='#111'>"
            ]
        );
        let shell = r##"<head><link href="/i.png" rel="icon"><meta name="theme-color" content="#222"><title></title><meta name="viewport" content="x"></head>"##;
        assert_eq!(not_in(CLIENT, shell), Vec::<String>::new());
    }
}
