// Official @blok/auth: which of Google and GitHub this app signs people in with (adapter: {{ADAPTER}}).
// `mode` is `own` (the app's own client) or `test` (BLOK Cloud's test sign-in, shown as such). Never a
// client id or a secret. `message` puts the code /auth/social?error= carries in our own words.
import { PROVIDER_NAMES, inWords, isLocalPath, labelOf, modeOf } from "../lib/social.mjs";

export default async function execute(input, ctx) {
  const returnTo = String(input.returnTo ?? "");
  const back = returnTo && isLocalPath(returnTo) ? `?returnTo=${encodeURIComponent(returnTo)}` : "";
  const providers = PROVIDER_NAMES
    .map((name) => ({ name, label: labelOf(name), mode: modeOf(ctx, name), href: `/auth/social/${name}/start${back}` }))
    .filter((p) => p.mode !== null);
  return { providers, test: providers.some((p) => p.mode === "test"), message: inWords(input.error) };
}
