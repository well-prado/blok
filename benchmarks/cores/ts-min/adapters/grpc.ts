/**
 * `type: "runtime.<kind>"` nodes served by a Blok SDK worker over
 * `blok.runtime.v1.NodeRuntime/Execute` (unary). A port of blok-rs
 * `src/adapters/grpc.rs`, on the standard Node gRPC stack (`@grpc/grpc-js` +
 * `@grpc/proto-loader`, the same stack Blok's GrpcRuntimeAdapter uses).
 *
 * | field      | blok-rs                                         | ts-min |
 * |------------|-------------------------------------------------|--------|
 * | `node`     | `{name: <use>, type: <step type>}`              | same   |
 * | `inputs`   | `serde_json::to_vec(inputs)`, UNWRAPPED         | `Buffer.from(JSON.stringify(inputs))`, unwrapped |
 * | `step`     | `{name: <step id>, index, total, depth: 0}`     | same   |
 * | `trigger`  | not sent                                        | not sent |
 * | `state`    | not sent                                        | not sent |
 * | `workflow` | `{run_id, name}`                                | same   |
 * | `options`  | `{deadline_ms: 30000, capture_metrics: true}` + 30 s gRPC deadline | same |
 *
 * Byte parity: prost (blok-rs) never encodes a proto3 field that holds its
 * default value; protobufjs (grpc-js) encodes every field that is PRESENT on
 * the object, even `""`, `0` or `false`. So default-valued fields (`version`,
 * `depth`, `path`, `stream_logs`, `hints`, and `index` on step 0) are left off
 * the request object, which makes the encoded ExecuteRequest byte-identical
 * to blok-rs's.
 *
 * Response: `success` -> `data` JSON-decoded (empty bytes -> `null`);
 * `!success` -> the structured `NodeError` becomes a node error.
 */

import path from "node:path";
import { fileURLToPath } from "node:url";
import grpc from "@grpc/grpc-js";
import type {
	CallOptions,
	ChannelOptions,
	Client,
	GrpcObject,
	ServiceClientConstructor,
	ServiceError,
} from "@grpc/grpc-js";
import protoLoader from "@grpc/proto-loader";
import type { Options as ProtoLoaderOptions } from "@grpc/proto-loader";
import { NodeError, type StepCall } from "../engine.ts";
import type { Json } from "../workflow.ts";

/** Blok's default per-call deadline (`GRPC_DEFAULTS.DEFAULT_DEADLINE_MS`). */
export const DEFAULT_DEADLINE_MS = 30_000;
/** Blok's default max message size (`GRPC_DEFAULTS.MAX_MESSAGE_BYTES`). */
export const MAX_MESSAGE_BYTES = 16 * 1024 * 1024;
/** blok-rs `Endpoint::connect_timeout`. */
const CONNECT_TIMEOUT_MS = 2000;

/** The canonical contract (blok-rs compiles a verbatim copy of this file). */
export const PROTO_PATH = path.resolve(
	path.dirname(fileURLToPath(import.meta.url)),
	"../../../../proto/blok/runtime/v1/runtime.proto",
);

/** Same `@grpc/proto-loader` options as Blok's GrpcCodec (PROTO_LOADER_OPTIONS). */
export const PROTO_LOADER_OPTIONS: ProtoLoaderOptions = {
	keepCase: false,
	longs: String,
	enums: String,
	defaults: true,
	oneofs: true,
	includeDirs: [],
};

/**
 * Channel options. Max message size as blok-rs/Blok. Retries and HTTP proxy
 * support are off because tonic (blok-rs) has neither; everything else is the
 * grpc-js default (TCP_NODELAY is always set by grpc-js; no keepalive pings).
 */
export const CHANNEL_OPTIONS: ChannelOptions = {
	"grpc.max_send_message_length": MAX_MESSAGE_BYTES,
	"grpc.max_receive_message_length": MAX_MESSAGE_BYTES,
	"grpc.enable_retries": 0,
	"grpc.enable_http_proxy": 0,
};

// Wire shapes (proto-loader camelCases field names). Request fields are
// optional because default-valued fields are omitted on purpose (see header).
export type ExecuteRequestMsg = {
	node: { name: string; type: string };
	inputs: Buffer;
	step: { name: string; index?: number; total: number };
	workflow: { runId: string; name: string };
	options: { deadlineMs: number; captureMetrics: boolean };
};

type NodeErrorMsg = { code: string; message: string };

type ExecuteResponseMsg = {
	success: boolean;
	data: Buffer;
	error: NodeErrorMsg | null;
};

export type HealthResponseMsg = {
	status: string;
	sdkVersion: string;
	registeredNodes: string[];
};

type Callback<T> = (err: ServiceError | null, res?: T) => void;

interface NodeRuntimeClient extends Client {
	Execute(req: ExecuteRequestMsg, options: CallOptions, cb: Callback<ExecuteResponseMsg>): void;
	Health(req: { service: string }, options: CallOptions, cb: Callback<HealthResponseMsg>): void;
}

let serviceCtor: ServiceClientConstructor | null = null;

/** The generated `NodeRuntime` client constructor; the proto is parsed once per process. */
function nodeRuntimeService(): ServiceClientConstructor {
	if (serviceCtor === null) {
		const pkg = grpc.loadPackageDefinition(protoLoader.loadSync(PROTO_PATH, PROTO_LOADER_OPTIONS));
		const runtime = (pkg.blok as GrpcObject).runtime as GrpcObject;
		serviceCtor = (runtime.v1 as GrpcObject).NodeRuntime as ServiceClientConstructor;
	}
	return serviceCtor;
}

function errText(e: unknown): string {
	return e instanceof Error ? e.message : String(e);
}

/**
 * One worker endpoint. Holds ONE grpc-js `Client` (one channel, one HTTP/2
 * connection, multiplexed); every call of every run goes through it.
 */
export class GrpcRuntime {
	readonly target: string;
	private readonly client: NodeRuntimeClient;
	private readonly deadlineMs: number;

	private constructor(host: string, port: number, deadlineMs: number) {
		this.target = `${host}:${port}`;
		const Ctor = nodeRuntimeService();
		this.client = new Ctor(
			this.target,
			grpc.credentials.createInsecure(),
			CHANNEL_OPTIONS,
		) as unknown as NodeRuntimeClient;
		this.deadlineMs = deadlineMs;
	}

	/** Connect eagerly (fails fast if the worker is not listening). */
	static async connect(host: string, port: number, deadlineMs: number): Promise<GrpcRuntime> {
		const rt = new GrpcRuntime(host, port, deadlineMs);
		try {
			await new Promise<void>((resolve, reject) => {
				rt.client.waitForReady(Date.now() + CONNECT_TIMEOUT_MS, (err) => (err ? reject(err) : resolve()));
			});
		} catch (e) {
			rt.close();
			throw new Error(`connect ${rt.target}: ${errText(e)}`);
		}
		return rt;
	}

	/** Connect on first use. */
	static connectLazy(host: string, port: number, deadlineMs: number): GrpcRuntime {
		return new GrpcRuntime(host, port, deadlineMs);
	}

	/** Close the channel (blok-rs drops it with the engine at the end of a scenario). */
	close(): void {
		this.client.close();
	}

	/** `NodeRuntime/Health`. */
	health(): Promise<HealthResponseMsg> {
		return new Promise((resolve, reject) => {
			this.client.Health(
				{ service: "blok.runtime.v1.NodeRuntime" },
				{ deadline: Date.now() + CONNECT_TIMEOUT_MS },
				(err, res) => {
					if (err || res === undefined) reject(new Error(err ? `${grpc.status[err.code]}: ${err.details}` : "empty"));
					else resolve(res);
				},
			);
		});
	}

	/** Build the wire request for one step (pure; exposed for the wire check). */
	buildRequest(node: string, typeStr: string, call: StepCall, inputs: Json): ExecuteRequestMsg {
		let bytes: Buffer;
		try {
			bytes = Buffer.from(JSON.stringify(inputs), "utf8");
		} catch (e) {
			throw NodeError.codec(`encode inputs: ${errText(e)}`);
		}
		return {
			node: { name: node, type: typeStr },
			inputs: bytes,
			// proto3 default: prost leaves index 0 off the wire, so ts-min does too.
			step:
				call.index === 0
					? { name: call.stepName, total: call.total }
					: { name: call.stepName, index: call.index, total: call.total },
			workflow: { runId: call.runId, name: call.workflowName },
			options: { deadlineMs: this.deadlineMs, captureMetrics: true },
		};
	}

	/** Execute one step on the worker. Rejects with a NodeError. */
	execute(node: string, typeStr: string, call: StepCall, inputs: Json): Promise<Json> {
		let req: ExecuteRequestMsg;
		try {
			req = this.buildRequest(node, typeStr, call, inputs);
		} catch (e) {
			return Promise.reject(e);
		}
		return new Promise((resolve, reject) => {
			this.client.Execute(req, { deadline: Date.now() + this.deadlineMs }, (err, resp) => {
				if (err || resp === undefined) {
					const why = err ? `${this.target} (${grpc.status[err.code]}): ${err.details}` : `${this.target}: no response`;
					reject(NodeError.transport(why));
					return;
				}
				if (!resp.success) {
					const e = resp.error;
					reject(
						e
							? NodeError.node(e.code, e.message)
							: NodeError.node("NODE_ERROR", "worker returned success=false without an error"),
					);
					return;
				}
				if (resp.data.length === 0) {
					resolve(null);
					return;
				}
				try {
					resolve(JSON.parse(resp.data.toString("utf8")));
				} catch (e) {
					reject(NodeError.codec(`decode data: ${errText(e)}`));
				}
			});
		});
	}
}
