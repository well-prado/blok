// Official @blok/auth credential verifier (adapter: {{ADAPTER}}).
// Users live in the project database (`ctx.sql`), shared by every replica of the server; the
// tables come from migrations/blok_auth.sql. Salted scrypt password hashing + timing-safe compare.
// Unknown emails are refused unless the workflow step passes `allowSignup: true`. A user with a
// confirmed TOTP also gives `totpCode`. The session is opened as auth/issue-session@1 opens it.
import { randomBytes, scryptSync, timingSafeEqual } from "node:crypto";
import {
  createUser, fail, normalizeEmail, nowSeconds, requireSecondFactor, signIn, userByEmail,
} from "../lib/lib.mjs";

function hashPassword(password) {
  const salt = randomBytes(16).toString("hex");
  return `scrypt$${salt}$${scryptSync(password, salt, 32).toString("hex")}`;
}

// Compared against when the email is unknown, so a refusal costs the same scrypt work.
const UNKNOWN_USER_HASH = hashPassword(randomBytes(16).toString("hex"));

// A passwordless user (password_hash "!") has no scrypt hash: nothing verifies against it.
function verifyPassword(password, stored) {
  const parts = String(stored).split("$");
  if (parts.length !== 3 || parts[0] !== "scrypt") {
    scryptSync(password, "blok-no-password", 32);
    return false;
  }
  const expected = Buffer.from(parts[2], "hex");
  const actual = scryptSync(password, parts[1], 32);
  return expected.length === actual.length && timingSafeEqual(expected, actual);
}

export default async function execute(input, ctx) {
  const email = normalizeEmail(input.email);
  const password = String(input.password || "");
  if (!email || password.length < 8) {
    fail("invalid_credentials", "Valid email and password (min 8 chars) required.");
  }
  let row = await userByEmail(ctx, email);
  let created = false;
  if (!row && input.allowSignup === true) {
    ({ user: row, created } = await createUser(ctx, email, hashPassword(password), "{{ADAPTER}}"));
  }
  if (!row) {
    verifyPassword(password, UNKNOWN_USER_HASH);
    fail("invalid_credentials", "Invalid email or password.");
  } else if (!created && !verifyPassword(password, row.password_hash)) {
    fail("invalid_credentials", "Invalid email or password.");
  }
  const now = nowSeconds(ctx);
  await requireSecondFactor(ctx, row.id, input.totpCode, now);
  return signIn(ctx, row, now);
}
