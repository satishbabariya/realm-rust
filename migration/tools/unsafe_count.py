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
SOURCES = [ROOT / "crates/nmdb-core/src", ROOT / "crates/realm-capi/src"]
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


# Strings and char literals are matched first, so a `//` inside one is not a comment.
TOKEN = re.compile(
    r'''\bb?r(?P<h>#*)".*?"(?P=h)|"(?:\\.|[^"\\])*"|'(?:\\[^\n]{1,10}?|[^\\'\n])'|(?P<comment>//[^\n]*)''', re.S
)


def strip_comments(text):
    """Remove line comments, keeping line numbers and string contents."""
    return TOKEN.sub(lambda m: "" if m.group("comment") else m.group(0), text)


def self_test():
    """Cases where a naive comment stripper would hide or invent code."""
    for text, want in [
        ('let _ = "//"; unsafe { f() }', 'let _ = "//"; unsafe { f() }'),
        ('a("\\"//"); b // c', 'a("\\"//"); b '),
        ('r#"x"//"#; b // c', 'r#"x"//"#; b '),
        ("m('\"'); b // c\nd", "m('\"'); b \nd"),
        ("fn f<'a>(x: &'a u8) {} // it's", "fn f<'a>(x: &'a u8) {} "),
    ]:
        got = strip_comments(text)
        assert got == want, (text, got)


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
    for path in sorted(path for source in SOURCES for path in source.rglob("*.rs")):
        name = str(path.relative_to(ROOT / "crates"))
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
    self_test()
    counts = scan()
    total = {k: sum(c[k] for c in counts.values()) for k in METRICS}
    if "--by-file" in sys.argv:
        for name, c in sorted(counts.items(), key=lambda x: -sum(x[1].values())):
            print(f"{name:60}", *(f"{k}={c[k]}" for k in METRICS))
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
