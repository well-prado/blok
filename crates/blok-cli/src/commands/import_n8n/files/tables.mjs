// n8n's data tables on the project's database: each one is a table of `migrations/`, and
// columns.mjs says which columns it has and what they hold. Written by `blokctl import n8n`; it is
// yours to change.
import { items, oneByOne, refusal, scope, written, zones } from "../lib/items.mjs";
import { tables } from "./columns.mjs";

const fail = (message) => Object.assign(new Error(message), { code: "expression_failed" });
/** What every table has besides its own columns. */
const OWN = { id: "number", createdAt: "date", updatedAt: "date" };
const quoted = (name) => `"${name.replaceAll('"', '""')}"`;
const isNothing = (value) => value === undefined || value === null;
const TRUTHS = new Map([["true", true], ["1", true], ["false", false], ["0", false]]);

/** A value as its column keeps it; `row` is the item's place, for the error. */
const kept = {
  string(value, wrong, row) {
    const text = written(value);
    if (/^[[{]/.test(text) && typeof value === "object") throw fail(`unexpected ${Array.isArray(value) ? "array" : "object"} input '${text}' in row ${row}`);
    return text;
  },
  number(value, wrong) {
    const number = typeof value === "object" ? NaN : Number(value);
    if (Number.isNaN(number)) throw wrong();
    return number;
  },
  boolean(value, wrong) {
    const known = TRUTHS.get(String(value).toLowerCase());
    if (known === undefined) throw wrong();
    return known;
  },
  date(value, wrong) {
    const text = value instanceof Date ? value.toISOString() : written(value);
    const date = typeof value === "number" ? NaN : moment(text);
    if (Number.isNaN(date)) throw wrong();
    return new Date(date).toISOString();
  },
};

/** The moment a text says; one without a zone is in the workflow's. */
function moment(text) {
  if (/(Z|[+-]\d\d:?\d\d)$/i.test(text) && text.includes(":")) return Date.parse(text);
  const there = Date.parse(/^\d{4}-\d\d-\d\d$/.test(text) ? text : `${text.replace(" ", "T")}Z`);
  if (Number.isNaN(there)) return Date.parse(text);
  const seen = new Date(there).toLocaleString("en-US", { timeZone: zones.getStore() ?? "UTC" });
  return there - (Date.parse(`${seen} UTC`) - Math.floor(there / 1000) * 1000);
}

/** One table: its columns, and the values of the statement being written. */
class Statement {
  constructor(table, row) {
    this.table = table;
    this.columns = tables[table] ?? {};
    this.row = row;
    this.params = [];
  }

  give(value) {
    return `$${this.params.push(value)}`;
  }

  keep(type, column, value) {
    if (isNothing(value)) return null;
    return kept[type](value, () => fail(`Invalid input for '${column}' [item ${this.row}]`), this.row);
  }

  condition([column, how, value]) {
    const type = this.columns[column] ?? OWN[column];
    if (!type) throw fail(`The table has no column "${column}": its columns are in nodes/v1/n8n/tables/columns.mjs.`);
    const c = quoted(column);
    const text = type === "string";
    const like = () => this.give(written(value).includes("%") ? written(value) : `%${written(value)}%`);
    const against = (sign) => `${c} ${sign} ${this.give(this.keep(type, column, value))}`;
    switch (how) {
      case "isEmpty": return text ? `(${c} IS NULL OR ${c} = '')` : `${c} IS NULL`;
      case "isNotEmpty": return text ? `(${c} IS NOT NULL AND ${c} <> '')` : `${c} IS NOT NULL`;
      case "isTrue": return `${c} = ${this.give(true)}`;
      case "isFalse": return `${c} = ${this.give(false)}`;
      case "like": return `${c} LIKE ${like()}`;
      case "ilike": return `LOWER(${c}) LIKE LOWER(${like()})`;
      case "eq": return isNothing(value) ? `${c} IS NULL` : against("=");
      case "neq": return isNothing(value) ? `${c} IS NOT NULL` : `(${against("<>")} OR ${c} IS NULL)`;
      case "gt": return against(">");
      case "gte": return against(">=");
      case "lt": return against("<");
      case "lte": return against("<=");
      default: throw fail(`The condition "${how}" is not known.`);
    }
  }

  where({ where = [], any }) {
    return where.length ? ` WHERE ${where.map((one) => this.condition(one)).join(any ? " OR " : " AND ")}` : "";
  }

  /** The fields to write: with `auto`, the item's own, and those must all be columns. */
  fields({ auto, values = {} }, item) {
    const given = Object.entries(auto ? item.json : values).filter(([column]) => !auto || !(column in OWN));
    return given.map(([column, value]) => {
      const type = this.columns[column];
      if (!type) throw fail(`unknown column name '${column}': the table's columns are in nodes/v1/n8n/tables/columns.mjs`);
      return [column, this.keep(type, column, value)];
    });
  }

  insert(fields, now) {
    const all = [...fields, ["createdAt", now], ["updatedAt", now]];
    const names = all.map(([column]) => quoted(column)).join(", ");
    return this.done(`INSERT INTO ${quoted(this.table)} (${names}) VALUES (${all.map(([, value]) => this.give(value)).join(", ")}) RETURNING *`);
  }

  update(fields, now, asked) {
    const set = [...fields, ["updatedAt", now]].map(([column, value]) => `${quoted(column)} = ${this.give(value)}`);
    return this.done(`UPDATE ${quoted(this.table)} SET ${set.join(", ")}${this.where(asked)} RETURNING *`);
  }

  delete(asked) {
    return this.done(`DELETE FROM ${quoted(this.table)}${this.where(asked)} RETURNING *`);
  }

  select(asked) {
    const by = asked.orderBy && quoted(asked.orderBy);
    const down = asked.direction !== "ASC";
    const order = by ? `(${by} IS ${down ? "" : "NOT "}NULL), ${by}${down ? " DESC" : ""}, "id"${down ? " DESC" : ""}` : `"id"`;
    const limit = isNothing(asked.limit) ? "" : ` LIMIT ${Math.max(0, Math.trunc(Number(asked.limit) || 0))}`;
    return this.done(`SELECT * FROM ${quoted(this.table)}${this.where(asked)} ORDER BY ${order}${limit}`);
  }

  done(sql) {
    return { sql, params: this.params };
  }

  /** A row as an item: a database gives dates its own way. */
  item(row) {
    const date = (column, value) => (this.columns[column] ?? OWN[column]) === "date" && !isNothing(value);
    return Object.fromEntries(Object.entries(row).map(([column, value]) => [column, date(column, value) ? new Date(value).toISOString() : value]));
  }
}

/** A data table's step: `how` says what it does, and `make` gives the conditions, the fields and the order for an item. */
export const table = (options, how, make) =>
  items(options, (run) => {
    const now = new Date(run.ctx.now ?? Date.now()).toISOString();
    if (how.does === "insert") return insertAll(run, how, make, now);
    return oneByOne(run, async (names, item, at) => {
      const asked = make(names);
      const statement = () => new Statement(how.table, at);
      const rows = async ({ sql, params }) => {
        const found = (await run.ctx.sql(sql, params)).rows.map((row) => statement().item(row));
        return how.does === "get" ? found : found.sort((a, b) => a.id - b.id);
      };
      const given = (found) => found.map((json) => ({ json, from: item.from }));
      switch (how.does) {
        case "get": return given(await rows(statement().select(asked)));
        case "rowExists": return (await rows(statement().select({ ...asked, limit: 1 }))).length ? [item] : [];
        case "rowNotExists": return (await rows(statement().select({ ...asked, limit: 1 }))).length ? [] : [item];
      }
      // Without a condition it would touch every row, which n8n does not let a workflow do.
      if (!asked.where?.length) throw fail("At least one condition is required.");
      if (how.does === "deleteRows") return given(await rows(statement().delete(asked)));
      const update = statement();
      const fields = update.fields(asked, item);
      const changed = await rows(update.update(fields, now, asked));
      return given(changed.length || how.does === "update" ? changed : await rows(statement().insert(fields, now)));
    });
  });

/** Every row together: one that the table refuses leaves none behind. */
async function insertAll(run, how, make, now) {
  try {
    const statements = run.list.map((item, at) => {
      const statement = new Statement(how.table, at);
      return statement.insert(statement.fields(make(scope(run, at)), item), now);
    });
    const done = await run.ctx.sql(statements);
    if (how.bulk) return [{ json: { success: true, insertedRows: run.list.length }, from: run.list[0].from }];
    return done.map(({ rows: [row] }, at) => ({ json: new Statement(how.table, at).item(row), from: run.list[at].from }));
  } catch (error) {
    if (!run.options.onError) throw error;
    const refused = run.list.map((item) => refusal(run.options, item, error.message));
    if (!run.options.outputs) return refused;
    run.failed.push(...refused);
    return [];
  }
}
