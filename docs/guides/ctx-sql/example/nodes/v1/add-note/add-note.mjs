// notes/add-note@1: ctx.sql runs on the project database (SQLite in dev and tests, Postgres
// under `serve --db`). Parameters are always bound ($1, $2, ...), never pasted into the text.
export default async function execute(input, ctx) {
  const taken = await ctx.sql(
    "SELECT id FROM notes WHERE lower(title) = lower($1)",
    [input.title],
  );
  if (taken.rows.length > 0) {
    throw Object.assign(new Error(`A note is already titled "${input.title}".`), {
      code: "title_taken",
    });
  }
  // A list is one transaction; `expect` rolls it all back when a statement touches another
  // number of rows (sql_expect_failed).
  await ctx.sql([
    {
      sql: "INSERT INTO notes (id, title, body, created_at) VALUES ($1, $2, $3, $4)",
      params: [input.id, input.title, input.body ?? "", new Date().toISOString()],
      expect: { rows: 1 },
    },
  ]);
  return { id: input.id, title: input.title };
}
