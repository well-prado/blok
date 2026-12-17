// Reads a repository the way blokctl loads a project, to fill the New project screen:
// the app root, its runtimes, workflows by trigger, crons, migrations, env and connections.
import { readdirSync } from "node:fs";
import { join } from "node:path";

/** A repository at one commit: its file paths (relative, `/`-separated) and their text. */
export interface Reader {
  tree(): string[];
  read(path: string): Promise<string | null>;
  /** Set when the listing was cut short, so counts may be low. */
  truncated?: boolean;
}

export interface Connection {
  name: string;
  provider: string | null;
  /** True only when every node that uses it marks it optional. */
  optional: boolean;
  nodes: string[];
}

export interface Detection {
  root_dir: string | null;
  blok_json_paths: string[];
  name: string | null;
  runtimes: string[];
  workflows: { total: number; http: number; cron: number; queue: number; mcp: number; code: number };
  crons: { id: string; schedule: string; timezone: string }[];
  migrations: number;
  env: string[];
  connections: Connection[];
  has_dockerfile: boolean;
  needs_db: boolean;
  suggested_tier: "hibernate" | "always_on";
  warnings: string[];
}

const KINDS = ["http", "cron", "queue", "mcp"] as const;
const ALWAYS_ON_UNDER_MINUTES = 15;

const hidden = (path: string) => path.split("/").some((s) => s === "node_modules" || s.startsWith("."));
const depth = (path: string) => path.split("/").length;

export async function detectProject(reader: Reader, rootDir?: string): Promise<Detection> {
  const files = reader.tree();
  const warnings: string[] = [];
  if (reader.truncated) warnings.push("GitHub cut the file list short (a very large repository), so counts may be low");
  const blokJsons = files
    .filter((p) => (p === "blok.json" || p.endsWith("/blok.json")) && !hidden(p))
    .sort((a, b) => depth(a) - depth(b) || a.localeCompare(b));
  const root = rootDir !== undefined ? cleanDir(rootDir) : blokJsons[0] ? dirOf(blokJsons[0]) : null;
  const out: Detection = {
    root_dir: root,
    blok_json_paths: blokJsons,
    name: null,
    runtimes: [],
    workflows: { total: 0, http: 0, cron: 0, queue: 0, mcp: 0, code: 0 },
    crons: [],
    migrations: 0,
    env: [],
    connections: [],
    has_dockerfile: false,
    needs_db: false,
    suggested_tier: "hibernate",
    warnings,
  };
  if (root === null) {
    warnings.push("no blok.json in the repository: this is not a BLOK project");
    return out;
  }
  const at = root === "." ? "" : `${root}/`;
  if (!files.includes(`${at}blok.json`)) {
    warnings.push(`no blok.json in ${root}`);
    return out;
  }
  if (rootDir === undefined && blokJsons.length > 1) {
    warnings.push(`${blokJsons.length} blok.json files; using ${root}, the shallowest (name another root to change it)`);
  }
  const config = parse(await reader.read(`${at}blok.json`), `${at}blok.json`, warnings) ?? {};
  out.name = typeof config.name === "string" ? config.name : null;
  out.runtimes = runtimeNames(config.runtimes?.enabled);
  out.env = Array.isArray(config.env) ? config.env.filter((e: unknown) => typeof e === "string") : [];
  out.has_dockerfile = files.includes(`${at}Dockerfile`);
  out.migrations = countMigrations(files, `${at}migrations/`, warnings);

  const workflowFiles = files.filter((p) => p.startsWith(`${at}workflows/`) && /\.(json|ts|rs)$/.test(p));
  const contractFiles = files.filter((p) => p.startsWith(`${at}nodes/`) && p.endsWith(".contract.json"));
  const texts = await readAll(reader, [...workflowFiles, ...contractFiles]);
  const shortestCron = readWorkflows(out, workflowFiles, texts.slice(0, workflowFiles.length), `${at}workflows/`);
  const dbNode = readContracts(out, contractFiles, texts.slice(workflowFiles.length), `${at}nodes/`);

  out.needs_db = dbNode || out.migrations > 0;
  out.suggested_tier = out.workflows.queue > 0 || shortestCron < ALWAYS_ON_UNDER_MINUTES ? "always_on" : "hibernate";
  return out;
}

/** Counts each workflow file's triggers into `out`; returns the shortest gap between cron fire times, in minutes. */
function readWorkflows(out: Detection, paths: string[], texts: (string | null)[], prefix: string): number {
  let shortest = Number.POSITIVE_INFINITY;
  paths.forEach((path, i) => {
    const text = texts[i] ?? "";
    if (!path.endsWith(".json")) {
      // A .rs or .ts file under workflows/ is a workflow only when it holds one (ADR 0023).
      const code = path.endsWith(".rs") ? /#\[(?:\w+::)*workflow\b/.test(text) : /export\s+default\s+workflow\s*\(/.test(text);
      if (code) {
        out.workflows.code++;
        out.workflows.total++;
      }
      return;
    }
    out.workflows.total++;
    const wf = parse(text, path, out.warnings);
    if (!wf) return;
    const trigger = wf.trigger && typeof wf.trigger === "object" ? wf.trigger : {};
    for (const kind of KINDS) if (trigger[kind]) out.workflows[kind]++;
    if (!trigger.cron) return;
    const schedule = trigger.cron.schedule;
    const every = typeof schedule === "string" ? cronEveryMinutes(schedule) : null;
    if (every === null) {
      out.warnings.push(`${path}: cron schedule ${JSON.stringify(schedule)} is not a five-field crontab`);
      return;
    }
    shortest = Math.min(shortest, every);
    const id = `workflows/${workflowKey(path.slice(prefix.length))}@${String(wf.version ?? "1").split(".")[0]}`;
    out.crons.push({ id, schedule, timezone: typeof trigger.cron.timezone === "string" ? trigger.cron.timezone : "UTC" });
  });
  out.crons.sort((a, b) => a.id.localeCompare(b.id));
  if (out.workflows.code > 0) {
    out.warnings.push(`${out.workflows.code} code workflow(s) (.rs/.ts): their triggers are not counted`);
  }
  return shortest;
}

/** Collects connections into `out`; returns whether any node touches the database. */
function readContracts(out: Detection, paths: string[], texts: (string | null)[], prefix: string): boolean {
  const byName = new Map<string, Connection>();
  let db = false;
  paths.forEach((path, i) => {
    const contract = parse(texts[i], path, out.warnings);
    if (!contract) return;
    const node = typeof contract.id === "string" ? contract.id : path.slice(prefix.length).replace(/\.contract\.json$/, "");
    const effects: unknown[] = Array.isArray(contract.effects) ? contract.effects : [];
    if (effects.some((e) => e === "db" || e === "db.read")) db = true;
    const connections = contract.connections && typeof contract.connections === "object" ? contract.connections : {};
    for (const [name, spec] of Object.entries<{ provider?: unknown; optional?: unknown } | null>(connections)) {
      const entry = byName.get(name) ?? { name, provider: null, optional: true, nodes: [] };
      if (entry.provider === null && typeof spec?.provider === "string") entry.provider = spec.provider;
      entry.optional &&= spec?.optional === true;
      entry.nodes.push(node);
      byName.set(name, entry);
    }
  });
  out.connections = [...byName.values()].sort((a, b) => a.name.localeCompare(b.name));
  for (const c of out.connections) c.nodes.sort();
  return db;
}

function countMigrations(files: string[], prefix: string, warnings: string[]): number {
  let count = 0;
  for (const path of files) {
    const name = path.startsWith(prefix) ? path.slice(prefix.length) : "";
    if (!name.endsWith(".sql") || name.includes("/")) continue;
    if (/^\d+_.+\.sql$/.test(name)) count++;
    else warnings.push(`${path} is not named NNNN_name.sql, so it does not run`);
  }
  return count;
}

function runtimeNames(enabled: unknown): string[] {
  if (Array.isArray(enabled)) return enabled.filter((r) => typeof r === "string");
  return enabled && typeof enabled === "object" ? Object.keys(enabled) : [];
}

/** A JSON object, or undefined with a warning: a broken file never stops detection. Fields are checked where read. */
function parse(text: string | null | undefined, path: string, warnings: string[]): any {
  if (text == null) return undefined;
  try {
    const value = JSON.parse(text);
    if (value && typeof value === "object" && !Array.isArray(value)) return value;
    warnings.push(`${path}: not a JSON object, skipped`);
  } catch (err) {
    warnings.push(`${path}: malformed JSON, skipped (${(err as Error).message})`);
  }
  return undefined;
}

/** The workflow id's path part, as blokctl derives it: no leading `v<N>/`, and `<name>/<name>` once. */
export function workflowKey(relative: string): string {
  const parts = relative.replace(/\.(json|rs|ts)$/, "").split("/");
  if (parts.length > 1 && /^v\d+$/.test(parts[0])) parts.shift();
  if (parts.length >= 2 && parts[parts.length - 1] === parts[parts.length - 2]) parts.pop();
  return parts.join("/") || "workflow";
}

const MACROS: Record<string, string> = {
  "@yearly": "0 0 1 1 *",
  "@annually": "0 0 1 1 *",
  "@monthly": "0 0 1 * *",
  "@weekly": "0 0 * * 0",
  "@daily": "0 0 * * *",
  "@midnight": "0 0 * * *",
  "@hourly": "0 * * * *",
};

/**
 * The shortest gap, in minutes, between two fire times of a five-field crontab, or null when it does not parse.
 * shortcut: reads only the minute and hour fields (and wraps midnight), so a schedule limited to some days may
 * read shorter than it is at the day boundary; good enough to pick a tier.
 */
export function cronEveryMinutes(schedule: string): number | null {
  const trimmed = schedule.trim();
  const fields = (MACROS[trimmed.toLowerCase()] ?? trimmed).split(/\s+/);
  if (fields.length !== 5) return null;
  const minutes = expand(fields[0], 0, 59);
  const hours = expand(fields[1], 0, 23);
  if (!minutes || !hours) return null;
  const times = hours.flatMap((h) => minutes.map((m) => h * 60 + m));
  let gap = times[0] + 24 * 60 - times[times.length - 1];
  for (let i = 1; i < times.length; i++) gap = Math.min(gap, times[i] - times[i - 1]);
  return gap;
}

function expand(field: string, min: number, max: number): number[] | null {
  const values = new Set<number>();
  for (const part of field.split(",")) {
    const m = /^(?:\*|(\d+)(?:-(\d+))?)(?:\/(\d+))?$/.exec(part);
    if (!m) return null;
    const step = m[3] ? Number(m[3]) : 1;
    const start = m[1] === undefined ? min : Number(m[1]);
    const end = m[1] === undefined ? max : m[2] !== undefined ? Number(m[2]) : m[3] ? max : start;
    if (step < 1 || start < min || end > max || end < start) return null;
    for (let v = start; v <= end; v += step) values.add(v);
  }
  return [...values].sort((a, b) => a - b);
}

/** Reads every path, 10 at a time: GitHub refuses bursts of concurrent requests (its secondary rate limit). */
async function readAll(reader: Reader, paths: string[]): Promise<(string | null)[]> {
  const out: (string | null)[] = new Array(paths.length).fill(null);
  let next = 0;
  const worker = async () => {
    while (next < paths.length) {
      const i = next++;
      out[i] = await reader.read(paths[i]);
    }
  };
  await Promise.all(Array.from({ length: Math.min(10, paths.length) }, worker));
  return out;
}

function cleanDir(dir: string): string {
  const cleaned = dir.trim().replace(/^\.\/+/, "").replace(/\/+$/, "");
  return cleaned === "" ? "." : cleaned;
}

function dirOf(path: string): string {
  const i = path.lastIndexOf("/");
  return i < 0 ? "." : path.slice(0, i);
}

/** A reader over a local folder (a checkout or an extracted tarball); skips hidden folders and node_modules. */
export function localReader(dir: string): Reader {
  const files: string[] = [];
  const walk = (rel: string) => {
    for (const entry of readdirSync(join(dir, rel), { withFileTypes: true })) {
      if (entry.name.startsWith(".") || entry.name === "node_modules") continue;
      const path = rel ? `${rel}/${entry.name}` : entry.name;
      if (entry.isDirectory()) walk(path);
      else if (entry.isFile()) files.push(path);
    }
  };
  walk("");
  return {
    tree: () => files,
    read: async (path) => {
      const file = Bun.file(join(dir, path));
      return (await file.exists()) ? file.text() : null;
    },
  };
}
