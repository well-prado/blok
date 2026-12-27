# BLOK Cloud

BLOK Cloud builds, releases and runs a BLOK app from one command, or from each push to GitHub. It gives the app an address with HTTPS, stops it
when nobody uses it and wakes it on a request. It runs the app you already have: `blokctl serve`, in a container. You can
[run it elsewhere](deploy.md) at any time.

It is open by invitation for now. Ask for one at [cloud.tetrix.pro](https://cloud.tetrix.pro).

## Check the folder first

BLOK Cloud deploys BLOK 3 apps and nothing else. This runs on your computer and needs no account:

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl check
blokctl cloud verify
```

## The first deploy

```bash
blokctl cloud login --url https://cloud.tetrix.pro    # opens the browser, where you approve a code
blokctl cloud deploy
```

The folder goes up without what Git ignores and without your secrets. BLOK Cloud builds the image, applies the migrations and gives the
version traffic only once it answers `/ready`. A version that does not start changes nothing: the one before goes on.

**The database.** An app that has none stops here, before anything is made, and the command lists your choices. Run it again with one:

```bash
blokctl cloud databases                          # what you can use, any time
blokctl cloud deploy --database neon             # a new one in your own Neon account (or supabase, prisma)
blokctl cloud deploy --database managed          # BLOK Postgres, on your BLOK Cloud bill, where it is open to your team
BLOK_CLOUD_DATABASE_URL=postgres://... blokctl cloud deploy --database external    # one you already run
```

The accounts are connected in the panel, under **Storage**. The CLI never chooses for you, because a database may cost money. Later deploys need
no flag.

**GitHub.** When the folder is a checkout of a GitHub repository you can push to, the project is linked to its default branch, and from then on every push there
deploys. Turn it off in the project's **Settings**. In a pull request, a **preview** gives the branch an address and a database of its own; turn that on
in Settings too.

**GitLab, Bitbucket and GitHub Enterprise.** The same, on their own servers too: an admin connects the server once in the team's **Integrations**, with an
access token, and `blokctl cloud deploy` from a checkout of it links the project. Without that connection the folder deploys all the same, and the terminal
says which server to connect. The CLI sends only the address of `origin`, never the user, password or token written in it.

## Sleep, or stay up

| `--tier` | What runs | Good for |
|---|---|---|
| `hibernate` (default) | Nothing while nobody calls. A request wakes the app, so the first one waits for it to start. BLOK Cloud also wakes it for its crons and queued jobs. | Sites, APIs with quiet hours, crons every five minutes or more. |
| `always-on` | One copy at least, more under load. | WebSockets, crons every minute, queues that never stop, answers that cannot wait. |

```bash
blokctl cloud deploy --tier always-on
```

## Variables and connections

```bash
blokctl cloud vars set BLOK_PUBLIC_SHOP_NAME="Ana's shop"
blokctl cloud vars set WEBHOOK_SECRET=... --secret      # sealed before it leaves, never shown again
blokctl cloud vars ls
blokctl cloud vars pull                                 # into .env.local, for blokctl dev; never the secrets
```

A change waits for the next deploy; `--apply` deploys at once. A workflow reads a variable as `${env.NAME}` when its name starts with
`BLOK_PUBLIC_` or is listed in blok.json `"env"`.

A node's secrets are [connections](connections.md). Put the published app's in `.blok/connections.cloud.secret.json`:

```json
{ "mail": { "apiKey": "re_...", "from": "hello@example.com" } }
```

Each deploy sends them sealed for the panel's key. The project's page also lists the connections the app declares, with what is missing, and
you can fill them in there instead.

BLOK Cloud gives the app `DATABASE_URL`, a sign-in secret of its own and `BLOK_PUBLIC_URL`, the address people open it at.

## Your own domain

```bash
blokctl cloud domains add shop.example.com              # prints the DNS records to create
blokctl cloud domains verify shop.example.com --wait    # until it is live, with HTTPS
```

Create the two records at your DNS provider. BLOK Cloud looks for them by itself every few minutes and issues the certificate.
For `example.com` itself, add `www.example.com` and redirect one to the other where your DNS is.

## Try a version before everybody gets it

```bash
blokctl cloud env add staging --branch staging --copy-settings    # its own app, database and address
blokctl cloud promote --to staging                                # run there what is live in production
```

`promote` runs in another environment the image that is already live, with that environment's own variables and database. Nothing is built again.
The other way, from staging to production, is a button on the staging environment's **Deployments** page, or a merge into your main branch.

## When something goes wrong

```bash
blokctl cloud logs -f                             # what the app writes, as it writes it
blokctl cloud deploys shop                        # find the number of the version that worked
blokctl cloud rollback shop 41                    # run it again, without a build
blokctl cloud run shop -- blokctl migrate status  # one command in the published app
```

- **A rollback pauses the deploys of a push**, or the next one would bring the fault back. They start again when you deploy on purpose.
- **A rollback does not undo migrations.** Write them so that the version before still works:
  [expand first, contract later](database.md).
- `blokctl cloud run` takes `blokctl` commands (`migrate`, `run`, `connection`, `check`, `doctor`, `openapi`), with the app's image, secrets and database.

**Backups.** The database is copied every day, and whenever you ask. A restore fills a *new* database, so the app goes on with its own until you switch:

```bash
blokctl cloud backups create
blokctl cloud backups ls
blokctl cloud backups restore <backup>
blokctl cloud backups switch <restore>
```

## From CI, or from an agent

Make a token on the panel's **Tokens** page, with the access **deploy** and this project alone. (Sending the folder's connections too
takes **manage**; it is safer to keep them in the panel.)

```yaml
# .github/workflows/deploy.yml
on: { push: { branches: [main] } }
jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
      - run: ~/.local/bin/blokctl check && ~/.local/bin/blokctl test
      - run: ~/.local/bin/blokctl cloud deploy
        env:
          BLOK_CLOUD_URL: https://cloud.tetrix.pro
          BLOK_CLOUD_TOKEN: ${{ secrets.BLOK_CLOUD_TOKEN }}
```

You need this only to run your tests first. A project linked to GitHub deploys each push by itself: turn that off, or both will deploy.

Coding agents work with your projects through the panel's MCP server. The browser asks you what the agent may do, and no key is copied:

```bash
claude mcp add --transport http blok-cloud https://cloud.tetrix.pro/mcp
```

## What it costs

A plan with some usage in it, then what your app uses by the minute. Each team has a monthly limit, with notices on the way: at the limit the
apps stop instead of costing more, until you raise it. The prices are at [cloud.tetrix.pro](https://cloud.tetrix.pro/#pricing).

## Mistakes to avoid

- **Settings baked into the image.** Use variables and connections: the same image then runs in every environment.
- **`"blok"` in blok.json newer than your `blokctl`.** The deploy is refused. Update `blokctl` first.
- **Files written by a handler.** A container's disk is gone at the next deploy. Use [the project database](database.md) or [storage](storage.md).
- **A webhook whose sender gives up in two seconds, on an app that sleeps.** Take it `always-on`, or answer it from a route that only
  [queues the work](queues.md) and let the sender try again.

## Reference

- [CLI: `blokctl cloud`](../reference/cli.md#blokctl-cloud)
- [Deploying anywhere else](deploy.md), [one server of your own](vps.md)
- [What is a BLOK app](../architecture/adr-0039-what-is-a-blok-app.md)
