#!/usr/bin/env bun
// What `blokctl deploy init --studio` writes for each target, started for real (BLOK-455): one image
// of a small app, one Postgres, and each target's Studio run with the command, the environment, the
// port and the probe its file says. Each must refuse to start with no key, sign a person in and
// pause a workflow of the app, which runs beside it. Without --studio nothing of it is written.
//
//   BLOKCTL=target/debug/blokctl bun scripts/deploy-studio-e2e/run.ts
//
// Needs docker with compose. CA_BUNDLE: a PEM file the image build trusts, behind a proxy that
// opens TLS (it changes only the test app's Dockerfile).
import { $ } from "bun";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const BLOKCTL = resolve(process.env.BLOKCTL ?? "target/release/blokctl");
const WORK = mkdtempSync(join(tmpdir(), "blok-studio-deploy-"));
const APP = join(WORK, "shop");
const TAG = `blok-beside-${process.pid}`;
const IMAGE = `${TAG}:app`;
const PASSWORD = "postgres";
const SECRET = "a-long-random-secret-for-this-test";
const DB = `postgres://postgres:${PASSWORD}@${TAG}-pg:5432/postgres`;
const VALUES: Record<string, string> = { DATABASE_URL: DB, BLOK_JWT_SECRET: SECRET, BLOK_CONNECTIONS_JSON: "{}" };
const children: Bun.Subprocess[] = [];

type Service = { command: string[]; env: Record<string, string>; port: number; probe: string };

const blokctl = (...args: string[]) => $`${BLOKCTL} --cwd ${APP} ${args}`.quiet().text();
const read = (rel: string) => readFileSync(join(APP, rel), "utf8");
function check(ok: unknown, what: string): asserts ok {
	if (!ok) throw new Error(what);
}

async function until<T>(what: string, seconds: number, look: () => Promise<T | undefined | false>): Promise<T> {
	const end = Date.now() + seconds * 1000;
	for (;;) {
		const found = await look().catch(() => undefined);
		if (found) return found;
		if (Date.now() > end) throw new Error(`${what}: not in ${seconds} s`);
		await Bun.sleep(200);
	}
}

/** The files under the app, but for what every command touches. */
function files(dir = APP, at = ""): Map<string, string> {
	const found = new Map<string, string>();
	for (const entry of readdirSync(join(dir, at), { withFileTypes: true })) {
		const rel = join(at, entry.name);
		if (rel === ".blok/deploy.json") continue;
		if (entry.isDirectory()) for (const [k, v] of files(dir, rel)) found.set(k, v);
		else found.set(rel, readFileSync(join(dir, rel), "latin1"));
	}
	return found;
}

/** Writes the target with and without Studio; what Studio adds must be files of its own. */
async function generate(target: string, changed: string[] = []): Promise<void> {
	for (const rel of ["deploy", ".blok/managed-base/deploy", "fly.toml", "fly.studio.toml", "compose.yaml"]) rmSync(join(APP, rel), { recursive: true, force: true });
	const init = ["deploy", "init", "--target", target, "--image", IMAGE, "--domain", "shop.example.com"];
	await blokctl(...init);
	const without = files();
	for (const [rel, text] of without) {
		const generated = rel.startsWith("deploy") || /^(fly|compose|Dockerfile)/.test(rel);
		check(!generated || !/studio/i.test(text), `${target}: ${rel} speaks of Studio without --studio`);
	}
	await blokctl(...init, "--studio");
	const withIt = files();
	for (const [rel, text] of without) {
		const own = changed.some((name) => rel.endsWith(name));
		check(own || withIt.get(rel) === text, `${target}: --studio changed ${rel}`);
	}
	check(withIt.size > without.size || changed.length > 0, `${target}: --studio wrote nothing`);
}

type EnvVar = { name: string; value?: string };
const env = (list: EnvVar[]) => Object.fromEntries(list.map((v) => [v.name, v.value ?? VALUES[v.name] ?? ""]));
const documents = (rel: string) => [Bun.YAML.parse(read(rel))].flat() as any[];

const READERS: Record<string, () => Service> = {
	keda() {
		const all = documents("deploy/keda/studio/studio.yaml");
		const pod = all.find((d) => d.kind === "Deployment").spec.template.spec.containers[0];
		const scaler = all.find((d) => d.kind === "ScaledObject").spec;
		check(scaler.minReplicaCount === 0, "keda: Studio does not go to zero");
		return { command: pod.command, env: env(pod.env), port: pod.ports[0].containerPort, probe: pod.readinessProbe.httpGet.path };
	},
	cloudrun() {
		const spec = documents("deploy/cloudrun/studio.yaml")[0].spec.template;
		check(spec.metadata.annotations["autoscaling.knative.dev/minScale"] === "0", "cloudrun: not to zero");
		const box = spec.spec.containers[0];
		const port = box.ports[0].containerPort;
		// Cloud Run sets PORT itself.
		return { command: [...box.command, ...box.args], env: { ...env(box.env), PORT: `${port}` }, port, probe: box.startupProbe.httpGet.path };
	},
	fly() {
		const toml = Bun.TOML.parse(read("fly.studio.toml")) as any;
		check(toml.http_service.min_machines_running === 0, "fly: not to zero");
		const secrets = { DATABASE_URL: DB, BLOK_JWT_SECRET: SECRET };
		return { command: toml.experimental.entrypoint, env: { ...toml.env, ...secrets }, port: toml.http_service.internal_port, probe: toml.http_service.checks[0].path };
	},
	azure() {
		const { configuration, template } = JSON.parse(read("deploy/azure/studio.json")).properties;
		check(template.scale.minReplicas === 0, "azure: not to zero");
		const box = template.containers[0];
		return { command: box.command, env: env(box.env), port: configuration.ingress.targetPort, probe: box.probes[0].httpGet.path };
	},
};

const docker = (...args: string[]) => $`docker ${args}`.quiet().text();
const inPostgres = (sql: string) => docker("exec", `${TAG}-pg`, "psql", "-U", "postgres", "-Atc", sql);

/** Starts a target's Studio as its platform would, and says where it answers. */
async function start(name: string, service: Service): Promise<string> {
	const vars = { ...service.env, BLOK_APP_URL: `http://${TAG}-app:8080` };
	const flags = Object.entries(vars).flatMap(([k, v]) => (v === "" ? [] : ["-e", `${k}=${v}`]));
	const [entrypoint, ...args] = service.command;
	await docker("run", "-d", "--name", name, "--network", TAG, "-p", `127.0.0.1::${service.port}`, ...flags, "--entrypoint", entrypoint, IMAGE, ...args);
	const at = (await docker("port", name, `${service.port}`).catch(() => "")).trim().split("\n")[0];
	return `http://${at}`;
}

/** A person signs in to the Studio at `base` and pauses a workflow, which the app then refuses to run. */
async function use(base: string, key: string, app: string, headers: Record<string, string> = {}): Promise<void> {
	const page = await fetch(`${base}/__blok/studio/`, { headers });
	check(page.status === 200, `the page answers ${page.status}`);
	const signIn = await fetch(`${base}/__blok/api/v1/session`, { method: "POST", headers, body: JSON.stringify({ key }) });
	check(signIn.ok, `the sign-in answers ${signIn.status}: ${await signIn.text()}`);
	const as = { ...headers, authorization: `Bearer ${key}` };
	const pause = `${base}/__blok/api/v1/pauses/workflows/hello@1`;
	const hello = () => fetch(`${app}/hello`, { method: "POST", headers: { "content-type": "application/json" }, body: '{"name":"Ada"}' });
	const paused = await fetch(pause, { method: "PUT", headers: as, body: '{"reason":"lunch"}' });
	check(paused.ok, `the pause answers ${paused.status}: ${await paused.text()}`);
	await until("the app is paused", 10, async () => (await hello()).status === 503);
	const resumed = await fetch(pause, { method: "DELETE", headers: as });
	check(resumed.ok, `the resume answers ${resumed.status}: ${await resumed.text()}`);
	await until("the app runs again", 10, async () => (await hello()).status === 200);
	check((await fetch(`${app}/__blok/api/v1`)).status === 404, "the app has a route of Studio");
}

const answers = (url: string, headers = {}) => async () => (await fetch(url, { headers })).ok;

async function buildImage(): Promise<void> {
	await $`${BLOKCTL} init shop --runtimes runtime.bun`.cwd(WORK).quiet();
	const base = join(WORK, "base");
	mkdirSync(base);
	copyFileSync(BLOKCTL, join(base, "blokctl"));
	writeFileSync(join(base, "Dockerfile"), "FROM scratch\nCOPY blokctl /usr/local/bin/blokctl\n");
	await $`docker build -q -t ${TAG}:base ${base}`.quiet();
	await blokctl("deploy", "init", "--target", "keda", "--image", IMAGE, "--base-image", `${TAG}:base`);
	const flags: string[] = [];
	let dockerfile = read("Dockerfile");
	if (process.env.CA_BUNDLE) {
		copyFileSync(process.env.CA_BUNDLE, join(APP, "test-ca.pem"));
		const trust = "COPY test-ca.pem /test-ca.pem\nENV CURL_CA_BUNDLE=/test-ca.pem NODE_EXTRA_CA_CERTS=/test-ca.pem\n";
		dockerfile = dockerfile.replace(/^(FROM debian.*\n)/m, `$1${trust}`);
		flags.push("--network", "host", "--build-arg", "HTTPS_PROXY", "--build-arg", "HTTP_PROXY");
	}
	writeFileSync(join(WORK, "Dockerfile.test"), dockerfile);
	await $`docker build ${flags} -t ${IMAGE} -f ${join(WORK, "Dockerfile.test")} ${APP}`;
	rmSync(join(APP, "test-ca.pem"), { force: true });
}

async function startApp(): Promise<string> {
	await docker("network", "create", TAG);
	await docker("run", "-d", "--name", `${TAG}-pg`, "--network", TAG, "-e", `POSTGRES_PASSWORD=${PASSWORD}`, "postgres:17");
	await until("Postgres", 60, async () => (await inPostgres("SELECT 1")).trim() === "1");
	await docker("run", "-d", "--name", `${TAG}-app`, "--network", TAG, "-p", "127.0.0.1::8080", "-e", `DATABASE_URL=${DB}`, "-e", `BLOK_JWT_SECRET=${SECRET}`, IMAGE);
	const app = `http://${(await docker("port", `${TAG}-app`, "8080")).trim().split("\n")[0]}`;
	await until("the app", 60, answers(`${app}/ready`));
	return app;
}

const newKey = async (run: (...args: string[]) => Promise<string>) =>
	(await run("blokctl", "studio", "keys", "add", "--name", "Ana", "--can", "see,operate")).split("\n")[0].trim();

async function containers(app: string): Promise<void> {
	const services = new Map<string, Service>();
	for (const [target, reader] of Object.entries(READERS)) {
		await generate(target);
		services.set(target, reader());
	}
	const early = `${TAG}-early`;
	await start(early, services.get("keda") as Service);
	await $`timeout 30 docker wait ${early}`.quiet().nothrow();
	const why = await $`docker logs ${early}`.quiet();
	check(`${why.stdout}${why.stderr}`.includes("studio keys add"), "Studio started with no key, or did not say what to do");
	const key = await newKey((...args) => docker("exec", `${TAG}-app`, ...args));
	for (const [target, service] of services) {
		const base = await start(`${TAG}-${target}`, service);
		await until(`${target}: Studio`, 30, answers(`${base}${service.probe}`));
		await use(base, key, app);
		await docker("rm", "-f", `${TAG}-${target}`);
		console.log(`ok ${target}`);
	}
}

async function compose(): Promise<void> {
	await generate("compose", ["compose.yaml"]);
	writeFileSync(join(APP, ".env"), `POSTGRES_PASSWORD=${PASSWORD}\nBLOK_JWT_SECRET=${SECRET}\n`);
	const up = (...args: string[]) => $`docker compose -p ${TAG} ${args}`.cwd(APP).quiet().text();
	await up("up", "-d", "--no-build", "--wait", "db", "app");
	await up("up", "-d", "--no-build");
	const app = "http://127.0.0.1:8080";
	await until("compose: the app", 60, answers(`${app}/ready`));
	check(!(await up("ps", "--services")).includes("studio"), "compose started Studio unasked");
	const key = await newKey((...args) => up("exec", "-T", "app", ...args));
	await up("--profile", "studio", "up", "-d", "--no-build", "studio");
	await until("compose: Studio", 30, answers("http://127.0.0.1:4000/ready"));
	await use("http://127.0.0.1:4000", key, app);
	await up("--profile", "studio", "down", "-v");
	console.log("ok compose");
}

/** The units' own commands and the edge's file, with plain HTTP on a high port and no certificate. */
async function systemd(): Promise<void> {
	await generate("systemd");
	const command = (unit: string) => (read(`deploy/systemd/${unit}`).match(/^ExecStart=\S+ (.*)$/m) as string[])[1].split(" ");
	const run = (args: string[]) => {
		const vars = { ...process.env, BLOK_JWT_SECRET: SECRET, DATABASE_URL: `sqlite:${WORK}/shop.sqlite?mode=rwc` };
		children.push(Bun.spawn([BLOKCTL, "--cwd", APP, ...args], { env: vars, stdout: "ignore", stderr: "ignore" }));
	};
	run(command("blok-shop.service"));
	const app = "http://127.0.0.1:8080";
	await until("systemd: the app", 60, answers(`${app}/ready`));
	const db = ["--db", `sqlite:${WORK}/shop.sqlite`];
	const key = (await blokctl("studio", "keys", "add", "--name", "Ana", "--can", "see,operate", ...db)).split("\n")[0].trim();
	run(command("blok-shop-studio.service"));
	await until("systemd: Studio", 30, answers("http://127.0.0.1:4000/ready"));
	await $`${BLOKCTL} edge --config ${join(APP, "deploy/systemd/edge.json")} --check`.quiet();
	const { acme, ...edge } = JSON.parse(read("deploy/systemd/edge.json"));
	check(acme.email && acme.storage, "the edge issues no certificate");
	const plain = join(WORK, "edge.json");
	const routes = edge.routes.map((route: object) => ({ ...route, redirectHttp: false }));
	writeFileSync(plain, JSON.stringify({ ...edge, routes, listen: { http: "127.0.0.1:18080", https: "127.0.0.1:18443" } }));
	run(["edge", "--config", plain]);
	const host = { host: "studio.shop.example.com" };
	await until("systemd: the edge", 20, answers("http://127.0.0.1:18080/ready", host));
	await use("http://127.0.0.1:18080", key, app, host);
	console.log("ok systemd, with the edge");
}

let failed = false;
try {
	console.log("== the app's image");
	await buildImage();
	const lambda = await $`${BLOKCTL} --cwd ${APP} deploy init --target aws-lambda --studio`.quiet().nothrow();
	check(lambda.exitCode !== 0 && `${lambda.stderr}`.includes("blokctl studio serve"), "aws-lambda took --studio");
	const app = await startApp();
	await containers(app);
	await compose();
	await systemd();
	console.log("PASS");
} catch (error) {
	failed = true;
	const said = error instanceof $.ShellError ? `${error.stdout}${error.stderr}` : "";
	console.error(`FAIL: ${error}\n${said}`);
	const names = (await $`docker ps -a --filter name=${TAG} --format ${"{{.Names}}"}`.quiet().nothrow().text()).trim().split("\n");
	for (const name of names.filter(Boolean)) {
		const logs = await $`docker logs --tail 30 ${name}`.quiet().nothrow();
		console.error(`--- ${name}\n${logs.stdout}${logs.stderr}`);
	}
} finally {
	for (const child of children) child.kill();
	const names = (await $`docker ps -aq --filter name=${TAG}`.quiet().nothrow().text()).trim().split("\n").filter(Boolean);
	if (names.length > 0) await $`docker rm -fv ${names}`.quiet().nothrow();
	await $`docker network rm ${TAG}`.quiet().nothrow();
	await $`docker rmi -f ${IMAGE} ${TAG}:base`.quiet().nothrow();
	rmSync(WORK, { recursive: true, force: true });
}
process.exit(failed ? 1 : 0);
