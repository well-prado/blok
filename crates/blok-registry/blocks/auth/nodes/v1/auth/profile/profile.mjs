// Official @blok/auth profile loader (adapter: {{ADAPTER}}).
// Reads the user from the project database (`ctx.sql`), shared by every replica of the server.
export default async function execute(input, ctx) {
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
