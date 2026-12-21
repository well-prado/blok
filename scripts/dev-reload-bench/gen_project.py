#!/usr/bin/env python3
"""Writes a BLOK project with N Node.js nodes and N HTTP workflows (BLOK-39 benchmark).

Usage: gen_project.py <dir> [N] [groups]
Nodes land in nodes/v1/g<k>/n<i>/ and workflows in workflows/v1/g<k>/w<i>/ (the > 20 items layout).
"""
import json
import os
import sys

def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)

def main():
    root = sys.argv[1]
    n = int(sys.argv[2]) if len(sys.argv) > 2 else 300
    groups = int(sys.argv[3]) if len(sys.argv) > 3 else 15
    write(f"{root}/blok.json", json.dumps({
        "name": "bench", "version": "0.1.0",
        "runtimes": {"enabled": {"runtime.nodejs": {}}},
    }, indent=2) + "\n")
    for i in range(n):
        g = f"g{i % groups}"
        node_id = f"{g}/n{i}@1"
        write(f"{root}/nodes/v1/{g}/n{i}/n{i}.contract.json", json.dumps({
            "id": node_id,
            "description": f"Bench node {i}: echoes a name.",
            "input": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]},
            "output": {"type": "object", "properties": {"greeting": {"type": "string"}},
                       "required": ["greeting"], "additionalProperties": False},
            "reuse": {"checked": ["text/template@1"], "why": "benchmark fixture"},
        }, indent=2) + "\n")
        write(f"{root}/nodes/v1/{g}/n{i}/n{i}.mjs",
              f"export default async function execute(input) {{\n"
              f"  return {{ greeting: `n{i}: ${{input.name}}` }};\n}}\n")
        write(f"{root}/workflows/v1/{g}/w{i}/w{i}.json", json.dumps({
            "$schema": "../../../../.blok/project-workflow.schema.json",
            "name": f"w{i}", "version": "1.0.0",
            "trigger": {"http": {"method": "POST", "path": f"/{g}/w{i}"}},
            "steps": [{"name": "say", "node": node_id, "inputs": {"name": "${request.body.name}"}}],
        }, indent=2) + "\n")

if __name__ == "__main__":
    main()
