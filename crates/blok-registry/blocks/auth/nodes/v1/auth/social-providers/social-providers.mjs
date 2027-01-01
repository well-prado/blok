// Official @blok/auth: which of Google, GitHub and Apple this app signs people in with (adapter: {{ADAPTER}}).
// `mode` is `own` (the app's own client) or `test` (BLOK Cloud's test sign-in, shown as such). Never a
// client id or a secret. Apple is left out on plain http (`blokctl dev`), where it signs nobody in, when
// the app says its address. `message` puts the code /auth/social?error= carries in our own words.
import { PROVIDER_NAMES, inWords, isLocalPath, labelOf, modeOf, plainHttp } from "../lib/social.mjs";

export default async function execute(input, ctx) {
  const returnTo = String(input.returnTo ?? "");
  const back = returnTo && isLocalPath(returnTo) ? `?returnTo=${encodeURIComponent(returnTo)}` : "";
  const away = (name) => name === "apple" && plainHttp(input) && !ctx.connections?.social?.["apple.baseUrl"];
  const providers = PROVIDER_NAMES
    .map((name) => ({ name, label: labelOf(name), mode: modeOf(ctx, name), href: `/auth/social/${name}/start${back}` }))
    .filter((p) => p.mode !== null && !away(p.name));
  return { providers, test: providers.some((p) => p.mode === "test"), message: inWords(input.error) };
}
