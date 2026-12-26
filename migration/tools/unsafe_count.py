#!/usr/bin/env python3
"""Count unsafe Rust in crates/ and fail when it rises above the baseline.

    unsafe_count.py             compare with migration/unsafe_baseline.json
    unsafe_count.py --update    write the current counts as the new baseline
    unsafe_count.py --by-file   list the counts per file

A source scan, not a compiler pass, so the counts are approximate but repeatable.
"""
import collections
import json
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SRC = ROOT / "crates/realm-core-rs/src"
BASELINE = ROOT / "migration/unsafe_baseline.json"
METRICS = {
    "unsafe_fn": "functions marked unsafe",
    "undocumented": "unsafe blocks and impls without a SAFETY comment",
    "redeclared": "extern declarations of functions already written in Rust",
    "transmute": "transmute calls",
}

EXTERN_BLOCK = re.compile(r'extern\s+"C(?:-unwind)?"\s*\{')
UNSAFE_FN = re.compile(r'\bunsafe\s+(?:extern\s+"[^"]*"\s+)?fn\s+\w')
UNSAFE_BLOCK = re.compile(r"\bunsafe\s*(?:\{|impl\b)")
LINK_NAME = re.compile(r'link_name\s*=\s*"([^"]+)"')
EXPORT_NAME = re.compile(r'export_name\s*=\s*"([^"]+)"')
NO_MANGLE_FN = re.compile(r"no_mangle\)?\][^;{]*?\bfn\s+(\w+)")


def strip_comments(text):
    """Blank out line comments, keeping line numbers. `://` in a URL is kept."""
    return re.sub(r"(?<!:)//[^\n]*", "", text)


def documented(lines, row):
    """Is there a SAFETY comment on this line or in the comment just above it?"""
    if "SAFETY:" in lines[row]:
        return True
    for line in reversed(lines[:row]):
        line = line.strip()
        if line.startswith("//"):
            if "SAFETY:" in line:
                return True
        elif not line.startswith("#[") and line.endswith((";", "{", "}", ",", "")) and not line.endswith(("=", "(")):
            return False
    return False


def extern_spans(code):
    spans = []
    for m in EXTERN_BLOCK.finditer(code):
        depth, i = 1, m.end()
        while depth and i < len(code):
            depth += {"{": 1, "}": -1}.get(code[i], 0)
            i += 1
        spans.append((m.end(), i))
    return spans


def scan():
    counts = collections.defaultdict(collections.Counter)
    exported, declared = set(), []
    for path in sorted(SRC.rglob("*.rs")):
        name = str(path.relative_to(SRC))
        text = path.read_text()
        code, lines = strip_comments(text), text.split("\n")
        counts[name]["unsafe_fn"] = len(UNSAFE_FN.findall(code))
        counts[name]["transmute"] = len(re.findall(r"\btransmute(?:_copy)?\s*(?:::<|\()", code))
        for m in UNSAFE_BLOCK.finditer(code):
            if not documented(lines, code.count("\n", 0, m.start())):
                counts[name]["undocumented"] += 1
        exported.update(EXPORT_NAME.findall(code), NO_MANGLE_FN.findall(code))
        for start, end in extern_spans(code):
            for item in code[start:end].split(";"):
                link = LINK_NAME.search(item)
                fn = re.search(r"\bfn\s+(\w+)", item)
                if fn:
                    declared.append((name, link[1] if link else fn[1]))
    for name, symbol in declared:
        counts[name]["redeclared"] += symbol in exported
    return counts


def main():
    counts = scan()
    total = {k: sum(c[k] for c in counts.values()) for k in METRICS}
    if "--by-file" in sys.argv:
        for name, c in sorted(counts.items(), key=lambda x: -sum(x[1].values())):
            print(f"{name:45}", *(f"{k}={c[k]}" for k in METRICS))
    if "--update" in sys.argv:
        BASELINE.write_text(json.dumps(total, indent=2) + "\n")
        print("wrote", BASELINE.relative_to(ROOT), total)
        return 0
    base = json.loads(BASELINE.read_text())
    failed = False
    for k, what in METRICS.items():
        rose = total[k] > base[k]
        failed |= rose
        print(f"  {'ROSE' if rose else 'ok  '} {total[k]:6} (limit {base[k]:6})  {what}")
    if failed:
        print("Unsafe count rose. See .claude/rules/unsafe-rust.md. If the rise is intended,")
        print("run migration/tools/unsafe_count.py --update and say why in the commit.")
    return failed


if __name__ == "__main__":
    sys.exit(main())
