import { writeFile } from "node:fs/promises";

export default async function execute(input) {
  const chunk = Buffer.alloc(100 * 1024 * 1024, 7);
  for (let i = 0; i < input.files; i++) {
    try {
      await writeFile(`fill-${i}.bin`, chunk);
    } catch (e) {
      throw Object.assign(new Error(`after ${i} files: ${e.message}`), { code: "disk_refused" });
    }
  }
  return { written: input.files };
}
