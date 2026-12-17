// The one GitHub REST call the other modules share: a GitHubError on any answer outside 2xx.

export const API = "https://api.github.com";

export class GitHubError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
    this.name = "GitHubError";
  }
}

export function headers(token?: string, accept = "application/vnd.github+json"): Record<string, string> {
  const out: Record<string, string> = {
    Accept: accept,
    "X-GitHub-Api-Version": "2022-11-28",
    "User-Agent": "blok-cloud",
  };
  if (token) out.Authorization = `Bearer ${token}`;
  return out;
}

export interface CallOptions {
  method?: string;
  body?: unknown;
  accept?: string;
}

export async function request(path: string, token?: string, opts: CallOptions = {}): Promise<Response> {
  const method = opts.method ?? "GET";
  const init: RequestInit = { method, headers: headers(token, opts.accept) };
  if (opts.body !== undefined) {
    init.headers = { ...init.headers, "Content-Type": "application/json" };
    init.body = JSON.stringify(opts.body);
  }
  const res = await fetch(API + path, init);
  if (!res.ok) {
    const detail = (await res.text()).slice(0, 200);
    throw new GitHubError(res.status, `GitHub ${method} ${path.split("?")[0]}: ${res.status} ${detail}`);
  }
  return res;
}

export async function github<T>(path: string, token?: string, opts: CallOptions = {}): Promise<T> {
  return (await request(path, token, opts)).json() as Promise<T>;
}

/** `owner/name`, checked, so a stored or webhook-given name cannot point the token at another API path. */
export function repoPath(repo: string): string {
  if (!/^[\w.-]+\/[\w.-]+$/.test(repo) || repo.split("/").some((s) => s === "." || s === "..")) {
    throw new GitHubError(400, `"${repo}" is not an owner/name repository`);
  }
  return `/repos/${repo}`;
}

/** A path or branch for a URL: each segment encoded, the slashes kept. */
export function segments(path: string): string {
  return path.split("/").map(encodeURIComponent).join("/");
}
