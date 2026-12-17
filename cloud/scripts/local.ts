// Runs the BLOK Cloud control plane on this machine: panel and API on http://127.0.0.1:8787.
//   bun scripts/local.ts            (from cloud/)
// It stands in until the control plane is hosted on Azure (panel-v1.md §5). Its state lives in
// Postgres on the private server, so the hosted one later picks up the same projects.
// Needs: `az login` (Contributor on the blokcloud-* groups), `gh auth login` (repositories are
// read with your token until a GitHub App is set up), ~/.blokcloud/azure-centralus.secret.json.
// shortcut: the Hibernate clock and pushes only run while this process runs; hosting fixes both.
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { ident, pgUrl, withPg } from "../lib/wiring/context.ts";

const HOME = join(homedir(), ".blokcloud");
const DIR = join(HOME, "control-plane");
const PORT = Number(process.env.PORT ?? 8787);
const DB = "blokcloud_control";

/** A random secret made once and kept (0600): the root key seals every stored secret. */
function kept(name: string, make: () => string): string {
  const path = join(DIR, name);
  if (!existsSync(path)) writeFileSync(path, make(), { mode: 0o600 });
  return readFileSync(path, "utf8").trim();
}
const random = (n: number) => Buffer.from(crypto.getRandomValues(new Uint8Array(n)));

function run(cmd: string[]): string {
  const r = Bun.spawnSync(cmd, { stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(`${cmd.slice(0, 3).join(" ")} failed: ${r.stderr.toString().trim()}`);
  return r.stdout.toString().trim();
}

/** This machine's IP in each server's firewall, as `operator-local` (IPs change). */
async function openFirewall(servers: { server: string }[]) {
  const ip = (await (await fetch("https://api.ipify.org")).text()).trim();
  for (const { server } of servers) {
    const base = ["az", "postgres", "flexible-server", "firewall-rule"];
    const where = ["-g", "blokcloud-core-centralus-rg", "--server-name", server, "--name", "operator-local"];
    const now = Bun.spawnSync([...base, "show", ...where, "--query", "startIpAddress", "-o", "tsv"]).stdout.toString().trim();
    if (now === ip) continue;
    console.log(`firewall: ${server} ← ${ip}`);
    run([...base, now ? "update" : "create", ...where, "--start-ip-address", ip, "--end-ip-address", ip, "-o", "none"]);
  }
}

/** The control plane's own role and database on the private server (made once). */
async function ensureDatabase(admin: { host: string; admin_user: string; admin_password: string }, password: string) {
  const role = ident(DB);
  await withPg(pgUrl(admin.host, admin.admin_user, admin.admin_password, "postgres"), async (sql) => {
    const exists = (await sql`SELECT 1 FROM pg_roles WHERE rolname = ${DB}`).length > 0;
    await sql.unsafe(`${exists ? "ALTER" : "CREATE"} ROLE ${role} WITH LOGIN PASSWORD '${password}'`);
    if ((await sql`SELECT 1 FROM pg_database WHERE datname = ${DB}`).length === 0) {
      await sql.unsafe(`GRANT ${role} TO CURRENT_USER`);
      await sql.unsafe(`CREATE DATABASE ${role} OWNER ${role}`);
    }
  });
  await withPg(pgUrl(admin.host, admin.admin_user, admin.admin_password, DB), (sql) =>
    sql.unsafe(`GRANT CREATE ON SCHEMA public TO ${role}`),
  );
}

mkdirSync(DIR, { recursive: true, mode: 0o700 });
chmodSync(DIR, 0o700);
const azure = JSON.parse(readFileSync(join(HOME, "azure-centralus.secret.json"), "utf8"));
const pub = azure.postgres;
const prv = azure.postgres_private;
const dbPassword = kept("db.password", () => random(24).toString("hex"));
await openFirewall([pub, prv]);
await ensureDatabase(prv, dbPassword);

const conn = (s: typeof pub) => ({ host: s.host, admin_user: s.admin_user, admin_password: s.admin_password });
const github = Bun.spawnSync(["gh", "auth", "token"]).stdout.toString().trim();
const connections = {
  "root-key": { key: kept("root.key", () => random(32).toString("base64")) },
  azure: { mode: "cli" },
  "pg-public": conn(pub),
  "pg-private": conn(prv),
  ...(github ? { "github-token": { token: github } } : {}),
};
const repoBlokctl = join(import.meta.dir, "../../target/release/blokctl");
const blokctl = process.env.BLOKCTL ?? (existsSync(repoBlokctl) ? repoBlokctl : "blokctl");

console.log(`BLOK Cloud: http://127.0.0.1:${PORT}  (state: ${prv.host}/${DB}, secrets: ${DIR})`);
const proc = Bun.spawn(
  [blokctl, "serve", "--port", String(PORT), "--host", "127.0.0.1", "--workers", "--db", pgUrl(prv.host, DB, dbPassword, DB)],
  {
    cwd: join(import.meta.dir, ".."),
    stdio: ["inherit", "inherit", "inherit"],
    env: {
      ...process.env,
      BLOK_JWT_SECRET: kept("jwt.secret", () => random(32).toString("hex")),
      BLOK_PUBLIC_URL: process.env.BLOK_PUBLIC_URL ?? `http://127.0.0.1:${PORT}`,
      BLOKCTL_PATH: blokctl,
      BLOK_CONNECTIONS_JSON: JSON.stringify(connections),
    },
  },
);
for (const sig of ["SIGINT", "SIGTERM"] as const) process.on(sig, () => proc.kill(sig));
process.exit(await proc.exited);
