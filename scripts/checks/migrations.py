#!/usr/bin/env python3
"""A migration that has shipped is never edited: databases that ran it would differ from new ones.

usage: migrations.py BASE_REF
migrations/FROZEN holds the number of the last migration that has shipped (0 before the first
release, when migrations may still be edited in place). Every migration up to it must be unchanged
since BASE_REF, and the numbering must have no gaps or repeats. Run from the repository root.
"""
import re
import subprocess
import sys

base = sys.argv[1]
frozen = int(open("migrations/FROZEN").read().split("#")[0].strip() or 0)
problems = []

names = sorted(subprocess.check_output(["git", "ls-files", "migrations"], text=True).split())
numbers = [int(m.group(1)) for n in names if (m := re.fullmatch(r"migrations/(\d+)_\w+\.sql", n))]
if numbers != list(range(1, len(numbers) + 1)):
    problems.append(f"migrations must be numbered 1, 2, 3 ... with no gaps or repeats; found {numbers}")

changes = subprocess.check_output(["git", "diff", "--name-status", "--no-renames", base, "--", "migrations"], text=True)
for line in changes.splitlines():
    status, name = line.split("\t")
    m = re.fullmatch(r"migrations/(\d+)_\w+\.sql", name)
    if m and int(m.group(1)) <= frozen and status != "A":
        problems.append(f"{name} has shipped (migrations/FROZEN says {frozen}) and cannot be changed; add a new migration instead")

print("\n".join(problems) if problems else f"migrations: ok (shipped up to {frozen})")
sys.exit(1 if problems else 0)
