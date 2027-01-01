// Official @blok/auth: where the browser goes next in a Google, GitHub or Apple sign-in, and under which
// names its cookies are set (adapter: {{ADAPTER}}): `host` holds the values of the `__Host-` cookies,
// for https, and `plain` those of http (`blokctl dev`). Only one of the two has values.
import { plainHttp } from "../lib/social.mjs";

const NONE = { state: null, pending: null, mfa: null };

export default async function execute(input) {
  const values = { state: input.state ?? null, pending: input.pending ?? null, mfa: input.mfa ?? null };
  const plain = plainHttp(input);
  return { path: input.path || "/", session: input.session ?? null, host: plain ? NONE : values, plain: plain ? values : NONE };
}
