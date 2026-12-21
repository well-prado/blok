// Official @blok/flags lister (adapter: {{ADAPTER}}).
// Pages the flags of the project database (`ctx.sql`, read only) by key: one row more than the
// page tells whether another page follows.
export default async function execute(input, ctx) {
  const limit = input.limit ?? 100;
  const after = input.after ?? null;
  const { rows } = await ctx.sql(
    `SELECT key, description, enabled, value_json, default_json, rules_json, rollout_bp, created_at, updated_at, updated_by
       FROM blok_flags WHERE $1 IS NULL OR key > $1 ORDER BY key LIMIT $2`,
    [after, limit + 1],
  );
  const page = rows.slice(0, limit);
  return {
    flags: page.map((row) => ({
      key: row.key,
      description: row.description,
      enabled: Number(row.enabled) === 1,
      value: JSON.parse(row.value_json),
      default: JSON.parse(row.default_json),
      rules: JSON.parse(row.rules_json),
      rollout: Number(row.rollout_bp) / 100,
      createdAt: row.created_at,
      updatedAt: row.updated_at,
      updatedBy: row.updated_by ?? null,
    })),
    next: rows.length > limit ? page[page.length - 1].key : null,
  };
}
