# Schema policy: what may change in v1

BLOK 3 reads three kinds of files an app writes by hand: **workflows**, **node contracts** and
**`blok.json`**. Their shape is frozen as **schema v1** (Plane BLOK-21). This page says what that
promise covers, how a file names its version, and what may change in a minor or a patch release.

## The v1 schemas

| File | Published id | Generated in a project |
| --- | --- | --- |
| `workflows/**/<name>.json` | `https://blok.dev/schemas/v1/workflow.json` | `.blok/project-workflow.schema.json` (with `node` narrowed to the project's nodes) |
| `nodes/**/<name>.contract.json` | `https://blok.dev/schemas/v1/contract.json` | `.blok/contract.schema.json` |
| `blok.json` | `https://blok.dev/schemas/v1/blok.json` | `.blok/blok.schema.json` |

The schemas are generated from the code (`crates/blok-cli/src/schemas.rs`) into
[schemas/v1/](schemas/v1/), and documented field by field in [schemas.md](schemas.md) and
[blok-json.md](blok-json.md). A test fails while the committed files differ from the code.

## How a file names its version

A file's `"$schema"` may be:

- the project's generated file, as every scaffold writes it:
  `"$schema": "../../../.blok/project-workflow.schema.json"`. It carries no version: it is always
  the schema of the blokctl that last ran `blokctl check`. **Every existing project keeps working
  unchanged.**
- a published id: `"$schema": "https://blok.dev/schemas/v1/workflow.json"`, or
  `.../v1/contract.json` in a contract.
- nothing: the file is read as v1.

A file that names a newer major (`https://blok.dev/schemas/v2/...`) is refused by every command
that loads the project (`schema_version_unsupported`), instead of being read as v1 and meaning
something else. Upgrade blokctl (`blokctl upgrade`) to read it.

## What may change, and when

Versions follow [Semantic Versioning](https://semver.org); the [versioning policy](../releases/versioning.md)
covers blokctl, blocks and catalog nodes. For the schemas:

| Change | Patch (3.x.Y) | Minor (3.Y.0) | Major (schema v2, BLOK 4) |
| --- | --- | --- | --- |
| Fix a description, an example, a typo in the schema | yes | yes | yes |
| Accept a value v1 refused by mistake (a bug: the docs said it was allowed) | yes | yes | yes |
| Add an **optional** field, a new trigger kind, a new block kind, a new enum value | no | yes | yes |
| Add a built-in node or a standard library node | no | yes | yes |
| Deprecate a field (still read, `blokctl check` warns, an `### Upgrade` note says what to use) | no | yes | yes |
| Make an optional field required, remove or rename a field, narrow a type | no | no | yes |
| Change what an existing field means at run time | no | no | yes |
| Change a default (an unset field behaves differently) | no | no | yes, unless the old default was a security hole: then a minor with an `### Upgrade` note |

So within v1 every file that `blokctl check` accepted keeps being accepted, and means the same
thing. A minor release may only add; a file that uses something new needs a blokctl at least that
minor (the `blok` field of `blok.json` records which release the project was last upgraded with).

### Deprecation

A deprecated field keeps working for the rest of v1. The release that deprecates it says so in its
CHANGELOG with an `### Upgrade` item naming the replacement, and from then on `blokctl check` warns
where a file still uses it. (No v1 field is deprecated yet.)

### Schema v2

Schema v2 ships only with a new major of BLOK. Its release ships `https://blok.dev/schemas/v2/*`,
an upgrade guide ([template](../releases/upgrade-guide-template.md)) and a `blokctl upgrade` step
that rewrites v1 files. blokctl of that major keeps reading v1 files for the whole
[support window](../releases/versioning.md#support-window) of the last v1 release.
