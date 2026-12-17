// The pure decisions of block E (panel-v1.md §2, §4), kept apart from the nodes so they are
// unit-tested without Azure, GitHub or a database: deploy phases, a deploy's exact values from
// its settings, the webhook nudge, the clock's wakes, and a runtime log line's level.
import { fireTimes, nextFire, parseSchedule } from "./cron.ts";

export function fail(code: string, message: string): never {
  throw Object.assign(new Error(message), { code });
}

// ---- phases -------------------------------------------------------------------------------

export type Phase = { name: string; status: string; started_at: string | null; finished_at: string | null };

/** The phases with `name` moved to `status` (running stamps started_at, an end stamps finished_at). */
export function setPhase(phases: Phase[], name: string, status: string, at = new Date().toISOString()): Phase[] {
  return phases.map((p) => {
    if (p.name !== name) return p;
    const started_at = p.started_at ?? at;
    return status === "running" ? { ...p, status, started_at } : { ...p, status, started_at, finished_at: at };
  });
}

/** On failure, the running phase (else the first pending one) fails. */
export function failPhases(phases: Phase[], at = new Date().toISOString()): Phase[] {
  const current = phases.find((p) => p.status === "running") ?? phases.find((p) => p.status === "pending");
  return current ? setPhase(phases, current.name, "failed", at) : phases;
}

// ---- a deploy's values --------------------------------------------------------------------

/** cloud_deploys.settings_json: the row versions a deploy uses, never their values. */
export type Settings = {
  branch: string;
  root_dir: string;
  plan: string;
  region: string;
  env: { key: string; kind: string; version: number }[];
  connections: { name: string; fields: string[]; version: number }[];
};

export interface Release {
  variables: { name: string; value: string; secret: boolean }[];
  connections: Record<string, Record<string, string>>;
  /** The user's own BLOK_JWT_SECRET, when set; else the project's generated one is used. */
  jwtSecret: string | null;
}

/**
 * The exact values a deploy runs with, rebuilt from its settings: each env key and connection at
 * the version the deploy recorded. `sealed` maps `<key>:<version>` to the sealed value
 * (cloud_env.value_sealed / cloud_connections.fields_sealed); `open` unseals one.
 */
export async function releaseValues(
  settings: Settings,
  sealed: { env: Map<string, string>; connections: Map<string, string> },
  open: (sealed: string) => Promise<string>,
): Promise<Release> {
  const out: Release = { variables: [], connections: {}, jwtSecret: null };
  for (const e of settings.env) {
    const s = sealed.env.get(`${e.key}:${e.version}`);
    if (s === undefined) fail("settings_missing", `Variable ${e.key} version ${e.version} is gone.`);
    const value = await open(s);
    if (e.key === "BLOK_JWT_SECRET") out.jwtSecret = value;
    else out.variables.push({ name: e.key, value, secret: e.kind === "secret" });
  }
  for (const c of settings.connections) {
    const s = sealed.connections.get(`${c.name}:${c.version}`);
    if (s === undefined) fail("settings_missing", `Connection ${c.name} version ${c.version} is gone.`);
    out.connections[c.name] = JSON.parse(await open(s));
  }
  return out;
}

/**
 * The part of a deploy's settings that lives in app-level secrets (secret variables and
 * connections). Reactivating an old revision brings back its plain variables only, so a
 * rollback reactivates only when this part is the same as the live deploy's.
 */
export function secretPart(settings: Settings): string {
  return JSON.stringify({
    env: settings.env.filter((e) => e.kind === "secret" || e.key === "BLOK_JWT_SECRET"),
    connections: settings.connections,
  });
}

// ---- the webhook nudge --------------------------------------------------------------------

const IN_FLIGHT = new Set(["queued", "building", "starting"]);

export interface DeployRef {
  id: string;
  sha: string | null;
  status: string;
}

/**
 * Whether a push nudge deploys the branch head: not when the live deploy runs it or a deploy in
 * flight does; a queued deploy without a sha yet (a manual one) builds the head itself.
 */
export function shouldDeploy(head: string, deploys: DeployRef[], liveId: string | null): boolean {
  return !deploys.some(
    (d) =>
      (d.id === liveId && d.sha === head) ||
      (IN_FLIGHT.has(d.status) && (d.sha === head || (d.status === "queued" && d.sha === null))),
  );
}

// ---- the clock ----------------------------------------------------------------------------

/** A run due this soon wakes the app now: the clock ticks every minute, a cold start takes ~20 s. */
export const WAKE_AHEAD_MS = 75_000;
const HORIZON_MS = 86_400_000;

export interface Wake {
  at: number;
  kind: "cron" | "run";
  target: string;
  reason: string;
}

export interface TenantState {
  /** blok_runs waiting or running, with their next_at_ms. */
  runs: { run_id: string; next_at_ms: number | null }[];
  /** blok_dispatch jobs ready to claim. */
  queued: number;
}

/** What wakes a Hibernate app now (`due`) and later within a day (`upcoming`). Bad crons are skipped. */
export function wakes(
  now: number,
  tenant: TenantState,
  crons: { id: string; schedule: string; timezone?: string }[],
): { due: Wake[]; upcoming: Wake[] } {
  const due: Wake[] = [];
  const upcoming: Wake[] = [];
  if (tenant.queued > 0) {
    const at = Math.floor(now / 60_000) * 60_000;
    due.push({ at, kind: "run", target: "queue", reason: `${tenant.queued} queued job(s)` });
  }
  for (const r of tenant.runs) {
    if (r.next_at_ms === null) continue;
    const wake: Wake = { at: Number(r.next_at_ms), kind: "run", target: r.run_id, reason: "run due" };
    if (wake.at <= now + WAKE_AHEAD_MS) due.push(wake);
    else if (wake.at <= now + HORIZON_MS) upcoming.push(wake);
  }
  for (const c of crons) {
    try {
      const schedule = parseSchedule(c.schedule);
      const tz = c.timezone || "UTC";
      const soon = fireTimes(schedule, tz, now, now + WAKE_AHEAD_MS);
      const reason = `cron ${c.schedule} (${tz})`;
      for (const at of soon) due.push({ at, kind: "cron", target: c.id, reason });
      const next = nextFire(schedule, tz, now + WAKE_AHEAD_MS, HORIZON_MS);
      if (next !== null) upcoming.push({ at: next, kind: "cron", target: c.id, reason });
    } catch {
      continue; // an unknown timezone or a schedule blokctl itself refuses
    }
  }
  upcoming.sort((a, b) => a.at - b.at);
  return { due, upcoming };
}

// ---- runtime logs -------------------------------------------------------------------------

/** A console line's level, from a JSON `level` field or the first level word in it; info otherwise. */
export function logLevel(text: string): "error" | "warn" | "info" | "debug" {
  let word: string | undefined;
  if (text.startsWith("{")) {
    try {
      word = String(JSON.parse(text).level ?? "");
    } catch {
      word = undefined;
    }
  }
  word ||= /\b(TRACE|DEBUG|INFO|WARN|WARNING|ERROR|FATAL|PANIC)\b/.exec(text)?.[1];
  const w = (word ?? "").toLowerCase();
  if (["error", "fatal", "panic"].includes(w)) return "error";
  if (w.startsWith("warn")) return "warn";
  if (w === "debug" || w === "trace") return "debug";
  return "info";
}
