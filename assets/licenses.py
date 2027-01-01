"""Writes the licenses of the libraries inside the program.

licenses.py <target> <file>, for example:
licenses.py x86_64-unknown-linux-gnu THIRD-PARTY-LICENSES.txt
"""

import json
import re
import subprocess
import sys
from pathlib import Path

target, output = sys.argv[1:]
command = ["cargo", "metadata", "--locked", "--format-version=1", f"--filter-platform={target}"]
metadata = json.loads(subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout)
packages = {package["id"]: package for package in metadata["packages"]}
nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}

# Only the libraries in the program, not the tools that build or test it.
used, pending = set(), [metadata["resolve"]["root"]]
while pending:
    package = pending.pop()
    if package not in used:
        used.add(package)
        for dependency in nodes[package]["deps"]:
            if any(kind["kind"] is None for kind in dependency["dep_kinds"]):
                pending.append(dependency["pkg"])
used.remove(metadata["resolve"]["root"])

# Many libraries have the same text: write it once, with all their names.
texts = {}
summary = []
for package in sorted((packages[id] for id in used), key=lambda p: (p["name"], p["version"])):
    name = f"{package['name']} {package['version']}"
    link = package["repository"] or f"https://crates.io/crates/{package['name']}"
    summary.append(f"{name}: {package['license'] or 'see its text below'} ({link})")
    for file in sorted(Path(package["manifest_path"]).parent.iterdir()):
        if file.is_file() and re.match(r"(licen[cs]e|copying|notice|copyright|unlicense)", file.name, re.I):
            text = file.read_text("utf-8", "replace").replace("\r\n", "\n").strip()
            texts.setdefault(text, []).append(name)

with open(output, "w", encoding="utf-8", newline="\n") as out:
    out.write("Evertpad uses these libraries:\n\n" + "\n".join(summary) + "\n")
    for text, names in texts.items():
        out.write(f"\n{'=' * 80}\n{', '.join(names)}\n{'-' * 80}\n{text}\n")
print(f"{len(summary)} libraries, {len(texts)} texts")
