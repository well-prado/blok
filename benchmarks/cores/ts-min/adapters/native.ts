/**
 * `type: "module"` nodes: async TypeScript functions in the core's own process.
 * A port of blok-rs `src/adapters/native.rs`.
 */

import { type NativeNode, NodeError } from "../engine.ts";
import { type Json, isObject } from "../workflow.ts";

/**
 * The SPEC `echo` node: `{ "value": s }` -> `{ "value": s }`.
 *
 * An `async` function, like blok-rs's boxed async fn: the node API is
 * asynchronous, so every call returns a Promise and the engine awaits it.
 */
export function echo(): NativeNode {
	return async (inputs: Json): Promise<Json> => {
		if (!isObject(inputs) || !Object.hasOwn(inputs, "value")) {
			throw NodeError.node("ECHO_MISSING_VALUE", "echo: input `value` is required");
		}
		return { value: inputs.value };
	};
}
