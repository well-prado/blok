// Official @blok/auth: which of Google and GitHub this app signs people in with (adapter: {{ADAPTER}}).
// `mode` is `own` (the app's own client) or `test` (BLOK Cloud's test sign-in, shown as such). Never a
// client id or a secret. `message` puts the code /auth/social?error= carries in our own words.
import { PROVIDER_NAMES, isLocalPath, modeOf } from "../lib/social.mjs";

const LABELS = { google: "Google", github: "GitHub" };
const MESSAGES = {
  invalid_state: "This sign-in expired. Try again.",
  social_refused: "The sign-in was canceled or refused. Try again.",
  social_unreachable: "The provider did not answer. Try again in a moment.",
  social_not_configured: "This app's sign-in is not set up yet.",
  unknown_provider: "This app does not sign people in that way.",
  unknown_user: "There is no account with this e-mail here.",
  too_many_requests: "Too many codes asked for. Wait a few minutes.",
};

export default async function execute(input, ctx) {
  const returnTo = String(input.returnTo ?? "");
  const back = returnTo && isLocalPath(returnTo) ? `?returnTo=${encodeURIComponent(returnTo)}` : "";
  const providers = PROVIDER_NAMES
    .map((name) => ({ name, label: LABELS[name], mode: modeOf(ctx, name), href: `/auth/social/${name}/start${back}` }))
    .filter((p) => p.mode !== null);
  const error = String(input.error ?? "");
  const message = error ? (Object.hasOwn(MESSAGES, error) ? MESSAGES[error] : "The sign-in did not work. Try again.") : null;
  return { providers, test: providers.some((p) => p.mode === "test"), message };
}
