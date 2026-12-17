export default async function execute(_input: unknown, ctx: any) {
  const { rows } = await ctx.sql("SELECT 1 AS one FROM blok_auth_users LIMIT 1", []);
  return { open: rows.length === 0 };
}
