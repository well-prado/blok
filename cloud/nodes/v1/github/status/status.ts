import { installUrl, listInstallations } from "../../../../lib/github/app.ts";
import { githubApp } from "../../../../lib/wiring/context.ts";

export default async function execute(_input: unknown, ctx: any) {
  const app = await githubApp(ctx);
  const installations = app ? (await listInstallations(app.appId, app.pem)).length : 0;
  return {
    connected: app !== null,
    app_slug: app?.slug ?? null,
    install_url: app ? installUrl(app.slug) : null,
    installations,
    token_fallback: Boolean(ctx.connections?.["github-token"]?.token),
  };
}
