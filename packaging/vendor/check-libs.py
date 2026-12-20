# SPDX-License-Identifier: GPL-3.0-only
# Copyright 2026 SMLIGHT. Licensed under GPL-3.0 (LICENSES/GPL-3.0.txt), as the libraries it checks.
"""Whether the flash helper's libraries are complete: every module that a package names in its
top_level.txt is there, as a folder, a .py file or one compiled file. Usage: check-libs.py <folder>"""
import pathlib
import sys

lib = pathlib.Path(sys.argv[1])
have = {p.name for p in lib.iterdir()}
missing = [
    f"{meta.parent.name}: {name}"
    for meta in sorted(lib.glob("*.dist-info/top_level.txt"))
    for name in meta.read_text().split()
    if not any(h in (name, name + ".py") or (h.startswith(name + ".") and h.endswith(".so")) for h in have)
]
if missing:
    sys.exit("the flash helper's libraries miss " + ", ".join(missing))
