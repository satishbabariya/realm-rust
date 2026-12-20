# set.cpp — parked (harness limitation, not a port bug)

Status: Rust port written and passing, but `make hybrid` cannot certify it.

## What passed (2026-12-20, hybrid linked by hand)

- diff-test: 30/30 traces byte-identical (rset_add / rset_remove exercise
  `Set<T>::do_insert/do_erase`).
- format-compat: 14 ok, 9 skipped by both stacks.
- `nm`/`--why-extract`: `librealm.a(set.cpp.o)` is not extracted.

## Why it is parked

`harness/check_replaced.sh` takes the basename of each manifest entry and fails
if `(<basename>.o)` appears anywhere in the link map. The object-store
(`librealm-object-store.a(set.cpp.o)`) and C API
(`librealm-ffi-static.a(set.cpp.o)`) have their own, unrelated `set.cpp`, so
the check reports "C++ STILL LINKED set.cpp" even though the core object is
gone. Making the check match `librealm.a(set.cpp.o)` only would fix it, but
CLAUDE.md forbids editing `harness/` to make a check pass, so that change is
waiting for the owner's decision.

Same problem will hit any core unit whose basename collides with an
object-store or c_api file (e.g. `dictionary.cpp`, `list.cpp`, `object.cpp`).

## Where the work is

The Rust module and the layout-probe additions are saved outside the repo
(project files: `realm-rust/parked-set/set.rs`, `layout.patch`). Format notes:
`resort_range` must mirror libstdc++ introsort exactly (the swap sequence
reaches the file during upgrades); `Set<T>::do_erase` devirtualises
`BPlusTreeBase::erase` speculatively, calling the virtual is equivalent.
