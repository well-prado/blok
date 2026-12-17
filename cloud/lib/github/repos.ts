// Reading a repository with an installation token, and the deploy's commit status.
import type { Reader } from "../detect";
import { API, GitHubError, github, headers, repoPath, request, segments } from "./api";

export interface Repo {
  name: string;
  full_name: string;
  default_branch: string;
  pushed_at: string | null;
}

/** Every repository the installation reaches, 100 a page. */
export async function listRepos(token: string): Promise<Repo[]> {
  const out: Repo[] = [];
  for (let page = 1; ; page++) {
    const res = await github<{ total_count: number; repositories: Repo[] }>(
      `/installation/repositories?per_page=100&page=${page}`,
      token,
    );
    for (const { name, full_name, default_branch, pushed_at } of res.repositories) {
      out.push({ name, full_name, default_branch, pushed_at });
    }
    if (res.repositories.length < 100 || out.length >= res.total_count) return out;
  }
}

/** The commit a branch (or any ref) points at. */
export async function getRef(repo: string, branch: string, token: string): Promise<{ sha: string; message: string }> {
  const res = await github<{ sha: string; commit: { message: string } }>(
    `${repoPath(repo)}/commits/${segments(branch)}`,
    token,
  );
  return { sha: res.sha, message: res.commit.message };
}

/** A file's text at a commit, or null when the commit has no such file. */
export async function readFile(repo: string, sha: string, path: string, token: string): Promise<string | null> {
  try {
    const res = await request(`${repoPath(repo)}/contents/${segments(path)}?ref=${encodeURIComponent(sha)}`, token, {
      accept: "application/vnd.github.raw+json",
    });
    return await res.text();
  } catch (err) {
    if (err instanceof GitHubError && err.status === 404) return null;
    throw err;
  }
}

/** Every file path of the commit; `truncated` when GitHub cut the list (over 100,000 entries or 7 MB). */
export async function tree(repo: string, sha: string, token: string): Promise<{ files: string[]; truncated: boolean }> {
  const res = await github<{ tree: { path: string; type: string }[]; truncated: boolean }>(
    `${repoPath(repo)}/git/trees/${encodeURIComponent(sha)}?recursive=1`,
    token,
  );
  return { files: res.tree.filter((e) => e.type === "blob").map((e) => e.path), truncated: res.truncated };
}

/** A detectProject reader over the API: the tree once, then one call per file read. */
export async function githubReader(repo: string, sha: string, token: string): Promise<Reader> {
  const t = await tree(repo, sha, token);
  return { tree: () => t.files, truncated: t.truncated, read: (path) => readFile(repo, sha, path, token) };
}

export function tarballUrl(repo: string, sha: string): string {
  return `${API}${repoPath(repo)}/tarball/${encodeURIComponent(sha)}`;
}

/** The commit as a .tar.gz. GitHub answers 302 to codeload with a short-lived URL. */
export async function downloadTarball(repo: string, sha: string, token: string): Promise<Uint8Array> {
  // Manual redirect: the codeload URL carries its own token, so ours stays with api.github.com.
  let res = await fetch(tarballUrl(repo, sha), { headers: headers(token), redirect: "manual" });
  const location = res.headers.get("location");
  if (res.status >= 300 && res.status < 400 && location) res = await fetch(location);
  if (!res.ok) throw new GitHubError(res.status, `GitHub tarball ${repo}@${sha}: ${res.status}`);
  return new Uint8Array(await res.arrayBuffer());
}

export type StatusState = "pending" | "success" | "failure" | "error";

export async function setStatus(
  repo: string,
  sha: string,
  state: StatusState,
  description: string,
  targetUrl: string,
  token: string,
): Promise<void> {
  await request(`${repoPath(repo)}/statuses/${encodeURIComponent(sha)}`, token, {
    method: "POST",
    // GitHub refuses a description over 140 characters.
    body: { state, description: description.slice(0, 140), target_url: targetUrl, context: "blok-cloud" },
  });
}
