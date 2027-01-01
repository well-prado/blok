// Official @blok/auth: reads one cookie of a Google, GitHub or Apple sign-in under way (adapter: {{ADAPTER}}).
// On https only its `__Host-` name counts, which a browser takes from this very host alone; the plain
// name is for http (`blokctl dev`). A cookie that comes twice is refused: nobody can say which is ours.
import { fail } from "../lib/lib.mjs";
import { cookieOf } from "../lib/social.mjs";

export default async function execute(input) {
  const token = cookieOf(input, input.name);
  if (!token) fail("invalid_state", "This sign-in was not started in this browser, or it expired; start again.");
  return { token };
}
