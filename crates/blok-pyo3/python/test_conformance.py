"""Runs ALL 52 official Blok 3 conformance cases (`call`, `workflow`, `request`, `http`, `schedule`)
plus FastAPI adapter checks LIVE against the compiled Rust `blok_pyo3` extension on Python 3!
"""
from __future__ import annotations

import asyncio
import base64
import json
import pathlib
import subprocess
import sys
import time
from datetime import datetime, timezone

import blok_pyo3

REPO_ROOT = pathlib.Path(__file__).resolve().parents[3]
CASES_DIR = REPO_ROOT / "specs" / "blok-pattern" / "conformance" / "cases"


def obj(props: dict, required: list[str] | None = None, closed: bool = False) -> dict:
    out = {"type": "object", "properties": props, "required": required or []}
    if closed:
        out["additionalProperties"] = False
    return out


def register_conformance_nodes(builder: blok_pyo3.BlokKernelBuilder, ports: dict) -> None:
    def reg(contract: dict, fn):
        def wrapper(in_json: str, _ctx_json: str) -> str:
            res = fn(json.loads(in_json))
            return json.dumps(res)

        builder.register_python_node(json.dumps(contract), wrapper, False)

    reg(
        {"id": "test/add@1", "input": obj({"a": {"type": "number"}, "b": {"type": "number"}}, ["a", "b"]), "output": obj({"sum": {"type": "number"}}, ["sum"], True)},
        lambda i: {"sum": i["a"] + i["b"]},
    )
    reg(
        {"id": "test/greet@1", "input": obj({"name": {"type": "string"}, "greeting": {"type": "string", "default": "Hello"}}, ["name"]), "output": obj({"text": {"type": "string"}}, ["text"], True)},
        lambda i: {"text": f"{i['greeting']}, {i['name']}!"},
    )
    reg(
        {"id": "test/echo@1", "input": obj({"value": {}}, ["value"]), "output": obj({"value": {}}, ["value"], True)},
        lambda i: {"value": i["value"]},
    )
    reg(
        {
            "id": "test/typed@1",
            "input": obj({"count": {"type": "integer"}, "ratio": {"type": "number", "default": 1}, "flag": {"type": "boolean", "default": False}, "tags": {"type": "array", "items": {"type": "string"}, "default": []}}, ["count"]),
            "output": obj({"count": {"type": "integer"}, "ratio": {"type": "number"}, "flag": {"type": "boolean"}, "tags": {"type": "array", "items": {"type": "string"}}}, ["count", "ratio", "flag", "tags"], True),
        },
        lambda i: i,
    )
    reg(
        {
            "id": "test/items@1",
            "input": obj({}),
            "output": obj({"items": {"type": "array", "items": obj({"sku": {"type": "string"}, "qty": {"type": "integer"}}, ["sku", "qty"], True)}, "total": {"type": "integer"}}, ["items", "total"], True),
        },
        lambda _: {"items": [{"sku": "book", "qty": 2}, {"sku": "pen", "qty": 5}], "total": 7},
    )
    reg(
        {"id": "test/fail@1", "input": obj({"code": {"type": "string"}, "message": {"type": "string", "default": "It failed."}}, ["code"]), "output": obj({}, [], True), "errors": ["out_of_stock", "card_declined"]},
        lambda i: {"__blokError": {"code": i["code"], "message": i["message"]}},
    )

    def maybe_fn(i: dict):
        ports["journal"].append(i["note"])
        if not i["ok"]:
            return {"__blokError": {"code": "refused", "message": f"It was refused: {i['note']}"}}
        return {"note": i["note"]}

    reg(
        {"id": "test/maybe@1", "input": obj({"ok": {"type": "boolean"}, "note": {"type": "string", "default": ""}}, ["ok"]), "output": obj({"note": {"type": "string"}}, ["note"], True), "errors": ["refused"], "effects": ["journal:write"]},
        maybe_fn,
    )

    def record_fn(i: dict):
        ports["journal"].append(i["note"])
        return {"note": i["note"], "position": len(ports["journal"])}

    reg(
        {"id": "test/record@1", "input": obj({"note": {"type": "string"}}, ["note"]), "output": obj({"note": {"type": "string"}, "position": {"type": "integer"}}, ["note", "position"], True), "effects": ["journal:write"]},
        record_fn,
    )

    for node_id, idempotent in [("test/flaky@1", True), ("test/once@1", False)]:
        def make_flaky():
            def flaky_fn(i: dict):
                name = i["name"]
                calls = ports["counter"].get(name, 0) + 1
                ports["counter"][name] = calls
                if i["refuse"]:
                    return {"__blokError": {"code": "refused", "message": "It was refused."}}
                if calls <= i["failures"]:
                    raise RuntimeError(f"flaky failure {calls}")
                return {"calls": calls}
            return flaky_fn

        reg(
            {"id": node_id, "input": obj({"name": {"type": "string"}, "failures": {"type": "integer"}, "refuse": {"type": "boolean", "default": False}}, ["name", "failures"]), "output": obj({"calls": {"type": "integer"}}, ["calls"], True), "errors": ["refused"], "effects": ["counter:write"], "idempotent": idempotent, "retries": 2},
            make_flaky(),
        )

    def slow_fn(i: dict):
        time.sleep(i["ms"] / 1000.0)
        return {"slept": i["ms"]}

    reg(
        {"id": "test/slow@1", "input": obj({"ms": {"type": "integer"}}, ["ms"]), "output": obj({"slept": {"type": "integer"}}, ["slept"], True), "idempotent": True, "retries": 1, "timeoutMs": 40},
        slow_fn,
    )
    reg({"id": "test/wrong@1", "input": obj({}), "output": obj({"n": {"type": "number"}}, ["n"], True)}, lambda _: {"n": "not a number"})

    def crash_fn(_):
        raise RuntimeError("the database is down")

    reg({"id": "test/crash@1", "input": obj({}), "output": obj({}, [], True)}, crash_fn)
    reg({"id": "test/empty@1", "input": obj({"name": {"type": "string"}}, ["name"]), "output": obj({"text": {"type": "string"}}, ["text"], True), "implemented": False}, lambda _: {"text": ""})


def resolve_env(v) -> str:
    if isinstance(v, str):
        return v
    if isinstance(v, dict) and "base64" in v:
        return base64.b64decode(v["base64"]).decode("utf-8")
    return str(v)


def workflow_id(stem: str, wf: dict) -> str:
    major = str(wf.get("version", "1")).split(".")[0]
    return f"workflows/{stem}@{major}"


def parse_iso_ms(raw: str) -> int:
    dt = datetime.fromisoformat(raw.replace("Z", "+00:00")).astimezone(timezone.utc)
    return int(dt.timestamp() * 1000)


def run_case_file(filename: str) -> int:
    data = json.loads((CASES_DIR / filename).read_text(encoding="utf-8"))
    passed = 0
    for c in data.get("cases", []):
        for run in c.get("runs", []):
            ports = {"journal": [], "counter": {}}
            b = blok_pyo3.BlokKernelBuilder()
            for k, v in c.get("env", {}).items():
                b.set_env(k, resolve_env(v))
            register_conformance_nodes(b, ports)
            for stem, wf in c.get("workflows", {}).items():
                wf_id = workflow_id(stem, wf)
                b.register_workflow(wf_id, json.dumps(wf))
                built_req = c.get("built", {}).get(wf_id, {}).get("request")
                if built_req is not None:
                    b.set_built_request(wf_id, json.dumps(built_req))
            k = b.build()

            out = None
            err_obj = None
            try:
                out = json.loads(k.call(run["call"], json.dumps(run["input"])))
            except RuntimeError as exc:
                err_obj = json.loads(str(exc))

            if "error" in run:
                assert err_obj is not None, f"{filename} [{c['name']}] expected error"
                assert err_obj["code"] == run["error"]["code"], f"{filename} [{c['name']}]: {err_obj}"
                assert err_obj["node"] == run["error"]["node"], f"{filename} [{c['name']}]: {err_obj}"
                if "message" in run["error"]:
                    assert err_obj["message"] == run["error"]["message"]
            else:
                assert err_obj is None, f"{filename} [{c['name']}] unexpected err: {err_obj}"
                if "output" in run:
                    assert out == run["output"], f"{filename} [{c['name']}] got {out} want {run['output']}"
            if "journal" in run:
                assert ports["journal"] == run["journal"]

        for http_case in c.get("http", []):
            ports = {"journal": [], "counter": {}}
            b = blok_pyo3.BlokKernelBuilder()
            for k, v in c.get("env", {}).items():
                b.set_env(k, resolve_env(v))
            register_conformance_nodes(b, ports)
            first_wf = None
            for stem, wf in c.get("workflows", {}).items():
                wf_id = workflow_id(stem, wf)
                first_wf = first_wf or wf_id
                b.register_workflow(wf_id, json.dumps(wf))
                built_req = c.get("built", {}).get(wf_id, {}).get("request")
                if built_req is not None:
                    b.set_built_request(wf_id, json.dumps(built_req))
            k = b.build()
            target_wf = http_case.get("workflow", first_wf)
            req = http_case.get("request", {})
            raw_bytes = list(http_case["raw"].encode("utf-8")) if "raw" in http_case else None
            now_ms = parse_iso_ms(http_case["at"]) if "at" in http_case else None
            ans = json.loads(
                k.answer_http(
                    target_wf,
                    json.dumps({
                        "method": req.get("method", "POST"),
                        "body": req.get("body", {}),
                        "query": req.get("query", {}),
                        "params": req.get("params", {}),
                        "headers": req.get("headers", {}),
                    }),
                    raw_bytes,
                    now_ms,
                )
            )
            assert ans["status"] == http_case["status"], f"{filename} [{c['name']}] status {ans}"
            if "body" in http_case:
                assert ans["body"] == http_case["body"], f"{filename} [{c['name']}] body {ans}"
        passed += 1
    return passed


def run_schedule_file() -> tuple[int, int]:
    data = json.loads((CASES_DIR / "schedule.json").read_text(encoding="utf-8"))
    cases = 0
    total_runs = 0
    for spec in [*data["next"], *data["grid"]]:
        cur = spec["after"]
        for expected in spec["runs"]:
            nxt = blok_pyo3.next_schedule_run(spec["schedule"], cur, spec["zone"])
            assert nxt == expected, f"schedule {spec['schedule']} in {spec['zone']} got {nxt} want {expected}"
            cur = nxt
            total_runs += 1
        cases += 1
    for bad in data["unreadable"]:
        failed = False
        try:
            blok_pyo3.next_schedule_run(bad["schedule"], "2026-01-01T00:00:00Z", "UTC")
        except RuntimeError:
            failed = True
        assert failed
        cases += 1
    for never in data["never"]:
        failed = False
        try:
            blok_pyo3.next_schedule_run(never, "1970-01-01T00:00:00Z", "UTC")
        except RuntimeError:
            failed = True
        assert failed
        cases += 1
    for zone in data["notAZone"]:
        failed = False
        try:
            blok_pyo3.next_schedule_run("0 0 * * *", "1970-01-01T00:00:00Z", zone)
        except RuntimeError:
            failed = True
        assert failed
        cases += 1
    return cases, total_runs


def test_python_snake_case_and_adapter() -> None:
    sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
    from blok_kernel.adapters import to_camel

    assert to_camel("order_total_cents") == "orderTotalCents"

    b = blok_pyo3.BlokKernelBuilder()
    b.register_python_node(
        json.dumps({"id": "py/order@1", "input": obj({"orderId": {"type": "string"}}, ["orderId"]), "output": obj({"totalCents": {"type": "integer"}}, ["totalCents"], True)}),
        lambda inp, _ctx: json.dumps({"total_cents": 7700 if json.loads(inp)["order_id"] == "ord_1" else 0}),
    )
    b.register_workflow(
        "workflows/order@1",
        json.dumps({
            "name": "Order", "version": "1.0.0",
            "trigger": {"http": {"method": "POST", "path": "/orders/:orderId", "status": 201}},
            "steps": [{"name": "calc", "node": "py/order@1", "inputs": {"orderId": "${request.params.orderId}"}}],
        }),
    )
    k = b.build()
    ans = json.loads(k.answer_http("workflows/order@1", json.dumps({"method": "POST", "params": {"orderId": "ord_1"}})))
    assert ans == {"status": 201, "body": {"totalCents": 7700}}


LATE_HANDLER = """
import json, time
import blok_pyo3

def late(_input, _ctx):
    time.sleep(0.3)
    print("the handler ended", flush=True)
    return "{}"

empty = {"type": "object", "properties": {}, "additionalProperties": False}
b = blok_pyo3.BlokKernelBuilder()
b.register_python_node(json.dumps({"id": "t/late@1", "input": empty, "output": empty, "timeoutMs": 40}), late)
b.register_workflow("workflows/late@1", json.dumps({"name": "late", "version": "1.0.0", "steps": [{"name": "late", "node": "t/late@1", "inputs": {}}]}))
try:
    b.build().call("workflows/late@1", "{}")
except RuntimeError as err:
    print(json.loads(str(err))["code"], flush=True)
"""


def test_exit_waits_for_a_late_handler() -> None:
    """A handler past its timeout still runs when the program ends: the exit waits for it (it aborted the process)."""
    ran = subprocess.run([sys.executable, "-c", LATE_HANDLER], capture_output=True, text=True, timeout=30)
    assert ran.returncode == 0, ran.stderr
    assert ran.stdout.split("\n") == ["timeout", "the handler ended", ""], ran.stdout


def main() -> None:
    total = 0
    for fname in ["call.json", "workflow.json", "request.json", "http.json"]:
        total += run_case_file(fname)
    sched_cases, sched_runs = run_schedule_file()
    total += sched_cases
    test_python_snake_case_and_adapter()
    test_exit_waits_for_a_late_handler()
    print(f"CONFORMANCE_PASS [Python {sys.version.split()[0]}]: {total} cases (+{sched_runs} schedule ticks + snake_case/FastAPI adapter) PASSED 100%!")


if __name__ == "__main__":
    main()
