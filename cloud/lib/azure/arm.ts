// ARM REST through `fetch`: retries on 429 and 5xx (honouring Retry-After), long-running
// operations (Azure-AsyncOperation or Location), and a guard that refuses any write outside the
// `blokcloud-*` resource groups (azure.md §4.5: the subscription is shared with Deskree).

import { armToken, type AzureAuth } from "./token.ts";

const ARM = "https://management.azure.com";
const MAX_ATTEMPTS = 6;
const LRO_DEADLINE_MS = 15 * 60_000;

/** The facts of our Azure setup (azure.md §8). */
export const AZURE = {
  subscription: "89e46918-776e-4dd0-acc1-e69c4e670306",
  region: "centralus",
  coreGroup: "blokcloud-core-centralus-rg",
  appsGroup: "blokcloud-apps-centralus-rg",
  acr: "crblokcloudcus",
  acrServer: "crblokcloudcus.azurecr.io",
  environments: { hibernate: "cae-blokcloud-xp-centralus", always_on: "cae-blokcloud-std-centralus" },
} as const;

export const API = { app: "2026-07-01", acrRuns: "2025-03-01-preview", acrTokens: "2023-07-01" } as const;

/** The `azure` connection (panel-v1.md §2). */
export type AzureConnection = AzureAuth & { subscription?: string };

let connection: AzureConnection = { mode: "cli" };

export function configureAzure(conn: AzureConnection): void {
  connection = conn;
}

export const bearer = (): Promise<string> => armToken(connection);

export const groupPath = (group: string): string =>
  `/subscriptions/${connection.subscription ?? AZURE.subscription}/resourceGroups/${group}`;

/** A resource name that goes into an ARM path: lowercase letters, digits and dashes only. */
export function assertName(name: string): void {
  if (!/^[a-z0-9][a-z0-9-]{1,62}$/.test(name)) throw new Error(`"${name}" is not a valid resource name`);
}

/** Waits and time, swapped out by tests. */
export const clock = {
  sleep: (ms: number): Promise<void> => Bun.sleep(ms),
  now: (): number => Date.now(),
};

/** An ARM failure: the HTTP status, ARM's error code and message, and the path without its query. */
export class ArmError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    readonly armMessage: string,
    readonly method: string,
    readonly path: string,
  ) {
    super(`${method} ${path}: ${status} ${code}: ${armMessage}`);
    this.name = "ArmError";
  }
}

/** One ARM call. Writes return when their long-running operation ends, unless `wait` is false. */
export async function armRequest<T = any>(
  method: string,
  path: string,
  body?: unknown,
  opts: { wait?: boolean } = {},
): Promise<T> {
  const url = path.startsWith("https://") ? path : ARM + path;
  guardGroup(method, url);
  const res = await send(method, url, body);
  if ((res.status === 201 || res.status === 202) && opts.wait !== false) return pollOperation(method, url, res);
  return readJson(res);
}

function guardGroup(method: string, url: string): void {
  if (method === "GET") return;
  const group = /\/resourceGroups\/([^/?]+)/i.exec(new URL(url).pathname)?.[1];
  if (!group?.toLowerCase().startsWith("blokcloud-")) {
    throw new ArmError(0, "OutsideBlokCloud", `refusing ${method} outside the blokcloud-* resource groups`, method, new URL(url).pathname);
  }
}

async function send(method: string, url: string, body?: unknown): Promise<Response> {
  const path = new URL(url).pathname;
  for (let attempt = 1; ; attempt++) {
    const headers: Record<string, string> = { Authorization: `Bearer ${await bearer()}` };
    if (body !== undefined) headers["Content-Type"] = "application/json";
    let res: Response;
    try {
      res = await fetch(url, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
    } catch (e) {
      if (attempt >= MAX_ATTEMPTS) throw new ArmError(0, "NetworkError", String((e as Error).message ?? e), method, path);
      await clock.sleep(backoff(attempt));
      continue;
    }
    if ((res.status === 429 || res.status >= 500) && attempt < MAX_ATTEMPTS) {
      await clock.sleep(retryAfter(res) ?? backoff(attempt));
      continue;
    }
    if (!res.ok) throw await armError(method, path, res);
    return res;
  }
}

async function pollOperation(method: string, url: string, first: Response): Promise<any> {
  const asyncUrl = first.headers.get("azure-asyncoperation");
  const location = first.headers.get("location");
  const firstBody = await readJson(first);
  const deadline = clock.now() + LRO_DEADLINE_MS;
  let delay = retryAfter(first) ?? 2000;
  const tick = async (r: Response) => {
    if (clock.now() > deadline) throw new ArmError(0, "OperationTimeout", "the long-running operation did not end", method, new URL(url).pathname);
    delay = retryAfter(r) ?? delay;
    await clock.sleep(delay);
  };
  if (asyncUrl) {
    for (let r = first; ; ) {
      await tick(r);
      r = await send("GET", asyncUrl);
      const op = await readJson(r);
      if (op?.status === "Succeeded") break;
      if (op?.status === "Failed" || op?.status === "Canceled") {
        throw new ArmError(first.status, op.error?.code ?? op.status, op.error?.message ?? "", method, new URL(url).pathname);
      }
    }
    if (method === "DELETE") return null;
    if (method === "POST") return location ? readJson(await send("GET", location)) : firstBody;
    return readJson(await send("GET", url));
  }
  if (location) {
    for (let r = first; ; ) {
      await tick(r);
      r = await send("GET", location);
      if (r.status !== 202) return readJson(r);
    }
  }
  return firstBody;
}

async function readJson(res: Response): Promise<any> {
  const text = await res.text();
  return text ? JSON.parse(text) : null;
}

async function armError(method: string, path: string, res: Response): Promise<ArmError> {
  const body = await readJson(res).catch(() => null);
  const err = body?.error ?? body ?? {};
  return new ArmError(res.status, err.code ?? `Http${res.status}`, err.message ?? "", method, path);
}

/** Retry-After in ms (seconds or an HTTP date), capped at a minute. */
function retryAfter(res: Response): number | undefined {
  const value = res.headers.get("retry-after");
  if (!value) return undefined;
  const secs = Number(value);
  const ms = Number.isFinite(secs) ? secs * 1000 : Date.parse(value) - Date.now();
  return Number.isFinite(ms) ? Math.min(Math.max(ms, 0), 60_000) : undefined;
}

const backoff = (attempt: number): number => Math.min(1000 * 2 ** (attempt - 1), 30_000);
