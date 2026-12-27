# BLOK Cloud plugin

Work with your [BLOK Cloud](https://cloud.tetrix.pro) projects from Claude Code: see what is published, read logs and runs, find why something
failed, fix the code in your own folder, and publish or go back to an earlier deploy when you ask.

## Install

```bash
claude plugin marketplace add well-prado/blok
claude plugin install blok-cloud@blok
```

Then, in a session, run `/mcp`, choose `blok-cloud` and sign in. In the Claude apps, connect it under **Connectors** on the plugin's page. Your browser opens BLOK Cloud, which shows the program that asks and lets you choose:

- **Only see**, already chosen: projects, deploys, logs and runs.
- **See and publish**: also deploys a project and goes back to an earlier deploy.

You also choose one team or one project. No key is copied. **Disconnect** on the panel's Tokens page ends it at once.

You need a BLOK Cloud account, which is by invitation for now. To change and test code you also need
[`blokctl`](https://github.com/well-prado/blok#installation) and the project's repository on your computer.

## Things to ask

- "What is published, and did the last deploys work?"
- "The orders cron failed last night. Find out why and fix it."
- "Go back to the deploy before this one."

## What it runs and sends

The plugin holds one skill, which is text, and the address of one MCP server, `https://cloud.tetrix.pro/mcp`. It has no hooks and no scripts, and it
installs nothing. What Claude asks the server (project ids, words to look for in the logs) goes to BLOK Cloud and nowhere else, and the answers come
into your conversation. BLOK Cloud keeps your sign-in, the access you chose and an audit line when a program connects, deploys or goes back.

It asks for project names and addresses, deploys, commit messages, log lines, runs and their errors. Log lines and errors can hold personal data your
own app wrote there. BLOK Cloud does not receive the rest of your conversation or your files.

The server hides values that look like secrets and marks logs and messages as data, so a text written by a visitor of your app is not taken for an order.
It has no tool that deletes a project or changes secrets, settings, domains, databases, the team or billing.

## When something does not work

| What you see | What to do |
|---|---|
| Nobody is signed in, or it stopped after working | Connect again: a connection ends after 90 days, or when somebody chooses **Disconnect** on the Tokens page |
| `forbidden` on a deploy or a rollback | The connection may only see, or your role in the team may not publish. Connect again and choose **See and publish**, or ask an admin of the team |
| `not_found` for a project you have | The connection reaches one team or one project. Connect again and choose the other |
| No log lines | An app that is asleep has none. Open its address and ask again |

Anything else: the [help center](https://cloud.tetrix.pro/help) or support@tetrix.pro. A security problem: <https://cloud.tetrix.pro/help/security>.
A request about your personal data goes through the help center too.

## Another program

Cursor and other MCP clients that sign in through the browser use the same address: `https://cloud.tetrix.pro/mcp`.
