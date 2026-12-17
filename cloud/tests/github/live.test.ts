// Read-only live check of detectProject on the Hybrid Pay gateway, over the GitHub API and over the
// local checkout. Runs only with BLOKCLOUD_LIVE=1; the token comes from `gh auth token` and is never printed.
import { describe, expect, test } from "bun:test";
import { homedir } from "node:os";
import { join } from "node:path";
import { type Detection, detectProject, localReader } from "../../lib/detect";
import { getRef, githubReader } from "../../lib/github/repos";

const REPO = "well-prado/HybridPay";
const LOCAL = join(homedir(), "Projects/TimeHibrido/HybridPay");
// The commit the expected counts were taken from with grep (PR #5, 2026-12-16): the local checkout's main then.
const PINNED = "71e3be95de17a9bc50becdb0f8c60981b39fd1d5";
const CONNECTIONS = [
  "api-key-pepper",
  "asaas",
  "asaas-webhook",
  "astron",
  "blocklist-key",
  "cademi",
  "jwt",
  "ledger-head",
  "mail",
  "memberkit",
  "merchant-webhook",
  "timehibrido",
];

let cached: string | undefined;
const token = async () => {
  cached ??= (await Bun.$`gh auth token`.quiet().text()).trim();
  return cached;
};
const remote = async (sha: string) => detectProject(await githubReader(REPO, sha, await token()));
const show = (label: string, value: unknown) => console.log(`${label}\n${JSON.stringify(value, null, 2)}`);

function expectGateway(d: Detection) {
  expect(d.root_dir).toBe("gateway");
  expect(d.runtimes).toEqual(["runtime.bun"]);
  expect(d.env).toEqual(["BLOK_PUBLIC_CHECKOUT_URL"]);
  expect(d.connections.map((c) => c.name)).toEqual(CONNECTIONS);
  expect(d.suggested_tier).toBe("always_on");
}

describe.skipIf(process.env.BLOKCLOUD_LIVE !== "1")("live: Hybrid Pay gateway", () => {
  test(
    "the API at the pinned commit gives the counted values",
    async () => {
      const d = await remote(PINNED);
      show(`api @ ${PINNED}`, d);
      expectGateway(d);
      expect(d.workflows).toMatchObject({ cron: 26, http: 59, queue: 46 });
      expect(d.migrations).toBe(35);
    },
    180_000,
  );

  test(
    "the local checkout and the API at the same commit agree",
    async () => {
      const sha = (await Bun.$`git -C ${LOCAL} rev-parse HEAD`.quiet().text()).trim();
      const local = await detectProject(localReader(LOCAL));
      show(`local ${LOCAL} (HEAD ${sha})`, local);
      expect(local).toEqual(await remote(sha));
    },
    180_000,
  );

  test(
    "main today",
    async () => {
      const { sha, message } = await getRef(REPO, "main", await token());
      const d = await remote(sha);
      show(`api @ main = ${sha} (${message.split("\n")[0]})`, d);
      expectGateway(d);
    },
    180_000,
  );
});
