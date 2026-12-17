import { github } from "../../../../lib/github/api.ts";
import { installationToken, listInstallations } from "../../../../lib/github/app.ts";
import { listRepos } from "../../../../lib/github/repos.ts";
import { githubApp } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

type Repo = { full_name: string; name: string; default_branch: string; pushed_at: string | null; installation_id: number | null };

/** The repositories of every App installation, else those the fallback token reads. */
export default async function execute(_input: unknown, ctx: any) {
  const out: Repo[] = [];
  const app = await githubApp(ctx);
  for (const inst of app ? await listInstallations(app.appId, app.pem) : []) {
    for (const r of await listRepos(await installationToken(app!.appId, app!.pem, inst.id))) out.push({ ...r, installation_id: inst.id });
  }
  const token = ctx.connections?.["github-token"]?.token;
  if (out.length === 0 && token) {
    // shortcut: the 100 most recently pushed; the fallback is for an operator before the App exists.
    const repos = await github<any[]>("/user/repos?per_page=100&sort=pushed&affiliation=owner,collaborator,organization_member", token);
    for (const r of repos) out.push({ full_name: r.full_name, name: r.name, default_branch: r.default_branch, pushed_at: r.pushed_at, installation_id: null });
  }
  if (!app && !token) fail("github_not_connected", "Connect GitHub first.");
  out.sort((a, b) => String(b.pushed_at ?? "").localeCompare(String(a.pushed_at ?? "")));
  return { repos: out };
}
