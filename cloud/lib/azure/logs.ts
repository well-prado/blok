// Runtime (console) logs of an app, read the way `az containerapp logs show` does: the app's
// latest revision, its replicas' `logStreamEndpoint`, and a token from `getAuthToken`, fetched
// with `follow=false&tailLines=N` so the caller polls. A sleeping app has no replica and no logs.
// The app-level `eventStreamEndpoint` (system logs) answers 400 on the Express environment.

import { API, AZURE, armRequest, assertName, groupPath } from "./arm.ts";

export interface LogLine {
  /** RFC 3339 with nanoseconds, as the platform writes it; sorts as text. */
  at: string;
  replica: string;
  stream: "stdout" | "stderr";
  text: string;
}

const EARLY_MS = 5 * 60_000;
const tokens = new Map<string, { token: string; expiresAt: number }>();

const appPath = (app: string): string => {
  assertName(app);
  return `${groupPath(AZURE.appsGroup)}/providers/Microsoft.App/containerApps/${app}`;
};

/** The log-stream token of one app (an hour long), cached until 5 minutes before it expires. */
export async function logStreamToken(app: string): Promise<string> {
  const hit = tokens.get(app);
  if (hit && hit.expiresAt - EARLY_MS > Date.now()) return hit.token;
  const res = await armRequest("POST", `${appPath(app)}/getAuthToken?api-version=${API.app}`);
  const fresh = { token: res.properties.token as string, expiresAt: Date.parse(res.properties.expires) };
  tokens.set(app, fresh);
  return fresh.token;
}

/** The last `tailLines` console lines of each replica of a revision (the latest by default), oldest first. */
export async function readAppLogs(app: string, opts: { tailLines?: number; revision?: string } = {}): Promise<LogLine[]> {
  const revision = opts.revision ?? (await armRequest("GET", `${appPath(app)}?api-version=${API.app}`)).properties.latestRevisionName;
  assertName(revision);
  const replicas = await armRequest<{ value: any[] }>(
    "GET",
    `${appPath(app)}/revisions/${revision}/replicas?api-version=${API.app}`,
  );
  if (replicas.value.length === 0) return [];
  const token = await logStreamToken(app);
  const tail = Math.min(Math.max(opts.tailLines ?? 100, 1), 300);
  const lines = await Promise.all(
    replicas.value.map(async (replica) => {
      const container = replica.properties.containers.find((c: any) => c.name === "app") ?? replica.properties.containers[0];
      const res = await fetch(`${container.logStreamEndpoint}?follow=false&output=text&tailLines=${tail}`, {
        headers: { Authorization: `Bearer ${token}` },
        signal: AbortSignal.timeout(30_000),
      });
      if (!res.ok) throw new Error(`log stream of ${replica.name}: HTTP ${res.status}`);
      return parseLogText(await res.text(), replica.name);
    }),
  );
  return lines.flat().sort((a, b) => (a.at < b.at ? -1 : a.at > b.at ? 1 : 0));
}

/** `<time> <stdout|stderr> <text>` lines; the stream's own "Connecting…" lines are dropped. */
export function parseLogText(text: string, replica: string): LogLine[] {
  const out: LogLine[] = [];
  for (const line of text.split("\n")) {
    // The standard environment writes CRI lines (`<time> stderr F <text>`), Express plain ones.
    // shortcut: a partial line (P) is shown as is, not joined to the next.
    const m = /^(\S+) (stdout|stderr) ?(?:[FP] )?(.*)$/.exec(line.replace(/\r$/, ""));
    if (m) out.push({ at: m[1]!, replica, stream: m[2] as LogLine["stream"], text: m[3]! });
  }
  return out;
}
