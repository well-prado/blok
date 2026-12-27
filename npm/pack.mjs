// Writes the npm packages of a release: `blokctl` and one package for each platform's binary.
//
//   node npm/pack.mjs --version 3.0.0-beta.43 --binaries <folder> --out <folder> [--only linux-x64]
//
// <folder> holds the files of the GitHub release: each binary is checked against its .sha256 first.
// The packages come out in the order they must be published: the platforms before `blokctl`.
import { createHash } from "node:crypto";
import { chmodSync, copyFileSync, cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const PLATFORMS = {
  "darwin-arm64": "aarch64-apple-darwin",
  "darwin-x64": "x86_64-apple-darwin",
  "linux-arm64": "aarch64-unknown-linux-gnu",
  "linux-x64": "x86_64-unknown-linux-gnu",
  "win32-x64": "x86_64-pc-windows-msvc",
};

const here = dirname(fileURLToPath(import.meta.url));
const { values } = parseArgs({
  options: {
    version: { type: "string" },
    binaries: { type: "string" },
    out: { type: "string" },
    only: { type: "string", multiple: true },
  },
});
const { version, binaries, out } = values;
if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$/.test(version ?? "") || !binaries || !out) {
  throw new Error("usage: node npm/pack.mjs --version <x.y.z> --binaries <folder> --out <folder> [--only <platform>]");
}

const shared = {
  version,
  license: "Apache-2.0",
  homepage: "https://github.com/well-prado/blok",
  repository: { type: "git", url: "git+https://github.com/well-prado/blok.git" },
};

function write(folder, manifest) {
  mkdirSync(join(folder, "bin"), { recursive: true });
  copyFileSync(join(here, "../LICENSE"), join(folder, "LICENSE"));
  writeFileSync(join(folder, "package.json"), `${JSON.stringify(manifest, null, 2)}\n`);
}

function platform(name, target) {
  const [os, cpu] = name.split("-");
  const windows = os === "win32";
  const source = join(binaries, `blokctl-${target}${windows ? ".exe" : ""}`);
  const [expected] = readFileSync(join(binaries, `blokctl-${target}.sha256`), "utf8").split(/\s/);
  const found = createHash("sha256").update(readFileSync(source)).digest("hex");
  if (found !== expected) throw new Error(`${source} is not the released one: its SHA-256 is ${found}, not ${expected}`);
  const folder = join(out, `blokctl-${name}`);
  write(folder, {
    name: `@blokjs/blokctl-${name}`,
    description: `The blokctl binary for ${name}. Install blokctl instead.`,
    ...shared,
    os: [os],
    cpu: [cpu],
    ...(os === "linux" ? { libc: ["glibc"] } : {}),
    preferUnplugged: true,
    files: ["bin"],
  });
  const binary = join(folder, "bin", windows ? "blokctl.exe" : "blokctl");
  copyFileSync(source, binary);
  chmodSync(binary, 0o755);
  console.log(folder);
}

rmSync(out, { recursive: true, force: true });
for (const [name, target] of Object.entries(PLATFORMS)) {
  if (!values.only || values.only.includes(name)) platform(name, target);
}
const main = join(out, "blokctl");
write(main, {
  name: "blokctl",
  description: "BLOK 3: build, run and watch workflows. `npx blokctl@next studio` opens the Studio of your project.",
  ...shared,
  keywords: ["blok", "workflow", "automation", "backend", "studio", "cli"],
  bin: { blokctl: "bin/blokctl.js" },
  engines: { node: ">=18" },
  files: ["bin"],
  optionalDependencies: Object.fromEntries(Object.keys(PLATFORMS).map((name) => [`@blokjs/blokctl-${name}`, version])),
});
cpSync(join(here, "blokctl"), main, { recursive: true });
console.log(main);
