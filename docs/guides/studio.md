# Studio on your computer

Studio shows a project's workflows and runs in the browser. One command starts the app and opens it:

```bash
blokctl studio              # with blokctl installed
npx blokctl@next studio     # nothing installed: Node.js is enough
```

The second one needs the npm package, which starts with the first BLOK 3 release published there: until then `npx blokctl` is BLOK 2.

Run it inside the project's folder. Its pages come inside `blokctl`, so it works with no internet. Ctrl-C stops the app and Studio.

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl studio --port 3000 --no-open > studio.log 2>&1 &
until grep -q 'Studio:  http' studio.log; do sleep 0.2; done
curl -sf -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{"name": "Ada"}'
curl -s http://127.0.0.1:3000/__blok/studio > page.html

# Asked again in the same folder, it opens the one that runs.
blokctl studio --no-open > again.txt
grep -q 'already runs here' again.txt
grep -q 'http://127.0.0.1:3000/__blok/studio#key=' again.txt
kill %1
```

| You want | Do this |
|---|---|
| Another port | `blokctl studio --port 4000`. Without it, the first free one from 3000 on. |
| The link instead of a browser | `blokctl studio --no-open`, or `BROWSER=none`. Over SSH, and on a Linux with no desktop, it only prints the link. |
| Another browser | `BROWSER=firefox blokctl studio`. |
| Studio beside a `dev` you start yourself | `blokctl dev --open`. |
| A project of [services](../architecture/adr-0038-services-and-distributed-traces.md) | Run it at the root: every service starts and the first one's Studio opens. |

## Who can open it

Only this computer. The app listens on `127.0.0.1`, answers no other site open in your browser, and asks for a key before it changes a file, a
connection or a run. The key is new at each start. It is in the link, after `#`, where a browser does not send it to a server, and in
`.blok/studio.secret.json`, which only you can read and Git ignores. Do not send the link to anybody.

The command gives your browser a ticket and not the key, since other people on the same machine can read the arguments of a program. A ticket works
once, for a minute.

## When it does not open

- **"has no blok.json"**: the folder is not a BLOK project. Go to one, or make one with `blokctl init my-app`.
- **"This blokctl was built without Studio's screens"**: a `blokctl` you compiled. Build them first with `bun install && bun run build` in
  `apps/studio`, then build `blokctl` again.
- **"is not installed" from `npx`**: npm was told to leave optional packages out. Run it again without `--omit=optional`.

A server is another matter: `blokctl serve` has no Studio unless you ask for it. See [Observability](observability.md).
