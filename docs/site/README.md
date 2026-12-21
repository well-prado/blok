# The documentation site

A BLOK 3 app that serves [docs/](../README.md) (Plane BLOK-25): getting started, concepts, the
guides, the generated reference and the release policy, as an Inertia page app, plus the v1 JSON
Schemas at `/schemas/v1/<name>` (their `$id`s, once the site answers at `blok.dev`).

| Route | Workflow |
| --- | --- |
| `GET /` | `home`: the docs index |
| `GET /docs/:slug` | `page`: one page (`getting-started`, `concepts`, `guides-auth`, `reference-cli`, ...) |
| `GET /schemas/v1/:name` | `schema`: `workflow.json`, `contract.json`, `blok.json` |

Both page routes call `workflows/render@1` as a step: it picks the page from
`templates/content/pages.json` with `data/filter@1`, renders its Markdown with `markdown/render@1`
(sanitized HTML) and adds the menu from `templates/content/nav.json`. The page component is
`client/src/pages/Doc.tsx`. There is no custom node.

## The content is generated

`templates/content/` is written by `blokctl reference` from the Markdown in `docs/`, with links
between pages turned into site routes and the rest into GitHub links. Edit the pages in `docs/`,
never here, then regenerate (from the repository root):

```bash
blokctl reference                    # or: BLOK_UPDATE_REFERENCE=1 cargo test -p blok-cli --test generated_docs
```

The `generated_docs` test fails while the copy is stale; `guides_e2e` runs `check`, `doctor`,
`doctor --reuse` and the requests in `smoke.json` against a real `blokctl dev`.

## Run it

```bash
cd docs/site
(cd client && bun install && bun run build)    # the page app's JavaScript, into public/
blokctl check && blokctl dev                   # http://127.0.0.1:3000
```

## Deploying it (not done yet)

To put it on BLOK Cloud: a Dockerfile (`blokctl deploy init`, `FROM ${BLOKCTL_IMAGE}`, building
`client/` into `public/` in its build stage), `blokctl cloud deploy --tier always-on` from this
folder, and `blokctl cloud domains add` for the docs domain. Serving `https://blok.dev/schemas/v1/*`
needs `blok.dev` (or a path on it) pointed at this app.
