"""Thin Python adapters (`BlokModel` + FastAPI route adapter) over the Rust `blok_pyo3` kernel."""
from __future__ import annotations

import json
from typing import Any, Callable


def to_camel(field: str) -> str:
    parts = field.split("_")
    return parts[0] + "".join(p.capitalize() for p in parts[1:])


def fastapi_adapter(kernel: Any, workflow_id: str) -> Callable[..., Any]:
    """Wraps a Rust Blok HTTP workflow into a FastAPI/Starlette route handler (~20 LOC)."""

    async def handler(request: Any) -> Any:
        from fastapi.responses import JSONResponse

        raw = await request.body()
        body = json.loads(raw.decode("utf-8")) if raw else {}
        payload = {
            "method": request.method,
            "body": body,
            "query": dict(request.query_params),
            "params": dict(request.path_params),
            "headers": {k.lower(): v for k, v in request.headers.items()},
        }
        ans = json.loads(kernel.answer_http(workflow_id, json.dumps(payload), list(raw)))
        return JSONResponse(status_code=ans["status"], content=ans["body"])

    return handler
