import { randomBytes, scryptSync } from "node:crypto";

// v1 has one user, the owner. A fixed id makes two first-run signups at once collide on the
// primary key, so exactly one of them wins.
const OWNER = "usr_owner";

function fail(code: string, message: string): never {
  throw Object.assign(new Error(message), { code });
}

export default async function execute(input: { email: string; password: string }, ctx: any) {
  const email = String(input.email ?? "").trim().toLowerCase();
  const password = String(input.password ?? "");
  if (!email.includes("@") || password.length < 8) {
    fail("invalid_input", "A valid email and a password of at least 8 characters are required.");
  }
  // Checked before the scrypt work, so a closed signup costs nothing.
  const { rows } = await ctx.sql("SELECT 1 AS one FROM blok_auth_users LIMIT 1", []);
  if (rows.length) fail("signup_closed", "Signup is closed: this control plane already has its owner.");

  // The format @blok/auth's verify-credentials checks at login.
  const salt = randomBytes(16).toString("hex");
  const hash = `scrypt$${salt}$${scryptSync(password, salt, 32).toString("hex")}`;
  const at = new Date().toISOString();
  try {
    await ctx.sql([
      {
        sql: "INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) SELECT $1, $2, $3, 'sql', $4 WHERE NOT EXISTS (SELECT 1 FROM blok_auth_users) ON CONFLICT DO NOTHING",
        params: [OWNER, email, hash, at],
        expect: { rows: 1 },
      },
      {
        sql: "INSERT INTO cloud_audit (id, at, actor, action, object, data_json) VALUES ($1, $2, $3, $4, $5, $6)",
        params: [`aud_${crypto.randomUUID().replaceAll("-", "")}`, at, OWNER, "auth.signup", OWNER, JSON.stringify({ email })],
      },
    ]);
  } catch (err: any) {
    if (err?.code === "sql_expect_failed") fail("signup_closed", "Signup is closed: this control plane already has its owner.");
    throw err;
  }
  return { user_id: OWNER };
}
