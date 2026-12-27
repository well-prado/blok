// The libraries in Studio's built screens, each with its license and its notice, as their licenses
// ask of whoever ships them: `blokctl` carries the screens in its binary (BLOK-524). They come from
// `bun.lock`: what `package.json` depends on, and what that brings. A license that is not
// accepted fails the build, as cargo-deny does for the Rust crates.
//
//   bun scripts/licenses.ts <file to write>
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

interface Locked {
	dependencies?: Record<string, string>;
	peerDependencies?: Record<string, string>;
	optionalPeers?: string[];
}
interface Lock {
	workspaces: Record<string, { dependencies?: Record<string, string> }>;
	packages: Record<string, [id: string, registry: string, info?: Locked]>;
}

// What the screens may use besides the licenses of `deny.toml`: 0BSD and the Unlicense ask for
// nothing, like its CC0-1.0; OFL-1.1 is for fonts, free to ship with a program with their notice.
const ALSO = ["0BSD", "Unlicense", "OFL-1.1"];
const NOTICE = /^(licen[cs]e|notice|copying|copyright|ofl)/i;

/** `react/scheduler` is `react`'s own copy of `scheduler`: the names, each scope with its package. */
export function names(key: string): string[] {
	return key.match(/@[^/]+\/[^/]+|[^/]+/g) ?? [];
}

/** The lock's keys of every package the app ships, by name. */
export function shipped(lock: Lock): string[] {
	const found = new Set<string>();
	const add = (name: string, from: string[]): void => {
		// A package's own copy first, then the one of whoever holds it, then the one at the top.
		for (let depth = from.length; depth >= 0; depth--) {
			const key = [...from.slice(0, depth), name].join("/");
			const locked = lock.packages[key];
			if (!locked) continue;
			if (found.has(key)) return;
			found.add(key);
			const info = locked[2] ?? {};
			const peers = Object.keys(info.peerDependencies ?? {}).filter((peer) => !info.optionalPeers?.includes(peer));
			for (const next of [...Object.keys(info.dependencies ?? {}), ...peers]) add(next, names(key));
			return;
		}
		throw new Error(`bun.lock has no ${name}${from.length ? `, which ${from.join("/")} needs` : ""}`);
	};
	for (const name of Object.keys(lock.workspaces[""]?.dependencies ?? {})) add(name, []);
	return [...found].sort();
}

/** Whether an SPDX expression can be met with the accepted licenses alone. */
export function accepts(expression: string, accepted: string[]): boolean {
	const either = expression.replace(/[()]/g, " ").split(/\sOR\s/);
	return either.some((all) => all.split(/\sAND\s/).every((one) => accepted.includes(one.trim())));
}

/** The licenses of `deny.toml`. */
export function acceptedIn(deny: string): string[] {
	const { licenses } = Bun.TOML.parse(deny) as { licenses: { allow: string[] } };
	return licenses.allow;
}

interface Library {
	id: string;
	license: string;
	home: string;
	notice: string;
}

function library(studio: string, lock: Lock, key: string): Library {
	const folder = join(studio, ...names(key).flatMap((name) => ["node_modules", name]));
	const about = JSON.parse(readFileSync(join(folder, "package.json"), "utf8"));
	const id = lock.packages[key]?.[0] ?? key;
	if (id !== `${about.name}@${about.version}`) {
		throw new Error(`${folder} holds ${about.name}@${about.version}, not ${id}: run \`bun install --frozen-lockfile\``);
	}
	const files = readdirSync(folder)
		.filter((file) => NOTICE.test(file))
		.sort();
	const texts = files.map((file) => readFileSync(join(folder, file), "utf8").trim());
	const by = typeof about.author === "string" ? about.author : about.author?.name;
	const license = typeof about.license === "string" ? about.license : (about.license?.type ?? "none named");
	const repository = typeof about.repository === "string" ? about.repository : about.repository?.url;
	return {
		id,
		license,
		home: about.homepage ?? repository ?? `https://www.npmjs.com/package/${about.name}`,
		notice: texts.join("\n\n") || `The package has no license file.${by ? ` Its author: ${by}.` : ""}`,
	};
}

function text(libraries: Library[]): string {
	const rule = "=".repeat(80);
	const list = libraries.map((l) => `- ${l.id}: ${l.license}`);
	const each = libraries.map((l) => `${rule}\n${l.id}\nLicense: ${l.license}\n${l.home}\n\n${l.notice}\n`);
	return `Studio, the screens of BLOK, is built with these libraries.\n\n${list.join("\n")}\n\n${each.join("\n")}`;
}

if (import.meta.main) {
	const studio = join(import.meta.dir, "..");
	const [out] = process.argv.slice(2);
	if (!out) throw new Error("Usage: bun scripts/licenses.ts <file to write>");
	const lock = Bun.JSONC.parse(readFileSync(join(studio, "bun.lock"), "utf8")) as Lock;
	const accepted = [...acceptedIn(readFileSync(join(studio, "../../deny.toml"), "utf8")), ...ALSO];
	const libraries = shipped(lock).map((key) => library(studio, lock, key));
	const refused = libraries.filter((l) => !accepts(l.license, accepted));
	if (refused.length) {
		console.error("Studio would ship libraries under licenses we do not accept (deny.toml, scripts/licenses.ts):");
		for (const l of refused) console.error(`  ${l.id}: ${l.license} (${l.home})`);
		process.exit(1);
	}
	mkdirSync(dirname(out), { recursive: true });
	writeFileSync(out, text(libraries));
	console.log(`${out}: ${libraries.length} libraries`);
}
