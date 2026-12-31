#!/usr/bin/env python3
"""Runs the probes of this directory: crashes at each step of a commit, and many processes that use one file.

See the comment of `crash-check` in the Makefile. What fails stays in <directory>/crash/<name of the run>.
"""

from __future__ import annotations

import argparse
import errno
import mmap
import os
import random
import re
import shutil
import signal
import struct
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "harness"))
import realm_tree  # noqa: E402

STACKS = ("oracle", "hybrid")
# The exit code of a worker that found out that another one ended in the middle of a commit.
SESSION_IS_OVER = 77


class Failed(Exception):
    pass


def tree_check(path: Path) -> None:
    try:
        realm_tree.Tree(path.read_bytes())
    except realm_tree.BadFile as exc:
        raise Failed(f"{path}: {exc}") from exc


def run(command: list, timeout: float = 120) -> subprocess.CompletedProcess:
    """Runs a probe. If it takes too long, this ends it and its children."""
    child = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
    try:
        output, errors = child.communicate(timeout=timeout)
    except subprocess.TimeoutExpired as exc:
        os.killpg(child.pid, signal.SIGKILL)
        child.communicate()
        raise Failed(f"{' '.join(map(str, command))}\n    does not end") from exc
    return subprocess.CompletedProcess(command, child.returncode, output, errors)


def text(data: bytes) -> str:
    return data.decode(errors="replace")


def error_of(call: str, name: str) -> str:
    """How `powercut_probe` prints the error of a commit in which this call to the system gave the error with this name."""
    number = getattr(errno, name)
    cause = os.strerror(number)
    if call == "msync":
        return f'error 1000/4 "msync() failed: {cause}"'
    if call == "fsync":
        return f'error 1999/36 "fsync() failed: {cause} ({number})"'
    function = {"pwrite": "write", "fallocate": "posix_fallocate"}.get(call, call)
    if name in ("ENOSPC", "EDQUOT"):
        return f'error 1004/4 "{function}() failed: {cause}"'
    return f'error 1999/36 "{function}() failed: {cause}: {cause} ({number})"'


def only_fails_better(oracle: bytes, hybrid: bytes) -> bool:
    """Whether the stacks differ only in the two ways that are meant to differ after a call to the system has failed.

    - C++ ends the process, and the port does not. If the commit gives an error, it must be that of the call. The one call that a
      commit may ignore is an `msync`: the one of the destructor in C++, when everything is on the disk already.
    - C++ says that an encrypted commit is on the disk although its `fsync` failed, and the port gives that error.

    `powercut_probe` checks in both stacks that the file has the old content or the new one.
    """
    old, new = ([part.split("\n") for part in text(output).split("\nfailure ")] for output in (oracle, hybrid))
    if len(old) != len(new):
        return False
    for ours, theirs in zip(new, old):
        if ours == theirs:
            continue
        if ours[0] != theirs[0] or len(ours) < 2 or len(theirs) != 2 + (theirs[-1] == ""):
            return False
        (call, was), end = (ours[1], theirs[1]), [line for line in ours if line][-1]
        if not re.search(r" close 1 has the (old|new) content$", end) or "signal" in "".join(ours):
            return False
        given = re.search(r"gives (\w+):", ours[0])
        failing = re.match(r"(  the call fails now:.* (\w+)( \d+\+\d+)? FAILS) ", call)
        if not given or not failing:
            return False
        has_error = call == f"{failing[1]} commit 0 {error_of(failing[2], given[1])} writable 1 rollback 1"
        if re.fullmatch(r"  the call fails now: signal 6 has the (old|new) content", was):
            is_done = failing[2] == "msync" and call == f"{failing[1]} commit 1 close 1 has the new content"
            if not has_error and not is_done:
                return False
        # The calls until the one that fails are the same.
        elif failing[2] != "fsync" or not has_error or was != f"{failing[1]} commit 1 close 1 has the new content":
            return False
    return True


def test_only_fails_better() -> None:
    """It must not accept anything else."""
    start = "failure 0: call 2 gives EIO:\n  the call fails now: pwrite 0+64"
    done = " commit 1 close 1 has the new content"
    after = " writable 1 rollback 1\n  after it, commit 1: close 1 has the new content"
    ended = "failure 0: call 2 gives EIO:\n  the call fails now: signal 6 has the old content"

    def accepts(oracle: str, hybrid: str) -> bool:
        return only_fails_better(oracle.encode(), hybrid.encode())

    write, sync = (f" FAILS commit 0 {error_of(call, 'EIO')}" for call in ("pwrite", "fsync"))
    assert accepts(ended, start + write + after)
    assert accepts(start + " fsync FAILS" + done, start + " fsync" + sync + after)
    assert not accepts(ended, start + sync + after), "the error of another call"
    assert not accepts(ended, start + write.replace("1999/36", "1000/4") + after), "another code"
    assert not accepts(ended, start + f" FAILS commit 0 {error_of('pwrite', 'ENOSPC')}" + after), "another cause"
    assert not accepts(ended, start + " FAILS" + done), "no error"
    assert not accepts(ended, start + write + after.replace("new", "WRONG")), "another content"
    assert not accepts(start + " fsync FAILS" + done, start + " fsync pwrite 0+64" + write + after), "another call"


class PowerCut:
    """`powercut_probe` prints the same in both stacks, and each stack reads what a crash of the other left."""

    def __init__(self, args: argparse.Namespace):
        self.programs = {stack: str(args.directory / f"powercut-{stack}") for stack in STACKS}
        self.dir: Path = args.directory / "crash"
        self.no_aslr: list[str] = args.no_aslr.split()

    def __call__(self, mode: str, seed: int, operations: int, encrypted: bool) -> str:
        name = f"{mode}-{seed}{'-encrypted' if encrypted else ''}"
        key = ["encrypted"] if encrypted else []
        top = self.dir / name
        shutil.rmtree(top, ignore_errors=True)
        outputs, files = {}, 0
        # After a commit that failed, C++ loses the file if there is a crash in one of the next commits.
        stacks = ("hybrid",) if mode == "retry" else STACKS
        for stack in stacks:
            path = top / stack / "new.realm"
            path.parent.mkdir(parents=True)
            numbers = [] if mode == "create" else [str(seed), str(operations)]
            command = [*self.no_aslr, self.programs[stack], mode, *numbers, str(path), *key]
            done = run(command, 600)
            (top / f"{stack}.txt").write_bytes(done.stdout)
            if done.returncode:
                raise Failed(f"{name}: {' '.join(command)}\n    exit {done.returncode}: {text(done.stderr)[-1500:]}")
            outputs[stack] = done.stdout.replace(f"/{stack}/".encode(), b"/")
            if found := re.search(rb"(\d+) files after a crash", done.stderr):
                files += int(found[1])
        if len(set(outputs.values())) != 1 and not (mode == "fail" and only_fails_better(outputs["oracle"], outputs["hybrid"])):
            raise Failed(f"{name}: the stacks do something else, see {top}/*.txt")
        for path in sorted(top.glob("*/*.kept?")):
            if not encrypted:
                tree_check(path)
            dumps = [run([self.programs[stack], "dump", str(path), *key]) for stack in STACKS]
            if any(dump.returncode for dump in dumps) or dumps[0].stdout != dumps[1].stdout:
                raise Failed(f"{path}: the stacks do not read the same in it")
        shutil.rmtree(top)
        return str(files)


class Crowd:
    """Processes with `crowd_probe work` on one file. Some are killed, and others take their place."""

    def __init__(self, args: argparse.Namespace):
        self.program = str(args.directory / "crowd-")
        self.dir: Path = args.directory / "crash"

    def __call__(self, seed: int, duration: float, processes: int, stacks: tuple[str, ...], kill: bool, encrypted: bool) -> str:
        name = f"crowd-{seed}-{'-'.join(stacks)}{'-kill' if kill else ''}{'-encrypted' if encrypted else ''}"
        top = self.dir / name
        shutil.rmtree(top, ignore_errors=True)
        top.mkdir(parents=True)
        path, shared = top / "new.realm", top / "shared"
        key = ["encrypted"] if encrypted else []
        done = run([self.program + stacks[0], "init", path, shared, *key])
        if done.returncode:
            raise Failed(f"{name}: {text(done.stderr)}")
        with shared.open("r+b") as file, mmap.mmap(file.fileno(), 0) as memory:
            workers = Workers(self.program, random.Random(seed), seed, stacks, kill, path, shared, key)
            try:
                for process in range(processes):
                    workers.start(process)
                end = time.monotonic() + duration
                while time.monotonic() < end:
                    time.sleep(0.01)
                    workers.replace_ended()
                    workers.kill_one()
                memory[0:4] = struct.pack("<I", 1)
                workers.wait_until(lambda: all(memory[4 + 4 * process] for process in workers.running), "the writers do not end")
                memory[0:4] = struct.pack("<I", 2)
                workers.wait_until(lambda: not workers.running, "the listeners do not end")
            finally:
                workers.kill_all()
        if not encrypted:
            tree_check(path)
        dumps = [run([self.program + stack, "verify", path, shared, *key]) for stack in STACKS]
        for done in dumps:
            if done.returncode:
                raise Failed(f"{name}: {text(done.stderr)}")
        if dumps[0].stdout != dumps[1].stdout:
            raise Failed(f"{name}: the stacks do not read the same in the file")
        shutil.rmtree(top)
        return f"{workers.started} processes, {workers.killed} killed, {text(dumps[0].stderr).strip()}"


class Workers:
    def __init__(self, program: str, rng: random.Random, seed: int, stacks: tuple[str, ...], kill: bool, path: Path, shared: Path,
                 key: list[str]):
        self.program, self.rng, self.seed, self.stacks, self.kill = program, rng, seed, stacks, kill
        self.path, self.shared, self.key = path, shared, key
        self.running: dict[int, subprocess.Popen] = {}
        self.started = self.killed = 0
        self.next_kill = time.monotonic() + rng.random()

    def errors(self, process: int) -> Path:
        return self.path.parent / f"process-{process}.txt"

    def start(self, process: int) -> None:
        self.started += 1
        # Half of them end themselves at one of their next syncs, which is in the middle of a commit.
        syncs = self.rng.randint(1, self.rng.choice((40, 300, 3000))) if self.kill and self.rng.random() < 0.5 else 0
        command = [self.program + self.rng.choice(self.stacks), "work", self.path, self.shared, str(process),
                   str(self.seed * 1000 + self.started), str(syncs), *self.key]
        with self.errors(process).open("ab") as errors:
            self.running[process] = subprocess.Popen(command, stderr=errors)

    def ended(self) -> list[int]:
        """The processes that have ended. Raises if one of them did not end as it should."""
        ended = [process for process, child in self.running.items() if child.poll() is not None]
        for process in ended:
            code = self.running.pop(process).returncode
            if code == -signal.SIGKILL and self.kill:
                self.killed += 1
            elif code != 0 and not (code == SESSION_IS_OVER and self.kill):
                raise Failed(f"{self.errors(process)}: exit {code}: {text(self.errors(process).read_bytes())[-1500:]}")
        return ended

    def replace_ended(self) -> None:
        for process in self.ended():
            self.start(process)

    def kill_one(self) -> None:
        if self.kill and time.monotonic() > self.next_kill and self.running:
            self.running[self.rng.choice(list(self.running))].kill()
            self.next_kill = time.monotonic() + self.rng.random() * 0.6

    def wait_until(self, condition, what: str) -> None:
        end = time.monotonic() + 90
        while not condition():
            time.sleep(0.01)
            self.ended()
            if time.monotonic() > end:
                raise Failed(f"{self.path.parent}: {what}: {sorted(self.running)}")

    def kill_all(self) -> None:
        for child in self.running.values():
            child.kill()
            child.wait()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="has the probes, and gets the output")
    parser.add_argument("--seeds", type=int, required=True)
    parser.add_argument("--first-seed", type=int, default=1)
    parser.add_argument("--operations", type=int, default=40)
    parser.add_argument("--seconds", type=float, default=4, help="for each file that many processes use")
    parser.add_argument("--no-aslr", default="", help="a command that runs its arguments without ASLR")
    args = parser.parse_args()
    # The probe finds the files it is asked to sync by their full names.
    args.directory = args.directory.resolve()
    seeds = range(args.first_seed, args.first_seed + args.seeds)
    print("crash-check:")
    test_only_fails_better()
    power_cut, crowd = PowerCut(args), Crowd(args)
    failed = 0

    def report(test, *what) -> str | None:
        nonlocal failed
        try:
            return test(*what)
        except Failed as exc:
            failed += 1
            print(f"  FAIL {exc}", flush=True)
            return None

    runs = [(mode, seed, args.operations // (1 if mode == "run" else 2), encrypted)
            for seed in seeds for mode in ("run", "fail", "retry") for encrypted in (False, True)]
    runs += [("create", 1, 0, encrypted) for encrypted in (False, True)]
    # In failure 36 of this one, the version that failed is only in part in what the process has mapped of the file.
    runs.append(("fail", 4, 37, True))
    with ThreadPoolExecutor(os.cpu_count()) as pool:
        files = sum(int(result or 0) for result in pool.map(lambda run: report(power_cut, *run), runs))
    if not failed:
        print(f"  ok   {len(runs)} runs: {files} files that a crash left have the old or the new content")
    # C++ cannot do all of this. If a process is killed, all others wait forever, and it fails to decrypt a file that other
    # processes write to. So these are only for the port. The others are also for both stacks at once.
    port, both = ("hybrid",), STACKS
    kinds = (("both stacks", 4, both, False, False), ("some are killed", 4, port, True, False),
             ("encrypted", 3, port, False, True), ("encrypted, some are killed", 3, port, True, True),
             ("one process is killed again and again", 1, port, True, False))
    for seed in seeds[: max(1, len(seeds) // 5)]:
        for what, processes, stacks, kill, encrypted in kinds:
            if (result := report(crowd, seed, args.seconds, processes, stacks, kill, encrypted)) is not None:
                print(f"  ok   many processes, {what}: {result}", flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
