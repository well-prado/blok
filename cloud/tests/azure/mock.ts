// Test helpers: a routed `fetch` mock, a fake clock, and identity-mode auth against the mock.

import { clock, configureAzure } from "../../lib/azure/arm.ts";
import { clearTokenCache } from "../../lib/azure/token.ts";

export const ARM_TOKEN = "arm-token-marker";
export const SUB = "/subscriptions/89e46918-776e-4dd0-acc1-e69c4e670306";
export const APPS = `${SUB}/resourceGroups/blokcloud-apps-centralus-rg/providers/Microsoft.App`;
export const ACR = `${SUB}/resourceGroups/blokcloud-core-centralus-rg/providers/Microsoft.ContainerRegistry/registries/crblokcloudcus`;

export interface Call {
  method: string;
  url: string;
  path: string;
  headers: Headers;
  body: any;
}

export const json = (body: unknown, status = 200, headers: Record<string, string> = {}): Response =>
  new Response(body === null ? null : JSON.stringify(body), { status, headers });

/** Installs a fetch that answers the identity endpoint itself and every other call through `route`. */
export function mockFetch(route: (call: Call) => Response | undefined): { calls: Call[]; slept: number[] } {
  const calls: Call[] = [];
  const slept: number[] = [];
  let now = 1_000_000;
  clock.now = () => now;
  clock.sleep = async (ms: number) => {
    slept.push(ms);
    now += ms;
  };
  clearTokenCache();
  process.env.IDENTITY_ENDPOINT = "http://identity.test/msi/token";
  process.env.IDENTITY_HEADER = "identity-header-marker";
  configureAzure({ mode: "identity", client_id: "client-marker" });
  globalThis.fetch = (async (input: string | URL | Request, init: RequestInit = {}) => {
    const url = String(input instanceof Request ? input.url : input);
    if (url.startsWith("http://identity.test/")) {
      return json({ access_token: ARM_TOKEN, expires_on: String(Math.floor(Date.now() / 1000) + 3600) });
    }
    const raw = init.body;
    let body: any = raw;
    if (typeof raw === "string") body = raw.startsWith("{") ? JSON.parse(raw) : raw;
    else if (raw instanceof URLSearchParams) body = Object.fromEntries(raw);
    const call = { method: init.method ?? "GET", url, path: new URL(url).pathname, headers: new Headers(init.headers), body };
    calls.push(call);
    const res = route(call);
    if (!res) throw new Error(`unexpected ${call.method} ${url}`);
    return res;
  }) as typeof fetch;
  return { calls, slept };
}

/** Routes by "METHOD path-substring"; each value is one response or a queue of them. */
export function routes(table: Record<string, Response | (() => Response) | Response[]>) {
  return (call: Call): Response | undefined => {
    for (const [key, value] of Object.entries(table)) {
      const [method, part] = key.split(" ", 2) as [string, string];
      if (call.method !== method || !call.url.includes(part)) continue;
      if (Array.isArray(value)) return value.length > 1 ? value.shift() : value[0]!.clone();
      return typeof value === "function" ? value() : value.clone();
    }
    return undefined;
  };
}
