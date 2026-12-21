import os, signal


def execute(inp, ctx):
    mode = inp.get("mode")
    if mode == "die":
        os.kill(os.getpid(), signal.SIGKILL)
    if mode == "loop":
        while True:
            pass
    if mode == "crash":
        raise SystemExit(3)
    return {"pid": os.getpid(), "attempt": ctx.get("attempt") or 0}
