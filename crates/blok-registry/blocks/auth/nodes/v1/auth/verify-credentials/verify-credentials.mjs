// Official @blok/auth credential verifier, contract @1 (adapter: {{ADAPTER}}).
// Users live in the project database (`ctx.sql`), shared by every replica of the server; the
// tables come from migrations/blok_auth*.sql. Salted scrypt password hashing + timing-safe compare.
// Unknown emails are refused unless the workflow step passes `allowSignup: true`.
// @1 answers only `invalid_credentials`, as it always has, so the app's own workflows that call
// it keep working across block upgrades (ADR 0044). A user with two-factor sign-in on never
// signs in here: auth/verify-credentials@2 asks for the code.
import { checkCredentials, confirmedTotp, fail, nowSeconds, signIn } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const row = await checkCredentials(ctx, input, "{{ADAPTER}}");
  if (await confirmedTotp(ctx, row.id)) {
    fail(
      "invalid_credentials",
      "This account has two-factor sign-in on: sign in where the authenticator code is asked (auth/verify-credentials@2).",
    );
  }
  return signIn(ctx, row, nowSeconds(ctx));
}
