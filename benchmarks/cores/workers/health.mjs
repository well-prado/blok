#!/usr/bin/env node
/**
 * Wait until every given worker answers `blok.runtime.v1.NodeRuntime/Health`
 * with SERVING and lists the `echo` node. Used by `start.sh`.
 *
 *   node health.mjs [--timeout <s>] <name>=<host:port> [<name>=<host:port> ...]
 *
 * Exits 0 when all are ready, 1 on timeout. Uses the repo's own
 * `@grpc/grpc-js` + `@grpc/proto-loader` and the canonical
 * `proto/blok/runtime/v1/runtime.proto`.
 */
import path from "node:path";
import { fileURLToPath } from "node:url";
import grpc from "@grpc/grpc-js";
import protoLoader from "@grpc/proto-loader";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const PROTO = path.resolve(HERE, "../../../proto/blok/runtime/v1/runtime.proto");

const args = process.argv.slice(2);
let timeoutS = 60;
const targets = [];
for (let i = 0; i < args.length; i++) {
	if (args[i] === "--timeout") {
		timeoutS = Number(args[++i]);
	} else {
		const [name, addr] = args[i].split("=");
		targets.push({ name, addr });
	}
}
if (targets.length === 0) {
	console.error("usage: node health.mjs [--timeout <s>] <name>=<host:port> ...");
	process.exit(2);
}

const def = protoLoader.loadSync(PROTO, { keepCase: false, longs: String, enums: String, defaults: true });
const NodeRuntime = grpc.loadPackageDefinition(def).blok.runtime.v1.NodeRuntime;

function health(client) {
	return new Promise((resolve) => {
		client.Health({}, { deadline: Date.now() + 1000 }, (err, res) => {
			resolve(err ? { ok: false, why: err.details || err.message } : { ok: true, res });
		});
	});
}

const deadline = Date.now() + timeoutS * 1000;
let failed = false;
for (const t of targets) {
	const client = new NodeRuntime(t.addr, grpc.credentials.createInsecure());
	let last = "";
	for (;;) {
		const r = await health(client);
		if (r.ok && r.res.status === "SERVING") {
			if (!r.res.registeredNodes.includes("echo")) {
				console.error(`[health] ${t.name} (${t.addr}) is SERVING but has no "echo" node`);
				failed = true;
			} else {
				console.log(`[health] ${t.name} (${t.addr}) SERVING, sdk ${r.res.sdkVersion}`);
			}
			break;
		}
		last = r.ok ? `status ${r.res.status}` : r.why;
		if (Date.now() > deadline) {
			console.error(`[health] ${t.name} (${t.addr}) not ready after ${timeoutS}s: ${last}`);
			failed = true;
			break;
		}
		await new Promise((res) => setTimeout(res, 250));
	}
	client.close();
}
process.exit(failed ? 1 : 0);
