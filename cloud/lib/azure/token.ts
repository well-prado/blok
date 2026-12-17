// An ARM access token from the managed identity (in Container Apps) or the local `az login`.
// Tokens are cached until 5 minutes before they expire, and never logged or put in errors.

export const ARM_RESOURCE = "https://management.azure.com/";
const EARLY_MS = 5 * 60_000;

/** The `azure` connection's auth fields (panel-v1.md §2). */
export type AzureAuth = { mode: "identity"; client_id?: string } | { mode: "cli" };

interface Cached {
  token: string;
  expiresAt: number;
}

const cache = new Map<string, Cached>();

export function clearTokenCache(): void {
  cache.clear();
}

export async function armToken(auth: AzureAuth): Promise<string> {
  const key = auth.mode === "identity" ? `identity:${auth.client_id ?? ""}` : "cli";
  const hit = cache.get(key);
  if (hit && hit.expiresAt - EARLY_MS > Date.now()) return hit.token;
  const fresh = auth.mode === "identity" ? await fromIdentity(auth.client_id) : await fromCli();
  cache.set(key, fresh);
  return fresh.token;
}

async function fromIdentity(clientId?: string): Promise<Cached> {
  const endpoint = process.env.IDENTITY_ENDPOINT;
  const header = process.env.IDENTITY_HEADER;
  if (!endpoint || !header) {
    throw new Error("managed identity: IDENTITY_ENDPOINT and IDENTITY_HEADER are not set (use mode \"cli\" outside Azure)");
  }
  const url = new URL(endpoint);
  url.searchParams.set("api-version", "2019-08-01");
  url.searchParams.set("resource", ARM_RESOURCE);
  if (clientId) url.searchParams.set("client_id", clientId);
  const res = await fetch(url, { headers: { "X-IDENTITY-HEADER": header } });
  if (!res.ok) throw new Error(`managed identity token: HTTP ${res.status}`);
  const body = (await res.json()) as { access_token?: string; expires_on?: string | number };
  if (!body.access_token) throw new Error("managed identity token: no access_token in the answer");
  return { token: body.access_token, expiresAt: Number(body.expires_on) * 1000 };
}

async function fromCli(): Promise<Cached> {
  const proc = Bun.spawn(["az", "account", "get-access-token", "--resource", ARM_RESOURCE, "-o", "json"], {
    stdout: "pipe",
    stderr: "pipe",
    env: { ...process.env, PYTHONWARNINGS: "ignore" },
  });
  const [out, err, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  if (code !== 0) throw new Error(`az account get-access-token failed: ${err.trim().slice(0, 300)}`);
  const body = JSON.parse(out) as { accessToken?: string; expires_on?: number; expiresOn?: string };
  if (!body.accessToken) throw new Error("az account get-access-token gave no accessToken");
  const expiresAt = body.expires_on ? body.expires_on * 1000 : Date.parse(body.expiresOn ?? "");
  return { token: body.accessToken, expiresAt };
}
