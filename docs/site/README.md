# The documentation site

A BLOK 3 app that serves [docs/](../README.md) (Plane BLOK-25): getting started, concepts, the
guides, the generated reference and the release policy, as an Inertia page app, plus the v1 JSON
Schemas at `/schemas/v1/<name>.schema.json` (the same files as `schemas/v1/`).

| Route | Workflow |
| --- | --- |
| `GET /` | `home`: the docs index |
| `GET /docs/:slug` | `page`: one page (`getting-started`, `concepts`, `guides-auth`, `reference-cli`, ...) |
| `GET /schemas/v1/:name` | `schema`: `workflow.schema.json`, `contract.schema.json`, `blok.schema.json`, `node-test.schema.json` |

Both page routes call `workflows/render@1` as a step: it picks the page from
`templates/content/pages.json` with `data/filter@1`, renders its Markdown with `markdown/render@1`
(sanitized HTML) and adds the menu from `templates/content/nav.json`. The page component is
`client/src/pages/Doc.tsx` (the menu, the search box and the home page are beside it), rendered on the server by `client/src/ssr.tsx` (the HTML arrives with its
title and text). There is no custom node.

## The content is generated

`templates/content/` is written by `blokctl reference` from the Markdown in `docs/`, with links
between pages turned into site routes and the rest into GitHub links. The same command writes
`client/public/search.json` (what the search box looks in, downloaded when it opens), `sitemap.xml` and
`llms.txt`. A new guide goes in `PAGES` of `crates/blok-cli/src/site_content.rs`: a test fails while it is
missing there, or while a link or an anchor leads nowhere. Edit the pages in `docs/`,
never here, then regenerate (from the repository root):

```bash
cargo run -p blok-cli --bin blokctl -- reference
```

The `schemas_e2e` test fails while the copy is stale; `docs_site_e2e` runs `check`, `doctor`,
`doctor --reuse` and the requests in `smoke.json` against a real `blokctl dev`.

## Run it

```bash
cd docs/site
(cd client && bun install && bun run build)    # the page app's JavaScript, into public/
blokctl check && blokctl dev                   # http://127.0.0.1:3000
```

## Deploying it

Live at https://blok-docs.tetrix.pro, the BLOK Cloud project `blok-docs`: a project on this repository with `docs/site` as its folder and `main` as its branch.
Every push to `main` then builds this folder's `Dockerfile` (written by `blokctl deploy init`) and
releases it. `blokctl cloud verify` says whether the folder can be deployed. The app keeps no data, so
it can hibernate; an apex domain of its own (`blokctl cloud domains add`) needs the always-on tier.
