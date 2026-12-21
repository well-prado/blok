export default async function execute(input, ctx) {
  if (input.mode === "die") process.kill(process.pid, "SIGKILL");
  if (input.mode === "die-first" && ctx.attempt === 1) process.kill(process.pid, "SIGKILL");
  if (input.mode === "loop") for (;;) {}
  if (input.mode === "crash") {
    setTimeout(() => { throw new Error("thrown outside the handler"); }, 0);
    await new Promise((done) => setTimeout(done, 60_000));
  }
  return { pid: process.pid, attempt: ctx.attempt ?? 0 };
}
