import { readdir, readFile, unlink } from "node:fs/promises";

const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

export default async function execute(input, ctx) {
  const folder = new URL(`../../../${input.folder}`, import.meta.url).pathname; // from the project
  const until = Date.now() + 1_000;
  while (Date.now() < until) {
    const names = (await readdir(folder)).filter((n) => n.endsWith(".json")).sort().slice(0, 10);
    if (names.length === 0) {
      await sleep(20);
      continue;
    }
    const messages = await Promise.all(
      names.map(async (id) => ({ id, value: JSON.parse(await readFile(`${folder}/${id}`, "utf8")) })),
    );
    await ctx.deliver(messages, names.at(-1));
    await sleep(100); // a kill here finds the messages stored and not acknowledged
    await Promise.all(names.map((n) => unlink(`${folder}/${n}`)));
  }
  return {};
}
