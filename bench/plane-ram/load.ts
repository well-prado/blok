// The same work on either Plane, as its web app does it: sign up, a workspace, a project with ISSUES
// issues, then CLIENTS signed-in clients that list, open, create and edit issues for SECONDS.
//   bun load.ts seed <official|port> <base> <state file>
//   bun load.ts run <state file> <seconds> <clients>
const [cmd, ...args] = process.argv.slice(2);
const ISSUES = 500;

function client(base: string, cookie = "") {
  return async (method: string, path: string, body?: unknown, form = false) => {
    const r = await fetch(base + path, {
      method,
      redirect: "manual",
      headers: {
        accept: "application/json",
        ...(cookie ? { cookie } : {}),
        ...(form ? { referer: base, origin: base } : body === undefined ? {} : { "content-type": "application/json" }),
      },
      body: form ? new URLSearchParams(body as Record<string, string>) : body === undefined ? undefined : JSON.stringify(body),
    });
    for (const c of r.headers.getSetCookie()) {
      const [pair] = c.split(";");
      const name = pair.split("=")[0];
      cookie = [...cookie.split("; ").filter((x) => x && !x.startsWith(`${name}=`)), pair].join("; ");
    }
    const text = await r.text();
    let json: any = null;
    try { json = JSON.parse(text); } catch {}
    return { status: r.status, json, text, cookie: () => cookie, location: r.headers.get("location") };
  };
}

async function seed(kind: string, base: string, file: string) {
  const call = client(base);
  const user = { email: "ada@acme.dev", password: `Aa9!${crypto.randomUUID()}` };
  let last;
  if (kind === "official") {
    const csrf = (await call("GET", "/auth/get-csrf-token/")).json.csrf_token;
    await call("POST", "/api/instances/admins/sign-up/", { csrfmiddlewaretoken: csrf, first_name: "Ada", last_name: "L", company_name: "Acme", ...user }, true);
    const again = (await call("GET", "/auth/get-csrf-token/")).json.csrf_token;
    last = await call("POST", "/auth/sign-in/", { csrfmiddlewaretoken: again, ...user }, true);
  } else {
    last = await call("POST", "/auth/sign-up", { ...user, display_name: "Ada" });
  }
  const must = async (path: string, body: unknown) => {
    const r = await call("POST", path, body);
    if (r.status !== 201) throw new Error(`POST ${path}: ${r.status} ${r.text.slice(0, 300)} (sign-in: ${last?.status} ${last?.location})`);
    return r;
  };
  await must("/api/workspaces/", { name: "Acme", slug: "acme-bench", organization_size: "2-10" });
  const project = (await must("/api/workspaces/acme-bench/projects/", { name: "Core", identifier: "CORE", network: 2 })).json;
  const issues = `/api/workspaces/acme-bench/projects/${project.id}/issues/`;
  const ids: string[] = [];
  let cookie = "";
  for (let i = 0; i < ISSUES; i += 10) {
    const made = await Promise.all(Array.from({ length: 10 }, (_, k) => must(issues, { name: `Issue ${i + k}`, priority: "medium", description_html: "<p>What to do, and how to know it is done.</p>" })));
    for (const m of made) ids.push(m.json.id);
    cookie = made[0].cookie();
  }
  await Bun.write(file, JSON.stringify({ base, issues, ids, cookie }));
  console.log(`seeded ${ids.length} issues on ${kind}`);
}

async function run(file: string, seconds: number, clients: number) {
  const { base, issues, ids, cookie } = await Bun.file(file).json();
  const end = Date.now() + seconds * 1000;
  const took: number[] = [];
  const failed: Record<string, number> = {};
  await Promise.all(Array.from({ length: clients }, async (_, c) => {
    const call = client(base, cookie);
    for (let n = c; Date.now() < end; n++) {
      const id = ids[(n * 7919) % ids.length];
      const step = n % 10;
      const at = performance.now();
      const r = step < 4 ? await call("GET", `${issues}?per_page=100&order_by=-created_at`)
        : step < 8 ? await call("GET", `${issues}${id}/`)
        : step === 8 ? await call("PATCH", `${issues}${id}/`, { priority: n % 20 < 10 ? "high" : "low" })
        : await call("POST", issues, { name: `Load ${c}-${n}`, priority: "low" });
      took.push(performance.now() - at);
      if (r.status >= 400) failed[`${step} ${r.status}`] = (failed[`${step} ${r.status}`] ?? 0) + 1;
    }
  }));
  took.sort((a, b) => a - b);
  const p = (q: number) => Math.round(took[Math.floor(took.length * q)] * 10) / 10;
  console.log(JSON.stringify({ requests: took.length, perSecond: Math.round(took.length / seconds), p50: p(0.5), p95: p(0.95), p99: p(0.99), failed }));
}

if (cmd === "seed") await seed(args[0], args[1], args[2]);
else await run(args[0], Number(args[1]), Number(args[2]));
