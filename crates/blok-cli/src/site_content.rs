//! The documentation site's pages (Plane BLOK-25): `docs/site/` is a BLOK app whose workflows
//! read `templates/content/pages.json`, the docs pages written by `blokctl reference` with their
//! links turned into site routes (`/docs/<slug>`) or, for a file the site does not serve, into
//! GitHub; `nav.json`, the menu; and `schemas.json`, the v1 schemas it serves at
//! `/schemas/v1/<name>`. A template name is fixed in a workflow (`blokctl check` refuses `${}` in
//! it), so a page is picked from the list by `data/filter@1`.

use std::collections::BTreeMap;
use std::path::Path;

use blok_domain::BlokError;
use serde_json::{Value, json};

use crate::project::cli_io;

/// Where a link to a file the site does not serve goes.
const REPO_URL: &str = "https://github.com/well-prado/blok/blob/main";

/// The content folder of the site app, from the repository root.
const CONTENT: &str = "docs/site/templates/content";

/// The pages the site serves: slug, source under `docs/`, menu section.
const PAGES: &[(&str, &str, &str)] = &[
    ("index", "README.md", "Start"),
    ("getting-started", "getting-started.md", "Start"),
    ("concepts", "concepts.md", "Start"),
    ("guides", "guides/README.md", "Guides"),
    ("guides-auth", "guides/auth.md", "Guides"),
    ("guides-oidc-provider", "guides/oidc-provider.md", "Guides"),
    ("guides-database", "guides/database.md", "Guides"),
    ("guides-realtime", "guides/realtime.md", "Guides"),
    (
        "guides-query-builders",
        "guides/query-builders.md",
        "Guides",
    ),
    ("guides-queues", "guides/queues.md", "Guides"),
    ("guides-mail", "guides/mail.md", "Guides"),
    ("guides-storage", "guides/storage.md", "Guides"),
    ("guides-webhooks", "guides/webhooks.md", "Guides"),
    ("guides-teams", "guides/teams.md", "Guides"),
    ("guides-billing", "guides/billing.md", "Guides"),
    ("guides-deploy", "guides/deploy.md", "Guides"),
    ("guides-vps", "guides/vps.md", "Guides"),
    ("guides-edge", "guides/edge.md", "Guides"),
    ("guides-observability", "guides/observability.md", "Guides"),
    (
        "guides-own-observability",
        "guides/own-observability.md",
        "Guides",
    ),
    (
        "guides-studio-dashboards",
        "guides/studio-dashboards.md",
        "Guides",
    ),
    ("guides-objects", "guides/objects.md", "Object storage"),
    ("guides-languages", "guides/languages.md", "Guides"),
    ("guides-mcp", "guides/mcp.md", "Guides"),
    ("reference-cli", "reference/cli.md", "Reference"),
    ("reference-blok-json", "reference/blok-json.md", "Reference"),
    ("reference-workflow", "reference/workflow.md", "Reference"),
    ("reference-contract", "reference/contract.md", "Reference"),
    ("reference-node-test", "reference/node-test.md", "Reference"),
    ("reference-schemas", "reference/schemas.md", "Reference"),
    ("versioning", "releases/versioning.md", "Releases"),
    (
        "upgrade-guide-template",
        "releases/upgrade-guide-template.md",
        "Releases",
    ),
];

/// The site's content files, by path from the repository root. `generated` holds the files
/// generated in the same pass (the reference pages and `schemas/v1/`, by path from the root),
/// read from there rather than from disk.
pub(crate) fn site_files(
    docs: &Path,
    generated: &[(String, String)],
) -> Result<Vec<(String, String)>, BlokError> {
    let generated: BTreeMap<&str, &str> = generated
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let mut files = Vec::new();
    let mut pages = Vec::new();
    let mut sections: Vec<(&str, Vec<Value>)> = Vec::new();
    for (slug, source, section) in PAGES {
        let text = match generated.get(format!("docs/{source}").as_str()) {
            Some(text) => (*text).to_owned(),
            None => std::fs::read_to_string(docs.join(source))
                .map_err(|e| cli_io(&format!("read docs/{source}"), &e))?,
        };
        let title = text
            .lines()
            .find_map(|l| l.strip_prefix("# "))
            .unwrap_or(slug)
            .trim()
            .to_owned();
        pages.push(
            json!({ "slug": slug, "title": title, "markdown": rewrite_links(&text, source) }),
        );
        let entry = json!({ "slug": slug, "title": title, "href": href(slug) });
        match sections.iter_mut().find(|(name, _)| name == section) {
            Some((_, pages)) => pages.push(entry),
            None => sections.push((section, vec![entry])),
        }
    }
    let nav: Vec<Value> = sections
        .into_iter()
        .map(|(name, pages)| json!({ "section": name, "pages": pages }))
        .collect();
    files.push((
        format!("{CONTENT}/nav.json"),
        template_json(&Value::Array(nav)),
    ));
    files.push((
        format!("{CONTENT}/pages.json"),
        template_json(&Value::Array(pages)),
    ));
    let schemas: Vec<Value> = generated
        .iter()
        .filter_map(|(path, text)| {
            let name = path.strip_prefix("schemas/v1/")?;
            let schema: Value = serde_json::from_str(text).ok()?;
            Some(json!({ "name": name, "schema": schema }))
        })
        .collect();
    files.push((
        format!("{CONTENT}/schemas.json"),
        template_json(&Value::Array(schemas)),
    ));
    Ok(files)
}

/// JSON a template renders back as written: each `{{` is `{{lb}}`, which the step renders with
/// `"data": { "lb": "{{" }`.
fn template_json(value: &Value) -> String {
    let text = serde_json::to_string_pretty(value).unwrap_or_default();
    format!("{}\n", text.replace("{{", "{{lb}}"))
}

fn href(slug: &str) -> String {
    if slug == "index" {
        "/".to_owned()
    } else {
        format!("/docs/{slug}")
    }
}

/// `text` with each relative markdown link resolved from `source`: to the page's route when the
/// site serves it, else to the file on GitHub. Absolute URLs and anchors stay.
fn rewrite_links(text: &str, source: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("](") {
        let (head, tail) = rest.split_at(at + 2);
        out.push_str(head);
        let end = tail.find(')').unwrap_or(tail.len());
        let target = &tail[..end];
        out.push_str(&resolve(target, source));
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn resolve(target: &str, source: &str) -> String {
    if target.is_empty()
        || target.contains("://")
        || target.starts_with('#')
        || target.starts_with("mailto:")
        || target.contains(char::is_whitespace)
    {
        return target.to_owned();
    }
    let (path, anchor) = target
        .split_once('#')
        .map_or((target, String::new()), |(p, a)| (p, format!("#{a}")));
    let base = Path::new("docs").join(source);
    let joined = base.parent().unwrap_or(Path::new("")).join(path);
    let mut parts: Vec<String> = Vec::new();
    for part in joined.components() {
        match part {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::Normal(p) => parts.push(p.to_string_lossy().into_owned()),
            _ => {}
        }
    }
    let resolved = parts.join("/");
    let served = PAGES
        .iter()
        .find(|(_, src, _)| format!("docs/{src}") == resolved);
    match served {
        Some((slug, _, _)) => format!("{}{anchor}", href(slug)),
        None => format!("{REPO_URL}/{resolved}{anchor}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_to_a_served_page_becomes_its_route_and_the_rest_go_to_github() {
        let text = "See [auth](auth.md#rules), [CLI](../reference/cli.md), \
                    [ADR](../architecture/adr-0019-polyglot-local-workers.md), \
                    [the schemas](../../schemas/v1/), [semver](https://semver.org) and [up](#top).";
        let out = rewrite_links(text, "guides/queues.md");
        assert!(out.contains("[auth](/docs/guides-auth#rules)"), "{out}");
        assert!(out.contains("[CLI](/docs/reference-cli)"), "{out}");
        assert!(
            out.contains(&format!(
                "[ADR]({REPO_URL}/docs/architecture/adr-0019-polyglot-local-workers.md)"
            )),
            "{out}"
        );
        assert!(
            out.contains(&format!("[the schemas]({REPO_URL}/schemas/v1)")),
            "{out}"
        );
        assert!(out.contains("[semver](https://semver.org)"), "{out}");
        assert!(out.contains("[up](#top)"), "{out}");
    }

    #[test]
    fn the_docs_index_is_the_home_page() {
        let out = rewrite_links(
            "[home](../README.md) [agents](../../AGENTS.md)",
            "guides/README.md",
        );
        assert!(out.contains("[home](/)"), "{out}");
        assert!(
            out.contains(&format!("[agents]({REPO_URL}/AGENTS.md)")),
            "{out}"
        );
    }
}
