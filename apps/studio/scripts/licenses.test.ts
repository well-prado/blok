import { expect, test } from "bun:test";
import { accepts, names, shipped } from "./licenses.ts";

const lock = {
	workspaces: { "": { dependencies: { a: "^1" }, devDependencies: { tool: "^1" } } },
	packages: {
		a: ["a@1.0.0", "", { dependencies: { "@s/b": "^2", c: "^1" }, peerDependencies: { d: "*", types: "*" }, optionalPeers: ["types"] }],
		"a/c": ["c@1.0.0", "", { dependencies: { e: "^1" } }],
		"@s/b": ["@s/b@2.0.0", "", { dependencies: { c: "^3" } }],
		c: ["c@3.0.0", ""],
		d: ["d@1.0.0", ""],
		e: ["e@1.0.0", ""],
		types: ["types@1.0.0", ""],
		tool: ["tool@1.0.0", "", {}],
	} as Record<string, [string, string]>,
};

test("what ships is what the app needs, each version of a package once", () => {
	expect(shipped(lock)).toEqual(["@s/b", "a", "a/c", "c", "d", "e"]);
});

test("a dependency the lock does not have is an error, not a hole in the list", () => {
	expect(() => shipped({ ...lock, packages: { a: lock.packages.a! } })).toThrow("bun.lock has no @s/b, which a needs");
});

test("a nested copy is in its holder's folder", () => {
	expect(names("@s/b/@t/c/d")).toEqual(["@s/b", "@t/c", "d"]);
});

test("one accepted choice is enough, and all of a pair", () => {
	const accepted = ["MIT", "ISC"];
	expect(accepts("MIT", accepted)).toBe(true);
	expect(accepts("(GPL-3.0 OR MIT)", accepted)).toBe(true);
	expect(accepts("MIT AND ISC", accepted)).toBe(true);
	expect(accepts("MIT AND GPL-3.0", accepted)).toBe(false);
	expect(accepts("none named", accepted)).toBe(false);
});
