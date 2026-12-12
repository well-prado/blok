"""Benchmark node for the cross-core benchmark (benchmarks/cores/SPEC.md).

`echo`: input {value} -> output {value}. Discovered at boot by the SDK's own
`bin/serve.py` through BLOK_NODES_DIR, the same way `blokctl dev` loads a
project's `runtimes/python3/nodes/<name>/node.py`.
"""

from __future__ import annotations

from pydantic import BaseModel

from blok import node
from blok.types.context import Context


class EchoIO(BaseModel):
    value: str


@node("echo", "Returns its input unchanged (benchmark node)")
def echo(ctx: Context, input: EchoIO) -> EchoIO:
    return EchoIO(value=input.value)
