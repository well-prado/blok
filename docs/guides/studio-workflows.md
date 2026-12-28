# Working on a workflow in Studio

See what a workflow does, change it, try it and save it, in the browser. What you save is the workflow's file in your project, the same one your
editor opens. Start with [`blokctl studio`](studio.md). This page names each button
as the screens in English do; they are [in Portuguese too](studio.md#the-language).

| You want to | Go to |
|---|---|
| See what calls what | **Map**. Click a workflow to open it. |
| See what happened | **Runs**, in the bar for every workflow, or the tab of one. |
| Change a workflow | Its tab **Edit**. |
| Know that it holds | Its tab **Tests**. |

## Read a run

A run is drawn on its own workflow. Green ran, amber was undone, red failed, and blue shows where a value came from. Open a block to see what it was
given (**Input**) and what it returned (**Output**), and play the run again from there with **Watch from here**.

Under `blokctl dev` every value is kept. A server keeps none unless you choose to: see [What the app keeps](studio-api.md#what-the-app-keeps).

## Change it

**Block** adds one after the block that is open. Drag a block to another place in the flow, and open its menu to copy it, swap its Node, run another beside it or put it in a
transaction. **Code** shows the JSON next to the canvas. The usual keys work: undo, redo, copy, paste, delete and save.

Your work is kept as a draft while you go, so closing the tab loses nothing, and the app keeps running the saved version. Each change is checked as
`blokctl check` does, and a block with a problem says so.

Workflows written in Rust or TypeScript are shown and not edited.

## Ask for it in words

Put the key of your own AI account in **Settings**, under **AI for asking in words**: Claude, or any service with OpenAI's API, one on your computer
included. Then **Ask** is next to **Code**, and **Ask in words** is on a new workflow, in the **+** of the sidebar, in the search (Ctrl K) and where a
block is chosen. In those last two, type what you want and press Ctrl Enter: the words go to the field, with the place of the block, and
nothing is sent until you press **Ask**. From the search it is about the workflow you have open, or a new one. Without a key none of them is there.

Write what you want and press **Ask**. New blocks come dashed, a changed one says what changes, and a line says which ones leave. Write again
to correct it, **Accept** to keep it in your draft, or **Discard**. Nothing is saved until you press **Save**, and undo takes it back.

When the project lacks a Node for it, **Bring** shows what would come in, and the ask goes on after it.

The AI gets your words and the names and contracts of the Nodes. The values written in the workflow, the runs and the secrets stay on your computer, so do not
write a secret in the words. Your AI account pays for each ask.

A published Studio that edits through Git asks too, with the key each person puts in its **Settings**. It uses only what the project already has: bring a new
Node with `blokctl dev`. See [where that key is](studio.md#asking-in-words).

## Try it before you save

**Run** runs the draft with a request you write, a case of its tests or the last request it had, on the Nodes, the connections and the database of
your `dev`. **Run up to here**, in a block's menu, stops after that block.

When a block would charge a card, send a message or call another service, nothing runs and Studio lists what would happen. **Run it anyway** does it
for real.

## Save it, and take it to production

**Save** lists what changes and writes the file. A workflow with an error is not saved: it stays a draft until you fix it.

Nothing you save reaches production by itself. It goes with your next commit, reviewed like any other change:

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
git init -q
git config user.name Ana && git config user.email ana@example.com
git add -A && git commit -qm "A new shop"

blokctl studio --port 3000 --no-open > studio.log 2>&1 &
until grep -q 'Studio:  http' studio.log; do sleep 0.2; done
```

These calls do what the screen does when you change the description of `hello` and press **Save**:

```bash guide-test
KEY=$(jq -r .key .blok/studio.secret.json)
FILES=http://127.0.0.1:3000/__blok/api/v1/files
FILE=workflows/v1/hello/hello.json

curl -sf "$FILES/$FILE" > opened.json
jq '{ base: .hash, text: (.text | sub("Greets the caller"; "Says hello to the caller")) }' opened.json > change.json
curl -sf -X PUT "$FILES/$FILE" -H "x-blok-studio-key: $KEY" -H 'content-type: application/json' -d @change.json
rm opened.json change.json
```

One line of the file changed, and Git sees only that. The rest is what every change of code goes through:

```bash guide-test
test "$(git diff --numstat)" = "$(printf '1\t1\t%s' "$FILE")"
blokctl check
blokctl test
git commit -qam "Say hello better"
```

```bash
git push        # your deploy takes it from here
```

If your project deploys on every push to `main`, push a branch and open a pull request instead.

## Test it

**Tests** runs the workflow's cases as `blokctl test` does. **New test** turns the last request, or one you write, into a case of `<name>.test.json`,
which goes to Git with the workflow. A secret of the request is never written there: Studio asks you for a made-up value.

**When everything goes wrong** runs the workflow once for each fault: a crash before or after each block, a block called twice, a failure that has to be
undone. A square in red is a block that did not keep its promise. It is `blokctl test --faults`.

```bash guide-test
kill %1
```

## On a phone

Studio looks, stops and runs again on a phone. Editing needs a wider screen.

## Where things are kept

| What | Where | In Git |
|---|---|---|
| Workflows and their tests | `workflows/` | yes |
| Drafts, and workflows you deleted | `.blok/studio/drafts/`, `.blok/studio/trash/` | no |
| The key of the running `dev` | `.blok/studio.secret.json` | no |
| Runs, and the values they keep | the app's database | no |

`blokctl` adds the lines that keep the last ones out to your `.gitignore`.

```bash guide-test
git check-ignore .blok/studio.secret.json .blok/studio/drafts
```

## When something is in the way

- **The tab says "Canvas" and not "Edit"**: you are on a server, which writes no files. Open the project on your computer.
- **Nothing can be changed under "Edit"**: the workflow is written in Rust or TypeScript. Change it in your editor.
- **"It cannot be saved yet"**: the list says what is wrong. **See on the canvas** goes to the block.
- **"The file changed elsewhere"**: your editor, or a `git pull`, changed the file while you had a draft. **Use the file** drops your draft,
  **Keep mine** goes on with it.
- **"Another window changed this"**: the same workflow is open in two windows. Choose which one goes on.
- **A deleted workflow you want back**: copy it from `.blok/studio/trash/`, or from Git.
- **A run shows no values**: the server keeps none. See [What the app keeps](studio-api.md#what-the-app-keeps).

## Next

- [Studio on a server](studio.md#on-a-server): keys for each person, and what each may do.
- [Dashboards in Studio](studio-dashboards.md).
- [The Studio API](studio-api.md): everything above, for a script of yours.
