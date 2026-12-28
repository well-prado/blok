# Deploying from your own pipeline

`blokctl cloud deploy` works in any CI: GitLab CI, Bitbucket Pipelines, GitHub Actions, or a runner beside a Git server that
nobody reaches from the internet. The pipeline tests the app and sends its files to [BLOK Cloud](blok-cloud.md). BLOK Cloud
builds and publishes them, and the pipeline ends when the version is live, or fails with the reason it is not.

## When you need it

BLOK Cloud deploys each push by itself when it can reach the repository: github.com, GitLab.com, Bitbucket.org, and a GitLab,
Bitbucket Data Center or GitHub Enterprise of your own with a public address. Use a pipeline when:

- **the Git server is in a closed network.** The runner is inside and only calls out, so nothing has to be opened;
- **your tests must pass first**, in the pipeline you already have.

Use one of the two, not both. If the project is linked to its repository, turn off automatic deploys in its **Settings**, or each push
publishes twice.

## Before the first run

The app is a folder with a blok.json, in a repository:

```bash guide-test
blokctl new shop --blueprint api
cd shop
blokctl check && blokctl test
```

1. **Publish it once from your machine**, with `blokctl cloud login` and `blokctl cloud deploy`. This makes the project and asks which
   database it uses, so the pipeline never has to choose.
2. **Fill in its connections in the panel.** They stay there, sealed, and the pipeline needs no secret of the app.
3. **Make a token** on the panel's **Tokens** page, with the access **deploy** and this project alone. It can publish this project and
   nothing else. It ends on the day you choose: put the next one in its place before that.
4. **Keep the token in the CI's own secrets** as `BLOK_CLOUD_TOKEN`, never in the repository.

Each example below installs the `blokctl` of the version in your blok.json, checks its SHA-256, and runs on the image `node:24-bookworm`.
Take an image with the languages of your nodes, plus `curl` and `git`. It must not be Alpine: `blokctl` needs glibc.

## GitLab CI

In **Settings > CI/CD > Variables**, add `BLOK_CLOUD_TOKEN`: masked, and protected when your main branch is.

```yaml file=.gitlab-ci.yml
deploy:
  image: node:24-bookworm
  rules:
    - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH
  # One deploy at a time.
  resource_group: production
  variables:
    BLOK_CLOUD_URL: https://cloud.tetrix.pro
    BLOK_INSTALL_DIR: /usr/local/bin
  script:
    - export BLOK_VERSION="v$(node -p 'require("./blok.json").blok')"
    - curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
    - blokctl check
    - blokctl test
    - blokctl cloud deploy
```

It is the same at GitLab.com and on a GitLab of your own.

## Bitbucket Pipelines

In **Repository settings > Repository variables**, add `BLOK_CLOUD_TOKEN` as a secured variable.

```yaml file=bitbucket-pipelines.yml
image: node:24-bookworm
pipelines:
  branches:
    main:
      - step:
          name: Test and deploy
          # One deploy at a time.
          deployment: production
          script:
            - export BLOK_CLOUD_URL=https://cloud.tetrix.pro BLOK_INSTALL_DIR=/usr/local/bin
            - export BLOK_VERSION="v$(node -p 'require("./blok.json").blok')"
            - curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
            - blokctl check
            - blokctl test
            - blokctl cloud deploy
```

Bitbucket Data Center has no pipelines of its own. In Jenkins, Bamboo or TeamCity, run the lines of `script` in that order.

## GitHub Actions, and GitHub Enterprise

In **Settings > Secrets and variables > Actions**, add `BLOK_CLOUD_TOKEN`.

```yaml file=.github/workflows/deploy.yml
on:
  push:
    branches: [main]
# One deploy at a time.
concurrency: production
jobs:
  deploy:
    runs-on: ubuntu-latest
    container: node:24-bookworm
    env:
      BLOK_CLOUD_URL: https://cloud.tetrix.pro
      BLOK_INSTALL_DIR: /usr/local/bin
    steps:
      - uses: actions/checkout@v4
      - run: echo "BLOK_VERSION=v$(node -p 'require("./blok.json").blok')" >> "$GITHUB_ENV"
      - run: curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
      - run: blokctl check
      - run: blokctl test
      - run: blokctl cloud deploy
        env:
          BLOK_CLOUD_TOKEN: ${{ secrets.BLOK_CLOUD_TOKEN }}
```

On GitHub Enterprise Server, write the label of your own runner in `runs-on`.

## A closed network

The runner calls out over HTTPS, and nothing calls in. Let it reach:

| Address | What for |
|---|---|
| `cloud.tetrix.pro` | the panel: the token, the deploy and its build log |
| `*.blob.core.windows.net` | where the app's files are uploaded, at an address made for that upload |
| `raw.githubusercontent.com`, `github.com`, `release-assets.githubusercontent.com` | installing `blokctl` |

With a proxy, set `HTTPS_PROXY` in the job. `blokctl` and `curl` both use it.

To leave GitHub out, install `blokctl` once in an image of your own, keep it in your registry, and take out the two lines that
install it:

```dockerfile
FROM node:24-bookworm
RUN curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh \
  | BLOK_VERSION=v3.0.0 BLOK_INSTALL_DIR=/usr/local/bin sh
```

Write there the version in your blok.json, and build the image again when you upgrade the app: a deploy refuses a blok.json newer than its `blokctl`.

## What the pipeline sends

The files git tracks, and never `.env*` or `.blok/*.secret.json`. The commit and its first line go along, so the panel shows which one is live.
The address of `origin` goes without its user and password, so a CI's own Git token stays in the CI.

## Mistakes to avoid

- **A token with more access than it needs.** `deploy`, for one project, is enough. **manage** is only for a pipeline that also sends connections or
  changes settings.
- **A first deploy from the pipeline.** With no project yet, a token of one project cannot make it, and nobody is there to choose the database.
- **A secret in `--env`.** It would be kept as a plain value. Secrets go in the panel.
- **Running on every branch.** Each run publishes to production: keep the rule that names your main branch.

## Reference

- [BLOK Cloud](blok-cloud.md): environments, domains, rollbacks and backups
- [CLI: `blokctl cloud`](../reference/cli.md#blokctl-cloud)
- [Testing an app](testing.md)
