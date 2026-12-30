#!/usr/bin/env python3
"""Runs the probes of this directory against both stacks, and compares what they print and what they write.

See the comment of `api-check` in the Makefile. Everything that fails stays in <directory>/<probe>.<seed>.*,
and `<directory>/<probe>-oracle run <seed> <operations> <new.realm>` runs one again.
"""

from __future__ import annotations

import argparse
import difflib
import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

STACKS = ("oracle", "hybrid")
OPERATIONS = 1000
# A few runs are longer, so that the lists get more than one leaf.
LONG_SEEDS = 4
LONG_OPERATIONS = 10000
# The C++ libraries inside of realm-core that are not a part of the port: Intel's decimal numbers, and S2.
NOT_PORTED = re.compile(r"(bid|s1|s2)\w*\.(c|cc)\.o")


def first_difference(expected: Path, actual: Path) -> str:
    texts = [path.read_text(errors="replace").splitlines() for path in (expected, actual)]
    lines = difflib.unified_diff(*texts, "oracle", "hybrid", lineterm="", n=3)
    return "\n".join(line[:300] for line, _ in zip(lines, range(20)))


class Check:
    def __init__(self, name: str, args: argparse.Namespace):
        self.name = name
        self.dir: Path = args.directory
        self.traces: Path = args.traces
        self.no_aslr: list[str] = args.no_aslr.split()
        self.compare: str = args.compare

    def probe(self, stack: str, out: Path, *args: object) -> str | None:
        """Runs the probe with its output in `out`. Returns what went wrong."""
        # The number that means null in some arrays is an address, so without ASLR a failure happens again.
        command = [*self.no_aslr, str(self.dir / f"{self.name}-{stack}"), *map(str, args)]
        with out.open("wb") as stdout:
            done = subprocess.run(command, stdout=stdout, stderr=subprocess.PIPE, timeout=600)
        if done.returncode == 0:
            return None
        return f"{' '.join(command)}\n    exit {done.returncode}: {done.stderr.decode(errors='replace')[:500]}"

    def same_content(self, name: str, files: dict[str, Path]) -> str | None:
        """Each stack must print the same for the file of the other as the oracle does for its own."""
        expected = self.dir / f"{name}.oracle-reads-oracle.txt"
        if (error := self.probe("oracle", expected, "dump", files["oracle"])) is not None:
            return error
        for reader, writer in (("oracle", "hybrid"), ("hybrid", "oracle"), ("hybrid", "hybrid")):
            out = self.dir / f"{name}.{reader}-reads-{writer}.txt"
            if (error := self.probe(reader, out, "dump", files[writer])) is not None:
                return error
            if out.read_bytes() != expected.read_bytes():
                return f"the {reader} reads something else in {files[writer]}\n{first_difference(expected, out)}"
        for path in self.dir.glob(f"{name}.*-reads-*.txt"):
            path.unlink()
        return None

    def seed(self, seed: int) -> str | None:
        texts = {stack: self.dir / f"{self.name}.{seed}.{stack}.txt" for stack in STACKS}
        files = {stack: self.dir / f"{self.name}.{seed}.{stack}.realm" for stack in STACKS}
        operations = LONG_OPERATIONS if seed <= LONG_SEEDS else OPERATIONS
        errors = {stack: self.probe(stack, texts[stack], "run", seed, operations, files[stack]) for stack in STACKS}
        if failed := [error for error in errors.values() if error is not None]:
            return "\n  ".join(failed)
        if texts["oracle"].read_bytes() != texts["hybrid"].read_bytes():
            return first_difference(texts["oracle"], texts["hybrid"])
        compared = subprocess.run(
            [sys.executable, self.compare, "--skip-padding", files["oracle"], files["hybrid"]],
            capture_output=True,
            text=True,
        )
        if compared.returncode:
            return f"compare_realm.py: exit {compared.returncode}\n{compared.stdout}{compared.stderr}"
        if (error := self.same_content(f"{self.name}.{seed}", files)) is not None:
            return error
        for path in (*texts.values(), *files.values()):
            path.unlink()
        return None

    def trace(self, oracle: Path) -> str | None:
        name = oracle.name.removesuffix(".oracle.realm")
        return self.same_content(name, {"oracle": oracle, "hybrid": self.traces / f"{name}.hybrid.realm"})

    def linked_cxx(self) -> list[str]:
        """The parts of realm-core that the hybrid probe has in C++."""
        text = (self.dir / f"{self.name}-hybrid.map").read_text(errors="replace")
        members = set(re.findall(r"librealm(?:-[a-z-]+)?\.a\(([^)]+)\)", text))
        if not members:
            return ["(nothing at all, so the link map is not understood)"]
        return sorted(member for member in members if not NOT_PORTED.fullmatch(member))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="has the probes, and gets the output")
    parser.add_argument("traces", type=Path, help="has the files of diff-test")
    parser.add_argument("probes", nargs="+", help="names: the binaries are <name>-oracle and <name>-hybrid")
    parser.add_argument("--seeds", type=int, required=True)
    parser.add_argument("--no-aslr", default="", help="a command that runs its arguments without ASLR")
    parser.add_argument("--compare", required=True, help="compare_realm.py")
    args = parser.parse_args()
    seeds = range(1, args.seeds + 1)
    traces = sorted(args.traces.glob("*.oracle.realm"))
    print("api-check:")
    if not seeds or not traces:
        print("  FAIL there is nothing to compare")
        return 1
    checks = [Check(name, args) for name in args.probes]
    failed = 0
    with ThreadPoolExecutor(os.cpu_count()) as pool:
        for check in checks:
            if linked := check.linked_cxx():
                print(f"  FAIL {check.name}: the hybrid has C++ of realm-core: {' '.join(linked)}")
                return 1
        runs = [(f"{check.name} seed {seed}", check.seed, seed) for check in checks for seed in seeds]
        # Every probe can print the content of any file, so one is enough here.
        runs += [(f"file {path.name}", checks[0].trace, path) for path in traces]
        for (what, _, _), error in zip(runs, pool.map(lambda run: run[1](run[2]), runs)):
            if error is not None:
                failed += 1
                print(f"  FAIL {what}\n  {error}")
    if failed:
        print(f"  {failed} of {len(runs)} failed")
        return 1
    for check in checks:
        print(f"  ok   {check.name}: {len(seeds)} random runs are the same, and each stack reads the files of the other")
    print(f"  ok   each stack reads the {len(traces)} files that the other wrote for the traces")
    return 0


if __name__ == "__main__":
    sys.exit(main())
