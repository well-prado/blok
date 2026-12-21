// Official @blok/auth profile loader (adapter: sql).
// Reads the user from the project database (`ctx.sql`), shared by every replica of the server.
const SCHEMA = [
  {
    sql: `CREATE TABLE IF NOT EXISTS blok_auth_users (
      id TEXT PRIMARY KEY,
      email TEXT NOT NULL UNIQUE,
      password_hash TEXT NOT NULL,
      adapter TEXT NOT NULL,
      created_at TEXT NOT NULL
    )`,
  },
];
let schemaReady;

// Once per worker; replicas creating the table at once take turns on the host.
function ensureSchema(ctx) {
  schemaReady ??= ctx.sql(SCHEMA).catch((err) => {
    schemaReady = undefined;
    throw err;
  });
  return schemaReady;
}

export default async function execute(input, ctx) {
  await ensureSchema(ctx);
  const { rows } = await ctx.sql("SELECT id, adapter FROM blok_auth_users WHERE id = $1", [input.subject]);
  if (!rows[0]) throw unknownUser();
  return { subject: rows[0].id, adapter: rows[0].adapter };
}

// A valid token whose user is gone (deleted, or signed by something else): the client should sign in again.
function unknownUser() {
  const err = new Error("No user matches this token.");
  err.code = "unknown_user";
  return err;
}
