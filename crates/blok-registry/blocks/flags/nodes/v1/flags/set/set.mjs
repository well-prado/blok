// Official @blok/flags writer (adapter: {{ADAPTER}}).
// Creates or replaces one flag in the project database (`ctx.sql`): a field the call leaves out
// (or sends as null) takes its default (value true, default false, no rules, rollout 0), as a PUT does. Rules are
// checked before anything is written, so a stored flag always evaluates.
function coded(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

const SCALAR = new Set(["string", "number", "boolean"]);

/** Why a rule can never be stored or evaluated, or null when it is sound (as flags/evaluate@1). */
function ruleProblem(rule, index) {
  const list = (v) => Array.isArray(v) && v.length > 0 && v.every((s) => typeof s === "string");
  if (rule === null || typeof rule !== "object" || !("value" in rule)) {
    return `rules[${index}] needs a value.`;
  }
  const attrs = rule.attributes ?? {};
  const attrOk = (v) => SCALAR.has(typeof v) || (Array.isArray(v) && v.length > 0 && v.every((x) => SCALAR.has(typeof x)));
  if (typeof attrs !== "object" || Array.isArray(attrs) || !Object.values(attrs).every(attrOk)) {
    return `rules[${index}].attributes maps names to a value or a non-empty list of values.`;
  }
  for (const field of ["subjects", "teams"]) {
    if (rule[field] !== undefined && !list(rule[field])) {
      return `rules[${index}].${field} is a non-empty list of strings.`;
    }
  }
  if (rule.subjects === undefined && rule.teams === undefined && Object.keys(attrs).length === 0) {
    return `rules[${index}] matches on subjects, teams or attributes.`;
  }
  return null;
}

function definition(input) {
  const key = String(input.key);
  if (key.trim() === "" || key.trim() !== key) {
    throw coded("invalid_flag", "A flag key is not blank and has no leading or trailing spaces.");
  }
  const rules = input.rules ?? [];
  const problem = rules.map(ruleProblem).find((p) => p !== null);
  if (problem) throw coded("invalid_rules", problem);
  return {
    key,
    description: input.description ?? "",
    enabled: input.enabled === true,
    value: input.value ?? true,
    default: input.default ?? false,
    rules,
    rolloutBp: Math.round(Number(input.rollout ?? 0) * 100),
  };
}

export default async function execute(input, ctx) {
  const flag = definition(input);
  const now = new Date(ctx.now ?? Date.now()).toISOString();
  const by = input.by ?? null;
  const [before, , after] = await ctx.sql([
    { sql: "SELECT key FROM blok_flags WHERE key = $1", params: [flag.key] },
    {
      sql: `INSERT INTO blok_flags (key, description, enabled, value_json, default_json, rules_json, rollout_bp, created_at, updated_at, updated_by)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            ON CONFLICT (key) DO UPDATE SET description = excluded.description, enabled = excluded.enabled,
              value_json = excluded.value_json, default_json = excluded.default_json, rules_json = excluded.rules_json,
              rollout_bp = excluded.rollout_bp, updated_at = excluded.updated_at, updated_by = excluded.updated_by`,
      params: [
        flag.key, flag.description, flag.enabled ? 1 : 0, JSON.stringify(flag.value),
        JSON.stringify(flag.default), JSON.stringify(flag.rules), flag.rolloutBp, now, now, by,
      ],
      expect: { rows: 1 },
    },
    { sql: "SELECT created_at FROM blok_flags WHERE key = $1", params: [flag.key] },
  ]);
  return {
    created: before.rows.length === 0,
    flag: {
      key: flag.key,
      description: flag.description,
      enabled: flag.enabled,
      value: flag.value,
      default: flag.default,
      rules: flag.rules,
      rollout: flag.rolloutBp / 100,
      createdAt: after.rows[0]?.created_at ?? now,
      updatedAt: now,
      updatedBy: by,
    },
  };
}
