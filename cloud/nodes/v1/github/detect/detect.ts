import { detectProject } from "../../../../lib/detect.ts";
import { GitHubError } from "../../../../lib/github/api.ts";
import { getRef, githubReader } from "../../../../lib/github/repos.ts";
import { githubToken } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

type Input = { repo: string; ref: string; root_dir?: string; installation_id?: number };

/** What the New project screen fills from the repository at `ref`; root_dir answers "" or "dir/". */
export default async function execute(input: Input, ctx: any) {
  if (typeof input.repo !== "string" || typeof input.ref !== "string" || !input.ref) fail("invalid_input", "repo and ref are required.");
  try {
    const gh = await githubToken(ctx, input.repo, input.installation_id);
    const head = await getRef(input.repo, input.ref, gh.token);
    // undefined: the shallowest blok.json; "" is the repository root.
    const root = input.root_dir === undefined ? undefined : input.root_dir || ".";
    const found = await detectProject(await githubReader(input.repo, head.sha, gh.token), root);
    return {
      ...found,
      root_dir: found.root_dir === null ? null : found.root_dir === "." ? "" : `${found.root_dir}/`,
      connections: found.connections.map((c) => ({ ...c, provider: c.provider ?? c.name })),
      sha: head.sha,
    };
  } catch (e) {
    if (e instanceof GitHubError) fail(e.status === 404 || e.status === 422 ? "not_found" : "github_error", e.message);
    throw e;
  }
}
