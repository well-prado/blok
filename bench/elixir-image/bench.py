#!/usr/bin/env python3
"""BLOK-41: the Elixir worker inside a deploy image, with and without its BEAM flags.

Runs an image that scripts/deploy-image-e2e/run.sh built and kept (KEEP=1) against Postgres,
limited to --cpus CPUs, once per variant and round, and prints one JSON line per run:

  idle      CPU (ms/s) of the container and of each process name over --idle seconds,
            after every route was called and the Elixir pool was warmed; PSS and threads
  elixir    ab -k -c 16 -n 6000 (--requests) on POST /elixir: requests/s, p50/p99 ms, CPU
            used by the BEAM processes and by the container for those requests
  mixed     /elixir, /nodejs and /python3 (or the --mixed routes) loaded at once for
            --mixed-secs seconds, 16 clients each: requests/s of each route
  after     idle CPU again, right after the loads

Variants set the app's environment. The BEAM reads ERL_ZFLAGS after the worker's own --erl
flags, so a later flag wins (erlang:system_info(emu_args) lists both, in that order):
  tuned     nothing: the flags blokctl passes (+sbwt none +sbwtdcpu none +sbwtdio none)
  default   the BEAM's defaults back (+sbwt medium +sbwtdcpu short +sbwtdio short)
  s1        tuned plus one scheduler of each kind (+S 1:1 +SDcpu 1:1 +SDio 1)
  pool1     tuned, BLOK_WORKER_POOL_SIZE=1: one process per language (every pool, not only
            Elixir's), to see what a second BEAM costs and buys

Needs docker, ab (apache2-utils) and root, for the cgroup and /proc of the container's processes:
  sudo bench/elixir-image/bench.py --image <image> [--variants tuned,default]
       [--rounds 3] [--cpus 2] [--idle 30] [--mixed nodejs,python3]
"""
import argparse
import json
import os
import re
import subprocess
import sys
import threading
import time

VARIANTS = {
    "tuned": {},
    "default": {"ERL_ZFLAGS": "+sbwt medium +sbwtdcpu short +sbwtdio short"},
    "s1": {"ERL_ZFLAGS": "+S 1:1 +SDcpu 1:1 +SDio 1"},
    "pool1": {"BLOK_WORKER_POOL_SIZE": "1"},
}
TICK = os.sysconf("SC_CLK_TCK")


def sh(*cmd, check=True):
    return subprocess.run(cmd, check=check, capture_output=True, text=True).stdout.strip()


def cgroup_dir(container):
    """The container's cgroup: one v2 folder, or the v1 cpuacct and memory folders."""
    pid = sh("docker", "inspect", "-f", "{{.State.Pid}}", container)
    paths = dict(
        line.split(":", 2)[1:] for line in open(f"/proc/{pid}/cgroup").read().splitlines()
    )
    v2 = "/sys/fs/cgroup" + paths.get("", "/")
    if os.path.exists(f"{v2}/cpu.stat"):
        return {"cpu": v2, "mem": v2, "v2": True}
    cpu = next(v for k, v in paths.items() if "cpuacct" in k.split(","))
    return {"cpu": f"/sys/fs/cgroup/cpuacct{cpu}", "mem": f"/sys/fs/cgroup/memory{paths['memory']}",
            "v2": False}


def snapshot(cg):
    """Container CPU (usec), memory, and per process name: CPU (ms), PSS (MiB), threads."""
    if cg["v2"]:
        usage = int(re.search(r"usage_usec (\d+)", open(f"{cg['cpu']}/cpu.stat").read()).group(1))
        mem = int(open(f"{cg['mem']}/memory.current").read())
    else:
        usage = int(open(f"{cg['cpu']}/cpuacct.usage").read()) // 1000
        mem = int(open(f"{cg['mem']}/memory.usage_in_bytes").read())
    procs, cpu = {}, {}
    for pid in open(f"{cg['cpu']}/cgroup.procs").read().split():
        try:
            stat = open(f"/proc/{pid}/stat").read()
            status = open(f"/proc/{pid}/status").read()
        except OSError:
            continue
        comm = stat[stat.index("(") + 1 : stat.rindex(")")]
        fields = stat[stat.rindex(")") + 2 :].split()
        try:
            rollup = open(f"/proc/{pid}/smaps_rollup").read()
            pss = int(re.search(r"Pss:\s+(\d+)", rollup).group(1))
        except (OSError, AttributeError):
            pss = 0
        threads = int(re.search(r"Threads:\s+(\d+)", status).group(1))
        cpu[pid] = (comm, (int(fields[11]) + int(fields[12])) * 1000 / TICK)
        p = procs.setdefault(comm, {"n": 0, "pss_mib": 0.0, "threads": 0})
        p["n"] += 1
        p["pss_mib"] += pss / 1024
        p["threads"] += threads
    return {"usec": usage, "mem_mib": mem / 2**20, "procs": procs, "cpu": cpu}


def cpu_delta(a, b, secs=None):
    """CPU used between two snapshots, by process name (processes alive at both, or started
    between them): ms in all, or ms per second with secs."""
    scale = 1 / secs if secs else 1
    out = {"container": round((b["usec"] - a["usec"]) / 1000 * scale, 1)}
    for pid, (comm, ms) in b["cpu"].items():
        before = a["cpu"].get(pid, (comm, 0.0))[1]
        out[comm] = round(out.get(comm, 0.0) + (ms - before) * scale, 1)
    return out


def idle(cg, secs):
    a = snapshot(cg)
    time.sleep(secs)
    b = snapshot(cg)
    return {
        "cpu_ms_per_s": cpu_delta(a, b, secs),
        "mem_mib": round(b["mem_mib"], 1),
        "procs": {
            comm: {k: round(v, 1) for k, v in p.items()}
            for comm, p in b["procs"].items()
        },
    }


def ab(url, *flags):
    body = "/tmp/elixir-image-bench-body.json"
    open(body, "w").write("{}")
    out = sh("ab", "-k", "-q", *flags, "-p", body, "-T", "application/json", url, check=False)
    num = lambda pat: float(m.group(1)) if (m := re.search(pat, out)) else None
    return {
        "rps": num(r"Requests per second:\s+([\d.]+)"),
        "p50_ms": num(r"\n\s+50%\s+(\d+)"),
        "p99_ms": num(r"\n\s+99%\s+(\d+)"),
        "mean_ms": num(r"Time per request:\s+([\d.]+) \[ms\] \(mean\)"),
        "failed": num(r"Failed requests:\s+(\d+)"),
        "non2xx": num(r"Non-2xx responses:\s+(\d+)") or 0,
    }


def mixed(base, routes, secs):
    results = {}

    def run(route):
        results[route] = ab(f"{base}/{route}", "-c", "16", "-t", str(secs), "-n", "10000000")["rps"]

    threads = [threading.Thread(target=run, args=(r,)) for r in routes]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    return results


def start(args, variant, net, n):
    name = f"elixir-bench-app-{n}"
    sh("docker", "rm", "-fv", name, check=False)
    env = [arg for k, v in VARIANTS[variant].items() for arg in ("-e", f"{k}={v}")]
    sh(
        "docker", "run", "-d", "--name", name, "--network", net, f"--cpus={args.cpus}",
        "-p", "127.0.0.1::8080", *env,
        "-e", "DATABASE_URL=postgres://postgres:e2e@elixir-bench-pg:5432/app",
        "-e", "BLOK_JWT_SECRET=elixir-image-bench-secret-0123456789abcdef",
        args.image,
    )
    port = sh("docker", "port", name, "8080/tcp").splitlines()[0].rsplit(":", 1)[1]
    base = f"http://127.0.0.1:{port}"
    for _ in range(180):
        if subprocess.run(["curl", "-fs", f"{base}/ready"], capture_output=True).returncode == 0:
            return name, base
        time.sleep(1)
    sys.exit(f"{name} never became ready:\n" + sh("docker", "logs", name, check=False))


def one_run(args, variant, net, n):
    name, base = start(args, variant, net, n)
    try:
        cg = cgroup_dir(name)
        for route in args.routes:
            code = sh("curl", "-s", "-o", "/dev/null", "-w", "%{http_code}", "-X", "POST",
                      "-H", "content-type: application/json", "-d", "{}", f"{base}/{route}")
            if code != "200":
                sys.exit(f"/{route} answered {code}")
        ab(f"{base}/elixir", "-c", "16", "-n", "2000")  # boot the whole Elixir pool
        time.sleep(5)
        row = {"image": args.image, "variant": variant, "round": n, "requests": args.requests,
               "idle": idle(cg, args.idle)}
        a = snapshot(cg)
        row["elixir"] = ab(f"{base}/elixir", "-c", "16", "-n", str(args.requests))
        b = snapshot(cg)
        row["elixir"]["cpu_ms"] = cpu_delta(a, b)
        row["mixed"] = mixed(base, ["elixir", *args.mixed], args.mixed_secs)
        row["after"] = idle(cg, args.idle)
        return row
    finally:
        sh("docker", "rm", "-fv", name, check=False)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--image", required=True)
    p.add_argument("--variants", default="tuned,default")
    p.add_argument("--rounds", type=int, default=3)
    p.add_argument("--cpus", default="2")
    p.add_argument("--requests", type=int, default=6000)
    p.add_argument("--idle", type=int, default=30)
    p.add_argument("--mixed", default="nodejs,python3")
    p.add_argument("--mixed-secs", type=int, default=15)
    p.add_argument("--routes", default="", help="routes to call once (default: elixir + mixed)")
    args = p.parse_args()
    args.mixed = [r for r in args.mixed.split(",") if r]
    args.routes = [r for r in args.routes.split(",") if r] or ["elixir", *args.mixed]
    net = "elixir-bench-net"
    sh("docker", "network", "create", net, check=False)
    sh("docker", "rm", "-fv", "elixir-bench-pg", check=False)
    sh("docker", "run", "-d", "--name", "elixir-bench-pg", "--network", net,
       "--tmpfs", "/var/lib/postgresql/data",
       "-e", "POSTGRES_PASSWORD=e2e", "-e", "POSTGRES_DB=app", "postgres:16-alpine")
    while subprocess.run(["docker", "exec", "elixir-bench-pg", "pg_isready", "-U", "postgres",
                          "-d", "app"], capture_output=True).returncode != 0:
        time.sleep(1)
    try:
        for n in range(1, args.rounds + 1):
            for variant in args.variants.split(","):
                print(json.dumps(one_run(args, variant, net, n)), flush=True)
    finally:
        sh("docker", "rm", "-fv", "elixir-bench-pg", check=False)
        sh("docker", "network", "rm", net, check=False)


if __name__ == "__main__":
    main()
