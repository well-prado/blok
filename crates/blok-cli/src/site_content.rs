//! The documentation site's pages (Plane BLOK-25, BLOK-649): `docs/site/` is a BLOK app whose
//! workflows read `templates/content/pages.json`, the docs pages written by `blokctl reference`
//! with their links turned into site routes (`/docs/<slug>`) or, for a file the site does not
//! serve, into GitHub; `nav.json`, the menu; and `schemas.json`, the v1 schemas it serves at
//! `/schemas/v1/<name>`. A template name is fixed in a workflow (`blokctl check` refuses `${}` in
//! it), so a page is picked from the list by `data/filter@1`. `client/public/` gets the files
//! that are served as they are: `search.json`, `sitemap.xml` and `llms.txt`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;
use serde_json::{Value, json};

use crate::project::cli_io;

/// Where a link to a file the site does not serve goes.
const REPO_URL: &str = "https://github.com/well-prado/blok/blob/main";

/// The content folder of the site app, from the repository root.
const CONTENT: &str = "docs/site/templates/content";

/// The files Vite copies into `public/` as they are.
const PUBLIC: &str = "docs/site/client/public";

/// The site's address, for the files that need a whole URL (`sitemap.xml`, `llms.txt`).
const SITE_URL: &str = "https://blok-docs.tetrix.pro";

/// The pages the site serves: slug, source under `docs/`, menu section.
const PAGES: &[(&str, &str, &str)] = &[
    ("index", "README.md", "Start"),
    ("getting-started", "getting-started.md", "Start"),
    ("concepts", "concepts.md", "Start"),
    ("guides-workflows", "guides/workflows.md", "Start"),
    ("guides-catalog", "guides/catalog.md", "Start"),
    ("guides-testing", "guides/testing.md", "Start"),
    ("guides", "guides/README.md", "Start"),
    ("guides-languages", "guides/languages.md", "Start"),
    (
        "guides-modular-projects",
        "guides/modular-projects.md",
        "Start",
    ),
    ("guides-database", "guides/database.md", "Build"),
    ("guides-query-builders", "guides/query-builders.md", "Build"),
    ("guides-auth", "guides/auth.md", "Build"),
    ("guides-social-sign-in", "guides/social-sign-in.md", "Build"),
    ("guides-auth-tenants", "guides/auth-tenants.md", "Build"),
    ("guides-oidc-provider", "guides/oidc-provider.md", "Build"),
    ("guides-teams", "guides/teams.md", "Build"),
    ("guides-billing", "guides/billing.md", "Build"),
    ("guides-mail", "guides/mail.md", "Build"),
    ("guides-storage", "guides/storage.md", "Build"),
    ("guides-forms", "guides/forms.md", "Build"),
    ("guides-connections", "guides/connections.md", "Connect"),
    (
        "guides-connected-accounts",
        "guides/connected-accounts.md",
        "Connect",
    ),
    (
        "guides-customer-connections",
        "guides/customer-connections.md",
        "Connect",
    ),
    (
        "guides-outside-services",
        "guides/outside-services.md",
        "Connect",
    ),
    ("guides-webhooks", "guides/webhooks.md", "Connect"),
    ("guides-import-n8n", "guides/import-n8n.md", "Connect"),
    ("guides-queues", "guides/queues.md", "Background work"),
    (
        "guides-channel-triggers",
        "guides/channel-triggers.md",
        "Background work",
    ),
    ("guides-releases", "guides/releases.md", "Background work"),
    ("guides-approvals", "guides/approvals.md", "Background work"),
    (
        "guides-failed-runs",
        "guides/failed-runs.md",
        "Background work",
    ),
    (
        "guides-time-limits",
        "guides/time-limits.md",
        "Background work",
    ),
    (
        "guides-stopping-runs",
        "guides/stopping-runs.md",
        "Background work",
    ),
    ("guides-pausing", "guides/pausing.md", "Background work"),
    (
        "guides-storing-nothing",
        "guides/storing-nothing.md",
        "Background work",
    ),
    (
        "guides-running-again",
        "guides/running-again.md",
        "Background work",
    ),
    (
        "guides-finding-runs",
        "guides/finding-runs.md",
        "Background work",
    ),
    (
        "guides-request-limits",
        "guides/request-limits.md",
        "HTTP and realtime",
    ),
    ("guides-realtime", "guides/realtime.md", "HTTP and realtime"),
    (
        "guides-live-routes",
        "guides/live-routes.md",
        "HTTP and realtime",
    ),
    (
        "guides-streamed-answers",
        "guides/streamed-answers.md",
        "HTTP and realtime",
    ),
    (
        "guides-streaming",
        "guides/streaming.md",
        "HTTP and realtime",
    ),
    (
        "guides-two-way-requests",
        "guides/two-way-requests.md",
        "HTTP and realtime",
    ),
    ("guides-socketio", "guides/socketio.md", "HTTP and realtime"),
    ("guides-agents", "guides/agents.md", "AI"),
    ("guides-mcp", "guides/mcp.md", "AI"),
    (
        "guides-building-with-agents",
        "guides/building-with-agents.md",
        "AI",
    ),
    ("guides-ai-costs", "guides/ai-costs.md", "AI"),
    ("guides-evaluating-ai", "guides/evaluating-ai.md", "AI"),
    ("guides-studio", "guides/studio.md", "Studio"),
    (
        "guides-studio-workflows",
        "guides/studio-workflows.md",
        "Studio",
    ),
    (
        "guides-studio-dashboards",
        "guides/studio-dashboards.md",
        "Studio",
    ),
    ("guides-studio-api", "guides/studio-api.md", "Studio"),
    (
        "guides-blok-cloud",
        "guides/blok-cloud.md",
        "Run in production",
    ),
    (
        "guides-pipelines",
        "guides/pipelines.md",
        "Run in production",
    ),
    ("guides-deploy", "guides/deploy.md", "Run in production"),
    ("guides-vps", "guides/vps.md", "Run in production"),
    ("guides-edge", "guides/edge.md", "Run in production"),
    ("guides-objects", "guides/objects.md", "Run in production"),
    (
        "guides-observability",
        "guides/observability.md",
        "Run in production",
    ),
    (
        "guides-own-observability",
        "guides/own-observability.md",
        "Run in production",
    ),
    ("reference-cli", "reference/cli.md", "Reference"),
    ("reference-blok-json", "reference/blok-json.md", "Reference"),
    ("reference-workflow", "reference/workflow.md", "Reference"),
    ("reference-contract", "reference/contract.md", "Reference"),
    ("reference-node-test", "reference/node-test.md", "Reference"),
    ("reference-dashboard", "reference/dashboard.md", "Reference"),
    ("reference-edge", "reference/edge.md", "Reference"),
    ("reference-schemas", "reference/schemas.md", "Reference"),
    ("versioning", "releases/versioning.md", "Reference"),
];

/// A page's title: its first heading, in plain text (`slug` when it has none).
fn title(text: &str, slug: &str) -> String {
    let heading = text.lines().find_map(|l| l.strip_prefix("# "));
    heading.unwrap_or(slug).replace('`', "").trim().to_owned()
}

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
    let mut pages = Vec::new();
    let mut sections: Vec<(&str, Vec<Value>)> = Vec::new();
    let mut search = Vec::new();
    let mut listed = String::new();
    for (slug, source, section) in PAGES {
        let text = match generated.get(format!("docs/{source}").as_str()) {
            Some(text) => (*text).to_owned(),
            None => std::fs::read_to_string(docs.join(source))
                .map_err(|e| cli_io(&format!("read docs/{source}"), &e))?,
        };
        let title = title(&text, slug);
        let description = description(&text);
        search.extend(search_entries(slug, &title, &text));
        if sections.iter().all(|(name, _)| name != section) {
            let _ = write!(listed, "\n## {section}\n\n");
        }
        let _ = writeln!(
            listed,
            "- [{title}]({SITE_URL}{}): {description}",
            href(slug)
        );
        pages.push(json!({
            "slug": slug,
            "title": title,
            "description": description,
            "source": format!("docs/{source}"),
            "markdown": name_files(&rewrite_links(&text, source)),
        }));
        // The menu has room for "The project database", not for what comes after its colon.
        let short = title.split(": ").next().unwrap_or(&title);
        let entry = json!({ "slug": slug, "title": short, "href": href(slug) });
        match sections.iter_mut().find(|(name, _)| name == section) {
            Some((_, pages)) => pages.push(entry),
            None => sections.push((section, vec![entry])),
        }
    }
    let nav: Vec<Value> = sections
        .into_iter()
        .map(|(name, pages)| json!({ "section": name, "pages": pages }))
        .collect();
    let schemas: Vec<Value> = generated
        .iter()
        .filter_map(|(path, text)| {
            let name = path.strip_prefix("schemas/v1/")?;
            let schema: Value = serde_json::from_str(text).ok()?;
            Some(json!({ "name": name, "schema": schema }))
        })
        .collect();
    let mut files: Vec<(String, String)> = [("nav", nav), ("pages", pages), ("schemas", schemas)]
        .into_iter()
        .map(|(name, list)| {
            let path = format!("{CONTENT}/{name}.json");
            (path, template_json(&Value::Array(list)))
        })
        .collect();
    files.extend(public_files(&search, &listed));
    Ok(files)
}

/// `search.json` (one section on each line), `sitemap.xml` and `llms.txt`.
fn public_files(search: &[Value], listed: &str) -> Vec<(String, String)> {
    let lines: Vec<String> = search.iter().map(Value::to_string).collect();
    let mut map = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for (slug, _, _) in PAGES {
        let _ = writeln!(map, "  <url><loc>{SITE_URL}{}</loc></url>", href(slug));
    }
    map.push_str("</urlset>\n");
    let llms = format!(
        "# BLOK 3\n\n> Backends made of tested nodes, in 13 languages, wired by workflows in JSON. \
         `blokctl` checks, runs, tests and serves them.\n\n\
         The rules for a coding agent are in {REPO_URL}/AGENTS.md, and `blokctl init` copies them into each app.\n{listed}"
    );
    vec![
        (
            format!("{PUBLIC}/search.json"),
            format!("[\n{}\n]\n", lines.join(",\n")),
        ),
        (format!("{PUBLIC}/sitemap.xml"), map),
        (format!("{PUBLIC}/llms.txt"), llms),
    ]
}

/// The page's text with its fenced blocks left out, line by line.
fn prose(text: &str) -> impl Iterator<Item = &str> {
    let mut fence: Option<usize> = None;
    text.lines().filter(move |line| {
        let ticks = fence_ticks(line);
        match fence {
            Some(open) if ticks >= open && line.trim().len() == ticks => {
                fence = None;
                false
            }
            Some(_) => false,
            None if ticks > 0 => {
                fence = Some(ticks);
                false
            }
            None => true,
        }
    })
}

/// How many backticks open or close a fenced block on this line (0: none).
fn fence_ticks(line: &str) -> usize {
    let ticks = line.trim_start().bytes().take_while(|b| *b == b'`').count();
    if ticks >= 3 { ticks } else { 0 }
}

/// Markdown without its marks: links keep their text, tables their cells.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("](") {
        out.push_str(&rest[..at]);
        rest = rest[at + 2..].split_once(')').map_or("", |(_, tail)| tail);
    }
    out.push_str(rest);
    let bare = out.replace("**", "").replace("\\|", "/");
    let words: Vec<&str> = bare
        .split(['`', '[', '|', ' '])
        .filter(|w| !w.is_empty() && !w.bytes().all(|b| matches!(b, b'-' | b':')))
        .collect();
    words.join(" ")
}

/// The page's first paragraph, as one line of plain text.
fn description(text: &str) -> String {
    let paragraph: Vec<&str> = prose(text)
        .skip_while(|l| !l.starts_with("# "))
        .skip(1)
        .skip_while(|l| l.trim().is_empty())
        .take_while(|l| !l.trim().is_empty())
        .collect();
    let line = plain(&paragraph.join(" ").replace('`', ""));
    let end = line.find(". ").map_or(line.len(), |at| at + 1);
    line[..end].trim_end_matches(':').to_owned()
}

/// How much of a section's text the search holds.
const SEARCH_TEXT: usize = 700;

/// One entry for the page and one for each of its sections.
fn search_entries(slug: &str, title: &str, text: &str) -> Vec<Value> {
    let mut found: Vec<(String, String, String)> =
        vec![(title.to_owned(), href(slug), String::new())];
    for (heading, anchor, body) in sections_of(text) {
        if anchor.is_empty() {
            found[0].2 = body;
        } else {
            found.push((heading, format!("{}#{anchor}", href(slug)), body));
        }
    }
    found
        .into_iter()
        .map(|(heading, href, body)| {
            let text: String = body.chars().take(SEARCH_TEXT).collect();
            json!({ "page": title, "heading": heading, "href": href, "text": text })
        })
        .collect()
}

/// The page cut at its headings: `(heading, anchor, text)`; the part under the title has no anchor.
fn sections_of(text: &str) -> Vec<(String, String, String)> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = vec![(String::new(), String::new(), String::new())];
    for line in prose(text) {
        let level = line.bytes().take_while(|b| *b == b'#').count();
        if (1..=6).contains(&level) && line[level..].starts_with(' ') {
            let heading = plain(&line[level..].replace('`', ""));
            let slug = heading_slug(&heading);
            let times = seen.entry(slug.clone()).or_default();
            let anchor = if *times == 0 {
                slug
            } else {
                format!("{slug}-{times}")
            };
            *times += 1;
            if level > 1 {
                out.push((heading, anchor, String::new()));
            }
        } else if let Some((_, _, body)) = out.last_mut() {
            let line = plain(line);
            if !line.is_empty() {
                if !body.is_empty() {
                    body.push(' ');
                }
                body.push_str(&line);
            }
        }
    }
    out
}

/// GitHub's anchor for a heading. `slugOf` in docs/site/client/src/lib/article.ts is its twin.
fn heading_slug(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' '))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

/// Puts the name of a ` ```json file=<path> ` block in a paragraph above it, which the page
/// draws as the block's title: the info string does not reach the HTML.
fn name_files(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut open: Option<usize> = None;
    for line in text.lines() {
        let ticks = fence_ticks(line);
        match open {
            Some(n) if ticks >= n && line.trim().len() == ticks => open = None,
            None if ticks > 0 => {
                open = Some(ticks);
                let indent = &line[..line.len() - line.trim_start().len()];
                let file = line
                    .split_whitespace()
                    .find_map(|word| word.strip_prefix("file="));
                if let Some(file) = file {
                    let _ = write!(out, "{indent}`{file}`\n\n");
                }
            }
            _ => {}
        }
        out.push_str(line);
        out.push('\n');
    }
    out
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

    fn docs() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs")
    }

    /// A guide or a reference page nobody put in `PAGES` is one nobody finds on the site.
    #[test]
    fn every_guide_and_reference_page_is_on_the_site() {
        for folder in ["guides", "reference"] {
            for entry in std::fs::read_dir(docs().join(folder)).unwrap() {
                let name = entry.unwrap().file_name().into_string().unwrap();
                let source = format!("{folder}/{name}");
                assert!(
                    Path::new(&name).extension().is_none_or(|e| e != "md")
                        || PAGES.iter().any(|(_, src, _)| *src == source),
                    "docs/{source} is not in PAGES"
                );
            }
        }
    }

    /// Every link of a page the site serves leads to a file that exists and, inside `docs/`, to a
    /// heading that exists.
    #[test]
    fn every_link_of_the_docs_leads_somewhere() {
        let mut broken = Vec::new();
        for (_, source, _) in PAGES {
            let file = docs().join(source);
            let text = std::fs::read_to_string(&file).unwrap();
            for line in prose(&text) {
                // A `](` inside inline code is an example, not a link.
                let line: String = line.split('`').step_by(2).collect();
                for target in line.split("](").skip(1).filter_map(|t| t.split(')').next()) {
                    if target.contains("://") || target.starts_with("mailto:") {
                        continue;
                    }
                    let (path, anchor) = target.split_once('#').unwrap_or((target, ""));
                    let to = if path.is_empty() {
                        file.clone()
                    } else {
                        file.parent().unwrap().join(path)
                    };
                    let found = to.exists()
                        && (anchor.is_empty()
                            || to.extension().is_none_or(|e| e != "md")
                            || sections_of(&std::fs::read_to_string(&to).unwrap())
                                .iter()
                                .any(|(_, a, _)| a == anchor));
                    if !found {
                        broken.push(format!("docs/{source}: {target}"));
                    }
                }
            }
        }
        assert!(broken.is_empty(), "{}", broken.join("\n"));
    }

    #[test]
    fn a_page_is_found_by_its_sections_and_described_by_its_first_sentence() {
        let text = "# Queues\n\nA **job** runs [later](x.md). More.\n\n## `ctx.sql` & you\n\n\
                    | A | B |\n|---|---|\n| one | two |\n\n```bash\n# not a heading\n```\n\n## `ctx.sql` & you\n";
        assert_eq!(description(text), "A job runs later.");
        let found = search_entries("guides-queues", "Queues", text);
        let hrefs: Vec<&str> = found.iter().filter_map(|e| e["href"].as_str()).collect();
        assert_eq!(
            hrefs,
            [
                "/docs/guides-queues",
                "/docs/guides-queues#ctxsql--you",
                "/docs/guides-queues#ctxsql--you-1"
            ]
        );
        assert_eq!(found[1]["text"], "A B one two");
    }

    #[test]
    fn a_block_that_is_a_file_says_its_name() {
        let out = name_files("```json file=a/b.json\n{}\n```\n```bash\nls file=x\n```\n");
        assert_eq!(
            out,
            "`a/b.json`\n\n```json file=a/b.json\n{}\n```\n```bash\nls file=x\n```\n"
        );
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
