/** Process and machine facts for the bench report (blok-rs `src/sysinfo.rs`). */

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";

/**
 * Current resident set size of this process in MiB. `process.memoryUsage().rss`
 * is libuv's `uv_resident_set_memory`, which reads mach `task_info`
 * `resident_size` on macOS: the same counter blok-rs reads.
 */
export function rssMb(): number {
	return process.memoryUsage().rss / (1024 * 1024);
}

/** e.g. "Apple M4, 10 cores, 24 GB". */
export function machine(): string {
	const cpus = os.cpus();
	const cpu = cpus[0]?.model ?? os.arch();
	return `${cpu}, ${cpus.length} cores, ${Math.floor(os.totalmem() / 2 ** 30)} GB`;
}

/** RFC 3339 UTC timestamp, second precision. */
export function utcNow(): string {
	return new Date().toISOString().replace(/\.\d{3}Z$/, "Z");
}

/** `git -C <repo> <args>`, trimmed; "" when git fails. */
export function git(repo: string, ...args: string[]): string {
	try {
		return execFileSync("git", ["-C", repo, ...args], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
	} catch {
		return "";
	}
}

/** The installed version of a package, found by walking up from its resolved entry point. */
export function packageVersion(name: string, from: string): string {
	try {
		let dir = path.dirname(createRequire(from).resolve(name));
		for (;;) {
			const file = path.join(dir, "package.json");
			try {
				const pkg = JSON.parse(readFileSync(file, "utf8"));
				if (pkg.name === name) return String(pkg.version);
			} catch {
				// no package.json here; keep walking up
			}
			const parent = path.dirname(dir);
			if (parent === dir) return "?";
			dir = parent;
		}
	} catch {
		return "?";
	}
}
