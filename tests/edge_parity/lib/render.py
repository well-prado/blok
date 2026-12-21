"""Render a ${VAR} template from the environment: render.py <template> <out>.

An unset variable is an error, so a template and its adapter cannot drift apart silently.
"""

import os
import string
import sys

src, out = sys.argv[1], sys.argv[2]
with open(src, encoding="utf-8") as f:
    text = f.read()
try:
    rendered = string.Template(text).substitute(os.environ)
except KeyError as exc:
    sys.exit(f"render.py: {src} needs ${{{exc.args[0]}}}, which is not set")
with open(out, "w", encoding="utf-8") as f:
    f.write(rendered)
