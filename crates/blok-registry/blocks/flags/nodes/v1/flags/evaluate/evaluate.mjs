// Official @blok/flags evaluator (adapter: {{ADAPTER}}).
// Answers one flag for one subject from the project database (`ctx.sql`, read only): a disabled
// flag answers its default; else the first rule that matches the subject, one of its teams or its
// attributes answers the rule's value; else a subject whose stable bucket,
// sha256(key + ":" + subject) as an integer mod 10000, is below the rollout (in hundredths of a
// percent) answers the flag's value; everyone else the default. The bucket of a subject never
// changes for a flag, so raising the rollout only turns more subjects on.
import { createHash } from "node:crypto";

function coded(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

/** The subject's bucket for a flag, 0..9999, the same on every call and every replica. */
export function bucketOf(key, subject) {
  const hex = createHash("sha256").update(`${key}:${subject}`).digest("hex");
  return Number(BigInt(`0x${hex}`) % 10000n);
}

const SCALAR = new Set(["string", "number", "boolean"]);

/** Why a rule can never be stored or evaluated, or null when it is sound. */
export function ruleProblem(rule, index) {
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

/** Whether every condition of a rule holds (conditions of one rule are joined by AND). */
function matches(rule, who) {
  if (rule.subjects && !rule.subjects.includes(who.subject)) return false;
  if (rule.teams && !rule.teams.some((t) => who.teams.includes(t))) return false;
  return Object.entries(rule.attributes ?? {}).every(([name, want]) => {
    const have = who.attributes[name];
    return Array.isArray(want) ? want.includes(have) : have === want;
  });
}

async function load(ctx, key) {
  const { rows } = await ctx.sql(
    "SELECT enabled, value_json, default_json, rules_json, rollout_bp FROM blok_flags WHERE key = $1",
    [key],
  );
  const row = rows[0];
  if (!row) return null;
  return {
    enabled: Number(row.enabled) === 1,
    value: JSON.parse(row.value_json),
    default: JSON.parse(row.default_json),
    rules: JSON.parse(row.rules_json),
    rolloutBp: Number(row.rollout_bp),
  };
}

/** A flag passed inline (a preview of a definition not saved yet), checked as flags/set@1 would. */
function inline(flag) {
  const rules = flag.rules ?? [];
  const problem = rules.map(ruleProblem).find((p) => p !== null);
  if (problem) throw coded("invalid_rules", problem);
  return {
    enabled: flag.enabled === true,
    value: flag.value ?? true,
    default: flag.default ?? false,
    rules,
    rolloutBp: Math.round(Number(flag.rollout ?? 0) * 100),
  };
}

export default async function execute(input, ctx) {
  const key = String(input.key);
  const subject = String(input.subject);
  const bucket = bucketOf(key, subject);
  const flag = input.flag ? inline(input.flag) : await load(ctx, key);
  if (!flag) {
    if ("fallback" in input) return { key, value: input.fallback, reason: "unknown", bucket };
    throw coded("not_found", `No flag "${key}".`);
  }
  if (!flag.enabled) return { key, value: flag.default, reason: "disabled", bucket };
  const who = { subject, teams: input.teams ?? [], attributes: input.attributes ?? {} };
  const rule = flag.rules.findIndex((r) => matches(r, who));
  if (rule >= 0) return { key, value: flag.rules[rule].value, reason: "rule", rule, bucket };
  if (bucket < flag.rolloutBp) return { key, value: flag.value, reason: "rollout", bucket };
  return { key, value: flag.default, reason: "default", bucket };
}
