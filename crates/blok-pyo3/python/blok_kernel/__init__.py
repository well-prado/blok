"""Blok 3 Rust kernel for Python 3 / FastAPI.

The compiled PyO3 extension ships as ``blok_kernel.blok_pyo3`` inside the wheel; local
development builds may instead expose it as a top-level ``blok_pyo3`` module.
"""
from __future__ import annotations

try:
    from .blok_pyo3 import *  # noqa: F401,F403  (wheel layout)
    from . import blok_pyo3 as _native
except ImportError:  # pragma: no cover - local dev layout
    import blok_pyo3 as _native  # type: ignore[no-redef]
    from blok_pyo3 import *  # type: ignore[no-redef]  # noqa: F401,F403

from .adapters import fastapi_adapter, to_camel  # noqa: E402,F401

__all__ = [name for name in dir(_native) if not name.startswith("_")] + [
    "fastapi_adapter",
    "to_camel",
]
