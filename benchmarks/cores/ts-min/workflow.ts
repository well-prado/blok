/**
 * Parser for the subset of Blok's JSON workflow format that `echo-K` needs.
 *
 * A line-for-line port of blok-rs `src/workflow.rs` (~/Projects/blok-core-rs):
 * same supported shape (Blok "v2" inline steps with `{"$ref"}` inputs), same
 * rejections, same error texts, same compile-once / resolve-per-run split.
 *
 * ```json
 * {
 *   "name": "echo-2",
 *   "version": "1.0.0",
 *   "trigger": { "http": { "method": "POST", "path": "/echo" } },
 *   "steps": [
 *     { "id": "echo-1", "use": "echo", "type": "runtime.rust",
 *       "inputs": { "value": { "$ref": { "step": "@trigger", "path": ["body", "value"] } } } },
 *     { "id": "echo-2", "use": "echo", "type": "runtime.rust",
 *       "inputs": { "value": { "$ref": { "step": "echo-1", "path": ["value"] } } } }
 *   ]
 * }
 * ```
 *
 * Anything outside the subset is rejected with an error instead of being
 * silently ignored.
 */

/** A JSON value (what `JSON.parse` returns; serde_json's `Value`). */
export type Json = null | boolean | number | string | Json[] | JsonObject;
export type JsonObject = { [key: string]: Json };

export function isObject(v: Json | undefined): v is JsonObject {
	return typeof v === "object" && v !== null && !Array.isArray(v);
}

/** Errors raised while parsing a workflow document (blok-rs `WorkflowError`). */
export class WorkflowError extends Error {
	readonly kind: "json" | "invalid";
	readonly at: string;

	constructor(kind: "json" | "invalid", at: string, msg: string) {
		super(kind === "json" ? `workflow JSON is not valid JSON: ${msg}` : `${at}: ${msg}`);
		this.name = "WorkflowError";
		this.kind = kind;
		this.at = at;
	}
}

function invalid(at: string, msg: string): WorkflowError {
	return new WorkflowError("invalid", at, msg);
}

/**
 * Where a step's node runs, from the step's `type` field.
 * `module`: a node registered in the core's own language (a TypeScript function).
 * `runtime`: `"runtime.<kind>"`, served by the runtime adapter registered for `<kind>`.
 */
export type NodeType = { t: "module" } | { t: "runtime"; kind: string };

export function parseNodeType(s: string): NodeType | null {
	if (s === "module") return { t: "module" };
	if (s.startsWith("runtime.") && s.length > "runtime.".length) {
		return { t: "runtime", kind: s.slice("runtime.".length) };
	}
	return null;
}

/** The string Blok puts on the wire as `NodeRef.type`. */
export function nodeTypeString(t: NodeType): string {
	return t.t === "module" ? "module" : `runtime.${t.kind}`;
}

/** One segment of a `$ref` path: an object key (string) or an array index (number). */
export type PathSeg = string | number;

/**
 * The root a `$ref` reads from.
 * `body`:  `{"step": "@trigger", "path": ["body", ...]}`, the run input.
 * `empty`: `{"step": "@trigger", "path": ["params" | "query" | "headers", ...]}`;
 *          this core starts runs from its own API, so these are always `{}`.
 * `step`:  `{"step": "<id>", ...}`, the output of an earlier step (by index).
 */
export type RefRoot = { t: "body" } | { t: "empty" } | { t: "step"; index: number };

/** A step's input mapping, compiled at load time (blok-rs `InputExpr`). */
export type InputExpr =
	| { t: "literal"; value: Json }
	| { t: "ref"; root: RefRoot; path: PathSeg[] }
	| { t: "object"; fields: Array<[string, InputExpr]> }
	| { t: "array"; items: InputExpr[] };

/**
 * blok-rs `Value::clone()`. JS strings, numbers, booleans and null are
 * immutable values, so sharing them IS the copy (blok-rs has to allocate and
 * memcpy a String because Rust ownership requires it; a JS core does not).
 * Objects and arrays are deep-copied so a node can never mutate the run input,
 * an earlier step's output or a literal, exactly as in blok-rs.
 */
function own(v: Json): Json {
	return typeof v === "object" && v !== null ? structuredClone(v) : v;
}

/**
 * Build the node's inputs for one run. `input` is the run input (trigger
 * body); `outputs[i]` is the output of step `i`. A path that does not exist
 * resolves to `null`.
 */
export function resolve(e: InputExpr, input: Json, outputs: Json[]): Json {
	switch (e.t) {
		case "literal":
			return own(e.value);
		case "ref": {
			const root = e.root;
			if (root.t === "body") return walk(input, e.path);
			if (root.t === "empty") return walk({}, e.path);
			if (root.index >= outputs.length) return null;
			return walk(outputs[root.index], e.path);
		}
		case "object": {
			const out: JsonObject = {};
			for (const [k, child] of e.fields) out[k] = resolve(child, input, outputs);
			return out;
		}
		case "array":
			return e.items.map((child) => resolve(child, input, outputs));
	}
}

function walk(base: Json, path: PathSeg[]): Json {
	let cur = base;
	for (const seg of path) {
		let next: Json | undefined;
		if (typeof seg === "string") {
			next = isObject(cur) && Object.hasOwn(cur, seg) ? cur[seg] : undefined;
		} else {
			next = Array.isArray(cur) && seg < cur.length ? cur[seg] : undefined;
		}
		if (next === undefined) return null;
		cur = next;
	}
	return own(cur);
}

/** A parsed step. */
export type StepDef = {
	/** Step id (`id`); sent as `StepInfo.name`. */
	id: string;
	/** Node name (`use`); sent as `NodeRef.name`. */
	node: string;
	nodeType: NodeType;
	inputs: InputExpr;
};

/** A parsed workflow. */
export type WorkflowDef = {
	name: string;
	version: string;
	steps: StepDef[];
};

const TOP_LEVEL_KEYS = ["$schema", "name", "version", "description", "trigger", "steps"];
const STEP_KEYS = ["id", "use", "type", "inputs", "description"];

/** Parse a Blok JSON workflow (supported subset only). */
export function parseWorkflow(json: string): WorkflowDef {
	let doc: Json;
	try {
		doc = JSON.parse(json);
	} catch (e) {
		throw new WorkflowError("json", "$", e instanceof Error ? e.message : String(e));
	}
	return parseWorkflowValue(doc);
}

function nonEmptyString(v: Json | undefined): string | null {
	return typeof v === "string" && v !== "" ? v : null;
}

/** Parse an already-decoded workflow document. */
export function parseWorkflowValue(doc: Json): WorkflowDef {
	if (!isObject(doc)) throw invalid("$", "workflow must be a JSON object");
	for (const key of Object.keys(doc)) {
		if (key === "nodes") {
			throw invalid("$.nodes", "the v1 {steps, nodes} shape is not supported; use inline steps[].inputs (Blok v2)");
		}
		if (!TOP_LEVEL_KEYS.includes(key)) throw invalid(`$.${key}`, "unsupported top-level key");
	}
	const name = nonEmptyString(doc.name);
	if (name === null) throw invalid("$.name", "required non-empty string");
	let version = "";
	if (Object.hasOwn(doc, "version")) {
		if (typeof doc.version !== "string") throw invalid("$.version", "must be a string");
		version = doc.version;
	}
	const stepsJson = doc.steps;
	if (!Array.isArray(stepsJson)) throw invalid("$.steps", "required array");
	if (stepsJson.length === 0) throw invalid("$.steps", "must contain at least one step");

	const ids = new Map<string, number>();
	const steps: StepDef[] = [];
	for (let i = 0; i < stepsJson.length; i++) {
		const at = `$.steps[${i}]`;
		const s = stepsJson[i];
		if (!isObject(s)) throw invalid(at, "step must be an object");
		for (const key of Object.keys(s)) {
			if (!STEP_KEYS.includes(key)) {
				throw invalid(
					`${at}.${key}`,
					"unsupported step key (ts-min supports only sequential steps: id, use, type, inputs)",
				);
			}
		}
		const id = nonEmptyString(s.id);
		if (id === null) throw invalid(`${at}.id`, "required non-empty string");
		if (id.startsWith("@")) throw invalid(`${at}.id`, "step ids starting with '@' are reserved");
		if (ids.has(id)) throw invalid(`${at}.id`, `duplicate step id \`${id}\``);
		const node = nonEmptyString(s.use);
		if (node === null) throw invalid(`${at}.use`, "required non-empty string");
		const typeStr = s.type;
		if (typeof typeStr !== "string") {
			throw invalid(`${at}.type`, 'required string ("module" or "runtime.<kind>")');
		}
		const nodeType = parseNodeType(typeStr);
		if (nodeType === null) {
			throw invalid(`${at}.type`, `unsupported type \`${typeStr}\` (expected "module" or "runtime.<kind>")`);
		}
		let inputs: InputExpr;
		if (!Object.hasOwn(s, "inputs")) {
			inputs = { t: "literal", value: {} };
		} else if (isObject(s.inputs)) {
			inputs = compileInput(s.inputs, ids, `${at}.inputs`);
		} else {
			throw invalid(`${at}.inputs`, "must be an object");
		}
		ids.set(id, i);
		steps.push({ id, node, nodeType, inputs });
	}
	return { name, version, steps };
}

/**
 * Compile one input value. `ids` holds only the steps BEFORE the current one,
 * so forward and self references fail here.
 */
function compileInput(v: Json, ids: Map<string, number>, at: string): InputExpr {
	if (isObject(v)) {
		if (Object.hasOwn(v, "$ref")) {
			if (Object.keys(v).length !== 1) throw invalid(at, 'a {"$ref"} node must have no other keys');
			return compileRef(v.$ref, ids, `${at}.$ref`);
		}
		if (Object.hasOwn(v, "$tpl")) throw invalid(at, '{"$tpl"} string templates are not supported by ts-min');
		const fields: Array<[string, InputExpr]> = [];
		let allLiteral = true;
		for (const [k, child] of Object.entries(v)) {
			const e = compileInput(child, ids, `${at}.${k}`);
			allLiteral &&= e.t === "literal";
			fields.push([k, e]);
		}
		return allLiteral ? { t: "literal", value: v } : { t: "object", fields };
	}
	if (Array.isArray(v)) {
		const items: InputExpr[] = [];
		let allLiteral = true;
		for (let i = 0; i < v.length; i++) {
			const e = compileInput(v[i], ids, `${at}[${i}]`);
			allLiteral &&= e.t === "literal";
			items.push(e);
		}
		return allLiteral ? { t: "literal", value: v } : { t: "array", items };
	}
	if (typeof v === "string" && (v.startsWith("js/") || v.includes("${"))) {
		throw invalid(at, 'legacy expression strings (js/..., ${...}) are not supported; use {"$ref"}');
	}
	return { t: "literal", value: v };
}

function compileRef(r: Json, ids: Map<string, number>, at: string): InputExpr {
	if (!isObject(r)) throw invalid(at, "must be an object {step, path}");
	for (const key of Object.keys(r)) {
		if (key !== "step" && key !== "path") throw invalid(`${at}.${key}`, "unsupported $ref key");
	}
	const step = r.step;
	if (typeof step !== "string") throw invalid(`${at}.step`, "required string");
	const path: PathSeg[] = [];
	if (Object.hasOwn(r, "path")) {
		const segs = r.path;
		if (!Array.isArray(segs)) throw invalid(`${at}.path`, "must be an array");
		for (let i = 0; i < segs.length; i++) {
			const seg = segs[i];
			if (typeof seg === "string" || (typeof seg === "number" && Number.isSafeInteger(seg) && seg >= 0)) {
				path.push(seg);
			} else {
				throw invalid(`${at}.path[${i}]`, "path segments must be strings or non-negative integers");
			}
		}
	}

	let root: RefRoot;
	if (step === "@trigger") {
		const first = path[0];
		if (typeof first !== "string") {
			throw invalid(`${at}.path`, '@trigger paths must start with "body", "params", "query" or "headers"');
		}
		if (first === "body") root = { t: "body" };
		else if (first === "params" || first === "query" || first === "headers") root = { t: "empty" };
		else throw invalid(`${at}.path[0]`, `unsupported @trigger field \`${first}\``);
		path.shift();
	} else if (step === "@error") {
		throw invalid(`${at}.step`, "@error refs (tryCatch) are not supported");
	} else {
		const index = ids.get(step);
		if (index === undefined) {
			throw invalid(`${at}.step`, `unknown step \`${step}\` (a $ref must name an EARLIER step or @trigger)`);
		}
		root = { t: "step", index };
	}
	return { t: "ref", root, path };
}

/**
 * Generate the `echo-K` workflow from SPEC.md as Blok JSON: K sequential
 * `echo` steps; step 1 reads `value` from the run input, step i from step i-1.
 *
 * Keys are written in the order serde_json prints them (its default `Map` is
 * sorted), so the text is byte-identical to `blok-rs gen-echo --steps K --type T`.
 */
export function echoKWorkflowJson(k: number, nodeType: string): string {
	if (!(Number.isInteger(k) && k >= 1)) throw new Error("echo-K needs at least one step");
	const steps: Json[] = [];
	for (let i = 1; i <= k; i++) {
		const source =
			i === 1
				? { $ref: { path: ["body", "value"], step: "@trigger" } }
				: { $ref: { path: ["value"], step: `echo-${i - 1}` } };
		steps.push({ id: `echo-${i}`, inputs: { value: source }, type: nodeType, use: "echo" });
	}
	const doc: Json = {
		description: "SPEC.md echo-K: K sequential echo steps",
		name: `echo-${k}`,
		steps,
		trigger: { http: { accept: "application/json", method: "POST", path: `/echo-${k}` } },
		version: "1.0.0",
	};
	return JSON.stringify(doc, null, 2);
}
