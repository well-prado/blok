export default async function execute(input: { lang: string }, ctx: any) {
  const res = await ctx.sql("SELECT CAST($1 AS TEXT) AS lang, version() AS db", [input.lang]);
  return { lang: res.rows[0].lang, db: res.rows[0].db };
}
