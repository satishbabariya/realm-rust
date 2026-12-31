#!/usr/bin/env python3
"""Compares how long both stacks take for common operations, with `speed_probe`.

The stacks take turns, and the best time of each operation counts. This is no gate: the times depend on the machine.
"""

import argparse
import subprocess
import sys
import tempfile
from pathlib import Path

STACKS = ("oracle", "hybrid")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dir", type=Path, help="where the probes are")
    parser.add_argument("--objects", type=int, default=100_000)
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()

    best: dict[str, dict[str, float]] = {stack: {} for stack in STACKS}
    sums = set()
    with tempfile.TemporaryDirectory() as scratch:
        for _ in range(args.rounds):
            for stack in STACKS:
                command = [args.dir / f"speed-{stack}", Path(scratch) / f"{stack}.realm", str(args.objects)]
                run = subprocess.run(command, capture_output=True, text=True)
                if run.returncode:
                    print(f"  FAIL {stack}: exit {run.returncode}\n{run.stderr}")
                    return 1
                sums.add(run.stderr)
                for line in run.stdout.splitlines():
                    name, time = line.rsplit(None, 1)
                    best[stack][name] = min(float(time), best[stack].get(name, float("inf")))
    if len(sums) != 1:
        print(f"  FAIL the stacks have different results: {sums}")
        return 1
    print(f"  {'milliseconds, ' + format(args.objects, ',') + ' objects':34} {'C++':>10} {'Rust':>10}  Rust / C++")
    for name, cpp in best["oracle"].items():
        rust = best["hybrid"][name]
        print(f"  {name:34} {cpp:10.3f} {rust:10.3f} {rust / cpp:10.2f}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
