/**
 * The engine: binds a parsed workflow to node implementations once (at load),
 * then executes runs. A run executes its steps strictly in order; many runs
 * may be in flight at once as independent async calls on the one event loop.
 *
 * A port of blok-rs `src/engine.rs`.
 */

import type { GrpcRuntime } from "./adapters/grpc.ts";
import {
	type InputExpr,
	type Json,
	type WorkflowDef,
	WorkflowError,
	nodeTypeString,
	parseWorkflow,
	resolve,
} from "./workflow.ts";

/** Why a node call failed (blok-rs `NodeError`). */
export class NodeError extends Error {
	/**
	 * `node`: the node itself reported a failure (SDK `NodeError`, a thrown native error).
	 * `transport`: gRPC transport/status failure (the call never produced a response).
	 * `codec`: JSON encode/decode failure at a boundary.
	 */
	readonly kind: "node" | "transport" | "codec";
	readonly code: string;

	constructor(kind: "node" | "transport" | "codec", code: string, message: string) {
		super(kind === "node" ? `node error ${code}: ${message}` : `${kind} error: ${message}`);
		this.name = "NodeError";
		this.kind = kind;
		this.code = code;
	}

	static node(code: string, message: string): NodeError {
		return new NodeError("node", code, message);
	}

	static transport(message: string): NodeError {
		return new NodeError("transport", "", message);
	}

	static codec(message: string): NodeError {
		return new NodeError("codec", "", message);
	}
}

/** Why a workflow could not be loaded. */
export class LoadError extends Error {
	constructor(message: string) {
		super(message);
		this.name = "LoadError";
	}
}

/** Why a run failed. */
export class RunError extends Error {
	readonly step: string;
	readonly index: number;
	readonly source: NodeError;

	constructor(step: string, index: number, source: NodeError) {
		super(`step \`${step}\` (#${index}) failed: ${source.message}`);
		this.name = "RunError";
		this.step = step;
		this.index = index;
		this.source = source;
	}
}

/** Per-call identity passed to runtime adapters (what Blok puts in `StepInfo` and `WorkflowInfo`). */
export type StepCall = {
	runId: string;
	workflowName: string;
	stepName: string;
	index: number;
	total: number;
};

/** A `type: "module"` node: an async function in the core's own process. Receives its resolved inputs. */
export type NativeNode = (inputs: Json) => Promise<Json>;

/** A runtime adapter registered for a `runtime.<kind>` type. ts-min has one: a Blok SDK worker over gRPC. */
export type RuntimeBinding = { t: "grpc"; rt: GrpcRuntime };

/** What a bound step calls. Resolved once at load time. */
type Target = { t: "native"; node: NativeNode } | { t: "grpc"; rt: GrpcRuntime; typeStr: string };

type BoundStep = {
	id: string;
	node: string;
	inputs: InputExpr;
	target: Target;
};

let runSeq = 1;

/**
 * Unique per process; Blok uses a UUID. A counter keeps the id cheap and still
 * unique for the bench (same format as blok-rs: `run-<pid>-<n>`).
 */
function nextRunId(): string {
	const n = runSeq++;
	return `run-${process.pid}-${n}`;
}

function asNodeError(e: unknown): NodeError {
	if (e instanceof NodeError) return e;
	// A native node that throws instead of rejecting with a NodeError.
	return NodeError.node("NODE_EXCEPTION", e instanceof Error ? e.message : String(e));
}

/** A loaded workflow, ready to run. Shared by every in-flight run. */
export class Workflow {
	readonly name: string;
	readonly version: string;
	private readonly steps: BoundStep[];

	constructor(name: string, version: string, steps: BoundStep[]) {
		this.name = name;
		this.version = version;
		this.steps = steps;
	}

	get length(): number {
		return this.steps.length;
	}

	/**
	 * Execute one run. `input` is the run input (the `@trigger` body). The
	 * result is the last step's output. Rejects with a {@link RunError}.
	 */
	async run(input: Json): Promise<Json> {
		const runId = nextRunId();
		const total = this.steps.length;
		const outputs: Json[] = [];
		for (let index = 0; index < total; index++) {
			const step = this.steps[index];
			const inputs = resolve(step.inputs, input, outputs);
			const target = step.target;
			let out: Json;
			try {
				if (target.t === "native") {
					out = await target.node(inputs);
				} else {
					const call: StepCall = { runId, workflowName: this.name, stepName: step.id, index, total };
					out = await target.rt.execute(step.node, target.typeStr, call, inputs);
				}
			} catch (e) {
				throw new RunError(step.id, index, asNodeError(e));
			}
			outputs.push(out);
		}
		return outputs.pop() ?? null;
	}
}

/** Node registry + runtime registry. */
export class Engine {
	private readonly natives = new Map<string, NativeNode>();
	private readonly runtimes = new Map<string, RuntimeBinding>();

	/** Register a `type: "module"` node implemented in TypeScript. */
	registerNative(name: string, node: NativeNode): this {
		this.natives.set(name, node);
		return this;
	}

	/** Serve `type: "runtime.<kind>"` steps with `binding`. */
	registerRuntime(kind: string, binding: RuntimeBinding): this {
		this.runtimes.set(kind, binding);
		return this;
	}

	/** Parse a Blok JSON workflow and bind every step to its implementation. Throws LoadError. */
	loadJson(json: string): Workflow {
		let def: WorkflowDef;
		try {
			def = parseWorkflow(json);
		} catch (e) {
			if (e instanceof WorkflowError) throw new LoadError(e.message);
			throw e;
		}
		return this.bind(def);
	}

	/** Bind an already-parsed workflow. */
	bind(def: WorkflowDef): Workflow {
		const steps: BoundStep[] = [];
		for (const step of def.steps) {
			const bindErr = (msg: string) => new LoadError(`step \`${step.id}\`: ${msg}`);
			let target: Target;
			if (step.nodeType.t === "module") {
				const node = this.natives.get(step.node);
				if (node === undefined) throw bindErr(`no module node named \`${step.node}\` is registered`);
				target = { t: "native", node };
			} else {
				const binding = this.runtimes.get(step.nodeType.kind);
				if (binding === undefined) {
					throw bindErr(`no runtime adapter is registered for \`runtime.${step.nodeType.kind}\``);
				}
				target = { t: "grpc", rt: binding.rt, typeStr: nodeTypeString(step.nodeType) };
			}
			steps.push({ id: step.id, node: step.node, inputs: step.inputs, target });
		}
		return new Workflow(def.name, def.version, steps);
	}
}
