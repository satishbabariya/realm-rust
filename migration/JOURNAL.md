# Migration journal

Append-only. One entry per session. This file is why unit N+1 is faster than unit N —
format decisions discovered here do not have to be rediscovered.

Written by `/port-unit` (per unit) and `/reflect` (per session). Never edited to make
anything pass.

---

## 2026-08-08 — harness bootstrap

**Established, with evidence, on this machine:**

- realm-core `v14.14.0-3-gf8752e180` configures and builds against Apple clang 21
  once `-Wno-invalid-specialization` is added. Without it the build fails at
  `upstream/src/external/s2/s1interval.h:189` — s2 specializes `std::is_pod`, which
  clang ≥ 21 rejects outright. Fixed in `harness/CMakeLists.txt`, not upstream.
- **The format is deterministic.** All five traces produced byte-identical files
  across two oracle runs. This is the finding the whole strategy rests on; if it had
  gone the other way, byte-identity would not be a usable acceptance criterion.
- File header decoding, confirmed against real output:
  `[0..16)` two top refs, `[16..20)` `T-DB`, `[20..22)` file format version —
  **one byte per slot, not a u16** — `[22]` reserved, `[23]` flags with bit 0
  selecting the live slot for both the ref and the format byte.
  Observed: `ff…ff 38 03 00 00 00 00 00 00 54 2d 44 42 18 18 00 01`
  → slot 1, top_ref 824, file format 24.
- `realm_compact()` before close removes allocator slack whose size otherwise depends
  on transient allocation order. Without it, file size varies run to run.
- realm's default logger writes compaction timings to stderr. Timings vary per run, so
  the runner sets `RLM_LOG_LEVEL_OFF`.

**Assumptions made without asking:**

- Fixed trace schema: one class `T` with `_id` (int pk), `i` int, `s` string,
  `d` double, `b` bool. Chosen to cover the scalar widths realm packs differently.
  Collections, links, and mixed are not yet exercised — that is a real coverage gap,
  and the first thing to extend once a unit touching them is queued.
- `REALM_ENABLE_SYNC=OFF`, `REALM_APP_SERVICES=OFF`, encryption and geospatial ON.
  Encryption stays on because it changes page layout even when unused.

**Known gap:** no unit has been ported, so `make diff-test` passing proves the harness
works, not that any Rust is correct. The harness has never failed on this machine
except under a deliberate negative control (comparing two different traces' output,
which correctly reported divergence at offset 8).

---

## 2026-08-08 — Phase 0 complete, verified

`make verify` exits 0. Full chain: doctor → oracle → hybrid → determinism-check →
diff-test → format-compat → fault-check.

**Two real bugs found and fixed during setup, both of the silent-green kind:**

1. **Arch mismatch.** This shell runs under Rosetta (`uname -m` = x86_64) while rustc
   is native aarch64. cargo produced an arm64 staticlib, cmake produced an x86_64
   binary, and `ld` **dropped the archive with only a warning and exited 0**. The
   hybrid was silently pure C++ — diff-test would have passed forever while testing
   nothing. Fixed by deriving the Rust triple from `uname -m` in the Makefile.

2. **Archive member never extracted.** Even with matching archs, ld only pulls an
   archive member that resolves an undefined symbol. Nothing referenced the probe, so
   it stayed absent. Fixed with `HARNESS_HYBRID` + an explicit reference in
   trace_runner. `make hybrid` now greps the linked binary for the probe symbol and
   fails the build if it is missing.

The general lesson, worth remembering: **every failure mode found so far during setup
was a false green, not a false red.** Design new checks assuming that is the default.

**`make fault-check` added.** Builds a third stack with one written integer off by one
and requires diff-test to catch it. Result: 5/5 traces caught it. This is the answer to
"how do I know the gate works" and it now runs as part of `make verify`.

**format-compat:** 14 legacy fixtures agree across both stacks, 9 rejected by both
(too old, or need sync history), 0 disagreements.

**queue.md generated:** 103 translation units under `upstream/src/realm/` excluding
object-store/sync/parser/exec/tools/metrics. 14 are depth-0 (no realm-internal
includes) and can be ported without a shim.

**Coverage gap, recorded deliberately:** the trace schema is scalar-only (int, string,
double, bool). No collections, links, Mixed, or Decimal128. Also, `realm_compact()`
runs before every close, so no trace compares an uncompacted file — a free-list bug
that compaction erases would slip through. Both need new traces before any unit
touching them is ported.

---

## 2026-12-19 — fresh start: the gate runs on Linux and in CI

Restarted from master (30b1c81). The earlier porting branch
`port/disable-sync-to-disk` was verified on macOS only and is not built on here;
its JOURNAL remains readable on that branch for the format/ABI facts it recorded.

`make verify` exits 0 on Ubuntu 24.04 / x86_64 / GCC 13.3 / OpenSSL 3.0.13 with
zero Rust units. Three things had to change, none of them weakening a check:

1. **Makefile `RUST_TARGET`** mapped `x86_64` to `x86_64-apple-darwin` on every OS.
   On Linux that would either fail to install or produce an archive ld drops.
   Now keyed on `uname -s` as well as `uname -m`.
2. **No default scheduler on Linux.** realm-core only ships Apple (CFRunLoop) and
   Android (ALooper) schedulers; `realm_open()` aborts elsewhere with "No built-in
   scheduler implementation for this platform" (object-store/util/scheduler.cpp:142).
   `trace_runner` now installs an inert scheduler (always on-thread, never delivers)
   on every platform, in both stacks. Notifications were already off, so this is
   what the Apple default did for this program.
3. **Upgrading format 22 → 24 writes address-derived bytes.** With ASLR on,
   `test_upgrade_database_4_22` and `_1000_22` differ *oracle vs oracle* in 5 bytes
   (`xx 7f 00 00` pointer material at body 0x594 / 0x70c, inside an array that
   follows an `AAAA` header). macOS happened to agree. `format-compat` now runs both
   stacks under `setarch -R`, which makes the oracle repeatable and the two stacks
   agree byte for byte. All bytes are still compared.
   **Carry forward:** any unit on the upgrade path (`group.cpp`/`transaction.cpp`
   upgrade code, table/cluster migration) must reproduce *what* upstream writes
   there, which is a function of an address. Find the source before porting it.

`.github/workflows/verify.yml` runs `cargo test` + `make corpus` + `make verify` on
every PR, so a port's evidence no longer depends on one machine.

---

## 2026-12-19 — unit 1 (Linux): `disable_sync_to_disk.cpp`

`make verify` exits 0 with the unit served by Rust. Not judged by diff-test (it
decides fsync, never bytes); what this unit proves is the replacement mechanism
on Linux.

**Mechanism, now checked rather than assumed.** The hybrid link line is
`trace_runner.o librealm-ffi-static.a libnmdb_core.a librealm-object-store.a
librealm-parser.a librealm.a`. The probe pulls the single crate object
(`codegen-units = 1`), which defines every ported symbol before ld reaches
`librealm.a`, so the C++ member is never extracted. `harness/check_replaced.sh`
reads the link map and fails if `<unit>.cpp.o` was extracted anyway; tested by
listing `alloc_slab.cpp` (not ported) and watching it fail.

**Rules for the next unit:**
- Export with `#[export_name = "<Itanium mangled>"]`, read from
  `nm build/oracle/realm-core/src/realm/librealm.a`. libstdc++ here, so `std::`
  types mangle as `St`/`NSt7__cxx11` — not the `NSt3__1` libc++ names the old
  macOS branch used. Symbols from that branch do not carry over.
- Define **every** global symbol the C++ object defines. One missing symbol makes
  ld extract the C++ object for it, and then the guard fires (or worse, a
  duplicate-definition race).
- `grep -q` under `pipefail` killed `nm` with SIGPIPE once the binary grew, and the
  old link-drop guard reported a linked probe as missing. Fixed; don't reintroduce.

---

## 2026-12-19 — trace coverage: `schema rich` and `nocompact`

Two new traces; the original five are byte-for-byte unchanged (checked `smoke`
before/after the runner change).

- `schema rich` adds class `R`: nullable int/float/timestamp/decimal128/objectId/
  uuid/binary/string, Mixed, a link, list<int>, set<string>, dictionary<Mixed>,
  list<R> (so backlink columns exist). New verbs `rinsert rset rerase rlist_*
  rset_* rdict_*`, documented at the top of `harness/trace_runner.cpp`.
- `nocompact` skips `realm_compact()` before close. Every other trace compacts,
  which rewrites the file and erases the free list — the thing `erase_churn` was
  written to test. `rich_nocompact` keeps it.

fault-check: 7/7 traces catch the injected fault.

### Upstream is not reproducible for 64-bit nullable ints

The first version of `rich_types` failed **determinism-check on the oracle**:
10 bytes at body 0x288 holding `xx xx xx xx ff 7f 00 00` — a stack address.
`ArrayIntNull::avoid_null_collision` (array_integer.cpp:129) picks a new null
sentinel with `choose_random_null`, which seeds from `&candidate`, whenever a
nullable int leaf **widens to 64 bits** — not only on a sentinel collision, as the
old branch's journal suggested. Any nullable int column (or timestamp seconds
≥ 2^31) holding a value that needs 64 bits makes the file vary with ASLR.

`rich_types` therefore keeps nullable ints and timestamp seconds below 2^31. The
64-bit nullable path is **untraced on purpose**. To cover it, both stacks would
need ASLR off *and* identical stack depth at `choose_random_null` — meaning any
port of `array_integer.cpp` must reproduce the address arithmetic, not just "pick
something". Decide that when array_integer is ported, not before.

---

## 2026-12-19 — unit 2 (Linux): `array_decimal128.cpp`

`make verify` exits 0 with `rust units ported = 2`. **Byte-judged**: three
negative controls, all caught by `make diff-test`:

| control | caught by |
|---|---|
| BID64 threshold never taken (values that fit 8 bytes go to 16) | rich_types, rich_nocompact |
| BID32→BID64 re-encode off by one bit | rich_types, rich_nocompact |
| BID64→BID128 re-encode off by one bit | rich_nocompact only |

The first version of the traces caught **none** of these: every value that went
through a conversion was later overwritten or re-widened, and compaction keeps
only the final state. Fixed in the trace PR (rich_types now *ends* at BID64;
rich_nocompact walks BID32→BID64→BID128 one commit at a time, and without
compaction the superseded leaves stay in free space and are compared too).
**Lesson: write the negative control before trusting a green trace.**

### Object model (GCC 13, libstdc++, x86_64), from the oracle object

- `ArrayDecimal128 : public ArrayPayload, private Array`, 120 bytes. Array at +8,
  its ArrayParent at +64. Array is 112 bytes: `m_data` 8, `m_ref` 16,
  `m_alloc` 24, `m_size` 32, `m_getter` 64 (member-fn ptr, 16 B), `m_width` 104,
  `m_context_flag` 107. All in `abi/layout.rs`, generated and checked by
  `make layout-check` (now part of `make verify`).
- The object defined **18 sole symbols**: 7 methods, D0/D1/D2, four
  non-virtual thunks (`_ZThn8_`, `_ZThn64_` × D0/D1), vtable (24 slots, three
  address points at 0/80/144), `__vmi_class_type_info` typeinfo (bases:
  ArrayPayload public @0 = `0x2`, Array private @8 = `0x800`), typeinfo name, and
  the inline `init_from_ref` GCC emitted out-of-line for the vtable. All defined
  in Rust; `set_parent`, `calc_byte_len` and the Array thunks are weak elsewhere
  and are only referenced.
- GCC's `~ArrayDecimal128` is: store primary vptr, tail-call `~ArrayPayload`.
  `~Array`/`~Node` inline to nothing. D0 frees 0x78 bytes with sized delete.
- `get_any` returns a 24-byte `Mixed` via sret (`rdi`), `this` in `rsi`.
  `std::optional<Bid32>` is 8 bytes (rax), `optional<Bid64>` 16 (rax:rdx).
  `Decimal128` by value: two GPRs.
- Release build: `*opt` on an empty optional is not checked; Rust reads the
  payload unchecked too.

### Rules carried forward
- Rust units that touch C++ objects are `#[cfg(not(test))]`: the `cargo test`
  binary has no C++ to link. Their evidence is the gate.
- **C++ exceptions**: `Node::alloc` can throw; with `panic = "abort"` a C++
  exception reaching a Rust frame aborts. Untraced (OOM / size limit only).
  Revisit before porting any unit whose throws are reachable from a trace.

---

## 2026-12-19 — unit 3 (Linux): `array_blob.cpp`

`make verify` exits 0, `rust units ported = 3`. Byte-judged. Negative controls
via the new `migration/checks/negative_control.sh <file> <old> <new>` (applies
one mutation, runs diff-test, always restores):

| control | caught by |
|---|---|
| zero terminator written as 1 | rich_nocompact, rich_types, string_widths |
| expand-gap copy shifted by one byte | rich_nocompact |
| skip the "unchanged, read-only → return ref" shortcut | rich_nocompact, rich_types |
| shrink-gap copy skipped | erase_churn, many_commits, smoke, string_widths, width_boundaries |

### Object model notes
- Four sole symbols only: `Array::blob_replace` (an `Array` member defined in this
  TU), `ArrayBlob::replace`, `get_at`, `verify` (empty in release — `endbr64; ret`).
- `ArrayBlob` has no out-of-line virtual, so its vtable is COMDAT in every user
  and is only *referenced*. Both `ArrayBlob` and `Array` vtables: primary address
  point +0x10, ArrayParent group at +0x50 (offset-to-top -56).
- Stack-constructed accessors (`ArrayBlob blob(m_alloc)`, `Array new_root(...)`)
  are `abi::array::StackArray`: two vptrs, `m_alloc`, default member
  initialisers. Their destructors are empty and are not run.
- `Array::get` is `(this->*m_getter)(ndx)`: an Itanium PMF `{ptr, adj}` at
  Array+64. `abi::array::ArrayPtr::get` handles the virtual (odd `ptr`) case too.
- `Allocator::free_` is inline → virtual `do_free`, slot 40 bytes from the
  address point (measured by the probe from a PMF, not counted by hand).

### Mirrored upstream oddity
`blob_replace`'s append path does `data_size -= space_left` even when
`data_size < space_left`, wrapping `size_t`. The crate builds with
`overflow-checks = true`, so the Rust spells it `wrapping_sub`; a plain `-=`
would abort where the C++ continues. Unreached by any trace (needs a > 16 MiB
blob), but behaviour-preserving either way.

---

## 2026-12-19 — trace `blob_erase`; negative controls count crashes

While porting `array_blobs_small`, the control "skip the offset shift after
erase" was **not caught** by any trace. Every erase in the existing traces
removed an empty or trailing value, so the shift was zero. `blob_erase.trace`
erases and overwrites non-empty binaries and 16..63-byte strings (the range
`ArrayString` keeps in `ArraySmallBlobs`) in the middle of a leaf.

A second, quieter gap: `negative_control.sh` only looked for `FAIL` lines. A
mutation that makes the hybrid crash stops `diff-test` before it prints one,
and the script said NOT CAUGHT. It now reports a non-zero exit as caught, and
says it was a crash rather than a byte difference.

---

## 2026-12-19 — unit 4 (Linux): `array_blobs_small.cpp`

`make verify` exits 0, `rust units ported = 4`. Byte-judged:

| control | caught by |
|---|---|
| null flag inverted on add | rich_types, string_widths |
| offset shift after `set` starts one element late | rich_nocompact |
| `create_array` fills m_nulls with the wrong default | all 8 traces |
| offset shift after `erase` skipped | blob_erase (hybrid crashes reading past the blob) |

The last one was NOT CAUGHT before `blob_erase.trace` existed — see the entry
above. Nine sole symbols, no vtable (`~ArraySmallBlobs` is inline, so its vtable
is COMDAT everywhere). Members measured: `m_offsets` 112, `m_blob` 224,
`m_nulls` 336; 448 bytes.

Mirrored C++ integer semantics: `set`'s `(start + stored_size) - current_end`
mixes `int64_t` and `size_t`, so it is computed unsigned and stored signed;
`erase`'s `int64_t(start) - end` likewise; `Array::adjust`'s `v + diff` wraps.
The crate traps on overflow, so each is spelled `wrapping_*`.

Inline `Array` members this TU had compiled in and the Rust now mirrors:
`adjust` (both overloads), `back`, `erase(size_t)` (= `move` + shrink). Called,
not mirrored: `Array::get(header, ndx)`, `get_two` (returns `std::pair` in
`rax:rdx`), `set`, `insert`, `move`.

---

## 2026-12-19 — unit 5 (Linux): `array_timestamp.cpp`

`make verify` exits 0, `rust units ported = 5`. Byte-judged:

| control | caught by |
|---|---|
| `set` drops the nanoseconds write | rich_types |
| nanoseconds leaf created `type_HasRefs` | blob_erase, rich_nocompact, rich_types |
| null `insert` writes nanoseconds 1 instead of 0 | blob_erase, rich_nocompact |
| `set` skips `avoid_null_collision` | rich_types |
| non-null `insert` skips `avoid_null_collision` | **NOT CAUGHT** |

Coverage gap, kept on record. `ArrayIntNull::avoid_null_collision` changes
the leaf when the value lies outside `[m_lbound, m_ubound)` below 64 bits (it
widens and moves the sentinel to the new upper bound, or picks a random one if
the new width is 64), or, at 64 bits, when the value equals the sentinel.
Skipping it on a non-null `insert` was not caught, so no trace reaches that
path with such a value: the timestamp rows arrive through the null insert
(control 3 is caught there) and are then `rset`. The same out-of-line function
is byte-judged through `set` (control 4). Closing the gap needs a trace that
inserts non-null timestamps directly, e.g. a list of timestamps (the rich schema
has none). Values that widen seconds to 64 bits must stay out of traces anyway:
`choose_random_null` is address-seeded (see the nullable-64 entry).

Vtable address points are measured by the layout probe from a constructed
`ArrayTimestamp` (`*_VT_NODE/PARENT/PAYLOAD`), so `make layout-check` fails if
they move; the Rust constructor uses those constants.

18 sole symbols. 14 defined (ctors C1/C2, `create`, `init_from_mem`, `set`,
`insert`, `verify`, six `find_first<Cond>`, `find_first_in_range`). The other
four are weak `ArrayIntNull::find_first<Cond>(std::optional<long>,...)`
instantiations that no other object references, so they are mirrored privately
as one scan; `find_impl`'s `Equal` raw-sentinel search and the `end-start==1`
shortcut pick the same index as that scan.

Layout (probe): ArrayTimestamp 0x168; ArrayPayload vptr 0, `Array` 8,
`m_seconds` (ArrayIntNull) 0x78, `m_nanoseconds` (ArrayInteger) 0xf0. Members
are `Array` + `ArrayPayload` vptr (0x78) with the Array at offset 0. Vtable
address points from the ctor's relocations: ArrayTimestamp +0x10/+0x58/+0x98,
ArrayIntNull and ArrayInteger +0x10 (Node) / +0x68 (ArrayParent) / +0x98
(ArrayPayload). `ArrayParent::get_child_ref` is vtable slot +16; the probe now
measures it, and `ArrayPtr::init_from_parent` uses it.

`Timestamp` is `{i64, i32, bool}` = 16 bytes, two GPRs. `ArrayInteger` adds
nothing over `Array` here: `get`/`set`/`insert` go straight to the `Array`
members.

---

## 2026-12-19 — unit 6 (Linux): `array_key.cpp`

`make verify` exits 0, `rust units ported = 6`. The object defines exactly two
symbols, `ArrayKeyBase<0>::verify` and `ArrayKeyBase<1>::verify`, and both are
`endbr64; ret` without `REALM_DEBUG`. Rust exports two empty functions. No negative
control applies, because nothing here reaches the file. The evidence is the link
map (the C++ object is not extracted) plus unchanged traces.

---

## 2026-12-19 — trace `cluster_keys_insert` and unit 7 (Linux): `array_unsigned.cpp`

`ArrayUnsigned` is the key array of a cluster leaf, and the old traces barely
reached it. Cluster keys only materialise once an erase makes them sparse, and
each leaf holds at most 256 rows (`cluster_node_size = 1 << 8` in release).
`cluster_keys_insert.trace` materialises a leaf's key array at width 8. It then
inserts until key 256 lands in that same leaf (the leaf has 255 rows after the
erase), which drives the `insert` widening from 8 to 16 bits.

Upstream nondeterminism found while writing it: an `erase` and an `insert` in
the SAME write transaction on a 300-row table left 6 uninitialised tail-padding
bytes (pointer-like `.. .. .. 7f 00 00`) after a 45-element 16-bit leaf, and
compaction copied them into the file. The oracle disagreed with itself on 3
bytes. Splitting the two operations into separate commits removes the effect.
Traces must not combine them.

`make verify` exits 0, `rust units ported = 7`. Byte-judged:

| control | caught by |
|---|---|
| `bit_width` 8-bit threshold at 0x80 instead of 0x100 | blob_erase, erase_churn, many_commits, rich_nocompact, rich_types |
| expanding `insert` jumps straight to 64 bits | cluster_keys_insert |
| expanding `insert` skips re-encoding the elements below `ndx` | cluster_keys_insert (keys corrupt; a later erase cannot find its row) |
| `erase` leaves the header size stale | all traces (hybrid segfaults) |
| `set` widening skips the re-encode | **NOT CAUGHT** |
| `truncate(0)` leaves the header width | **NOT CAUGHT** |

Both gaps are unreachable from cluster keys, not just untraced. A panic placed in
`set`'s widening branch never fires: `ensure_general_form()` only sets keys below
256. `truncate(0)` needs a split at index 0. The other users of `ArrayUnsigned`
(string index, B+tree offsets) are not traced yet.

Width rules mirrored (they are NOT `Array`'s): unsigned, byte-granular
(8/16/32/64), widen when `value > m_ubound`, never narrow except
`truncate(0)` → 8. `set_width(0)` shifts by 64; x86 `shr` masks that to 0, so
`m_ubound` becomes all ones (`wrapping_shr`). In `insert`, the inline `alloc`
has already bumped `m_size` when `ndx != m_size` is tested, so the
`copy_backward` always runs (zero bytes when appending). The binary searches are
mirrored as written: libstdc++'s `lower_bound`/`upper_bound` loop for 8/16/32/64,
and `realm::lower_bound<w>` (signed `int64_t` compare) for sub-byte widths.

Layout: `ArrayUnsigned : Node`, 64 bytes; `m_width` at 53 (right after
`m_missing_parent_update`), `m_ubound` at 56. No vtable of its own. Ten sole
symbols, all defined in Rust.

## 2026-12-19 — trace fixed_bytes + unit 8: array_fixed_bytes.cpp

New trace `fixed_bytes.trace` (coverage only). It puts ObjectId/UUID values and nulls
in several 8-element blocks, sets values back to null (`set_null` writes the
sentinel), stores the sentinel itself as a real value, erases across block
boundaries, and grows to 300 rows. The oracle file holds 63 ObjectId sentinels and
45 UUID sentinels. Erases and inserts are in separate transactions (see the
erase+insert nondeterminism entry). It was deterministic on 3 oracle runs.

Port notes:
- The .cpp explicitly instantiates `ArrayFixedBytes{,Null}<ObjectId,12>` and
  `<UUID,16>`. Its object is the sole definer of 112 symbols: every header-inline
  member it emitted out of line (`size`, `get`, `get_pos`, all four `Pos::*`,
  `is_valid_ndx`, ...), the 2x2 vtables/typeinfos/names, and the thunks. One
  `macro_rules!` generates each instantiation; `#[export_name = concat!(...)]`
  works for the mangled names.
- Block = `8N+1` bytes: a null bitmap byte, then 8 values. `get_pos` wraps, as
  in C++ (`move` calls it with `size_t(-1)`).
- Returns:
  - `ObjectId`/`UUID` come back in rax:rdx.
  - `optional<ObjectId>` (13 bytes) comes back in rax:rdx, with the flag at bit 32
    of rdx.
  - `optional<UUID>` (17 bytes) uses sret. A disengaged UUID result writes only
    byte 16.
  - Base `get_any` does not check for null.
- `ArrayFixedBytes` derives from `Array` *protected*: vmi base flags are `0x800`
  (offset 8, no public bit). The Null typeinfo is `__si_class_type_info`.
- The destructors of BOTH classes store the BASE primary vptr before
  `~ArrayPayload`, which is what GCC emitted. `is_valid_ndx` is a virtual call
  to `calc_byte_len` (vtable slot 7).
- `insert` reads `value` through the reference only after `alloc` and the shift,
  as the C++ does. It is not copied first.

Negative controls:

| Control | Result |
|---|---|
| erase drops the null-bit shift | caught by blob_erase, fixed_bytes and rich_types |
| `set_null` skips the sentinel | caught by fixed_bytes |
| `calc_required_bytes` rounds down | caught (abort) |
| insert skips zeroing a new block's null byte | NOT CAUGHT |
| move skips the last null-byte init | NOT CAUGHT |
| move drops null bits | NOT CAUGHT |
| `find_first_null` uses an unsigned shift | NOT CAUGHT |

Why the misses are not covered:
- **Insert null byte:** freshly allocated file space is already zero, so skipping
  the zeroing only shows on recycled memory.
- **Move (both controls):** a panic probe showed that `move` never runs with
  `n_to_move > 0`. Object keys are append-only, so a cluster split only ever moves
  an empty tail.
- **find_first_null:** a panic probe showed it is never called (queries are not
  traced). The signed and unsigned shifts are equivalent here anyway, because
  ctz finds the same lowest bit.

## 2026-12-19 — trace mixed + unit 9: array_mixed.cpp

New trace `mixed.trace` (coverage only). It puts every Mixed kind the trace
format can spell into the `mix` column:
- ints: tiny, 16..32-bit, and beyond 32 bits (the last go to `m_ints`);
- floats, doubles, bools;
- short, medium and long strings;
- timestamps, including pre-epoch ones with negative nanoseconds;
- ObjectId, UUID and null.

It then overwrites values across kinds, nulls some, and erases rows. It grows
one dictionary of Mixed to 1200 entries in key-shuffled order, so B+-tree
leaves split in the middle (`ArrayMixed::move` with elements). Erases and
overwrites go to a second, one-leaf dictionary. The oracle was deterministic
on 5 runs.

Port notes:
- `ArrayMixed` is 1080 bytes. Its vtable, typeinfo and inline virtuals are COMDAT
  (no key function), so only the 26 out-of-line members are sole definitions.
- **Catch: `ArrayRef`'s weak vtable, typeinfo and destructors are emitted only
  by array_mixed.cpp.o and cluster.cpp.o.** The Rust constructor references
  `_ZTVN5realm8ArrayRefE`, and ld extracted array_mixed.cpp.o to satisfy it,
  which gave duplicate-symbol errors. So those 8 symbols are defined in Rust
  too. Strong beats weak, so this does not clash with cluster.cpp.o. Rule: also
  check for weak symbols with only 2–3 definers, not just sole definers.
- `Mixed` (24 bytes, trivially copyable) is passed by value in memory on the
  stack, and Rust `extern "C"` with a 24-byte `#[repr(C)]` struct does the
  same. It is returned through sret.
- In `get`, the inline Mixed constructors turn several values into a null
  Mixed: the null float/double bit patterns (0x7fc000aa,
  0x7ff80000000000aa), a null StringData/BinaryData pointer, a null
  Decimal128 (out-of-line `is_null`), `ObjKey(-1)`, and an ObjLink with
  either key null.
- `ObjLink` is `{ObjKey m_obj_key; TableKey m_table_key;}`: the obj key is at
  +0. `store` pushes the table key first.
- `type_punning<int64_t>(float)` zeroes the upper 4 bytes. It is not
  sign-extended (control E).
- The base array is created with 6 slots, so `Array::size() > payload_idx_key`
  is always true for leaves made by `create()`.
- `abi/array.rs` gained `create_sized`, `detach`, `destroy`, `update_parent`
  (virtual `update_child_ref`, slot 24), `erase`, `find_first`, the static
  `destroy_ref`/`destroy_deep_ref`, and `stack_array` (Array vtable address
  points from the probe).

**Upstream nondeterminism found while writing the trace.** After
shuffled-insert leaf splits, erasing a key from the 1200-entry dictionary can
leave 6 pointer-like bytes in the padding of a 13-slot, 16-bit hasrefs node,
and those bytes reach the file. This is likely the same mechanism as the
erase+insert finding: SlabAlloc reuses a freed block that still holds
free-list pointers, and the writer copies the new node's unwritten padding.
Whether it happens depends only on the op sequence; ASLR changes only the byte
values. So a trace that is identical across runs stays identical.

Negative controls:

| Control | Result |
|---|---|
| inline-int threshold set to i16 | caught by mixed |
| `replace_index` does nothing | caught (segfault) |
| string erase uses the wrong slot | caught by mixed |
| pair truncate off by one | caught by mixed and rich_types |
| float sign-extended | caught by mixed |
| move drops values | caught by mixed |
| nanoseconds zero-extended | caught by mixed |

Probes: a panic probe showed `move` runs with elements to move. `find_first`
is not reached (queries are not traced). The keys / nested-collection paths
(`ensure_keys`, `set_key`, `get_key`, `find_key`, the ref payload) are
unreachable from the trace format.

## 2026-12-19 — traces big_strings{,_nocompact} + unit 10: array_blobs_big.cpp

Two new traces (coverage only).

`big_strings.trace`:
- sets long strings in `os` and long binaries in `bin`;
- overwrites them with longer values;
- sets values to null and back;
- inserts 120 long dictionary keys out of order, so the dictionary's
  big-blobs key leaf gets mid-leaf inserts.

`big_strings_nocompact.trace` runs the first two transactions without
compaction. That is the only way a leaked blob (set to null without
`destroy_deep`) shows up in the file. Both were deterministic on 5 oracle runs.

**Upstream nondeterminism (blob padding).** Blob nodes are allocated without
clearing, and the writer copies the node's padding up to the 8-byte boundary.
When a slab's memory is reused heap memory, a blob whose size is not a multiple
of 8 carries stale heap bytes (0x7f.. pointers) into the file. The first
version of big_strings (70..78-byte keys) diverged oracle against oracle. Fix:
every blob in the trace is padding-free (string length + NUL ≡ 0 mod 8, binary
length ≡ 0 mod 8). This is the same family as the erase+insert and
dictionary-erase findings. The general rule: a node with padding that is
allocated from reused memory can leak. The uncompacted file also leaked when
the third transaction (long dictionary keys) was included, so the nocompact
trace stops before it.

Port notes:
- `ArrayBigBlobs : public Array` has no vtable of its own. It has 8 sole
  symbols.
- `find_all` calls the inline `BPlusTree<int64_t>::insert`. That is
  `bptree_insert(npos, FunctionRef)` followed by `m_size++`.
  - `FunctionRef` is `{void* obj, callback}`, passed in two registers (read
    off the call site).
  - The lambda callback is `Array::insert(node + 16, ndx, *obj)` and returns
    the leaf size.
  - The layout probe now measures `BPlusTreeBase::m_size` (40) and the
    `LeafNode` → `ArrayInteger` offset (16).
  - This answers the old "FunctionRef layout" question for this case.
- `array_blob.rs` made `stack_array_blob`, `blob_create` and `blob_add`
  `pub(crate)`.

Negative controls:

| Control | Result |
|---|---|
| add drops the zero terminator | caught by mixed and string_widths |
| set/replace drops the zero terminator | caught by mixed and string_widths |
| insert appends instead of inserting | caught by big_strings |
| set-to-null keeps the blob | caught by big_strings_nocompact only |
| set ignores the new ref from replace | NOT CAUGHT |

The last miss is not a coverage gap. `Node::alloc` already calls
`update_parent()` on the blob, whose parent was set to (this, ndx), so the
explicit `set_as_ref` is redundant.

## 2026-12-19 — array_binary.cpp (11 units)

`ArrayBinary : public ArrayPayload` (480 bytes) placement-constructs either an
`ArraySmallBlobs` or an `ArrayBigBlobs` into `m_storage` (offset 24, 448 bytes)
and keeps `m_arr` pointing at it. `m_is_big` (472) mirrors the leaf header's
context flag, which `init_from_mem` reads to choose the format.

Format decisions:
- The upgrade threshold is `small_blob_max_size = 64`, and it is inclusive: a
  value of exactly 64 bytes stays small. The new `binary_upgrade` trace gives a
  third cluster a 64-byte value that nothing else upgrades. Without that, an
  off-by-one threshold was not caught, because a later upgrade in the same
  leaf hid it.
- `upgrade_leaf` does these steps in order:
  1. Creates the big node (`type_HasRefs`, context flag set).
  2. Appends every small value in order. A null stays ref 0. An empty value
     becomes an 8-byte header-only blob.
  3. Frees the small node's blob, offsets, nulls and then the node itself.
  4. Re-points the parent.
  The free order and the allocation order both reach the file.
- This object and `array_string.o` are the only definers of the inline vtables,
  typeinfo and destructors of `ArraySmallBlobs` and `ArrayBigBlobs`. Those are
  now Rust (`array_subclass_rtti!`), with the same 14-slot shape as ArrayRef.
  `sizeof(ArrayBigBlobs)` is 112: `m_nullable` sits at offset 108, in Array's
  tail padding.
- `init_from_parent` calls `init_from_ref` through the vtable (GCC speculatively
  devirtualised it). The port does the virtual call.
- New helpers in `abi/array.rs`: `construct_array_at` (placement
  `Array(Allocator&)`), `truncate_and_destroy_children`, `parent`,
  `ndx_in_parent` and `get_mem`.

`binary_upgrade` with `nocompact` is nondeterministic on the oracle (1 byte), so
only the compacted trace is added.

Negative controls:

| Control | Result |
|---|---|
| threshold `<` instead of `<=` | caught by binary_upgrade |
| upgrade copies nulls instead of values | caught by big_strings, big_strings_nocompact, binary_upgrade |
| upgrade copies in reverse | caught by big_strings, big_strings_nocompact, binary_upgrade |
| upgrade leaks the small node | caught by big_strings_nocompact and mixed |
| big erase leaks the blob | caught by big_strings_nocompact, mixed, rich_nocompact |
| small get off-by-one begin | caught by binary_upgrade |
| init_from_mem ignores the big flag | caught (crash) |
| big `get` returns size 0 | NOT CAUGHT |

`ArrayBigBlobs::get` only feeds reads and `ArrayBinary::move`. The traces
cannot reach `move` with elements, because ObjKeys are append-only. Compaction
does not copy through it either, so a wrong value is never written.

## 2026-12-19 — array_string_short.cpp (12 units)

`ArrayStringShort : public Array` (112 bytes, `m_nullable` at 108) stores
strings of up to 63 bytes in `wtype_Multiply` blocks of `m_width` bytes. Each
block holds the payload, then zero padding, then one last byte. That last
byte is the padding count, or `m_width` for a null. With width 0, every element
is null (nullable) or "" (not nullable).

Format decisions:
- `round_up(len + 1)` gives widths 0, 1, 2, 4, 8, 16, 32 and 64. Lengths 1 and
  2 map to themselves.
- Widening happens in place, back to front. Each old last byte gets
  `+ (new_width - old_width)` added, so a null marker stays equal to the width.
  The payload is copied even for nulls: the C++ test
  `old_end - old_begin < old_width` is always true.
- Lengths are `(m_width - 1) - data[m_width - 1]` in int arithmetic on a
  *signed* char, converted to `size_t`. A null gives `size_t(-1)`.
- `set` of a value equal to the stored one, on a read-only leaf, returns
  without copy-on-write. That is format-visible: a copy moves the leaf.
- `calc_byte_len` is `8 + n * width`, with no rounding.

Shared helper: `array_blobs_big::integer_column_add`, which is
`IntegerColumn::add` (bptree_insert + m_size++). `find_all` here uses it too.

The new trace `short_strings` writes nulls into a leaf whose width is already
above 0. It does this both through rows appended after values exist and
through explicit `os null`. It also sets values equal to the stored ones in a
fresh transaction. No earlier trace reached either path.

Negative controls (all caught):

| Control | Caught by |
|---|---|
| round_up skips the decrement | all traces |
| widening keeps the old pad count | crash (invalid column key) |
| null marker `width - 1` | short_strings only |
| erase does not shift | cluster_keys_insert, many_commits, mixed, rich_* |
| insert makes no gap | mixed, rich_types |
| set skips zero padding | cluster_keys_insert, mixed |
| no zero-width early return | binary_upgrade, blob_erase, fixed_bytes, mixed |
| read-only equal value still copies on write | short_strings only |
| zero-width expansion marker `w - 1` | rich_types |

## 2026-12-19 — array_string.cpp (13 units)

`ArrayString : public ArrayPayload` (512 bytes) dispatches over four leaf
formats placed in `m_storage` (24, 448 bytes):

| `m_type` | Leaf | Header |
|---|---|---|
| small | ArrayStringShort | no refs, wtype_Multiply |
| medium | ArraySmallBlobs | has refs, context flag clear |
| big | ArrayBigBlobs | has refs, context flag set |
| enum | Array of indexes into the Spec's enum keys | no refs, not Multiply |

Leaves only upgrade. Strings up to 15 bytes stay small, and up to 63 bytes stay
medium; both limits are inclusive.

Format decisions:
- Each upgrade does these steps in order:
  1. Builds the new node on the stack.
  2. Copies every value into it in order, with a zero terminator (`add_string`).
  3. Frees the old node. For small this is `Node::destroy`; for medium it is
     blob, offsets, nulls, then the node.
  4. Re-points the parent.
- The short-leaf accessor built by the constructor, `detach` and `create` is
  always nullable. `set_nullability` changes only `ArrayString::m_nullable`,
  which `init_from_mem` uses later. A new leaf of a non-nullable column
  therefore still widens to 1 for "". Mirrored exactly.
- Enum strings: `make_unique<ArrayString>` is operator new(512) plus the Rust
  constructor. The old pointer is deleted through its vtable D0, and
  `init_from_ref`/`set_parent` on it are virtual calls. Nothing reaches this
  path in the traces; it needs an enumerated column.
- The ArrayString destructors are inline, so 8 objects emit weak copies. Rust
  defines them strongly. They store the vptr, delete `m_string_enum_values`
  virtually, then call `~ArrayPayload`.
- Helpers from array_binary.rs are now `pub(crate)` and reused here:
  `construct_small`, `construct_big`, `sb::*` and `bb::*`.

New trace `string_upgrades` gives one cluster per case, and each leaf ends in
the format under test:
- short → medium at exactly 63 bytes, then 63 again (stays medium);
- short → big directly, with values to copy;
- exactly 15 bytes (stays short);
- short → medium → big.

The first version upgraded the medium leaf to big later on, and compaction then
hid the threshold controls. The rule: give the final state of each case its own
leaf.

Negative controls:

| Control | Result |
|---|---|
| small threshold `<` | caught by short_strings and string_upgrades |
| medium threshold `<`, in medium | caught by string_upgrades |
| small→medium vs big threshold `<` | caught by string_upgrades |
| small→medium copy without terminator | caught by mixed, rich_*, string_widths |
| medium→big copy keeps the terminator in the size | caught by big_strings*, mixed, string_widths |
| small→big copy reversed | caught by string_upgrades |
| medium→big copy reversed | caught by big_strings*, mixed, string_upgrades, string_widths |
| upgrade leaks the small node | caught by mixed and rich_nocompact |
| `lower_bound` prefix tie / nulls last | NOT CAUGHT: no caller in core |
| short leaf ignores `m_nullable` | NOT CAUGHT: unreachable, see the nullability bullet above |

## 2026-12-19 — array_integer.cpp (14 units)

`ArrayInteger` and `ArrayIntNull` are both `: Array, ArrayPayload`. Each is
120 bytes, with the ArrayPayload vptr at offset 112. Only ArrayIntNull carries
format decisions. Slot 0 holds the null value and the elements start at slot 1.

Format decisions:
- `create_array` creates `size + 1` zeros, so a new leaf's null is 0.
- `avoid_null_collision` runs only when the value falls outside the current
  width's `[lbound, ubound)`:
  - The null becomes `ubound_for_width(bit_width(value))`.
  - If the value equals that bound, the width steps once more: 0 → 1, else ×2.
  - `replace_nulls_with` then rewrites slot 0 and every element equal to the
    old null, scanning from slot 1 with `Array::find_first`. Writing the new
    null is what widens the array.
- Width 64 takes a "random" null from a stack address. This is upstream
  nondeterminism; the port mirrors it, and traces avoid it.
- `value < lbound` versus `<=` is not observable. A value equal to the
  lower bound gives a new null equal to the current one.

ABI notes:
- `std::optional<int64_t>` is 16 bytes and travels in two registers: the
  value, then the flag byte.
- `Array::get_chunk` is inline: a pointer-to-member call through
  `m_vtable->chunk_getter`, the `{ptr, adj}` pair at VTable offset 16.
- `find_first<Equal>` builds a `QueryStateFindFirst` on the stack. The probe
  measures its layout (64 bytes). It then calls the `ArrayWithFind::find<Equal>`
  instance that array_with_find.o emits.
- The ArrayInteger vtable has 26 slots in three groups, at address points
  16, 104 and 152. Its typeinfo is a `__vmi_class_type_info` with Array at 0
  and ArrayPayload at `112<<8|2`.

The new trace `int_nulls` does three things:
- It stores each bound value into leaves that hold runs of adjacent nulls:
  0 into an all-null leaf, then 1, 3, 15, 127, 32767, -128 and -32769.
- It stores 0 into a separate leaf that never changes again, because a later
  widening of the same leaf hid the 0 → 1 step.
- It keeps every value below 2^31 - 1.

Negative controls:

| Control | Result |
|---|---|
| create_array without the null slot | caught (5 traces; mixed hangs) |
| upper-bound check `>` | caught by rich_types |
| no extra step when value == bound | caught by rich_types |
| replace_nulls rewrites only slot 0 | caught by int_nulls |
| replace_nulls skips adjacent nulls | caught by int_nulls |
| zero-width step to 2 instead of 1 | caught by int_nulls |
| lower-bound check `<=` | not observable (see above) |

---

## 2026-12-19 — array_backlink.cpp (15 units)

`ArrayBacklink : ArrayPayload, private Array`; the Array base is at offset 8.
Its vtable, typeinfo and destructors are emitted by its callers (cluster.cpp
and six others), so only the eight out-of-line methods are ported.

Format decisions (one slot per object in the cluster):
- `0` means no backlinks; `key << 1 | 1` is a single backlink stored inline;
  an even value is the ref of a `BPlusTree<int64_t>` of origin keys.
- 1 → 2: `BPlusTreeBase::create()`, `set_as_ref(ndx, tree ref)`, then add the
  OLD key, then the new one. The tree gets no parent in this branch.
- Removing from a tree moves the LAST key into the found position and erases
  the last position. When the size was 2, the survivor is read, the tree is
  destroyed and the slot becomes `key << 1 | 1` again.
- `erase(ndx)` destroys the tree with `destroy_deep` before `Array::erase`.

ABI notes:
- `BPlusTree<int64_t>` has an inline constructor. The port builds one in Rust
  stack memory: BPlusTree vptr, `m_alloc`, cached leaf range = -1/-1, and the
  leaf cache (LeafNode = BPlusTreeLeaf + ArrayInteger) with its four address
  points (node 16, array 160, ArrayParent 248, ArrayPayload 296 into
  `_ZTVN5realm9BPlusTreeIlE8LeafNodeE`). It is destroyed with the out-of-line
  `~BPlusTree<long>()` (D1), which ten other objects emit.
- The insert/set/erase/find_first lambdas are written in Rust and passed as
  `FunctionRef {obj, callback}` in two registers. `IteratorControl::Stop` is 1.
- `CascadeState::enqueue_for_nullification` is inline in group.hpp; only this
  object emitted and called it, so it is folded into `nullify_fwd_links`. With
  no Group notification handler (`m_notify_handler.impl == nullptr`) it nullifies
  at once: `ClusterTree::try_get` (32-byte State via sret), `Obj(TableRef,
  MemRef, ObjKey, index)`, then `Obj::nullify_link() &&`. Otherwise it appends a
  40-byte `Link` to `m_to_be_nullified` with libstdc++'s growth rule.
- `TableRef` (16 bytes) and `ObjLink {ObjKey, TableKey}` travel in two registers.

Oracle nondeterminism found while writing the trace: once a single list<links>
holds more than 1000 entries (and for some smaller sizes, e.g. 500), four bytes of
a heap pointer (`a5 7f 00 00`) land in the padding of a 14-element 16-bit array
near the start of the file. The new traces keep the lists at 64 entries, so a
backlink tree with more than one leaf is untraced. To find such leaks, run the
oracle 4+ times on the trace, map each differing byte to its node, and check
whether it falls in the node's padding.

New traces: `backlinks` (each slot transition on its own target object) and
`backlinks_nocompact` (same, keeping the free list, so a leaked tree shows).

Negative controls:

| Control | Result |
|---|---|
| tag bit dropped on first backlink | caught (hybrid aborts) |
| 1 → 2 conversion drops the old key | caught by backlinks |
| remove erases the found slot instead of moving the last key | caught by backlinks |
| no collapse back to a tagged value | caught by backlinks, rich_types |
| tagged remove leaves a value | caught by backlinks |
| erase leaks the tree | caught by backlinks_nocompact only |
| nullify skipped | caught by backlinks, rich_types, rich_nocompact |
| nullify stops after the first list entry | caught by backlinks |
| collapse keeps the tree | caught by rich_types |

## 2026-12-19 — bplustree.cpp (16 units)

Format decisions owned by this unit:

- A tree of more than `REALM_MAX_BPNODE_SIZE` (1000) entries has a
  `BPlusTreeInner` root: an Array with the context flag set whose slot 0 is
  either `elems_per_child << 1 | 1` (compact form, every child but the last
  full) or the ref of an `ArrayUnsigned` of cumulative child offsets (general
  form, one entry per child except the last). The last slot is the tagged total
  tree size `size << 1 | 1`; child refs sit between them.
- The general form appears on the first insert that is not an append. It is
  built by `ensure_offsets`, which creates the offsets array with width chosen
  from `num_offsets * elems_per_child`. Widths converge, because the largest
  value written is that hint, so a wrong hint is not visible in file bytes (see
  controls).
- A leaf split at the end puts the new element alone in a new leaf
  (`split_offset = ndx`). A split mid-leaf moves the tail to the new leaf and
  inserts into the old one (`split_offset = ndx + 1`).
- On erase, a child under 500 entries merges with its right sibling when the
  two together hold fewer than 750 entries. An empty child is destroyed and
  its offset removed (the last offset when it was the last child). A root with
  one child collapses into that child; the old root is destroyed afterwards.

ABI and linking:

- Vtables and RTTI for BPlusTreeNode, BPlusTreeLeaf, BPlusTreeBase and
  BPlusTreeInner are defined in Rust. The abstract ones keep 0 in the D1/D0
  slots and `__cxa_pure_virtual` in pure slots, as the oracle emits them.
  BPlusTreeInner's vtable has three address points (primary, Array at +0x90 with
  offset -16, ArrayParent at +0xd0 with offset -72). Its D1 is empty and its D0
  is `operator delete(p, 200)`.
- `vtable for ArrayUnsigned` is COMDAT in bplustree.o only, and its typeinfo
  in four objects (bplustree, cluster, cluster_tree, query_engine). Both are
  defined in Rust. Without the typeinfo, `--why-extract` showed it pulling
  bplustree.o back in. Use `-Wl,--why-extract=<file>
  -Wl,--allow-multiple-definition` on the hybrid link command (`ninja -t
  commands trace_runner`) to find the culprit symbol fast.
- `create_root_from_ref` returns `unique_ptr<BPlusTreeNode>` via sret.

New traces: `bptree` and `bptree_nocompact` (list<int> of up to 2500 entries;
six objects, one per case: compact appends, mid-leaf split into the general
form, merge + root collapse, merge with offsets and last-leaf destruction,
cross-transaction insert at both ends, and erase-all). Both are
oracle-deterministic over 4 runs. list<int> > 1000 does NOT trip the
list<links> leak. Not covered: a second inner level (> 1,000,000 entries).

Negative controls:

| Control | Result |
|---|---|
| merge threshold 750 → 500 | caught by bptree, bptree_nocompact |
| no root collapse | caught by bptree, bptree_nocompact |
| destroying the last child erases offset 0 | caught by bptree, bptree_nocompact |
| mid-leaf split reports `split_offset = ndx` | caught by bptree, bptree_nocompact, mixed |
| destroyed leaf leaked | caught by bptree, bptree_nocompact |
| compact tag off by 2 | caught by bptree, bptree_nocompact |
| offsets width hint 0 | NOT CAUGHT: equivalent (width converges to the last offset's) |

## 2026-12-19 — node.cpp (17 units)

Format decisions owned by this unit:

- `create_node`: capacity is `max(calc_byte_size(wtype, size, width), 128)`.
  The header is zeroed and then each field is set: inner-B+tree bit 0x80,
  has-refs 0x40 (any type but Normal), context 0x20, wtype bits 3-4, log2
  width bits 0-2, 24-bit size, and capacity stored `>> 3`.
- `Node::alloc`: when the capacity is too small it doubles, capped at
  `max_array_payload_aligned`. If doubling is not enough, it uses the exact
  need rounded up to 8. `calc_byte_len` is called through the vtable.
- `do_copy_on_write`: the copy is `max(byte size, minimum)` rounded to 8,
  plus 64 bytes of slack. The old node is freed after `update_parent`.
- The inline `Allocator::alloc` / `realloc_` throw `LogicError(
  WrongTransactionState)` when the allocator is read-only. The port builds the
  exception the way GCC does (`__cxa_allocate_exception(16)`, the out-of-line
  ctor taking `string_view` as len+ptr in two registers, `__cxa_throw` with
  the D1). With `panic = "abort"` it aborts at the first Rust frame, and no
  trace writes in a read transaction. `REALM_ASSERT_RELEASE(init_size <=
  max_array_size)` is mirrored as `abort()` without the message.
- node.o was the only object to emit `Node`'s vtable, RTTI and D0/D1/D2
  (D0 = delete 56), and `ArrayPayload`'s (D0 = delete 8, three pure slots,
  then the inline `need_spec`/`set_spec` that 65 objects emit). Rust defines
  them all.

New trace: `node_growth` (nocompact). Width-0 lists widened past double their
capacity inside one transaction, doubling growth, and a copy-on-write followed
by a widen. Oracle-deterministic over 4 runs. A panic-probe confirmed the
exact-size path is reached with an unaligned need.

Negative controls:

| Control | Result |
|---|---|
| copy-on-write slack 64 → 56 | caught by 15 traces |
| no doubling | caught by 12 traces |
| initial capacity 128 → 64 | caught by 6 traces |
| width log2 computed wrong | caught (hybrid aborts) |
| exact-size path not rounded to 8 | NOT CAUGHT: believed equivalent, not proven. The slab allocator rounds the block to 8 and free_ sizes by byte size, not capacity; the commit writer appears to drop the in-memory capacity |
| context flag dropped in `create_node` | NOT CAUGHT: equivalent. The only caller (ArrayUnsigned) passes false |

## 2026-12-19 — spec.cpp (18 units)

Format decisions owned by this unit:

- `create_empty_spec` builds a 6-slot `HasRefs` top array. Children are
  allocated in this order: types (`wtype_Bits`), names (`ArrayStringShort`,
  i.e. `wtype_Multiply`), attributes (`wtype_Bits`). Then two zero slots
  (vacant, enum keys), then column keys (`wtype_Bits`). The allocation order is
  in the file.
- `insert_column` inserts at the same index into names (skipped for backlink
  columns), types, attributes and keys, then into enum keys if that array is
  attached and the column is not a backlink.
- `migrate_column_keys` rewrites legacy `col_type_LinkList` (13) keys to
  `col_type_Link` (12), keeping index, attributes and tag:
  `idx | type << 16 | (attrs & 0xFF) << 22 | tag << 30`.
- `erase_column` drops the enum-keys array (and zeroes top slot 4) once every
  remaining entry is 0.

ABI:

- `Spec` is not polymorphic. Its D1/D2 are `ret` (member arrays have trivial
  destructors). Layout: six 112-byte arrays (top, types, names, attr,
  enumkeys, keys) then `m_num_public_columns`, size 680.
- `insert_column(size_t, ColKey, ColumnType, StringData, int)`: the ColKey goes
  in one GPR, ColumnType as an int, StringData in two GPRs, and `attr` on the
  stack.
- The `InvalidArgument(InvalidName, util::format(fmt, name))` throws are built
  the GCC way: a 32-byte `Printable(StringData)`, `format` returning
  `std::string` via sret, the ctor taking `string_view` (len, ptr), then
  `basic_string::_M_dispose()` and `__cxa_throw`.

Coverage:

- diff-test reaches `create_empty_spec`, `init`, and `insert_column` (including
  backlink columns from `schema rich`).
- format-compat reaches `migrate_column_keys` (sync-metadata-v4/5/6). The
  controls below abort the hybrid or are caught there.
- NOT reached by any trace or corpus file (panic-probed): `erase_column`,
  `upgrade_string_to_enum`, and any attached enum-keys array. The trace runner
  has no schema-change verb, and the C API cannot create a string enum column.

Negative controls:

| Control | Result |
|---|---|
| enum-keys slot written as 1 | caught (hybrid aborts) |
| backlink column gets a name | caught (hybrid aborts) |
| names array created `wtype_Bits` | caught by all 22 traces |
| attribute stored as 0 | caught by 16 traces |
| migrated key keeps type 13 | caught by format-compat (sync-metadata-v4/5/6) |
| migrated key not written | caught by format-compat (sync-metadata-v4/5/6) |
| migrated attrs masked 0x7F | NOT CAUGHT: equivalent for these files (no attr bit 7) |

## 2026-12-19 — harness: `query` verb, and diff-test compares query output

Read-only code (find, the query engine, collection lookups) never changes file
bytes, so byte-identity cannot judge it. Every earlier unit recorded its find
paths as "unreachable (queries are not traced)".

- New trace verb `query <T|R> <RQL to end of line>`. It runs the query through
  the C API (`realm_query_parse`, `count`, `find_first`, `find_all`) and
  prints one stdout line: trace line number, count, first match, and every
  match's object key in result order.
- `diff-test` now captures each stack's stdout and fails a trace when the two
  differ ("query output differs"), before comparing bytes.
  `determinism-check` also requires identical stdout across two oracle runs.
  This adds a check and weakens none. Traces without `query` print nothing,
  so their verdict is unchanged.
- New trace `queries`: 600 T rows grouped by integer width per cluster, plus
  40 R objects with nullable ints, lists, sets, dictionaries and links. It runs
  30 T and 27 R queries (comparisons, string operators, BETWEEN/IN,
  SORT/DISTINCT/LIMIT, collection aggregates, link paths, backlink counts).

Oracle finding: queries run in a READ transaction (after the last commit) make
the oracle nondeterministic. Heap bytes land in the padding of two 6-entry
16-bit HasRefs arrays at compaction. Running the same queries inside the last
write transaction is deterministic, so the trace does that.

Evidence the check bites: `ArrayString::get` returning medium strings one byte
short is caught by `queries` only ("query output differs"). Every byte-compared
trace passes with that bug.

Reach today (probed with stderr markers): of the ported find functions, only
`ArrayInteger::find_first_in_range` runs. Its result does not change query
output (three mutations NOT CAUGHT, including "never matches"), so it is only
a pre-check there. `ArrayIntNull::find` is not called. The query engine uses
its own inline templates.

## 2026-12-19 — array_with_find.cpp (19 units)

No file-format decisions: this unit only searches. It is judged through the
`query` verb's stdout comparison.

- Only two out-of-line functions are referenced elsewhere: `first_set_bit` (De
  Bruijn multiply, with `INT_MIN` special-cased to 31) and `first_set_bit64`
  (low word first, else high word + 32). The bit-parallel templates
  (`find_gtlt_fast`, the SSE loops) instantiated in array.o, array_integer.o,
  query.o and array_timestamp.o call them.
- `ArrayWithFind::find<Equal>` is a weak template emitted only by this object.
  Its one caller in the link is the Rust `ArrayIntNull::find_impl`, so the port
  defines it too. It is a scalar scan that makes the same `state->match` calls
  in the same order, with the same `can_match` early-out and the same width-0
  `find_all_will_match` path. That path processes `limit - match_count`
  elements and then returns true even when the limit was hit.
- `ArrayWithFind::find(int, ...)` and `find_all(...)` are referenced by no
  object in the build, so they are dead code and not ported.

New trace `find_bits`: one 256-row cluster per integer width (1, 4, 8, 16, 32
bits, pseudo-random non-negative values), plus sparse-match clusters of width
2 and 4 for `find_gtlt_fast`, and 29 queries. Probes showed `first_set_bit64`
reaching the high word 27 times and the `INT_MIN` case 3 times.

Lesson: a match mask marks each element's top bit, and the index is then
`bit / width`. So a mutation that moves the bit by less than one element is
equivalent ("+31 instead of +32", "INT_MIN → 30 or 29"). Controls must move
the bit by at least one element.

Negative controls:

| Control | Result |
|---|---|
| De Bruijn entries for bits 29/14 swapped | caught by find_bits |
| De Bruijn entries for bits 0/1 swapped | caught by find_bits, queries, int_nulls |
| De Bruijn entries for bits 2/3 swapped | caught by find_bits |
| high word adds 36 instead of 32 | caught by find_bits |
| `INT_MIN` returns 27 | caught by find_bits |
| high word adds 31 / `INT_MIN` returns 30 or 29 | NOT CAUGHT: equivalent (same element after `/ width`) |
| `find<Equal>` skips the last element; will-match path ignores the limit | NOT CAUGHT: not reached. `ArrayIntNull::find_first` is never called by queries (the engine uses its own templates) |

Harness fix (from CodeRabbit review of PR23): comment stripping is now
quote-aware on `query` lines, so a `#` inside an RQL string literal stays in
the query. Other verbs are unchanged. find_bits holds two queries with a quoted
`#`, one followed by a real trailing comment.

## alloc.cpp (20 units)

Two things live here: `Allocator::get_default()` (the malloc-backed
`DefaultAllocator` that free-standing arrays use) and
`Allocator::translate_less_critical()`, the slow path of `translate()`. The
inline fast path calls it whenever a ref is at or above the section's
`lowest_possible_xover_offset`. It then raises that limit past the array, or,
for an array that crosses a 64 MiB section, uses or creates the cross-over
mapping through the virtual `get_or_add_xover_mapping`.

- `DefaultAllocator` is in an anonymous namespace, so its object, vtable and
  RTTI (`N12_GLOBAL__N_116DefaultAllocatorE`, si-class over `Allocator`) are
  local statics in Rust. The object is built at compile time: vptr plus
  all-zero members. The C++ global constructor only sets `m_baseline = 0`.
  The members are atomics, so the static goes into `.data` and C++ can write to it.
- `typeinfo for realm::Allocator` is COMDAT in alloc.o, alloc_slab.o and
  table.o. alloc.o is the first archive member that offers it, so a Rust
  reference to it dragged alloc.o into the link. It is now defined in Rust
  (found with `--why-extract`).
- New layout-probe constants: the size and counter offsets of `Allocator`,
  `section_shift`, the vslots of verify/do_translate/get_or_add_xover_mapping,
  and every `RefTranslation` field (56 bytes).
- `NodeHeader::get_byte_size_from_header` reuses `node::calc_byte_size`.

Negative controls:

| Control | Result |
|---|---|
| slow path returns `addr + 8` | caught (segfault) |
| `mapping_addr + 4096` | caught (segfault) |
| `do_realloc` copies only half the old bytes | caught (segfault) |
| `do_alloc` fills the new block with 0x5a | caught by all 24 traces |
| `do_translate` returns `ref + 8` | NOT CAUGHT: unreached. An abort probe confirms no trace translates a default-allocator ref |
| every array treated as crossing a section | NOT CAUGHT: equivalent. The slab allocator's xover mapping maps the same bytes, which also exercises the xover branch |

Observation: the 0x5a control fails *every* trace. Bytes of malloc'd scratch
nodes reach the file, typically node padding copied verbatim. The oracle is
deterministic only because those bytes are fresh zero pages or repeatable
heap state. This matches the known leaks of heap bytes into padding.

## table_ref.cpp (21 units)

`ConstTableRef`/`TableRef` hold `{ Table*, instance_version }`. A ref is valid
while `Table::m_alloc` (a `WrappedAllocator` at offset 0 of `Table`) still
reports the same `m_instance_versioning_counter`. `operator->`/`operator*`
call `check()`, which throws `InvalidTableRef("null")` or
`InvalidTableRef(table->get_state())`. The refs are trivially copyable 16-byte
values, so `unsafe_create` returns them in RAX:RDX. `get_state()` stays in
C++ (table.cpp). The throw follows the node.rs pattern:
`__cxa_allocate_exception`, then the `LogicError` C2 ctor with a string_view,
then the `InvalidTableRef` vptr is stored, then `__cxa_throw`.

The weak `InvalidTableRef(const char*)` ctor is emitted only by table_ref.o
and referenced by nothing else, so Rust does not define it.

Negative controls:

| Control | Result |
|---|---|
| `check()` inverts the version comparison | caught (realm error 2010 / abort) |
| `TableRef::operator->` returns `table + 8` | caught (abort) |
| `operator bool` ignores the version | NOT CAUGHT: equivalent. An abort probe shows it is reached, but traces never hold a stale ref |
| either `unsafe_create` adds 1 to the version | NOT CAUGHT: unreached (abort probes) |

## obj_list.cpp (22 units)

The only code is the empty `ObjList::~ObjList()`, the key function of
`ObjList`. Rust therefore also defines the `ObjList` vtable (15 slots:
D1, D0, 8 pure virtuals, then `matches`, `get_owning_obj` and
`get_owning_col_key`) and its RTTI (`__class_type_info`, no base).

The three inline virtuals are COMDAT in obj_list.o and table_view.o. A Rust
reference to them extracted obj_list.o, because obj_list.o comes first in the
archive. So they are defined in Rust as well:
- `matches` returns `true`.
- `get_owning_col_key` returns the null ColKey `0x7fff_ffff_ffff_ffff`.
- `get_owning_obj` writes the default `Obj` bytes through sret: zero, then -1
  at 16, then 16 bytes of 0xff at 40.

Negative controls:

| Control | Result |
|---|---|
| D2 aborts | caught: reached by every TableView/collection destructor |
| vtable D1 slot points to D0 | NOT CAUGHT: the base vtable is live only during the base ctor/dtor, and nothing calls a virtual there |
| `get_owning_obj` key 5 / `matches` false | NOT CAUGHT: derived classes override or never call them in traces |

This unit is linkage, not format: the only reached code is the empty destructor.

## array.cpp (23 units)

This is the core integer array: every node in the file goes through
`create`, `insert`, `set`, `truncate`, `move`, `do_write_shallow/deep`, `clone`
and `update_width_cache_from_header`. It is fully in Rust now.

- **Per-width dispatch.** `Array::m_getter` and `m_vtable` hold Itanium
  pointer-to-member-functions (`{fnptr, adj = 0}`, 16 bytes) into a
  `VTable { getter, chunk_getter, setter, finder[4] }` (112 bytes, offsets
  probed). In C++ these are guarded function-local statics; Rust builds one
  per width as a plain `static` (`w0` … `w64`). Other TUs call `get(ndx)` and
  `find<cond>()` inline through these, so the layout matters as much as a
  file format.
- **Widening order.** `insert` saves the old getter before `alloc()` widens,
  moves elements above `ndx` from the top down with the old getter, and
  rewrites elements below `ndx` only when it expanded. When byte-sized and not
  expanding it uses `copy_backward`. `do_ensure_minimum_width` rewrites
  everything top-down.
- **Finders.** `find_vtable<cond, W>` is `ArrayWithFind::find_optimized`. The
  C++ uses SSE and 64-bit bit hacks, but every path calls `state->match` once
  per matching index, in ascending order, and stops on false, so a scalar
  loop is equivalent. The `can_match`/`will_match` early-outs and
  `find_all_will_match` (bounded by limit − match_count) are mirrored exactly.
  Overload choice:
  - Equal/NotEqual always call `match(index)`, as `compare_equality` does.
  - Greater/Less call `match(index, Mixed(v))`. The C++ mixes both forms by
    position and CPU, but the two forms differ only for aggregate states
    without `m_source_column`, where the one-argument form would crash in C++.
  - `Mixed` is 24 bytes and trivially copyable, so it is passed on the stack.
- `sum`, `count`, `get_chunk`: the C++ uses SIMD and popcounts; the values
  are the same as scalar loops.
- `lower_bound`/`upper_bound`: the C++ unrolls 3 identical steps; Rust uses
  one loop with the same probe sequence.
- `QueryStateFindAll<std::vector<ObjKey>>::match` does a libstdc++
  `push_back`, growing to `size + max(size, 1)` via `_Znwm`/`_ZdlPvm`.
- The `QueryStateBase` vtable has zero D1/D0 slots in the C++ (abstract
  base), so it does here too. `match_pattern` is COMDAT in 5 objects and
  defined here, because array.o comes first in the archive.
- The layout probe gains the `Array::VTable` layout, the `cond_*` enum, the
  `match(size_t, Mixed)` and `ArrayWriterBase::write_array` vslots, the
  QueryState sizes and `m_keys` offsets, `type_InnerBptreeNode`,
  `Array::initial_capacity` and `type_Int`.
- node.rs header helpers and `alloc::get_byte_size_from_header` became `pub(crate)`.

Reachability: marker probe over all traces. Unreached: `set_type`, `clone`,
`_mem_usage`, `upper_bound_int`, `count`, `truncate_and_destroy_children`,
`QueryStateFindAll<IntegerColumn>::match`. `sum` is reached, but its result
never reaches the file or the query output.

Negative controls:

| Control | Result |
|---|---|
| `bit_width` 16→32 boundary at `>> 16` | caught by big_strings |
| `create` capacity +8 | caught by 16 traces |
| write checksum `AAAB` | caught by every trace |
| `truncate(0)` keeps the width | caught by bptree_nocompact, rich_types |
| Greater finder uses `>=` | caught by find_bits (query output) |
| `lower_bound` uses `<=` | caught by backlinks, binary_upgrade |
| `insert` copy_backward one element short | caught (corrupt file) |
| `get_two` swapped | caught (abort) |
| `move(dst, ndx)` allocates one extra slot | caught by bptree |
| `find_first` on a 1-element range returns not_found | caught (segfault) |
| `upper_bound` strict | NOT CAUGHT: unreached |
| `sum` +1 | NOT CAUGHT: result unobserved (the `query` verb prints no aggregates) |

## string_data.cpp (unit 24)

Pure code with no C++ references, so `string_data.rs` is compiled into `cargo test` too.

- `matchlike` and `matchlike_ins` mirror the C++ backtracking matcher, including the
  wrapping `pattern.size() - 1` and the `?` skip over UTF-8 continuation bytes
  (`(b & 0xc0) == 0x80`). The C++ `char` is signed, but `& 0x80` and `& 0xc0` give the
  same answers on `u8`.
- `cityhash_64` and `murmur2_32` are the libc++ hashes. One trap: in `hash_len_0_to_16`,
  `a << 3` is computed in `uint_least32_t` and truncates *before* it is added to `len`.
- `load4`/`load8` are `memcpy` into a native integer, so they use native-endian reads.
- `murmur2_or_cityhash` is CityHash64 on 64-bit targets.

New trace `queries_like`: 27 LIKE and LIKE[c] queries covering multi-star
backtracking, a trailing star, `?` over 1- to 4-byte UTF-8 characters, and the
case-folded alternate pattern. It is judged by query stdout, and the oracle is deterministic over 8 runs.

Reachability: `matchlike` is reached by queries and queries_like. `matchlike_ins` is
reached through `string_like_ins` (unicode.cpp) by LIKE[c]; the mutation control
below proves it. The marker script skips it because its signature spans several lines.
The hashes are NOT reached by any trace: in v14, dictionaries are sorted by key rather
than hashed, and the only `unordered_map<Mixed>` is in object-store sectioned results.
Their evidence is instead a direct cross-check. A throwaway program
linked against the oracle's `string_data.cpp.o` printed murmur2_32, cityhash_64 and
murmur2_or_cityhash for lengths 0..300 over unaligned data. The Rust output was
byte-identical, and that range covers every CityHash length class and the 64-byte loop.

Negative controls:

| Control | Result |
|---|---|
| `matchlike_ins` ignores the alternate at p2 == 0 | caught by queries_like |
| `?` continuation mask 0xc0→0xe0 | caught by queries_like |
| end-of-text trailing-`*` rule disabled | caught by queries_like |
| backtrack never pops at end of text | caught (segfault) |
| backtrack advances by 2 | caught (hybrid hangs on queries) |

## unicode.cpp (unit 25)

This unit holds the case-insensitive string predicates behind `[c]` queries.
`case_map` is also used by the string search index, but the trace runner
creates no index.

- `case_map` returns `util::Optional<std::string>` (40 bytes, engaged flag at
  32) through sret. The `IgnoreErrors` overload returns `std::string` (32 bytes).
  Rust builds the libstdc++ SSO string in place. The probe now records the
  `StdString_*` layout by scanning live objects, because the std headers come
  before the `private`→`public` define. It also records `OptionalStdString_*`.
- **Heap behaviour is mirrored on purpose.** `std::string::resize(n)` from empty
  allocates `operator new(cap + 1)` with cap = 30 when 15 < n < 30, and cap = n
  otherwise. The string is filled in place, freed on failure, and
  `string_like_ins(text, pattern)` builds and destroys its two strings in C++
  order. Why: `Array::do_write_deep` builds hasrefs nodes in **malloc'd**
  memory (the DefaultAllocator) at compaction and writes their padding to the
  file. Recycled heap chunks therefore reach the file, and a different
  allocation sequence in the hybrid could produce different bytes.
- `contains_ins` computes `p - needle_size + 1` in size_t, which wraps and then
  comes back when p == last_char_pos. Rust's overflow checks aborted the hybrid
  on that line, so it now uses wrapping arithmetic. Only some data
  reaches it, because the first byte must match the needle's last character.
- `char` and `bool` parameters are taken as `i32` and truncated. GCC does not
  extend sub-int arguments, and rustc's `u8`/`bool` assume extension.

**Trace `queries_case` and the oracle heap leak.** The arrays involved are the
6-entry 16-bit hasrefs arrays: T's cluster and its table arrays, each with 4
padding bytes. At compaction they are built in malloc'd 128-byte chunks, and
whatever the chunk held before can land in the padding. Whether a heap pointer
lands there depends on the exact heap history. That history includes the trace
runner's line reads, so adding comment lines to the trace flipped the result.
The committed trace was found by search. It is deterministic over 12 or more
runs, and the hybrid matches it. Its header must stay at 6 lines: **re-run
`det_probe.sh` after any edit to the file.** The fixable root cause is upstream
(`do_write_deep` not zeroing its node), so the trace is pinned instead.

Reachability: the marker probe reaches `case_map(Optional)`, `equal_case_fold`
and `string_like_ins(3)`. Controls show `contains_ins` is reached; the marker
script skips it because its signature spans several lines. Unreached:
`sequence_length`, `utf8value`, `search_case_fold` (the query engine takes the
`contains_ins` fast path), `string_like_ins(2)` and the `IgnoreErrors`
`case_map`.

Negative controls:

| Control | Result |
|---|---|
| `contains_ins` skips one byte too far | caught by queries_case |
| `case_map` upper-cases U+00F7 (÷) | caught by queries_case |
| `contains_ins` `p - n + 1` with overflow checks | caught (hybrid abort) before the fix |
| `equal_sequence` stops comparing after one continuation byte | NOT CAUGHT: equivalent. The byte-wise first pass already matched every byte, and case_map maps only 2-byte Latin-1 letters, which share their lead byte |
| `search_case_fold` returns 0 when not found | NOT CAUGHT: unreached |
| `sequence_length` + 1 | NOT CAUGHT: unreached |

## utilities.cpp (unit 26)

- `sse_support` / `avx_support` are exported writable data (`static mut i8 = -1`),
  because the C++ headers read them inline (`sseavx<N>()`).
- `cpuid_init` mirrors the GCC build: CPUID leaf 1 ECX, and the `xgetbv`
  AVX check is compiled in (`!defined __clang__ && __GNUC__`).
- `fastrand` keeps its process-wide state behind a Rust `Mutex`, which stands
  in for `util::Mutex fastrand_mutex`. Its static initializer and
  `util::Mutex::~Mutex` are not needed: the C++ object is no longer linked, and
  the weak `Mutex` D1/D2 come from other objects.
- `platform_timegm(tm)` takes the 56-byte `struct tm` by value (passed in
  memory). It mirrors the C++ truncation of `time_t` to `int32_t`, so RQL dates
  after 2038-01-19 wrap negative. The trace `queries_ts` pins that with a query
  on a 2040 date.

New trace `queries_ts`: RQL timestamp literals (`@` form through timegm, `T`
form not). Stored seconds stay below 2^31-1. At 2^31-1 and above, the oracle's
nullable-int null value is random, which is the known rule. Trace rows 6 and 7
first tripped it.

Reachability: `cpuid_init` is reached by every trace and `platform_timegm` by
queries_ts. Unreached: `fast_popcount32/64` (array.rs sums with `count_ones`),
`fastrand`, `FastRand::operator()` and `millisleep` (DB waits).

Negative controls:

| Control | Result |
|---|---|
| `platform_timegm` without the int32 truncation | caught by queries_ts |
| `platform_timegm` + 1 | caught by queries_ts |
| `cpuid_init` reports no SSE | NOT CAUGHT: equivalent (scalar and SSE finders agree) |

## impl/output_stream.cpp (unit 27)

`_impl::OutputStream` is the `ArrayWriterBase` that `Group::write` streams a
realm through, and compaction writes every node of every trace's final file
with it. Three members are out of line: `write`, `write_array` and `do_write`.
The vtable, typeinfo and inline destructors are emitted by every includer (71
objects), so Rust does not define them.

- `write_array` writes the 4-byte checksum in place of the header's first word,
  then `data + 4`. It returns `m_next_ref` from *before* the advance.
- Layout probe: `OutputStream` is 24 bytes, `m_next_ref` is at 8, and `m_out`
  (a reference, found by scanning a live object) is at 16. The probe also gains
  `sizeof(std::overflow_error)`.
- Deviation, on an untraceable path: on `m_next_ref` overflow it throws the base
  `std::overflow_error`, not `util::overflow_error`, which is
  `ExceptionWithBacktrace<...>`. No catch site names the derived type. An
  ostream exception unwinding through Rust aborts (`panic=abort`).

Negative controls:

| Control | Result |
|---|---|
| checksum ^ 1 | caught by every trace |
| `write` advances `m_next_ref` 8 bytes too far | caught by every trace |
| `write_array` returns the ref after the advance | caught by every trace |

## object_id.cpp (unit 28)

- `ObjectId` (12 bytes) and `std::array<uint8_t, 12>` are returned in RAX:RDX.
  `Timestamp` (16 bytes, trivially copyable) is passed and returned in two
  registers. C1/C2 constructors are exported as separate thin wrappers.
- `ObjectId(StringData)` calls libc `strtol` per byte pair, exactly as the C++
  does. This keeps strtol's behaviour on input that the compiled-out assert
  would have rejected (leading space, sign, `0x`).
- `to_string` returns `std::string{buffer, 24}`, which is a heap string with
  capacity exactly 24. The new helper `unicode::std_string_from_bytes` mirrors
  `_M_construct`.
- `g_gen_state` (from `std::random_device`) is lazily initialised from
  `getrandom` rather than by a static initializer. It is random either way.

New trace `queries_ids`: `oid(...)` and `uuid(...)` literals, mixed-case hex,
equality, ordering, IN lists and null. It also prepares coverage for uuid.cpp.

Reachability: `ObjectId(StringData)`, `ObjectId(const ObjectIdBytes&)` and `hash`
(an IN list builds a hash set) are reached. Unreached: `is_valid_str` (the
parser checks the shape itself), `gen`, the `Timestamp` constructor,
`get_timestamp`, `to_string` and `to_bytes`.

Negative controls:

| Control | Result |
|---|---|
| parsed byte 11 flipped | caught by queries_ids |
| bytes constructor flips bit 7 of byte 0 | caught by fixed_bytes, mixed, queries_ids, rich_types |
| `hash` over 11 bytes | NOT CAUGHT: equivalent (any consistent hash gives the same set results) |

## uuid.cpp (unit 29)

- `InvalidUUIDString` is a header-only `std::logic_error` subclass. Only uuid.o
  emits its vtable `{0, typeinfo, D1, D0, logic_error::what}`, its
  `__si_class_type_info` RTTI (base `std::logic_error`) and its destructors, so
  they are defined in Rust. The probe gains `InvalidUUIDString_SIZE` (16).
- The throw follows GCC's order: allocate, `Printable(init)`, `util::format`,
  `logic_error` C2 constructor, store the derived vptr, dispose the temporary,
  `__cxa_throw` with D1. The constructors are `extern "C-unwind"`, but
  `panic=abort` still aborts the unwind.
- `to_string` starts from `std::string ret(null_uuid_string)`: a heap string
  with capacity exactly 36 (`std_string_from_bytes`). `to_base64` resizes an
  empty string to 24, which gives capacity 30 (`std_string_init_resized`, now
  `pub(crate)`). It then calls the C++ `util::base64_encode` with two Spans in
  four registers.
- `is_valid_string` mirrors the loop quirk: at a hyphen position, `++i`
  happens *before* the hex check, so hyphens are skipped without being checked.

Reachability: `UUID(StringData)` and `is_valid_string` are reached through
queries_ids. Unreached: `to_string`, `to_base64` and the throw.

Negative controls:

| Control | Result |
|---|---|
| `parse_xdigit('A'..'F')` off by one | caught by queries_ids |
| high nibble `<< 3` | caught by queries_ids |
| `is_valid_string` rejects 'e' after the 2nd hyphen | NOT CAUGHT: no traced literal has 'e' there. The rejection path is untraced |

## query_value.cpp (unit 30)

`TypeOfValue` (`{int64_t m_attributes}`) is the value behind RQL `@type`.

- `attribute_map` is a static Rust table in the C++ order, not a heap
  `std::vector` built at startup. `get_single_from` still resizes a
  `std::string` like the C++ does, because it runs during queries, before
  compaction (see the heap-leak notes under unicode.cpp).
- `std::string_view` is passed as `{len, ptr}` in two registers.
- Throws `query_parser::InvalidQueryArgError`. Its vtable and typeinfo come from
  the parser library, so Rust runs the `InvalidArgument` C2 constructor, then
  stores the vptr. The probe gains `TypeOfValue_SIZE`,
  `InvalidQueryArgError_SIZE`, `ErrorCodes_InvalidQueryArg` (3015) and
  `type_List`/`type_Dictionary`.
- `REALM_ASSERT_RELEASE` failures abort without `util::terminate`'s message,
  and `to_string` skips the C++ temporaries. Both are off the traced paths.
- `@type` on a typed (non-Mixed) column does not parse in this version
  (error 1009), so `TypeOfValue(ColKey)` is unreachable from RQL.

New trace `queries_type`: `mix.@type` against every tag spelling class
(case-insensitive, aliases, numeric/collection unions, IN, null).

Reachability: the `Mixed`, `string_view` and `int64_t` constructors are
reached. Unreached: `ColKey`, `DataType`, `matches(Mixed)` (the query engine
uses the inline overload) and `to_string`.

Negative controls:

| Control | Result |
|---|---|
| no lower-casing | caught (unknown-tag throw aborts the hybrid) |
| `numeric` without float | caught by queries_type |
| Mixed type 9 (float) misread | caught by queries_type |

## util/base64.cpp (unit 31)

This unit is pure code, so it is also compiled into `cargo test`, except the
`operator new` part of `base64_decode_to_vector`.

- `Span<T>` is passed as `{data, size}` in two registers. `std::optional<size_t>`
  returns in RAX:RDX. `std::optional<std::vector<char>>` goes through sret: the
  probe now records size 32, engaged at 24, and `{begin, end, cap}` order.
- `base64_decode_to_vector` mirrors the vector's heap use: `operator new(max)`
  plus zero-fill, freed on failure. `resize` to a smaller size moves only `end`.
- The decode table accepts '-' and '_' as aliases of '+' and '/', but the RQL
  lexer only admits `[A-Za-z0-9/+=]` inside `B64"..."`.

New trace `queries_bin`. A decoded `B64"..."` literal is a *string*, and
comparing it with a binary property fails to parse (error 1009), so the trace
compares against the string property `os`. It covers padded and unpadded
literals, `+` and `/`, BEGINSWITH, ENDSWITH and CONTAINS.

Reachability: `base64_decode` is reached by queries_bin. Unreached:
`base64_encode` (its only callers are UUID::to_base64 and sync) and
`base64_decode_to_vector` (bson).

Negative controls:

| Control | Result |
|---|---|
| 2-byte tail `>> 3` | caught (parse fails: malformed UTF-8) |
| unpadded rule `extra > 2` | caught (parse fails: invalid base64) |
| 'o' decodes as 41 | NOT CAUGHT: no traced literal contains 'o' |
| encoded size + 1 | NOT CAUGHT: encode is unreached |

## impl/transact_log.cpp (unit 32)

Found by a gdb reach scan: one temporary breakpoint on every `T` symbol of each
linked, unported queue unit, then every trace run under the oracle. Reached:
transact_log, link_translator, collection, collection_parent, util/to_string,
util/thread, util/file_mapper. Not reached: status.cpp (an error `Status` is
built only when an exception is thrown, and the trace runner never catches one),
util/time, util/demangle, util/memory_stream, exceptions.cpp and others.

The transaction log reaches the file (in-realm history), so its integer
encoding is format: 7 bits per byte, high bit means "more", and the sign goes
in bit 6 of the last byte as `-(v+1)`. Unsigned `encode_int<T>` stops after
`(digits + 7) / 7` bytes: 5 for `unsigned` (TableKey), 10 for `size_t`.

- `TransactLogEncoder` is `{ TransactLogStream& m_stream; char* free_begin;
  char* free_end; }`, 24 bytes. `transact_log_reserve` sits at vtable byte 16.
  The probe reads it from an Itanium pointer-to-virtual-member (`1 + offset`).
- `reserve(n)` sizes are mirrored (`max_size_list`: 1 for an `Instruction`, 10
  for any other number), even though no trace shows a difference when they
  change. The stream's growth policy is free to absorb it.
- The weak `append_simple_instr<...>` instances are inlined, not exported.
  Every other user emits its own copy.
- `parser_error` throws `realm::Exception`. `Exception`'s vtable, type_info and
  destructor are weak (emitted in many objects), so naming them from Rust could
  pull in an arbitrary archive member. Instead, construct the exception through
  the strong out-of-line constructor and read the type_info from `vptr[-1]` and
  D1 from `vptr[0]`.
- `encode_string` has no caller in v14 (strings go through the inline
  `append_string_instr`).

Reachability: select_table and select_collection with a one-element path are
reached by every trace. Unreached: by-path selection (needs nested collections,
which the runner cannot build), negative integers, encode_string and
parser_error.

Negative controls:

| Control | Result |
|---|---|
| select_table `levels` = 1 | caught by every trace |
| TableKey + 1 | caught by every trace |
| collection `col_key ^ 1` | caught (9 traces) |
| collection ObjKey + 1 | caught (9 traces) |
| encode_string flips first byte | NOT CAUGHT: no caller |
| by-path salt + 1 | NOT CAUGHT: unreached |
| reserve 1 instead of 21 | NOT CAUGHT: the stream's growth absorbs it |
| continuation test `>> 7` | NOT CAUGHT: no traced value in 64..127 |

## util/to_string.cpp (unit 33)

`util::format` runs in every trace: `BackupHandler::cleanup_backups()` (from
`DB::open`) builds backup names like `<path>.v23.backup.realm`. It also
formats `" ref %1"` strings. Neither string reaches the `.realm` file or
stdout, so the trace gate sees only the heap traffic. That traffic matters,
because the heap leak in `do_write_deep` can carry heap history into the file.

- The streams are libstdc++'s own. GCC inlines `std::stringstream`'s
  constructor into the C++. Rust calls the out-of-line `C1Ev`/`D1Ev`/`str()`
  that libstdc++.so exports for the `char` instantiation, which is the same
  header code, so allocations match.
- Layout probe: `Printable` (24 bytes, union at 8, string_view stored as
  `{len, ptr}`), `std::stringstream` 392 bytes (ostream at 16, basic_ios at
  128), `std::ostringstream` 376 bytes (ostream at 0, basic_ios at 112), and the
  ios_base fields `_M_width` 16, `_M_exception` 28 and `_M_streambuf_state` 32,
  found by scanning live objects. For an arbitrary `std::ostream&`, the
  basic_ios base comes from the vbase offset at `vptr[-3]`.
- `out << char` is libstdc++'s inline: `__ostream_insert(&c, 1)` when a width
  is set, otherwise `put(c)`. `std::quoted(string_view)` builds a temporary
  `ostringstream` and inserts its `str()`; Rust mirrors that, temporaries
  included.
- `imbue` returns the old locale by value (sret), and the C++ destroys it
  immediately.
- The file-static `locale_classic` is dropped. Rust passes
  `std::locale::classic()` straight to imbue, which copies it.

Extra evidence beyond the gate: a gdb script stopped every
`format[abi:cxx11]` call, ran `finish`, and logged the returned string, for
all traces on both stacks. 371 strings, identical.

Reachability: `format` (both overloads) and the String/Uint cases of `print`
are reached. Unreached: `str()`, `print_all`, the quoted path, and the
StringData constructor (only error paths build those).

Negative controls:

| Control | Result |
|---|---|
| 40 extra chars written before each `%` | caught (`mixed`: heap history reaches the file) |
| unquoted string arg loses its last byte | NOT CAUGHT by the gate; the gdb string log catches it |
| Uint printed ×100000 | NOT CAUGHT by the gate (only `" ref %1"` strings, not in the file) |

## Infrastructure: C++ exceptions cross Rust frames (`make unwind-check`)

CodeRabbit found this on PR38, and a standalone probe confirmed it. With
`panic = "abort"`, a C++ exception that unwinds into a Rust frame aborts the
process (status 134), even when the frame is `extern "C-unwind"`. That covers
every ported unit that calls C++ that can throw (operator new, stream members,
`Printable` callbacks) and the units that throw C++ exceptions themselves
(uuid, query_value, transact_log). The traces cannot see this, because the
trace runner never catches.

- The workspace profile is now `panic = "unwind"`.
- `src/panic_abort.rs` installs a panic hook from `.init_array` that prints
  the message and aborts. Rust panics (overflow checks included) still never
  unwind, so a C++ `catch (...)` cannot swallow them. The closure captures
  nothing, so its `Box` is zero-sized and no allocation happens at load time,
  which matters for the heap-leak hazard.
- `to_string.rs` now keeps its C++ temporaries (the streams, the `str()`
  copy, the old locale from `imbue`) in `CxxObj` guards. They are destroyed
  exactly once, in C++ order, on return or during unwinding.
- New check, `make unwind-check` (part of `make verify`). It links
  `migration/checks/unwind/unwind_probe.cpp` with the crate ahead of the C++
  archives, as the hybrid does. It catches a callback exception through
  `util::format`, `realm::Exception` from `TransactLogParser::parser_error`,
  and `InvalidQueryArgError` from `TypeOfValue`. It also checks `format` and
  `Printable::str` output, which no trace sees. Under the old profile it fails
  with `terminate called after throwing an instance of 'std::runtime_error'`.

## util/file_mapper.cpp (unit 34)

Every trace maps, remaps, syncs and unmaps its file through these wrappers, so
the success paths are on the gate. The error paths cannot be reached by a
trace. `make unwind-check` is now differential to cover them: the probe is
built against the oracle and against the hybrid, and the two stdouts must be
identical. The probe provokes each throw site (bad fd, a 2^62-byte anonymous
map, `munmap(p, 0)`, msync of an unmapped page, mmap_fixed with a bad fd) and
prints the exception type, code and `what()`.

- `FileAttributes` is `{int fd; AccessMode access; EncryptedFile* encryption}`,
  16 bytes. The unique_ptr reset deletes the old `EncryptedFileMapping`
  (non-virtual D1 + sized delete of 72 bytes) after storing the new pointer.
- The encrypted branch's `ScopeExitFail` becomes a Rust guard that munmaps on
  unwind and is forgotten on success.
- Exception construction:
  - `AddressSpaceExhausted` and `SystemError` use the strong `RuntimeError`
    constructors, and the vptr is set to the derived vtable + 16. Their
    vtables and type_info are `V` symbols, but only exceptions.cpp.o defines
    them, and the hybrid links it anyway, so naming them pulls nothing new.
  - `SystemError(int, msg)` builds `format("%1: %2 (%3)", msg,
    generic_category().message(err), err)` into a `Status` via
    `ErrorInfo::create`, then calls `RuntimeError(Status&&)`, then
    `~Status` (bind_ptr unbind).
  - `std::system_error` is `runtime_error(what + ": " + message)` plus
    `_M_code` at offset 16. The cxx11 `error_category::message` is at vtable
    byte 32 (after D1, D0, name and the COW-ABI `_M_message`).
- Messages are built in Rust and copied into one `std::string`. The texts
  match (unwind-check), but the C++'s intermediate string temporaries are not
  mirrored. Only error paths are affected.
- `mmap_fixed` returns `MAP_FAILED` as is, as the C++ does: it throws only when
  the kernel maps at a different address.

Negative controls:

| Control | Result |
|---|---|
| file mapped `PROT_READ` only | caught (SIGSEGV, every trace) |
| `MAP_PRIVATE` instead of `MAP_SHARED` | caught: the hybrid hangs on smoke (run stopped by hand) |
| round_up_to_page_size one page too far | caught: the hybrid hangs on smoke (run stopped by hand) |
| `"munmap() failed!"` text | caught by unwind-check (oracle/hybrid diff) |
| ENOMEM not treated as a memory error | caught by unwind-check (wrong exception type and text) |

Tooling note: a control that makes the hybrid hang keeps `negative_control.sh`
running forever. Stop the runner and the script, then restore the file by hand
from a backup, because a killed script does not restore it.

## Infrastructure: half-built exceptions are freed (`src/cxx.rs`)

Carried over from a minor CodeRabbit finding on PR40. A C++ throw expression
frees its `__cxa_allocate_exception` storage, and destroys the argument
temporaries, if constructing the exception object throws. The Rust throw
helpers did neither.

- `cxx::PendingException` owns the storage. Its Drop calls
  `__cxa_free_exception`, and `throw()` forgets the guard just before
  `__cxa_throw`. All 13 throw sites in the crate use it: alloc, array, node,
  output_stream, query_value, spec, table_ref, transact_log, uuid, and the 4
  in file_mapper.
- `cxx::CxxObj` (moved here from to_string) and `StdStringObj` guard the
  message strings in spec, uuid and file_mapper. A `StatusGuard` in
  file_mapper unbinds the `Status` if `RuntimeError(Status&&)` throws.
- These paths need a `bad_alloc` in the middle of throwing, which no check
  can provoke. `make verify` (including the differential unwind-check, which
  throws through several of these helpers) shows the normal paths still
  behave.
- Pitfall that unwind-check caught while this was written: `drop(guard)` moves
  the guard before dropping it. A short `std::string` points into its own
  buffer, so the moved copy looked like a heap string and `free()` aborted.
  Destroy guarded objects in place with `CxxObj::destroy()`.

## util/thread.cpp (unit 35)

Reached by every trace: `DB` sets up its process-shared, robust mutexes and
condition variables through `Mutex::init_as_process_shared`,
`RobustMutex::low_level_lock` / `is_valid` and `CondVar(process_shared_tag)`.
The rest are error paths of the header-inline lock and wait code.

Build configuration, read off the oracle object rather than the source:
- Robust and process-shared pthreads are on (glibc >= 2.12), so the
  `EOWNERDEAD` / `ENOTRECOVERABLE` cases exist.
- `Thread::set_name` is `ret` and `Thread::get_name` is `return false`: the TU
  is compiled without `_GNU_SOURCE` or `REALM_HAVE_PTHREAD_{SET,GET}NAME`. The
  port mirrors the stubs. Check the disassembly before porting an `#if` maze.
- Assertions are off, so `REALM_ASSERT(r == 0)` disappears.

Port notes:
- `REALM_TERMINATE` prints `__FILE__:__LINE__` first. CMake compiles by
  absolute path, so the crate now has a `build.rs` that exports
  `REALM_UPSTREAM_SRC` (`<repo>/upstream/src/realm`, derived lexically from
  the crate's location). The line numbers are upstream's. **Under ccache with
  `CCACHE_BASEDIR` (CI), `__FILE__` is rewritten relative to the compile
  directory: `../../upstream/src/realm/...`.** The first CI run failed on
  exactly that, so build.rs mirrors it when `CMAKE_CXX_COMPILER_LAUNCHER`
  names ccache and the source is under the base.
- `RobustMutex::NotRecoverable` (vtable, RTTI, D0/D1/D2, `what`): thread.o is
  the only definer, so they are defined in Rust.
- **`util::bad_alloc` (`ExceptionWithBacktrace<std::bad_alloc>`) has two
  definers, thread.o and demangle.o, and thread.o comes first in
  librealm.a.** Referencing its vtable from Rust extracted thread.o
  (duplicate symbols). Its base `detail::ExceptionWithBacktraceBase` has
  vtable and RTTI whose first definer is output_stream.o (already ported), so
  referencing those extracted output_stream.o. All of them are defined in
  Rust: the `__vmi_class_type_info` (two public bases, offset_flags 0x2 and
  0x802), the two-group vtable (the secondary group at byte 48 has offset-to-top
  -8 and the `message` thunk), D0/D1/D2, `what` (`materialize_message` on the base) and `message`.
  Rule: for a weak symbol, check the first definer in archive order, not only
  the number of definers.
- The throw builds the object as GCC inlines the constructor: both base
  vptrs, `Backtrace::capture()` (sret) into offset 16, the flag, an empty SSO
  string, then the most-derived vptrs.
- `std::system_error` reuses file_mapper's `throw_std_system_error`.

unwind-check (differential) now covers this unit: robust-mutex owner death
(`EOWNERDEAD` through lock and trylock, recovery, unrecoverable state and
`NotRecoverable` from lock, trylock and `handle_wait_error`), every
init/attr_init error (`util::bad_alloc` by type and `message()`, since
`what()` carries a backtrace, and `std::system_error`), and every
`REALM_TERMINATE`. Those run in a forked child, and the probe compares the
first stderr line and the signal. The probe also prints `typeid(e).name()`
for every exception now (PR40 review).

Negative controls:

| Control | Result |
|---|---|
| `low_level_lock` reports a dead owner on success | not caught by traces: `DB` runs recovery, which writes nothing |
| `is_valid` inverted | not caught by traces |
| `is_valid` does not unlock after a successful trylock | caught: the hybrid hangs (run stopped by hand) |
| EPERM text with a space after the colon | caught by unwind-check |
| ENOMEM not mapped to `util::bad_alloc` | caught by unwind-check |
| trylock `EOWNERDEAD` returns 1 | caught by unwind-check |
| `destroy_failed` line 165 | caught by unwind-check |

## util/interprocess_condvar.cpp (unit 36)

Found by a wider reach scan: gdb `tbreak` on every T symbol of 29 linked,
unported units, run under the oracle for all 30 traces. Reached units, by
hits: replication, index_string, interprocess_condvar, decimal128, mixed,
sort_descriptor, dictionary, table_view, history, list, set.

`REALM_CONDVAR_EMULATION` follows robust-mutex emulation and is off on Linux.
So `InterprocessCondVar` is only `CondVar* m_shared_part` (8 bytes, probed),
and every named-pipe path is compiled out. What is left:
- ctor, `close()`: store `nullptr`. The destructor calls `close()`, but the
  oracle's destructor is a bare `ret` (dead store), so it is empty here too.
- `set_shared_part(SharedPart&, std::string x3)`: the strings are by value,
  which means by invisible reference. The caller owns them, so they are
  ignored.
- `init_shared_part`: placement-new `CondVar(process_shared_tag)`, which goes
  straight to thread.rs.
- `wait`: the header-inline `CondVar::wait(RobustMutex&, [] {}, tp)`. It
  returns on `ETIMEDOUT`, sends other errors to `handle_wait_error`, then runs
  the empty recovery and `mark_as_consistent`. `InterprocessMutex::m_shared_part`
  is at 0 (probed).
- `notify_all`: `pthread_cond_broadcast`.

unwind-check drives it the way DB does. It checks attach and detach, an
expired deadline (`ETIMEDOUT` returns with the mutex held), and a waiter
thread woken by `notify_all`. Pitfall: waiting on a robust mutex the thread
does not own hangs on glibc; it does not return `EPERM`. Do not put that
case in the probe.

Negative controls:

| Control | Result |
|---|---|
| `set_shared_part` does not store the pointer | caught (SIGSEGV in diff-test) |
| `init_shared_part` skips the `CondVar` init | not caught: zeroed lock-file memory is a valid default condvar |
| `ETIMEDOUT` not treated as a normal return | caught by unwind-check (terminate) |
| `close()` keeps the pointer | caught by unwind-check |

## decimal128.cpp (unit 37)

All 47 T symbols of the unit are in `src/decimal128.rs`: every ctor (default,
double + RoundTo, int/int64/uint64, Bid32, Bid64, Bid128+exp+sign, StringData,
null), `nan`, `is_null`, `is_nan`, `to_int`, the comparisons, `* / + -` and
their assign forms, `is_valid_str`, `to_string`, `to_bid32`, `to_bid64`,
`unpack`, and the free `operator==(Bid32, Bid32)`. The Intel `__bid128_*`
library functions stay in C (they are in other archive members) and are
called by name.

- `Decimal128(double)` inlines `binary64_to_bid128` (static in the unit), so it
  is ported. Its six tables (`decimal128/tables.rs`) were extracted from the
  upstream source and checked byte-for-byte against the `.rodata` of the
  oracle's `decimal128.cpp.o`. The 128x256 and 256x256 products use an exact
  u128 schoolbook multiply; the C++ macros produce the same exact product.
  `r.w[0] = t_prime.w[4] + 1` has no carry out, as in the C++. Shifts use
  `wrapping_shl/shr` because the C++ `shrd` takes counts of 64 as no-ops.
- The rounding mode is the TLS `__bid_IDEC_glbround`, read with inline asm
  (GOTTPOFF + `fs:`); it is always 0 here.
- ABI: `Decimal128` (16 bytes, trivially copyable) goes in two integer
  registers and comes back in rax:rdx. `optional<Bid32>` comes back in rax,
  `optional<Bid64>` in rax:rdx.
- `to_string` builds its bytes in Rust and gets the digits from
  `Printable::str`, so the text is identical, but the intermediate
  `std::string` heap traffic of the C++ is not mirrored. That is safe: it runs
  only from queries and printing, never before compaction.
- The traces store raw BID words, so diff-test only covers the Bid ctors and
  compares. The double, string, arithmetic and printing paths are covered by
  `decimal128_checks()` in the differential unwind probe: special doubles, a
  200k random-bit sweep, every binary exponent, powers of 10, strings with
  `is_valid_str`, an operator grid, and Bid32 equality including value-equal
  pairs with exponent gaps 0..8.

Negative controls:

| Control | Result |
|---|---|
| `e_out -= 1` adjustment dropped | caught by unwind-check (1E-7 prints as 1E-6) |
| `DECIMAL_NULL_32` changed | caught by unwind-check |
| Bid32 `==` rescale limit `> 6` becomes `> 5` | caught by unwind-check (gap-6 pair) |
| `t_prime[4] + 1` increment dropped | not caught: a 2^-256 change to the reciprocal never moved a rounding in 200k+ doubles |

## mixed.cpp (unit 38)

Reached in every trace that writes an indexed or Mixed column:
`get_index_data` (30 traces) feeds the string index, `compare` (24) orders
`Set<Mixed>` and the index, and `types_are_comparable`,
`data_types_are_comparable` and `use_buffer` are hit too. All 27 T symbols are
in `src/mixed.rs`: `Mixed(const Obj&)` C1/C2, the comparability helpers,
`accumulate_numeric_to`, `compare`, the six `export_to_type<T>`, the six
`get<std::optional<T>>`, `+ - * /`, `hash`, `get_index_data`, `use_buffer`,
`to_string` and `operator<<`.

- `Mixed` (24 bytes) comes back through a hidden pointer. A null result writes
  only `m_type`, as `Mixed()` does. The header-inline ctors are mirrored,
  including the null-float/-double NaN and null-Decimal checks.
- `std::optional<T>` returns use `repr(C)` mirrors with the same SysV
  classification: `optional<double>` is xmm0 + rax, `optional<float>` is rax,
  `optional<ObjectId>` (13 bytes) is rax:rdx, `optional<UUID>` (17 bytes)
  uses sret.
- **NaN payloads expose operand order.** GCC commuted float/double `+` and
  `*` (`addss %xmm1(this),%xmm0(rhs)`), so with two NaNs the result carries
  the rhs payload. `-` and `/` keep `this` as the destination. The port does
  all four with inline `addss/subss/mulss/divss` (and the sd forms) in the
  oracle's order. A plain Rust `a + b` gave the other payload, and the
  unwind probe caught it.
- `int(float)` / `int(double)` in `get_index_data` are UB when out of range.
  They compile to `cvttss2si` / `cvttsd2si` (INT_MIN), done here with the same
  instructions. A Rust `as i32` saturates, and the probe catches that on
  2147483648.0f. Int `/` keeps `idiv`, so `INT64_MIN / -1` traps the same way.
- `compare_string` is `StringData` `==` and `<`, including the null-before-
  everything rule. `ObjLink` orders by table key, then object key.
- `use_buffer` runs before commit, so it mirrors libstdc++'s construct +
  move-assign heap sequence exactly. A short temporary is copied into the
  current buffer. A heap temporary is stolen, and the old heap buffer is
  freed with the temporary.
- **Unmatchable UB in `to_string` (Binary):** `hex_chars[c >> 4]` with a
  signed `char` reads before the array for bytes >= 0x80. In the linked
  oracle those bytes are PC-relative switch-table entries, whose values
  depend on where the linker put mixed.o's `.text`. The hybrid writes NUL.
  It is a logging helper, and the probe skips those inputs.
- `to_string` builds its result in Rust for the string, binary and timestamp
  cases. The other cases go through a real `ostringstream` and `operator<<`,
  which calls the same libstdc++ members and `print_value` overloads.
  `print_value<ObjLink>` is the generic template (a `stringstream`), inlined
  into mixed.o, so it is rebuilt here from the same stream calls.
- Release asserts (compare, hash, index) terminate with the oracle's message,
  file and line; unwind-check compares them via `report_terminate`.

Coverage: the traces index only string columns, so the numeric
`get_index_data` paths are checked only by `mixed_checks()` in the unwind
probe. That probe runs a 94-value grid, every pair through compare and the
arithmetic operators, plus hash, index, text, exports, optionals,
`use_buffer` and `Mixed(Obj)`.

Negative controls:

| Control | Result |
|---|---|
| string compare order flipped | caught by diff-test (queries) |
| int index data written as 4 bytes | not caught by traces (no int index); caught by unwind-check |
| `cvttss2si` replaced by a saturating `as i32` | caught by unwind-check |
| float `+` operand order swapped | caught by unwind-check (NaN payload) |
| sorting rank of String changed | caught by unwind-check |

## history.cpp (unit 39)

`make_in_realm_history()` and the anonymous `InRealmHistoryImpl` /
`InRealmHistory` classes. Every trace goes through it: each commit appends its
changeset to a `BinaryColumn` whose root is slot 8 of the group's top array,
and `set_oldest_bound_version` trims old entries.

- The whole object graph is built in Rust: the `Replication` constructor and
  destructor are inline (0xd0-byte zero fill, encoder pointing at `m_stream`,
  null `ObjKey`/`TableKey` in the selection state; the destructor frees the
  two vectors and then the stream's `util::Buffer`). The `BinaryColumn`
  constructor is inline too, with a secondary LeafNode vptr at `+0x50` equal
  to the LeafNode vtable's address point + 0x90.
- `history.cpp.o` is the first archive member to emit the `BinaryColumn`
  destructors, vtable and RTTI, `_impl::History`'s RTTI, and the header-inline
  `Replication::rename_column` / `typed_link_change`. Rust references all of
  them (our vtables), so all are defined here strongly. Otherwise the linker
  would pull history.o back in. The other weak symbols (`BPlusTree<BinaryData>`
  and its LeafNode vtable, the erase/clear/... members) are first emitted by
  members that stay C++, so they are only referenced.
- The anonymous-namespace classes keep their `*N12_GLOBAL__N_1...` typeinfo
  names. The `*` makes libstdc++ compare those type_infos by address, which
  is correct for internal-linkage classes.
- `prepare_for_write` records `hist_InRealm` (2), schema version 1, file
  ident 0 through `Group::prepare_top_for_history`, then parents the column
  on `&m_top` slot 8 before `create()`. A null changeset is stored as an
  empty non-null binary.
- `BPlusTreeBase::init_from_ref` is inline: create the root from the ref,
  `bp_set_parent`, swap it in (deleting the old root), invalidate the leaf
  cache, then `m_size = root->get_tree_size()`.
- Layout probe: `DB` cannot be included under `#define private public`
  (a nested struct is redeclared with a different access). `db.hpp` is
  included after the `#undef`, and `DB::m_alloc` is reached with an
  explicit-instantiation member-pointer trick.
- **Probe pitfall:** `repl->typed_link_change(...)` in the probe TU is
  speculatively devirtualised and inlined by GCC, so the probe ran its own
  inline copy on both stacks. Calls go through `volatile`
  pointers-to-member, which force the vtable slot.

Coverage: the traces never rename a column or change a link type, so those
two encoders are checked only by `history_checks()` in the unwind probe. It
makes 300 calls with edge-case `ColKey`/`TableKey` values, enough for several
stream-buffer growths, and hashes the encoded bytes.

Negative controls:

| Control | Result |
|---|---|
| history schema version 1 -> 2 | caught by diff-test (all 30 traces) |
| trim one entry fewer in `set_oldest_bound_version` | caught by diff-test (all 30) |
| changeset stored one byte short | caught by diff-test (all 30) |
| TableKey sign-extended in `typed_link_change` | caught by unwind-check (only after fixing the probe; first two attempts were not caught: devirtualised call, then key values never reached) |
| ColKey + 1 in `rename_column` | caught by unwind-check |

## backup_restore.cpp (unit 40)

`BackupHandler` is constructed on every `DB::open`, which also calls
`must_restore_from_backup`, `cleanup_backups` and `backup_realm_if_needed`,
so all 30 traces reach it. None of it changes the `.realm` bytes, so the
behaviour is checked by `backup_checks()` in the unwind probe.

- **New infra: `cxx::try_catch_all`.** The unit has four `catch (...)`
  blocks. Rust cannot catch a C++ exception (`catch_unwind` aborts on a
  foreign exception), so `cxx.rs` now carries a hand-written
  `realm_rs_try_catch_all(f, data)` in `global_asm!` with GCC's LSDA for
  `try { f(data); } catch (...) {}`: one call-site entry with a catch-all
  action whose pad runs `__cxa_begin_catch` / `__cxa_end_catch` and returns
  1, and a terminate region (no pad, action 0) around `__cxa_end_catch`.
  It uses the comdat `DW.ref.__gxx_personality_v0` like GCC does.
- `ensure_logger` mirrors the inline `make_unique<AppendToFileLogger>`
  construction step by step (Logger thresholds `new(0x3c)`, category
  `realm` + `set_default_level_threshold`, `File` ctor in append mode,
  `File::Streambuf` with `new[4096]`, `ios_base` + `basic_ios::init`), with
  a staged drop guard that undoes exactly what was built when a step throws.
  `AppendToFileLogger`'s D0/D1/D2, vtable and typeinfo are first emitted by
  backup_restore.o, so Rust defines them.
- The two static vectors are filled by a Rust `.init_array` function (exact
  `new(0x1c)` / `new(0x30)` like the C++ initializer lists, then
  `__cxa_atexit`). Deviation: they are now built before the C++ static
  initializers instead of at this object's slot among them. No trace or
  determinism run moved.
- `m_path` is copy-assigned (libstdc++ 30-capacity rule), the prefix is
  move-assigned, and each vector is copied with an exact allocation only
  when the source is non-empty, as the oracle's code does.
- Logging writes only when `thresholds[storage.m_index] <= level` (info 4,
  error 6), then calls virtual slot 2 (`do_log`).
- Mangling slips that only the link caught: the ctor's third parameter is
  `RKS9_ISt4pairIiiESaISF_EE` (not `S8_`/`SD_`), and `accepted_versions_`
  has an 18-character name. A wrong name means Rust's symbol is unused and
  the linker extracts backup_restore.o again.

Negative controls (diff-test cannot see this unit; all via unwind-check):

| Control | Result |
|---|---|
| `diff > max_age` -> `<` in `cleanup_backups` | caught (wrong backups removed) |
| `size > 6` -> `>= 6` in `get_prefix_from_path` | caught (`.realm` prefix) |
| `restore_from_backup` skips the move | caught |
| catch-all call-site without a landing pad | caught (terminate on FileAccessError from removing a directory) |

## util/time.cpp (unit 41)

`util::localtime` / `util::gmtime`: `localtime_r` / `gmtime_r` writing
straight into the hidden `std::tm` return slot, throwing
`util::invalid_argument("..._r() failed")` on failure. Linked through
`BackupHandler::prep_logging` and the logger; no trace output depends on it,
so `time_checks()` in the unwind probe covers it (a POSIX `TZ` rule, DST
edges, year 1 / 9999 / 36812, and the overflow error path).

- `util::invalid_argument` = `ExceptionWithBacktrace<std::invalid_argument>`
  (88 bytes, base subobject at 16). time.o is the first archive member to
  emit its vtable, RTTI, D0/D1/D2, `what`, `message` and the `_ZThn16_`
  thunk, so `time.rs` defines them, following `thread.rs`'s `util::bad_alloc`.
  `std::invalid_argument(const char*)` can throw, so it is bound C-unwind and
  a `PendingException` frees the half-built object.
- Carried from the PR 47 review: `operator new` / `new[]` are now bound once,
  as `extern "C-unwind"`, in `cxx.rs` and shared by every module (they throw
  `std::bad_alloc`, which an `extern "C"` binding cannot unwind through).

Negative controls (all via unwind-check; diff-test cannot see this unit):

| Control | Result |
|---|---|
| `gmtime` calls `localtime_r` | caught |
| message text `gmtime() failed` | caught |
| `ExceptionWithBacktraceBase` not public in the RTTI | caught (terminate: no handler matches) |
| primary `message` slot points at `what` | caught only after the probe called it through a volatile pointer-to-member (first attempt: not caught, the base-reference call uses the thunk) |

## util/demangle.cpp (unit 42)

`util::demangle` over `abi::__cxa_demangle`. Linked (logger / exception
paths) but no trace output depends on it, so `demangle_checks()` in the
unwind probe covers it: valid, invalid and unmangled names, SSO boundaries
(15/16 bytes), and the result's capacity.

- status 0: the C++ builds a local `std::string` (exact capacity), moves it
  into the return slot and frees the demangler's buffer. Building straight
  in the return slot makes the same heap calls in the same order. A drop
  guard frees the buffer if the copy throws.
- status -1: `throw util::bad_alloc{}`, reusing `thread.rs`'s thrower (now
  `pub(crate)`). Any other status: a copy of the input.
- `ExceptionWithBacktrace<std::bad_alloc>`'s weak symbols are also emitted by
  demangle.o, but thread.o comes first and they are already defined in
  `thread.rs`.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| demangled length - 1 | caught |
| status 0 treated as "return the input" | caught |
| fallback copy truncated to half | caught |
| result built with the doubling-capacity rule | caught only after adding a 17-byte demangled name (all earlier results were SSO or >= 30 bytes, where both rules agree) |

## util/basic_system_errors.cpp (unit 43)

The `realm.basic_system` `std::error_category` and `make_error_code`. Used by
file_mapper / file error paths; no trace output depends on it, so
`basic_system_errors_checks()` in the unwind probe covers it (name, identity,
messages and their capacities, `default_error_condition`, `equivalent`, and a
`std::system_error` built from it).

- The category's constructor is constexpr, so the function-local static is
  constant-initialized: the C++ object sits in `.data.rel.local` with its
  vptr already set, and the guard only registers the destructor with
  `__cxa_atexit`. Rust mirrors that: a static with the vptr in place, a
  guard word, acquire-load of the guard byte, then
  `__cxa_guard_acquire` / `__cxa_atexit(D1)` / `__cxa_guard_release`.
- The class is in an anonymous namespace, so its vtable, RTTI and
  destructors are local symbols; Rust keeps them private. The typeinfo name
  keeps GCC's leading `*` (compare by address).
- `std::error_code` is returned in RAX/RDX as a `#[repr(C)] {i32, ptr}`.
- `message` uses the GNU `strerror_r` (returns the message pointer; the
  "Unknown error" fallback is unreachable on glibc) and builds an
  exact-capacity string.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| category name changed | caught |
| `strerror_r` buffer 16 bytes | caught |
| `make_error_code` returns `err | 1` | caught (also in the file_mapper error lines) |
| `default_error_condition` slot points at `equivalent` | caught |

## util/memory_stream.cpp (unit 44)

`MemoryInputStreambuf`'s out-of-line virtuals and `do_seekoff`. No trace
output depends on them; `memory_stream_checks()` in the unwind probe drives
them through `MemoryInputStream` (get/peek/putback/unget, formatted reads,
`getline`, `readsome`, and `pubseekoff`/`pubseekpos` over every direction,
in/out modes and boundary offsets).

- Only the seven strong functions are defined. Every weak symbol of
  memory_stream.o (stream vtables, VTTs, construction vtables, typeinfo,
  inline and thunk destructors) is first emitted by group.o, which stays
  C++, and those vtables reference these functions by name.
- `pbackfail` compares `ch` against the previous char as a **signed**
  `char` promoted to int, but returns it as `to_int_type` (unsigned). So
  `putback('\xff')` fails (255 != -1): the probe checks this quirk.
- `do_seekoff` accepts only `which == in` exactly (`in|out` fails).
- `pos_type` (`std::fpos<mbstate_t>`, 16 bytes) is returned in RAX/RDX and
  passed by value in two registers: a `#[repr(C)] {i64, u64}`.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| `pbackfail` compares unsigned | caught |
| end bound exclusive in `do_seekoff` | caught |
| `which & in` instead of `== in` | caught |
| `uflow` returns the signed char | caught |
| `showmanyc` counts from begin | caught |

### Probe fix (with unit 44): Mixed Binary compare magnitude

CI failed PR 51 on `mixed_checks`' compare hash, with no change to
`mixed.rs`. `compare_binary` returns `memcmp`'s raw result, and glibc's
vectorised `memcmp` chooses its path by size, alignment and page offset:
some paths return the byte difference, others -1/1. The probe's binary
values sit at different heap addresses in the oracle and hybrid binaries,
so the magnitude can differ on one machine (it did on the CI runner, not
locally). Only the sign is defined, so the probe now hashes the sign for
Binary-vs-Binary pairs; every other pair still hashes the raw value. The
port still returns `memcmp`'s raw result, as the C++ does.
## util/fifo_helper.cpp (unit 45)

`create_fifo` / `try_create_fifo`, plus the header-inline
`SystemError(int, std::string_view)` constructor (C1/C2), whose first
emitter in librealm.a is fifo_helper.o; Rust exports it so other C++ users
do not extract fifo_helper.o. `file_mapper.rs`'s SystemError construction
is now shared (`system_error_construct`, `throw_system_error_with`, which
follows a throw expression's order: allocate, build the message, construct,
destroy the message, throw). `fifo_checks()` in the unwind probe covers
creation, mode, existing fifo / file / directory, a missing parent
directory, `try_create_fifo` with and without fallbacks, and the error
texts.

- **`#ifdef REALM_ANDROID` is always true.** `util/features.h` defines
  `REALM_ANDROID` on every platform, as 1 or 0, so `#ifdef` (unlike `#if`)
  selects the Android branches in the Linux oracle: mode 0666 and
  `ENOSYS` -> `EEXIST`. The first draft followed the comment and used 0600;
  the probe's mode line caught it (oracle 644 vs hybrid 600 after umask).
  Check the object code, not the preprocessor reading, for every
  `#ifdef REALM_*`.
- `format_errno` puts the `realm.basic_system` message of `err` as `%1`.
- `try_create_fifo(path, true)` is `try { ... } catch (...)`, via
  `cxx::try_catch_all`.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| mode 0600 (the original draft) | caught |
| non-FIFO check inverted | caught |
| `format_errno` arguments swapped | caught |
| `try_create_fifo` with fallbacks returns true on failure | caught |

## status.cpp (unit 46)

`Status::ErrorInfo` constructor (C1/C2), `ErrorInfo::create`, and
`operator<<(std::ostream&, const Status&)`. status.o was linked but never
reached by a trace (the runner catches no exceptions), so the unit is
judged by `status_checks()` in the unwind probe: reasons of length 0..100
with their capacities, the moved-from source's length and capacity, the
refcount after `create`, an OK status, an unknown code, and
`Exception::to_status()`.

- The constructor moves the reason: libstdc++'s move constructor copies
  `len + 1` bytes when the source is in SSO, otherwise steals the pointer
  and capacity; either way the source is reset to empty SSO. The new
  object keeps the source's capacity, so a `reserve(64)` case is needed to
  tell "steal" from "copy with exact capacity".
- `create` is `operator new(40)` + C1 + one atomic increment of `m_refs`
  (the intrusive pointer it returns takes the reference).
- `operator<<` prints `error_string(code)`, then `": "` on the stream
  that call returned, then `reason()`. `reason()` is inline and returns a
  function-local `static const std::string empty` when there is no error
  info; that static (and its guard) is first emitted by exceptions.o, so
  Rust names the same `_ZZNK5realm6Status6reasonB5cxx11EvE5empty` /
  `_ZGV...` symbols and runs the guard + atexit itself, as the inline copy
  would.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| refs incremented by 2 in `create` | caught |
| separator `": "` -> `":"` | caught |
| moved-from length not reset | caught |
| heap capacity set to length | caught |

## util/terminate.cpp (unit 47)

`util::terminate`, `util::terminate_with_info` and the `extern "C"`
`please_report_this_issue_in_github_realm_realm_core_v_14_14_0` (which only
aborts; Rust exports it `#[inline(never)]` so the name stays in crash
stacks). No trace terminates, so `terminate_checks()` in the unwind probe
runs each case in a child with stderr on a pipe and prints the whole
report with the backtrace frames dropped (lines ending `[0x...]`; their
presence is printed), plus how the child ended.

- The report is built in a `std::stringstream` (392 bytes; ostream at +16,
  stringbuf at +24 - `StdStringstream_rdbuf` in the layout probe) and sent
  to `std::cerr` with `operator<<(streambuf*)`. The stream is never
  destroyed: the function does not return.
- Insertion order and overloads follow the object code: `file`
  (`operator<<(const char*)`), `':'`, `_M_insert<long>`, the literal
  `": [realm-core-14.14.0] "` (`__ostream_insert`, 23 bytes), `message`;
  with names, `" with "` on the stringstream, then `names`, `" = "`.
  `print_all`'s quote flag is `names != nullptr`.
- Linux has no termination callback (`termination_notification_callback`
  is a constant `nullptr` and the branch is folded away). `Thread::get_name`
  always returns false in this build (see util/thread.cpp), so the
  "Thread name:" tail is unreachable but mirrored.
- A null `file` sets badbit on the stringstream; nothing reaches stderr
  (the probe's "null file" case checks that).

Negative controls (unwind-check):

| Control | Result |
|---|---|
| version text 14.14.1 | caught |
| `':'` -> `';'` after the file | caught |
| `print_all` quote flag inverted | caught |
| `" with "` -> `" with"` | caught |
| extra `'\n'` after the report | caught |

## util/backtrace.cpp (unit 48)

`util::Backtrace` (D1/D2, copy and move constructors C1/C2, both
assignments, `capture`, `print`) and
`detail::ExceptionWithBacktraceBase::materialize_message`. backtrace.o was
linked (every `util::*_error` captures a backtrace) but no trace observes
it. `backtrace_checks()` in the unwind probe builds `Backtrace`s from
fixed string arrays (through `#define private public`) and prints copy /
move / assignment results, the copy's block layout, a null entry, and
`materialize_message` results with capacities; `capture()` itself only
reports its shape, as its frames differ between the stacks.

- Copy assignment is one `malloc(8 * len + sum(strlen + 1))`: the pointer
  array, then the strings. `m_len` is stored before the copy and re-read
  from `other` after it; on `malloc` failure `m_strs` points at the static
  "<error allocating backtrace>" pointer with `m_len = 1`.
- `capture` drops its own frame (`backtrace_symbols(callstack + 1, n - 1)`);
  the Rust function is `#[inline(never)]` so that frame is still its own.
- `print` puts `"\n"` between entries; a null entry goes through
  `operator<<(const char*)`, which sets badbit (the probe prints `<bad>`).
- `materialize_message` is `try { stringstream ...; m = ss.str(); flag =
  true; } catch (...) { return msg; }` (via `cxx::try_catch_all`). GCC
  inlines the stream constructor and `str()`, but libstdc++'s exported
  `basic_stringstream::str()` and `basic_string::operator=(string&&)` are
  the same template code, so capacities agree: `str()` assigns into an empty
  local string (16..29 bytes -> capacity 30), and the move assignment hands
  a heap `m_materialized_message`'s old buffer to the temporary.
- `message()` is slot 0 of the base's vtable and is called outside the try.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| `"\n"` after every entry, including the last | caught |
| copy assignment string stride `len + 2` | caught (probe crashes) |
| header without its trailing `"\n"` | caught |
| move assignment does not swap `m_len` | caught (probe segfaults) |
| success path returns `msg` instead of the member | caught |

## util/sha_crypto.cpp (unit 49)

`util::sha1`, `util::sha256`, `util::hmac_sha224`, `util::hmac_sha256`
(the OpenSSL branch). sha_crypto.o was linked (the encryption code calls the
HMACs) but no trace reaches it: comparison realms are never encrypted.

- `message_digest`: `EVP_sha*()` first, then `EVP_MD_CTX_new`,
  `EVP_DigestInit_ex(ctx, md, nullptr)`, `EVP_DigestUpdate`,
  `EVP_DigestFinal_ex`, `EVP_MD_CTX_free`. A failed init or update frees the
  context and throws; a failed final throws after the free. The output-size
  `REALM_ASSERT`s are compiled out.
- Spans: `Span<const uint8_t>` is passed as (data, size) in two registers;
  `Span<T, N>` (fixed extent) is a bare pointer.
- `util::runtime_error` (`ExceptionWithBacktrace<std::runtime_error>`):
  sha_crypto.o is its first emitter in librealm.a (uri.o is the other), so
  sha_crypto.rs defines the vtable, RTTI, D0/D1/D2, `what`, `message` and
  the `_ZThn16_` thunk, as time.rs does for `util::invalid_argument`.
  `throw_util_runtime_error` is `pub(crate)` for later units.
- Probe technique: `sha_crypto_checks()` defines `EVP_DigestInit_ex`,
  `EVP_DigestUpdate`, `EVP_DigestFinal_ex` and `EVP_MD_CTX_free` in the
  probe executable. They log the call and forward through
  `dlsym(RTLD_NEXT)`, or fail on demand. Definitions in the executable win
  over libcrypto.so for both stacks, so every error path and the order of
  OpenSSL calls are compared. The same trick works for any libc or
  OpenSSL function a unit calls.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| update error text changed | caught |
| no `EVP_MD_CTX_free` on a failed update | caught |
| `hmac_sha224` digests with SHA-256 | caught |
| HMAC key length 31 | caught |
| final's check inverted | caught (uncaught throw aborts the probe) |

## column_binary.cpp (unit 50)

`BinaryColumn::get_at(size_t ndx, size_t& pos) const noexcept`: inside the
cached leaf range it calls the leaf cache's `ArrayBinary::get_at`;
otherwise `m_root->bptree_access(ndx, FunctionRef)` with a lambda
capturing `{&value, &pos}` that reads the leaf's `ArrayBinary` base (+16).
`FunctionRef` is (object, trampoline) in two registers. Only sync code
calls it; column_binary.o was linked because object-store's dictionary.o
references it. `column_binary_checks()` in the unwind probe builds a
2601-row column over three leaves (nulls, empty, small and big blobs, and
a 17 MiB blob read in two chunks) and reads it cached and uncached.

- `bptree_access` caches the leaf it visits (`cache_leaf` +
  `set_leaf_bounds`), so a read after an uncached read of the same leaf
  takes the cached path. The probe prints the cache bounds after every
  read; a first control that only touched index 1 was invisible because
  index 1 was always cached by then.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| cached range check `ndx <= end` | caught |
| cached index off by one | caught |
| callback ignores `pos` | caught |
| uncached read of row 1000 returns null | caught |

## global_key.cpp (unit 51)

`operator<<` / `operator>>` for `GlobalKey`, `GlobalKey::to_string`,
`GlobalKey::from_string`, `GlobalKey(Mixed)` (C1/C2). `GlobalKey` is
`{m_lo, m_hi}` and defaults to `{-1, -1}`. `global_key_checks()` in the
unwind probe covers formatting on fresh and preset streams, a custom ctype
facet, a bad stream, 23 `from_string` inputs, extraction with and without
`noskipws` (including chained reads and an exception mask), and
representative `Mixed` types (null, int, string, ObjectId, UUID, and the
unhandled bool, double and Timestamp that take the default).

- **Inlined iostream manipulators.** GCC inlines `setw`, `right`, `hex`
  and `setfill` into stores on the stream: `_M_width` (+16), the
  adjustfield / basefield bits of `_M_flags` (+24), and `basic_ios::fill`,
  which on first use (`_M_fill_init` == 0) runs `widen(' ')`: a null ctype
  throws `bad_cast`; otherwise, if `_M_widen_ok` is 0, `_M_widen_init()`,
  then a virtual `do_widen` call only when the slot is not
  `ctype<char>::do_widen`. Offsets come from the layout probe via derived
  classes (`IosPeek`, `CtypePeek`) and a pointer-to-virtual-member (1 +
  vtable offset). The probe's logging ctype facet shows exactly one widen
  call per stream.
- Referencing `ctype<char>::do_widen` from Rust is safe only because the
  probe and trace_runner objects already define it (weak): the first
  librealm.a member that defines it is chunked_binary.o.
- `strtoull` is `__isoc23_strtoull` in this glibc (C23 headers); the Rust
  calls that symbol.
- `operator>>` catches only `InvalidArgument`, which only `from_string`
  can throw inside the `try`, so the Rust uses a non-throwing `parse` and
  takes the handler path (string destroyed, key = `{-1, -1}`,
  `clear(rdstate() | failbit)`) when it fails. Other exceptions propagate.
- `GlobalKey(Mixed)` takes the 24-byte `Mixed` by value in memory. UUID:
  `hi` = bytes 0..8, `lo` = bytes 8..16 (both little-endian loads);
  ObjectId: SHA-1 of its 12 bytes; String: SHA-1 of the bytes, `lo` =
  digest[0..8], `hi` = digest[8..16].

Negative controls (unwind-check):

| Control | Result |
|---|---|
| fill initialisation skips the custom `do_widen` | caught |
| width not reset to 0 at the end | caught |
| `hi_len > 17` accepted | caught |
| extraction failure leaves failbit unset | caught |
| UUID halves swapped | caught (after making the probe's UUID asymmetric) |

## tokenizer.cpp (unit 52)

Unreached by the traces (no full-text index verb); checked by
`tokenizer_checks()` in the unwind probe. Its only caller,
index_string.cpp, extracts tokenizer.o through `Tokenizer::get_instance`.

- The results are libstdc++ containers the C++ caller owns:
  `set<string>`, `pair<set, set>`, `map<string, TokenInfo>`. The Rust builds
  them in libstdc++'s representation (layout probe: `RbTree_*`, `RbNode_*`,
  `StdVector_*`, `TokenInfo_*`) and balances with libstdc++'s exported
  `_Rb_tree_insert_and_rebalance`. The insertion algorithms are GCC 13
  `stl_tree.h`, kept apart because they allocate differently:
  `emplace` (`_M_emplace_unique`) builds the node first and drops it when
  the key exists; `insert(const string&)` (`_M_insert_unique`) finds the
  position first and allocates only for a new key; `map::emplace(k, v)`
  (C++17) is `lower_bound` + `_M_emplace_hint_unique` (node built by
  moving both arguments, then the hint position).
- `return {includes, excludes};` copies both sets (`_M_copy`: recurse
  right, iterate left, colours copied), then destroys the locals.
- `get_token_info` builds the `TokenInfo` argument before the key string
  (allocations `+4 +8` then the string), and the `find` temporary string is
  destroyed before either.
- Vector growth is `_M_realloc_insert`: capacity `size + max(size, 1)`,
  new buffer, element, old elements, sized delete of the old buffer.
- `reset`/`next` are called through the vtable (the C++ devirtualises
  `reset` only speculatively); the probe's `CommaTokenizer` overrides both.
  The abstract `Tokenizer` vtable has null destructor slots.
- `DefaultTokenizer::next` mirrors the C++ cursor arithmetic: a trailing
  2-byte lead byte reads the byte after the text, and 3/4-byte leads can
  step the cursor past the end (the loop uses `<`). `m_end` is only written
  when a token is ended by a separator, so a token running to the end
  keeps the previous `m_end` (visible in the probe as ranges like (26,25)).
- Probe technique: it replaces `operator new`/`operator delete` and logs
  every allocation and sized free while a check runs, so the allocation
  sequence itself is compared between the stacks, including the frees on
  each exception path (`InvalidArgument`, and a `next()` that throws).

Negative controls (unwind-check):

| Control | Result |
|---|---|
| 3-byte UTF-8 lead skips 1 byte instead of 2 | caught |
| vector growth `max(size, 2)` | caught |
| `_M_insert_unique` inserts on the wrong side | caught (crash) |
| repeated token adds `0.5 / weight` | caught |
| set node freed with the wrong size | caught |

## Typed C++ catch for Rust; GlobalKey extraction fix (infra)

- `cxx::try_catch_type!(fn_name, "_ZTI...")` emits, per exception type, the
  function GCC 13 compiles for `try { f(d); return false; } catch (const T&)
  { return true; }`: one typed LSDA clause whose type-table entry points at
  a `DW.ref._ZTI...` comdat slot, and `_Unwind_Resume` for anything else.
  `cxx::try_catch_invalid_argument` is the first instance; exceptions.cpp
  (`exception_to_status`) will need more.
- `operator>>(istream&, GlobalKey&)` (unit 51) now runs its whole body under
  that catch, as the C++ `try` encloses the sentry and the reads too, not
  only `from_string`: an `InvalidArgument` thrown by a stream buffer and
  rethrown by the stream (`exceptions(badbit)`) takes the handler (key reset,
  then `setstate(failbit)`, which throws `ios_base::failure` there). The
  parse failure now really throws from `from_string`, so the allocation
  sequence matches the C++ (exception message `+19 +40`). Found by
  CodeRabbit on PR58.
- Probe: `global_key_extract_checks()` (a throwing `streambuf` under three
  exception masks; allocation logs of failing extractions).

Negative controls (unwind-check):

| Control | Result |
|---|---|
| non-throwing parse instead of `from_string` | caught |
| catch clause typed `std::exception` | caught |
| handler does not set failbit | caught |

## exceptions.cpp (unit 53)

- 34 exception classes, all single inheritance from `std::exception` through
  `Exception` (one `Status` = `bind_ptr<ErrorInfo>` at offset 8). exceptions.o
  anchors their vtables `{0, ti, D1, D0, Exception::what}`, their
  `__si_class_type_info`s and their destructors (`Exception`'s own are weak
  there and its RTTI is vague linkage, but it is the first definer, so all
  are strong in Rust). One `exception_class!` invocation per class emits
  name, typeinfo, vtable and D2/D1/D0 (D2 = D1: reset the vptr to
  `Exception`'s, locked decrement of the `ErrorInfo` refcount, last one
  disposes the reason and `delete(info, 40)`, then `~exception()`).
- Constructors follow the C++ allocation order: `Status(code, string_view)`
  builds a temporary `std::string` (null-data check, `_M_create` length and
  `bad_alloc` checks) that `ErrorInfo::create` moves from; the formatting
  constructors (`UnsupportedFileFormatVersion`, `OutOfBounds`) format into a
  `std::string` that outlives the `Exception` constructor. `OutOfBounds`
  prints the message with a `Printable` callback (a private Rust fn stands in
  for the header lambda, which is weak and not referenced otherwise).
- `exception_to_status()` is GCC's frame for the `try` in `global_asm!`:
  one call site (`__cxa_rethrow`), action chain `Exception` (1) ->
  `std::exception` (2) -> `catch (...)` (3), type table through
  `DW.ref._ZTIN5realm9ExceptionE` / `DW.ref._ZTISt9exception`. The handler
  bodies are Rust, called between `__cxa_begin_catch` and `__cxa_end_catch`
  outside the call-site table, so anything escaping them terminates (noexcept).
  `get_type_name` skips a leading `*` of the typeinfo name before demangling.
- `Status::reason()`'s `static const std::string empty` and its guard are
  STB_GNU_UNIQUE hidden comdat objects (`.data.rel.local` / `.bss`), first
  emitted by exceptions.o; status.rs referenced them, so they are emitted here
  with GCC's directives (`@gnu_unique_object`, `.weak`, `.hidden`).
- The probe's allocation logs exposed two earlier drifts, fixed here:
  * The C++ inlines `~[o]stringstream` on normal exits (sized delete of the
    stringbuf's buffer, `-513`) and calls libstdc++'s out-of-line destructor
    (unsized delete, `-0`) only while unwinding. `to_string::release_
    [o]stringstream_buf` frees the buffer the inlined way before a normal
    destruction (util::format, Printable::str, the quoted-string inserter,
    Mixed printing, GlobalKey::to_string, the backtrace message). New layout
    constants `StdStringbuf_M_string` (72) and `StdOstringstream_rdbuf` (8).
  * `SystemError(int, msg)` went through Rust `Vec`s (malloc, unlogged) and
    freed the `message()` string early. It now keeps `message()` and the
    formatted string alive to the end of the full expression and copies the
    formatted string into `ErrorInfo::create` (the `Status` template
    constructor takes it as a `string_view`).
- Probe `exceptions_checks()`: every class thrown, caught, described (RTTI
  name, what/code/code_string/reason/category, dynamic_casts), converted with
  `exception_to_status`, and new/deleted through D0, with allocation logs;
  `std::` exceptions, a long demangled name, an anonymous-namespace type, a
  `*`-prefixed typeinfo name (faked vtable copy), null `string_view`s, copies
  sharing the `ErrorInfo`, and the `catch (...)` terminate report.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| `KeyNotFound` typeinfo base `LogicError` | caught |
| `OutOfBounds` prints `sz` instead of `sz - 1` | caught |
| `exception_to_status` copies the status without a reference | caught (crash) |
| typeinfo name `*` not skipped | caught |
| `FileAccessError` drops `m_errno` | caught |

## error_codes.cpp (unit 54)

- The `error_categories` switch and the 160-row `string_to_error_code` table
  are transcribed by `migration/tools/gen_error_codes.py` into
  `error_codes_tables.rs`, case label by case label and row by row in source
  order; enumerator and category values come from compiling a printer
  against the upstream headers. No static initialisation: `ErrorCodesMap`'s
  constructor is empty without `REALM_DEBUG`, and exceptions.o has no
  `.init_array`.
- `error_string` / `operator<<` return the first row with the code (codes are
  unique, so order only matters for that rule), `"unknown"` (7) otherwise.
- `from_string` is `std::lower_bound` with `strncmp(row.name, name.data(),
  name.size()) < 0` (a prefix compare: `"Bad"` lands on the first `Bad*` row),
  then `strlen(row) == size && memcmp(name, row, size) == 0`; the view need
  not be NUL-terminated.
- `get_all_codes` / `get_all_names` / `get_error_list` grow their vectors as
  the inlined `push_back` / `emplace_back` do: capacity `size + max(size,
  1)`, new buffer, copy, sized delete of the old one (allocation logs
  `+4 +8 -4 ... +1024 -512` for codes).
- Probe `error_codes_checks()`: every code's name, categories, round trip and
  `operator<<`, odd codes, categories for -10..5000, `from_string` on
  prefixes, case changes, empty/null and non-terminated views, the three
  lists with allocation logs.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| lower_bound predicate `<= 0` | caught |
| vector growth `max(size, 2)` | caught |
| `"Unknown"` for an unknown code | caught |
| `error_string` searches from the end | not caught: equivalent (all codes are unique) |
| `OperationAborted` dropped from the runtime_error arm | caught |

## replication.cpp (unit 55)

- `replication.rs` defines every T symbol plus the header-inline virtuals,
  D0/D1/D2, and `_ZTS`/`_ZTI`/`_ZTV` for `realm::Replication`: replication.o
  was the first archive definer of the vtable and RTTI, so leaving them to
  C++ re-extracts the object. The vtable has 41 slots in oracle order;
  `rename_column` and `typed_link_change` come from history.rs.
- ABI: `add_class_with_primary_key(..., StringData pk_name, ...)` passes the
  16-byte StringData on the stack once the integer registers run out, while
  later integer arguments still use registers. Declaring it as two `usize`
  parameters crashed; take it by value as a `repr(C)` struct.
- Logging: `would_log(level)` compares against the logger's OWN category
  (`Realm.Storage` for DBLogger); `Logger::log` then checks the message's
  category (`Realm.Storage.Object`). Arguments (`Mixed::to_string(80)`, the
  path vectors) are evaluated after `would_log` passes but before the Object
  check, so they still run when that second check drops the message.
- `track_new_object` mirrors libstdc++ `reserve(2*table_index)` and
  `resize` (fill 0xff, growth `size + max(size, extra)`, sized deletes).
- `list_move` skips the instruction when the translated indexes agree, as
  `TransactLogEncoder::collection_move` does; unreachable via the API
  (`Lst::move` returns on `from == to`, `swap_repl` orders the indexes).
- Collection salts come from a default-seeded static mt19937, so they match
  across stacks for the same process history.
- Probe `replication_checks()`: four logger threshold combinations over a
  schema / create / mutate / erase script, printing Object-category log
  lines (DB prefix stripped: its hash is pointer-derived) and the changeset
  hash per txn, then two allocation-log phases. String `Set`s are kept out
  of the allocation log: the earlier mixed.rs port builds
  `Mixed::to_string` without operator new (C++ `+81 +161 -81 +86 ...`,
  Rust `+87 -87`). That is a mixed.rs deviation, not this unit's.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| `reserve(3*idx)` in track_new_object | caught |
| log format `'%2' [%3]` | caught |
| newly-created shortcut ignored in do_select_obj | caught |
| would_log uses `>` | caught |
| list_move emits equal indexes | not caught: unreachable (see above) |

## util/serializer.cpp (unit 56)

- `serializer.rs`: all 19 T symbols (`print_value<T>` specialisations,
  `print_value(ObjLink, Group*)`, the six `SerialisationState` members,
  `Timestamp::to_string(std::array<char, 32>&)`).
- LINK GOTCHA: serializer.o emits WEAK copies of `basic_string::reserve`,
  `push_back` and `_M_replace_aux`. Referencing those libstdc++ members from
  Rust extracted serializer.o again (lld's `--why-extract` blamed an unrelated
  symbol), so `std::string` growth is mirrored in Rust instead: `_M_create`
  (a request in (cap, 2*cap) gets 2*cap; `operator new(cap + 1)`) and
  `_M_mutate` (new buffer, copy, free old). Before calling any libstdc++
  member from Rust, check `nm --defined-only` of the ported object for it.
- GCC 13 `const string& + const char*` is `__str_concat`: `reserve(l + r)`
  then two appends (not copy-then-append). Only differs for a left operand of
  30+ characters (probe case "describe prefix 30/40").
- `col_name.substr(0, pos) + "\\" + col_name.substr(pos)`: GCC builds the
  right `substr(pos)` first (allocation log `+tail +head +grow`).
  `operator+(string&&, string&&)` inserts into the right operand when only it
  has room; `operator=(string&&)` hands the old heap buffer to the source,
  so it is freed with the temporaries.
- Every `std::stringstream` here is destroyed out of line (unsized
  `operator delete`, logged `-0`): do not call `release_stringstream_buf`.
  The `std::ostringstream` of `print_value(ObjLink)` is inlined (sized).
- `contains_invalids`' function-local static whitelist is `operator new(31)`
  on first use, freed at exit (Rust: `Once` + `atexit`).
- Probe `serializer_checks()`: 96 timestamps (pre-epoch, negative nanos,
  years < 0 and > 9999), floats/doubles incl. NaN sign, 24 strings (SSO and
  30-cap boundaries, invalid and valid UTF-8, B64), binary, ids, typeof,
  geospatial, links (pk string/int, missing object, no pk, bad table key,
  stale transaction), variable names incl. wrap to `$xx`, escaped column
  names, backlinks, describe_column(s) with prefixes, expression types. All
  under the allocation logger.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| head `substr` built first | caught |
| double precision 16 | caught |
| `@` dropped from the whitelist | caught |
| negative-nanosecond fix-up only below -1 | caught |
| `__str_concat` without `reserve` | caught (after adding the 30/40-char prefix cases) |
| B64 path without `reserve(4 + n)` | not caught: equivalent (append grows to the same capacity) |

## Mixed::to_string heap fidelity (fix to mixed.rs)

- The unit 38 port built `Mixed::to_string`'s string and binary text in a
  Rust `Vec`, so its `operator new` sequence differed from the C++ (unit 55
  had to keep string `Set`s out of the replication allocation log). Now:
  string text is `std::string ret = "\""; ret += std::string(sv)` (or the
  first `max_size` bytes plus `" ..."`, appended to that temporary first);
  `ret += "\""`, with the serializer.rs `_M_create`/`_M_mutate` helpers.
  For a long string, the log reads `+81 +161 -81 +86 -161 +171 -86`. Binary
  text is written char by char into the `std::ostringstream`, as in the C++.
- The replication probe's string `Set`s are back under the allocation
  logger, and `serializer_checks()` runs `to_string` on 10 lengths x 4
  limits for both types. Binary bytes >= 0x80 stay uncompared: the oracle
  reads layout-dependent bytes before `hex_chars`.
- Controls: append to `ret` directly instead of the temporary; `<` for
  `<=` on the limit; skip `"..."` for one-byte input. All three caught.

## impl/copy_replication.cpp (unit 57)

- `_impl::CopyReplication` is header-only except for its callbacks, so this
  object first-defined its vtable/RTTI, D0/D1/D2, the inline helpers
  (`get_table_in_destination_realm`, `get_colkey_in_destination_realm`,
  `sync(const CollectionBase&)`) and `Group::get_table(StringData)`; all are
  in copy_replication.rs. It also first-defines `Lst<ObjKey>::~Lst` and
  `ObjCollectionBase<LstBase>::~ObjCollectionBase`, but nothing else made the
  linker come back for them (later members define them weakly), so they were
  not needed in Rust.
- The private members are found by the layout probe in a constructed object
  (header reaches db.hpp, which cannot be opened up): `m_tr` holds a sentinel
  pointer, the empty map header points to itself. State is
  `{Table*, ObjKey, Obj}` (80 bytes); `Obj` is trivially copied (61 bytes in
  the C++, 64 here).
- GCC inlines `Obj::get_linklist` + `LnkLst::get_object` + `~LnkLst`,
  `Table::get_object` and `ClusterTree::get`; the Rust calls the out-of-line
  copies (LnkLst C1 from query_expression.o, get_object/D1 from query.o,
  `ClusterTree::get` from cluster.o). Check the first definer of each before
  relying on such a copy.
- `std::map<const Table*, Table*>::operator[]` mirrored exactly (lower_bound,
  48-byte node, `_M_get_insert_hint_unique_pos`, insert_and_rebalance);
  `vector<State>` grows by `_M_realloc_insert`. Both show in the probe's
  allocation log.
- ABI: `handle_link` takes `FunctionRef` (trivially copyable, 2 regs) by
  value; `add_class_with_primary_key`'s `pk_name` StringData spills to the
  stack and `nullable` lands in r9; `std::optional<CollectionType>` is one
  register (value | engaged << 32).
- The traverse_path branch of `sync` is never reached by `copy_to` itself; the
  probe calls `repl.set()` directly on embedded objects that are not current
  (through links, lists and dictionaries, three levels deep).
- The dictionary lambda's "existing embedded" branch is not reached: the
  dictionary returns typed links, so `is_type(type_Link)` is false and C++
  recreates the object too.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| state vector grows by 1 | caught |
| map node size 56 | caught |
| `sync` early return on table only | caught |
| no `add_search_index` | caught |
| handle_link returns `type_Link` | caught (hybrid probe aborts) |
| "%1.%2" in the property message | caught |

## util/logger.cpp (unit 58)

- logger.o is the first archive member to emit the vtables, typeinfo and
  D0/D1/D2 of `StderrLogger`, `StreamLogger`, `ThreadSafeLogger`,
  `PrefixLogger` and `LocalThresholdLogger`, the
  `_Sp_counted_ptr_inplace<StderrLogger>` control block (vtable with
  `_M_dispose` / `_M_destroy` / `_M_get_deleter`), `~LogCategory`,
  `~shared_ptr<Logger>` and `~map<string_view, LogCategory*>`. logger.rs
  defines all of them; the hybrid linked without logger.o on the first try.
  `Logger`'s own vtable and typeinfo come from s2edgeindex.o.
- Static init (`_GLOBAL__sub_I_logger.cpp`) is a Rust `.init_array` entry
  with the C++ order: two `new std::mutex` (40 zeroed bytes, leaked),
  `__cxa_atexit(~shared_ptr)`, the empty map + `__cxa_atexit(~map)`, then
  each category's ctor + `__cxa_atexit(~LogCategory)`.
- INIT ORDER MATTERS HERE. First version ran it from Rust's own (early)
  `.init_array` entry: local `make verify` passed, but CI's format-compat
  failed on 3 upgraded corpus files (test_backup-olden-and-golden,
  test_upgrade_database_11, _4_22): 2-6 padding bytes held different heap /
  libc pointer material (`40 f7 ff 7f`, `55 55` vs `00`/`ff 7f`). The startup
  heap history reaches the file. In the oracle logger.o's initializer runs
  after every other initializer that is still C++ (s2edgeutil.o's is the
  last). Fix: the early Rust entry rewrites the executable's LAST
  `.init_array` slot (`__init_array_start/end`, mprotect RW then R; the array
  is RELRO) to a trampoline that calls the original last initializer and then
  builds the categories. glibc's `call_init` reloads each slot before calling
  it, so it takes effect in the same pass. gdb shows the ctor under
  `run_last_then_logger` after `_GLOBAL__sub_I_s2edgeutil.cc`. Use the same
  trick for any future unit whose static init allocates.
- Heap use mirrored: `parent->get_name() + "."` is `reserve(len + 1)` (30-cap
  rule), `_M_append` x2, move-assign into `m_name`; `m_children.push_back`
  is `_M_realloc_append` (`n + max(n, 1)`); `m_name += name` is `_M_append`;
  `emplace` allocates the 56-byte node before the lookup and frees it when
  the key exists. `PrefixLogger::do_log`'s `m_prefix + message` is
  `reserve(a + b)` then two appends. `get_default_logger` is
  `make_shared<StderrLogger>`: 48-byte block, then the 60-byte thresholds.
- `string_view` is `{len, ptr}`: the ctor takes (this, len, ptr, parent),
  `get_category` takes (len, ptr), `level_to_string` returns len in rax and
  ptr in rdx. `REALM_ASSERT(false)` in `level_to_string` is compiled out
  (bad level -> "").
- `std::endl` is called out of line (libstdc++'s explicit instantiation; no
  archive member defines it); its behaviour matches the inlined
  put(widen('\n')) + flush.
- PROBE HAZARD: a category whose parent is a built-in category gets index
  >= 15 and is reached by `set_*_level_threshold` recursions, which then
  write past every logger's 60-byte threshold array (a real upstream
  limitation; it corrupted the oracle heap). The probe's new categories hang
  only off each other.
- The probe now records every allocation from a priority-101 constructor to
  `main` and compares the sorted multiset (Rust init order differs). One
  `+1440` is dropped: query_value.cpp's `attribute_map` vector, a documented
  Rust static since unit 30.
- Ride-along (CodeRabbit on PR 66): `copy_replication_checks` now removes its
  temporary realms and directory.

Negative controls (unwind-check):

| Control | Result |
|---|---|
| children vector grows by 1 | caught |
| duplicate key node not freed | caught |
| "WARN: " prefix | caught |
| `reserve(len)` instead of `len + 1` for the parent name | caught |
| no `reserve` in `PrefixLogger::do_log` | caught |
| Query/Object categories built in swapped order | caught |
| `get_category` upper bound instead of lower bound | caught (hybrid probe aborts) |

## table_view.cpp (unit 59)

- Reach scan: the traces reach `do_sync`, `apply_descriptors`,
  `apply_descriptor_ordering`, the `QueryStateFindAll<std::vector<ObjKey>>`
  match functions and the TableView ctors/dtors. Everything else
  (aggregates, counts, `to_json`, `clear`, handover ctor, sort/distinct/
  limit/filter, `update_query`, stale-key handling) is covered only by
  `table_view_checks()` in the unwind probe, including allocation sequences.
- TableView's own D1/D0 and copy ctor stay in query.o (first definer); Rust
  calls them. The TableView vtable (15 slots) and the QueryStateFindAll
  vtable/RTTI are defined in table_view.rs.
- BUG FOUND: a Query holds a `std::string` whose SSO pointer refers to its
  own buffer. Building it in a `MaybeUninit` and then moving it into a struct
  left a dangling SSO pointer, and `~TableView` freed a stack address. Rule:
  build every C++ object in its final place (`CxxObj` + `.ptr()`), never
  move it after construction. FilterDescriptor's `std::function` temp is
  built in place for the same reason.
- `sort(ColKey, bool)`: C++ evaluates arguments right to left, so the
  `vector<bool>` for `ascending` is allocated before the ColumnPath vector.
  The probe's alloc log caught the swapped order.
- Sorter teardown order: m_cache elements, cache buffer, each column's
  key string, translated_keys, columns buffer.
- Layout probe now covers TableView, Query, DescriptorOrdering, IndexPair,
  Sorter, SortColumn, the descriptor classes and their vtable slots, and
  `Transaction::m_read_lock.m_version` (found by filling a buffer with word
  i = i and calling `get_version_of_current_transaction`).

Negative controls (diff-test):

| Control | Result |
|---|---|
| `apply_descriptors` not called in `do_sync` | caught (queries) |
| last index pair skipped | caught (queries) |
| index-pair keys pushed as null | caught (queries) |
| IndexPairs realloc size +8 | not caught (heap only, never reaches the file) |
| Mixed type word in IndexPair not written | not caught |
| extra key push in `apply_indexpairs` | not caught |
| key values not cleared in the query branch | not caught (always empty there on traced paths) |
| limit comparison inverted | not caught (no trace uses LIMIT) |
| `sz` not refreshed after a non-indexpair descriptor | not caught |

The uncaught ones are coverage gaps of the traces, not of the port.

## Harness: check_replaced.sh matches the unit's own archive (owner-approved)

Satish approved this change on 2026-12-20 (decision card). The link check used
to fail a core unit when any archive had an object with the same basename:
object-store and the C API have their own `set.cpp`, `list.cpp`,
`dictionary.cpp`, ... The check now picks the archive from the manifest path
(`parser/` → librealm-parser.a, `object-store/c_api/` → librealm-ffi-static.a,
`object-store/` → librealm-object-store.a, everything else → librealm.a) and
matches `<archive>(<basename>.o)` or the ld64 `<archive>[N](<basename>.o)`
form, preceded by a path separator or white space. Verified on synthetic maps:
an object-store `set.cpp.o` passes, a core `librealm.a(set.cpp.o)` (GNU or
ld64 form) still fails, and the 59 current units all pass.

## set.cpp (unit 60)

Un-parked after the check_replaced.sh fix. Rust in `set.rs` defines every `T`
symbol of `librealm.a(set.cpp.o)` (Set<ObjKey>/<ObjLink>/<Mixed>/<String>/
<Binary> do_insert/do_erase/do_clear/migrate, insert_repl/erase_repl/clear_repl,
LnkSet helpers, to_json) plus the weak members whose first definer is set.cpp.o.

- **Trace reach is thin.** The traces only use `set<string>` (`rset_add` /
  `rset_remove`), and Set<String> insert/erase are header templates, so only
  insert_repl/erase_repl come from set.cpp. diff-test caught 2 of 6 controls
  (insert_repl index+1, insert_repl skipped). Not caught by diff-test:
  objkey_do_insert at index 0, objkey backlink removal, tree size bump,
  erase_repl skipped.
- **Unwind probe `set_checks()`** covers the rest differentially: Set<Mixed>
  with typed links (backlink counts), erase, subset/superset/intersects/equals,
  assign_union/difference/symmetric_difference/intersection, clear; LnkSet
  insert/erase/remove_target_row/remove_all_target_rows/to_json; Set<String>
  union/intersection/json; allocation sequences for each. A `type_TypedLink`
  set column is rejected by core ("TypedLink properties not yet supported"), so
  Set<ObjLink> is only reached through Mixed links.
- **Bug the probe found:** `ObjCollectionParent : public Obj, public
  CollectionParent` puts the polymorphic CollectionParent first (primary base),
  so the `Obj` sub-object is at +32 (layout const `ObjCollectionParent_OBJ_BASE`).
  The parked port passed `&m_obj_mem` straight to `Obj::get_target_table`, which
  read garbage and threw InvalidTableRef in LnkSet::remove_target_row /
  remove_all_target_rows. Any Rust code treating `m_obj_mem` as an `Obj` must add
  that offset.
- Unwind controls (all caught): Mixed typed-link insert without set_backlink;
  remove_target_row not removing the object; objkey_do_insert without
  set_backlink.

## sort_descriptor.cpp (unit 61)

All of sort_descriptor.cpp in `sort_descriptor.rs`: ExtendedColumnKey helpers,
LinkPathPart, Columns/Distinct/Sort/Limit/Filter descriptors (ctors, clone,
merge, sorter, execute, get_description, D0/D1/D2, vtables, TS/TI),
BaseDescriptor::Sorter (ctor, operator(), cache_first_column) and every
DescriptorOrdering member. std::sort / std::unique / remove_if are ported
from libstdc++ (introsort: threshold 16, depth 2*lg(n), median-of-3,
unguarded partition, heap fallback, final insertion sort) because the
comparison order decides which ObjCache slots are filled and so the heap.

- **Oracle facts from disassembly:** `m_cache[t-1].resize(256)` writes 32 zero
  bytes then key -1 per entry; `cached_value = Mixed()` and ECK::get_value's
  `return {}` write only m_type; Dictionary bit test is `0x10000000`;
  LimitDescriptor::get_description inlines `print_value<size_t>` (stringstream,
  `_M_insert<unsigned long>`, str(), D1, insert "LIMIT(" at 0, append ")").
- **Copy, not move:** `SortDescriptor` declares `~SortDescriptor() = default`,
  which suppresses the implicit move constructor, so
  `new SortDescriptor(std::move(sort))` in append_sort is a COPY (vector copy
  ctor + `_M_copy_aligned`), and the by-value parameter is destroyed by the
  caller. Distinct/Limit/Filter have no declared destructor and really move.
  The unwind probe's allocation log (table_view `sort(col)`) caught the first
  version, which moved. Check for user-declared destructors before porting any
  "move".
- **Error code:** InvalidSortDescriptor is 3013 (use the generated table, do
  not hand-type codes).
- Controls caught by diff-test (queries trace): ascending flag ignored;
  total-ordering tiebreak reversed; distinct equality using total ordering.
  Not caught by traces but caught by unwind-check `sort_descriptor_checks()`:
  limit off by one; null-link ordering flipped.

## Fix: sort_descriptor.rs exception-safety guards (review follow-up to PR 72)

CodeRabbit flagged leaks on throw paths (a key copy or allocation failing
partway through). Added a `Partial` unwind guard that mirrors libstdc++'s catch
blocks: `veck_copy`/`vveck_copy` destroy the finished prefix and free the
buffer; `veck_assign`'s tail copy and `_M_range_insert`'s in-place tail copy
destroy what they built. In the reallocating `_M_range_insert`, the guard
destroys `[new_start, new_finish)` and frees the new buffer, leaving the
moved-from prefix empty. That is libstdc++'s basic guarantee, so it is NOT
restored. The sorter's by-value `ExtendedColumnKey` parameter is now destroyed
by a guard. `DescriptorOrdering::append(&&)` clears the source slot only after
the push succeeds. Normal paths are unchanged (verify: byte- and
heap-identical). Not changed: `max_element` on an empty IndexPairs in the
Sorter ctor. The oracle dereferences `end()` there too.

## Unit 62: collection.cpp

Ports `Collection::get_any` (the RQL path walker over nested Mixed
lists/dictionaries and typed links), `Collection` vtable/RTTI/dtors,
`CollectionBase::do_init_from_parent` and `out_of_bounds`, and the `_impl`
helpers (`virtual2real` x2, `real2virtual`, `update_unresolved`,
`check_for_last_unresolved`, `get_collection_size_from_ref`).

- **Weak-thunk technique (new, reusable):** collection.cpp.o is the FIRST
  archive definer of `BPlusTree<StringData>` / `BPlusTree<Mixed>` vtables,
  RTTI and weak members (C1/D1, `get`). Referencing them from Rust would
  re-extract the .o. Instead, a `global_asm!` thunk declares the target
  `.weak` and jumps through the GOT (`jmp *SYM@GOTPCREL(%rip)`). A weak
  UNDEFINED reference never extracts an archive member, so the symbol binds
  to whichever later member (list.cpp.o, dictionary.cpp.o, ...) defines it.
  Use this whenever a needed comdat's first definer is the unit being ported
  and other linked members also emit it.
- **String leaves:** a `BPlusTree<StringData>` leaf is an `ArrayString`
  (base +16), whose size is NOT `Array::size()` of the leaf (it holds an
  `Array*` + storage union). Use `array_string::size`. The first build
  segfaulted in `ArrayStringShort::find_first` for this reason.
- **out_of_bounds:** C++ allocates the exception first, then evaluates the
  `util::format` args right to left (property name, then class name through
  `get_obj()` vslot, then `get_collection_type` vslot 40). The short path is
  printed through a callback Printable calling
  `operator<<(ostream&, const vector<PathElement>&)`; the front path element is
  erased with copy-assign (PathElement has a user-declared copy-assign, so
  vector::erase uses it).
- **Mixed by value:** `get_any(QueryCtrlBlock&, Mixed, size_t)` takes the
  24-byte trivially-copyable Mixed in memory (repr(C) struct by value).
- `virtual2real(tree, ndx)` returns `ndx - adjust` (tombstones BEFORE ndx);
  it is only used by `Lst<ObjKey>::translate_index` for replication.
- Coverage: diff-test traces reach get_any/dtors/do_init_from_parent, but none
  of six controls was caught by traces. `collection_checks()` in the unwind
  probe catches all six: real2virtual not subtracting; dictionary size from
  top array; virtual2real/update_unresolved/check_for_last_unresolved with the
  unresolved test inverted; missing NULL for a missing dictionary key. A
  lower_bound -> upper_bound control is EQUIVALENT (a live index is never a
  tombstone index), so it is not a useful control.

## Skipped: collection_parent.cpp (again, with numbers)

`create_collection<>` inlines the constructors of ~30 Lst/Set/LnkLst/LnkSet/
Dictionary types. The Lst vtables come from list.cpp.o, but collection_parent
.cpp.o is the ONLY definer of 14 `Set<T>` vtables (Set<long>, Set<optional<..>>,
Set<UUID>, ...). Each vtable drags ~45 weak template members, so porting would
mean ~600 functions in Rust. The objects themselves are simple (a dump of the
constructed bytes: vptrs at +0/+8|+16, ObjCollectionParent vptr after them,
ColKey at +136 for Lst, nullable byte at +160). Revisit after set/list
templates are Rust-owned.

## Unit 63: version.cpp

Not linked into trace_runner (nothing calls it), so the gate is the unwind
probe's `version_checks()`: `get_version()` string/capacity/allocations,
`get_extra()`, `is_at_least` over a grid including the extra-string compare,
and `has_feature`. `get_version` keeps the C++ `std::stringstream` sequence
(ctor, `operator<<(int)`, `__ostream_insert`, `str()`, release buffer, dtor).
Controls caught: patch number; replication feature; `StringData <` on equal
prefixes. A signed/unsigned-char control is EQUIVALENT here: the left side is
always the empty `REALM_VERSION_EXTRA`, so no characters are compared.

PR 74 review follow-ups in the same commit: `collection_checks()` removes its
temp directory; size asserts for collection.rs ABI structs; the weak thunks
now test the GOT entry and abort with a message (instead of jumping to 0) if a
target is ever not linked.

## Unit 64: util/misc_ext_errors.cpp

The `realm.util.misc_ext` error category. Not linked into trace_runner; gated
by the unwind probe's `misc_ext_errors_checks()` (name, `message()` for every
value with capacity and allocation log, `error_code`/`error_condition`
round trips, `std::system_error` what(), typeid name, dynamic_cast).
- External-linkage class: vtable, typeinfo, typeinfo name (no leading `*`)
  and D0/D1/D2 are exported under the C++ names; the global object is a static
  vptr (constexpr ctor), so no constructor runs.
- The C++ static initializer's `__cxa_atexit(~MiscExtErrorCategory)` is NOT
  mirrored: that destructor is unobservable, and a Rust `.init_array` entry
  would add a startup hook to every binary linking the crate.
- An unknown value returns "" (the oracle disassembly shows
  `REALM_ASSERT(false)` emits nothing here).
- Controls caught (4): name text; one message text; unknown-value text;
  typeinfo name pointer.

## Unit 65: util/misc_errors.cpp

The `tigthdb.misc` (sic) error category: same shape as basic_system_errors
(anonymous class, function-local static, guard + `__cxa_atexit` on first use;
module-local vtable/RTTI with GCC's leading `*` in the typeinfo name).
`message(1)` is "Unknown error"; every other value is "" (the
`REALM_ASSERT(false)` emits nothing on that path in the oracle object). Not
linked into trace_runner; gated by `misc_errors_checks()` in the unwind probe.
Controls caught (3): name text; message for the wrong value; typeinfo name.

## Unit 66: util/random.cpp

`_impl::get_extra_seed_entropy`: low 32 bits of `system_clock::now()`
(libstdc++'s `high_resolution_clock`), `getpid()`, and a pre-increment of a
file-local atomic counter. Not linked into trace_runner; `random_checks()` in
the unwind probe checks the clock value lies between two reads taken around
the call, the pid, the counter's first value and its step, and that
`seed_prng_nondeterministically` (header template) still works through it.
Controls caught (3): counter not incremented; pid off by one; clock scale.

## Unit 67: util/resource_limits.cpp

POSIX branch: `system_has_rlimit` (true), `get_hard_rlimit`,
`get_soft_rlimit`, `set_soft_rlimit`. The Resource -> RLIMIT_* map is the
oracle's lookup table; out-of-range values map to 0 (`RLIMIT_CPU`) because
`REALM_ASSERT(false)` emits nothing there. Errors throw
`std::system_error(errno, system_category(), "getrlimit()/setrlimit() failed")`
via `file_mapper::throw_std_system_error`.
Gate: `resource_limits_checks()` in the unwind probe INTERPOSES
`getrlimit`/`setrlimit` (executable definitions win; `RLIMIT_STACK` hard =
infinity, `RLIMIT_CPU` soft = 0) to log ids/values and force both failures.
Controls caught (4): table order; infinity test; negative-to-infinity; soft vs
hard. The infinity control needed a zero-valued limit in the fake table to be
distinguishable.

## Unit 68: util/cli_args.cpp

`CliArgumentParser::add_argument` / `parse`, `CliArgument::as<std::string>`
/ `as<int64_t>`, plus `CliParseException`'s vtable, RTTI and D0/D1/D2 (this
object is its only emitter). Behaviour kept exactly, quirks included:
`--name` matches by PREFIX (`--countdown=3` sets `count`), `-x` short flags
need length 2, the value after `=` may be empty, and `as<int64_t>` reads a
possibly stale `errno` (the probe sets ERANGE first and both stacks throw).
Vectors grow via `collection::vec_append` (now pub(crate)), the libstdc++
`_M_realloc_append` mirror. Gate: `cli_args_checks()` in the unwind probe
(seven argv sets with the allocation log, nine `as<int64_t>` inputs, a direct
throw + dynamic_cast). Controls caught (4): exact-length name match; short
flag length; errno check; double push of unmatched args.

## Unit 69: util/platform_info.cpp

`get_platform_info(PlatformInfo&)` (five consecutive std::strings). On Linux
the osname is "Linux": `features.h` defines `REALM_ANDROID` as 0, and the
`#elif REALM_ANDROID` branch tests its value, so it is not taken. Fields are
copied from utsname 0/2/3/4 into a local `info_3` (each `= cstr` on an empty
string: cap `max(len, 30)` when len > 15), then `info = std::move(info_3)`
mirrors libstdc++ `operator=(&&)` per field: an SSO source is copied, a heap
source is stolen and the destination's old heap buffer is handed back to the
source (freed when `info_3` dies). uname failure throws
`std::system_error(make_basic_system_error_code(errno))`, built by hand
(runtime_error(ec.message()) + system_error vptr/code). Gate:
`platform_info_checks()` in the unwind probe INTERPOSES `uname` (field lengths
0..64 across every capacity class, plus EACCES), pre-fills `info` with
SSO/heap strings and logs allocations; also runs the inline string version.
Controls caught (4): min-capacity rule; buffer hand-back in move-assign;
utsname field index; osname text.

## Unit 70: util/enum.cpp

`_impl::EnumMapper` ctor (C1/C2) and `parse` (module `enum_mapper.rs`;
`enum` is a Rust keyword). The two `std::map`s are built node by node as
libstdc++ 13 does: C++17 `map::emplace(k, v)` is `lower_bound` then, only if
the key is absent, `_M_emplace_hint_unique` (72-byte node, pair constructed
with an exact-capacity string copy, `_Rb_tree_insert_and_rebalance` from
libstdc++.so). A duplicate allocates nothing: `REALM_ASSERT(was_inserted)` is
compiled out (no terminate call in the object). The insertion slot of an
absent key is unique, so a plain descent picks the same parent and side as
the hint path. `ctype<char>::tolower` of the classic locale only maps A..Z.
`value_to_name` keeps the original case (tolower happens after its emplace).
New layout constants: EnumMapper_*, RbNodeIntString_SIZE,
PairIntString_second, RbNodeStringInt_SIZE, PairStringInt_second.
Gate: `enum_checks()` in the unwind probe (four tables incl. empty, value and
case-folded duplicates, non-ASCII and long names; prints both trees' shape and
colours, allocation logs, parse results, and `util::Enum` << / >>).
Controls caught (4): ignore_case fold skipped; duplicate-value insert; parse
always found; inverted insertion side.

## Unit 71: util/json_parser.cpp

`JSONParser::ErrorCategory` (exported vtable/RTTI/D0-D2, `name`, `message`;
other values hit `REALM_UNREACHABLE` at line 68), the constant-initialized
`JSONParser::error_category` object, `make_error_condition`, and
`Event::unescape_string`. The `.init_array` atexit registration of
`~ErrorCategory` is not mirrored (exit-time only, as in unit 64). Quirks kept:
surrogate pairs combine without `+ 0x10000`; hex test is libc `isxdigit` on
the sign-extended char; an invalid `\u` writes `\u` and the rest is copied as
text; a trailing lone `\` is dropped; the asserts are compiled out.
Gate: `json_parser_checks()` in the unwind probe (category, conditions,
unreachable report in a child, 32 escape bodies, a real parse). A first
boundary control (`i + 4 <= size`) was equivalent because the byte after the
body was always the closing quote; two raw ranges ending in a hex digit now
catch it. Controls caught (5): surrogate +0x10000; both length tests; unknown
escape backslash; message text.
Also in this commit (PR 82 review): local std::string buffers are u64 arrays
(8-byte aligned) in enum_mapper/platform_info/query_value/unicode, and
enum_checks prints every parse allocation and misses.

## Unit 72: util/bson/regular_expression.cpp

`bson::RegularExpression` (module `bson_regex.rs`): both constructors (C1 =
C2), `pattern()` (sret copy), `options()`, `operator<<(ostream&, const
Option&)`. The by-value `std::string pattern` parameter arrives as a pointer
to the caller's temporary. `m_pattern` (@0) is copied before the option chars
are folded, so an invalid char frees it during unwind (probe allocation log
shows `+pattern +copy +exception -copy -pattern`). `operator<<` uses the
libstdc++ char inserter (padded insert when a width is set, else `put`) and
re-reads the option through the reference after each insert.
Gate: `bson_regex_checks()` in the unwind probe (3 patterns x 9 option strings
incl. invalid and non-ASCII chars, Option ctor with out-of-range values, setw
output, default ctor). Controls caught (4): m_pattern not freed on throw; fold
assigns instead of ORs; 's' flag value; width ignored in the inserter.

## Unit 73: impl/simulated_failure.cpp

Built without `REALM_ENABLE_SIMULATED_FAILURE`, the object holds only the
anonymous-namespace `realm.simulated_failure` error category and
`make_error_code(SimulatedFailure::FailureType)`. Same shape as
misc_errors.rs, but the category is a namespace-scope constant-initialized
object (no guard); its `.init_array` atexit registration is not mirrored
(exit-time only, as in unit 64). Messages are exact-capacity copies; values
outside 0..6 return an empty string (`REALM_ASSERT(false)` compiled out).
Gate: `simulated_failure_checks()` in the unwind probe (every value plus
out-of-range ones, allocation log, RTTI, conditions). Controls caught (4):
swapped message; non-empty default; category name; value masking.

## Unit 74: util/timestamp_formatter.cpp

`TimestampFormatter(Config)` (C1 = C2; `Config` {bool, Precision, const
char*} arrives in RSI:RDX), `format(time_t, long)` (returns string_view
{len, ptr} in RAX:RDX) and `make_format_segments`. The constructor builds the
`MemoryOutputStream m_out` member in place exactly as GCC inlines its ctor:
`ios_base()` on the virtual base @184, basic_ios fields zeroed, construction
vtable `_ZTCN5realm4util18MemoryOutputStreamE0_So` (+24 / +64), then
`basic_ios::init(&m_streambuf)`, final vtables (+24 / +64), the streambuf
(basic_streambuf vptr, six null pointers, `locale()`, then the
MemoryOutputStreambuf vptr), `imbue(classic())` and the inlined `fill('0')`.
The vtables/VTT are weak and first emitted by group.o (always linked, ahead
of memory_stream.o in the archive), so they are referenced, not defined.
`format` mirrors the inlined `util::put_time`: getloc copy, use_facet's
standard-facet fast path (index check, no dynamic_cast), locale released,
strlen, `widen(' ')`, `time_put::put` with the ostreambuf_iterator in two
registers. NOTE: put_time overflowing the 64-byte buffer does not set
badbit (the iterator only records failure); only the `<< long` fraction does,
which is when "Failed to format timestamp" is thrown.
New layout constants: TimestampFormatter_SIZE, MemoryOutputStream_SIZE,
MemoryOutputStreambuf_SIZE, StdBasicIos_SIZE, StdIosBase_SIZE,
TimestampFormatterConfig_SIZE.
Gate: `timestamp_formatter_checks()` in the unwind probe (11 formats x 4
precisions x UTC/POSIX-TZ local x 4 times, overflow and throw, chrono
overload, ctor/format/delete allocation logs). Controls caught (4): fill
char; millisecond divisor; %T split; failbit check.

## Unit 75: util/uri.cpp

`Uri(string_view)` (C1 = C2; the view arrives as (len, ptr)), `try_parse`,
`parse` (both return by sret: `StatusWith<Uri>` is the Status bind_ptr @0 +
`optional<Uri>` @8, engaged flag @168, 176 bytes), the five setters,
`canonicalize`, `get_auth(userinfo, host, port)`, `uri_percent_encode/decode`.
Heap rules mirrored:
- the ctor's `assign(first, last)` is `_M_replace` on an empty string, so
  16..29 bytes get capacity 30 (`_M_create(n, 15)`);
- setters use libstdc++'s `_M_assign` (self-assignment safe);
- `substr` temporaries are exact copies, move-assigned;
- the error `StatusWith(code, std::string reason)` COPIES the formatted
  reason (`Status(code, Reason&&)` builds `std::string{string_view{reason}}`)
  before `ErrorInfo::create`;
- `parse` copies the Uri out of the StatusWith (exact capacities) and
  throws `Exception(Status copy)` (refcount + 1) otherwise.
The string streams use libstdc++'s ctor; normal-path destruction frees the
buffer the inlined (sized) way first. The decode error mirrors the cold path:
`__cxa_allocate_exception`, `operator+` (reserve + 2 appends), the
out-of-line `EWB<runtime_error>(string&&)` (std::runtime_error(const
string&) copy; sha_crypto.rs now has `util_runtime_error_ctor_string` and
`throw_constructed_util_runtime_error`), dispose the temporary, throw.
REALM_ASSERT in get_auth is compiled out (assertions off); parse keeps the
`REALM_ASSERT_RELEASE(m_value)` terminate (status_with.hpp:100). uri.o's weak
EWB/StatusWith/Uri comdats are not referenced from elsewhere, so not defined.
global_key.rs's stream helpers (set_fill, set_width, set_flags_field) are now
pub(crate). New layout constants: Uri_*, StatusWithUri_*, OptionalUri_*,
IosFmt_uppercase, ErrorCodes_BadServerUrl.
Gate: `uri_checks()` in the unwind probe (32 inputs through ctor / try_parse /
parse / canonicalize / get_auth, every setter accept/reject + self-assign,
encode/decode round trips and every decode error, allocation logs and
capacities). Controls caught (5): no _M_create doubling; rfind->find in
get_auth; no uppercase in encode; reason moved instead of copied;
canonicalize ignoring auth-only URIs (needed the "//host" inputs to catch).

## Unit 76: util/load_file.cpp

`util::load_file(const std::string&)` (22 lines; outside the first 60 of
queue.md, which lists only 60 of the 103 units). `util::File{path}`
(mode_Read; File is 48 bytes, held in a CxxObj), then the inlined
`Buffer<char>::reserve_extra(used, 256)`: overflow of `used + 256` throws
`BufferSizeOverflow`; below capacity it grows to `max(cap*3/2 (saturating),
used+256)` as `new char[n]()` (zeroed), memmove of the used bytes, `delete[]`
of the old array. Reads at `used` until `File::read` returns 0; then the
result string (exact capacity), `delete[]` buffer, `~File`.
BufferSizeOverflow's vtable/typeinfo/D1 are weak and first emitted by query.o
(always linked), so they are referenced. New layout constants:
File_mode_Read, UtilFile_SIZE, UtilBufferChar_SIZE.
Gate: `load_file_checks()` in the unwind probe (15 file sizes across the
256 / x1.5 growth steps and the 15-byte SSO limit, a missing path, a
directory; allocation logs, capacities, content hashes). Controls caught (4):
growth x2; min extra 128; buffer freed before the string is built; wrong
open mode. The zero fill is unobservable (every byte read is overwritten).

## Unit 77: util/timestamp_logger.cpp

`TimestampStderrLogger(Config, Level)` (C1 = C2; Config in RSI:RDX, level in
ECX), `do_log`, and the class's vtable [0, TI, D1, D0, do_log], typeinfo
(si, base Logger) and D0/D1/D2: the class is header-only and only
timestamp_logger.o emits them. Layout: Logger 32 bytes, TimestampFormatter
@32 (480 total). Ctor: the inlined `Logger()` (logger.rs `logger_base_ctor`,
now pub(crate)), the final vptr BEFORE the member, `TimestampFormatter(Config)`
(unwind destroys the Logger part), then
`LogCategory::set_level_threshold(this, level)`. The destructor mirrors the
inlined `~TimestampFormatter`: MOS vptrs (+24/+64) with basic_streambuf's
vptr, `~locale` on the streambuf, construction vtable (+24) and basic_ios
vptr, `~ios_base`, the segment string, `~Logger`. `do_log` calls
`system_clock::now()` BEFORE taking the function-local static mutex, floors
to whole seconds (one less when `sec*1e9 > ns`, i.e. negative times), then
cerr << format << ": " << category name << ": " << level prefix (null ->
badbit) << message << '\n'. DEVIATION: the static mutex is a zeroed Rust
static (glibc's `pthread_mutex_init(m, nullptr)` state) without guard or
atexit destructor.
Gate: `timestamp_logger_checks()` in the unwind probe. The probe interposes
`clock_gettime` (CLOCK_REALTIME) to pin `now()` and redirects std::cerr
into a string; 5 configs x 4 times x 5 levels x 2 categories, the buffer
overflow throw out of do_log (later logs prove the mutex was released),
the default config, allocation logs. Controls caught (4): segment string not
freed in the dtor; separator; no floor for negative times; threshold not set.

## Unit 78: chunked_binary.cpp

`ChunkedBinaryData`'s out-of-line members (iterator, size, is_null, empty,
operator[], hex_dump, write_to, copy_to, get_first_chunk) plus the private
`util::hex_dump<char>` instance (only chunked_binary.o emits it; nothing else
references it). The object is a single 48-byte `BinaryIterator`; each member
walks a copy with the inlined `get_next()`, which calls the ported
`BinaryColumn::get_at(ndx, pos)` (column_binary.rs, whose BinaryData fields
are now pub(crate)) or yields `m_binary` once. operator[] out of range
throws `RuntimeError(RangeError, "Offset is out of range")`. hex_dump: per
byte `[separator] setw(min_digits) setfill('0') hex uppercase <<
int64_t(byte)` (min_digits < 0 -> 2; null separator -> badbit, nothing
written) into an ostringstream; chunk dumps appended to the NRVO result.
copy_to inlines `AppendBuffer::resize(size())` (Buffer growth: x1.5,
zeroed new[], copy used, delete[]) then memmoves each chunk.
LINK GOTCHA (fixed here): chunked_binary.o was the FIRST librealm.a member
emitting the weak `std::ctype<char>::do_widen`, which global_key.rs and
timestamp_formatter.rs referenced for GCC's devirtualisation check - so the
probe extracted chunked_binary.o and the link failed with duplicate
definitions. global_key.rs now takes the address through a global_asm
`.quad` with a `.weak` undefined reference (`do_widen_addr()`), which never
extracts an archive member.
New layout constants: AppendBufferChar_*, UtilBufferChar_m_*,
ErrorCodes_RangeError, ChunkedBinaryData_SIZE.
Gate: `chunked_binary_checks()` in the unwind probe (default, BinaryData
null/empty/short/long, BinaryColumn rows null/empty/small/300 B/17 MiB in
several chunks; every member, hex_dump with 4 separators x 5 min_digits,
copy_to into AppendBuffers of 4 starting sizes, allocation logs). Controls
caught (5): default digits; operator[] index (probe aborts); copy_to
growth x2; single-chunk iteration; lowercase hex.

## Unit 79: util/interprocess_mutex.cpp

The whole file is `#if REALM_PLATFORM_APPLE` (the dispatch-semaphore
`SemaphoreMutex`). On Linux the object defines no strong symbols at all; it
only emits weak `File::Streambuf` comdats (vtable/typeinfo/members) that
many other members emit too. There is nothing to write in Rust: the port is
the entry in ported_units.txt, and check_replaced confirms the object is not
linked into the hybrid. Revisit if a macOS gate is added (the Apple path
would need dispatch_semaphore_* bindings).

## Unit 80: util/compression.cpp

zlib-only on Linux (no `REALM_USE_LIBCOMPRESSION`). Module `compression.rs`:
the anonymous `ErrorCategoryImpl` (constant-initialized; the `.init_array`
atexit is not mirrored, as in unit 64; `message` copies the literal at exact
capacity and anything outside 1..8 is `REALM_UNREACHABLE` at line 86),
`compress`, both `decompress`, `compress_bound`, `allocate_and_compress`,
both `allocate_and_compress_nonportable`, `decompress_nonportable`,
`decompress_nonportable_input_stream`, `get_uncompressed_size_from_header`.
compression.o is the ONLY definer of several comdats, so Rust defines them:
`CompressMemoryArena` vtable/typeinfo/alloc/free/D0-D2, `Alloc` and
`InputStream` typeinfo, `SimpleInputStream::next_block`/D0-D2 (its vtable is
emitted by users, not here). The module-local `DecompressInputStreamNone`
(32 B) and `DecompressInputStreamZlib` (168 B: z_stream at 32, AppendBuffer
at 0x90) get Rust vtables/typeinfo with GCC's leading `*`.
Notes:
- `REALM_ASSERT` is compiled out (inflate_zlib_header's checks vanish); the
  unknown-inflate-result `REALM_UNREACHABLE` is line 474.
- Success is `std::error_code{}`: value 0 with `system_category()`.
  `ec == error::X` compares value and category pointer.
- `deflateInit_`/`inflateInit_` get the oracle's `ZLIB_VERSION` "1.3" and
  sizeof(z_stream) 112.
- `decompress(Span, Span)` inlines its `SimpleInputStream` adapter (no vtable
  emitted); Rust uses a private one-slot table pointing at the exported
  `next_block`.
- `std::vector<char>::resize` is `_M_default_append`: len = size + max(size,
  n), new before delete (sized). `CompressMemoryArena::resize`: zeroed
  `new[]`, then `delete[]` old. `AppendBuffer::reserve` keeps `m_size`.
- `throw std::system_error(ec, what)` (GCC 13 inline ctor): message string,
  `insert(0, ": ")`, `insert(0, what)` (serializer `s_prepend`), runtime_error
  copy, release. `what` is the z_stream `msg` (null would fault in both).
Gate: `compression_checks()` in the unwind probe, which interposes
deflateInit_/deflateEnd/inflateInit_/inflate/inflateEnd (counting, forced
failures, an unknown inflate rc in a child) and logs allocations: category,
3 data kinds x sizes x levels x buffer sizes x arenas, decompress round trips
in chunked streams, corrupt/truncated/trailing/dictionary inputs, a
throwing source, allocate_and_compress with 4 vector shapes, nonportable
round trips through both readers, hand-made headers, arena growth on
out_of_memory, the system_error throws. PROBE GOTCHA again: the header's
`CompressMemoryArena::alloc` is inlined into the probe unless called through
a volatile pointer-to-member. Controls caught (6): vector growth; arena
alignment; a message text; decompress_none trailing-data test; ": "
separator; 1 MiB stream buffer cap.

## Unit 81: util/file.cpp

POSIX build (no std::filesystem, no file-lock emulation, posix_fallocate,
encryption compiled in). Module `file.rs`: every `File`, `File::MapBase` and
`DirScanner` member plus `try_make_dir`, `make_dir`, `make_dir_recursive`,
`remove_dir`, `try_remove_dir(_recursive)`, `make_temp_dir/_file`,
`page_size`. Layout: `m_fd` 0, `m_have_lock` 4, `m_encryption` 8, `m_path` 16;
MapBase 48 B (encrypted mapping at 40); `EncryptedFileMapping::m_observer` at
56 (layout probe). Notes:
- `m_path = path` is `_M_replace`: a 16..29-byte path into an empty string
  gets capacity 30, a longer one exact; reopening a File reuses the buffer
  when it fits (new helpers `serializer::s_assign`, `s_copy_assign`).
  The traces never see the difference (paths are short): only the probe
  catches it.
- The move ctor / move assignment do NOT move `m_path` (target keeps its own;
  a moved-to new File has an empty path). Move assignment `close()`s first.
- `close()` frees the EncryptedFile inline: mappings vector (sized delete),
  `~AESCryptor`, delete 248. `set_encryption_key` constructs the new one
  before freeing the old.
- `FunctionRef` is passed BY VALUE in two registers (obj, callback) here,
  not by pointer (contradicts the older note): `for_each(path, obj, cb)`.
  A throwing handler terminates (the callback thunk is noexcept).
- `is_same_file_static` fstat's f2 first (GCC right-to-left).
- Error texts are `format_errno` (`%1` = realm.basic_system message). The
  `message()` string must live until `format` returns and the formatted
  `std::string` until the exception is constructed (load_file's probe
  alloc log caught the Vec-based first draft): `errno_msg!` macro +
  `throw_system_error_built`.
- `Exists` (anonymous) gets local Rust vtable/typeinfo `*N5realm4util12_GLOBAL__N_16ExistsE`.
- New `cxx::noexcept(f)`: a global_asm frame whose LSDA has an empty
  call-site table, so a C++ exception escaping `f` calls std::terminate with
  the exception active (verbose handler prints type + what), exactly like a
  GCC `noexcept` function. Used for close/unlock/rw_unlock/~File/MapBase
  dtor/unmap/move/try_extend_to.
- file.o is first definer of `format_errno<...>` (3), `~unique_ptr<EncryptedFile>`
  and `std::system_error(int, cat, const string&)`: not referenced from Rust.
Gate: `file_checks()` in the unwind probe (interposes posix_fallocate and
flock): temp names under 5 TMPDIRs x 3 prefixes, open/get_path for 4 path
lengths, moves, rw/size/seek/lock matrix, unique ids, prealloc manual
fallback (+4097 chunk) and errors, all open errors (incl. Exists), exists/
is_dir/remove/move/copy, resolve/parent_dir (10 cases each, alloc logs),
make_dir*/DirScanner/for_each/try_remove_dir_recursive, Maps (move, reserve,
extend), encrypted read/write/prealloc, 15 terminations (asserts and
noexcept). Controls caught (7/7 via unwind-check): exact-capacity assign;
parent_dir separator run; 4096-byte zero chunk; ENOTDIR message; `..` not
skipped; unlock not clearing m_have_lock; move ctor copying m_path. The
assign control is NOT caught by diff-test.

## Unit 82: util/encrypted_file_mapping.cpp
`AESCryptor` (OpenSSL EVP AES-256-CBC, HMAC-SHA224 via sha_crypto),
`EncryptedFile`, `EncryptedFileMapping`, the size conversions and
`DecryptionFailed::get_message_with_bt`. 1076 lines, 49 T symbols.
- Encrypted output IS deterministic here: the IVs are counters (`iv1` bumped
  per write, 0 skipped) and the CBC IV is `iv1 || data_pos (LE) || 0`. So
  the probe hashes the whole encrypted file after each phase; the trace gate
  still never opens a realm with a key (rule 5 is about realm-level writes).
- Layout: AESCryptor 176 (ctx 0, key 8, iv_buffer 72, cache 96,
  vector<bool> 120, rw 160, dst 168); EncryptedFile 248 (mutex 0, fd 40,
  cryptor 48, mappings 224); EncryptedFileMapping 72 (file 0, addr 8,
  first_page 16, page_state 24, access 48, observer 56, marker 64).
- libstdc++ growth, mirrored by element size (`RawVec`): `reserve` exact;
  `_M_default_append` / `_M_fill_insert` / `_M_realloc_insert` grow to
  `size + max(size, n)`. `vector<bool>::resize` = `_M_fill_insert` with
  words `(len+63)/64`; `assign(size(), false)` memsets the WHOLE storage
  (`_M_initialize_value`). `set()` clears page_state then resizes (len = n).
- `CheckedLockGuard` = `std::unique_lock<std::mutex>`: pthread_mutex_lock,
  failure -> `std::__throw_system_error(err)`. noexcept fns (flush, sync,
  write_barrier, dtor, get_iv_table, write, crypt, try_read_block) wrap
  in `cxx::noexcept` (crypt's handle_error inside write terminates).
- REALM_ASSERT compiled out; validate/validate_page are empty (no REALM_DEBUG).
- `DecryptionFailed`: vtable/TI/TS/D0-2 via `exception_class!` in
  exceptions.rs (this .o is the only vtable emitter; alloc_slab.o emits
  TI/TS weak too). C1 order: empty path string, get_message_with_bt, base
  ctor, temps freed, vptr. read()'s timeout inlines it AFTER the format;
  throw_decryption_error allocates the exception BEFORE the format.
- get_message_with_bt: library stringstream ctor/str() are the inlined
  code's equivalents; release_stringstream_buf before the normal destroy.
- try_read_block: `cerr << text << std::hex << pos << std::endl` (hex sticky).
Gate: `encrypted_file_mapping_checks()` (interposes EVP_CIPHER_CTX_new and
EVP_CipherInit_ex): size conversions, 70-page RW mapping write/flush with a
WriteMarker log, file hashes per phase, a second (copying) mapping, a
second EncryptedFile decrypting, write propagation, mark-stale re-read,
extend_to/set alloc logs, fresh-file reads for never-written / restored-IV /
corrupt-once / corrupt-twice / zeroed / truncated pages (with and without
to_modify), the observer retry loop (call counts), try_read_block's cerr
lines, dtor flush, ctx_new failure, CipherInit failure (terminate).
Controls caught (4/4 via unwind-check): growth rule `size + n`; CBC IV pos at
bytes 8..16; retry bound 5 -> 4; invalidate_ivs no-op.

## Unit 83: group_writer.cpp
`GroupWriter` (free-space search, free-list rebuild, compaction/evacuation,
backdate), `WriteWindowMgr` + `MapWindow`, `GroupCommitter::commit`,
`InMemoryWriter`. 1442 lines, 43 T symbols; 14 first-defined comdats
(InMemoryWriter vtable/TI/TS/D*/write_array, GroupWriter TI/TS/VT, the two
vector dtors) are referenced by nothing else, so they stay unexported Rust
statics. Only db.o / transaction.o call in (ctor, dtor, write_group,
prepare_evacuation, sync_according_to_durability, GroupCommitter).
- Layout: GroupWriter 656 (vptr 0, group 8, alloc 16, durability u16 24,
  window_mgr 32, arrays 88/200/312, current_version 424, oldest 432,
  top_ref_map 440, any_new_unreachables 488, free_space 496, locked 504,
  evac_limit 512, backoff 520, logical_size 528, not_free 536,
  under_evac 560, size_map 584, evac_progress 632). WriteWindowMgr 56,
  GroupCommitter 80. MapWindow (cpp-private) = Map<char> 48 + base_ref +
  alignment = 64; InMemoryWriter 24; backdate's FreeList 368 (make_unique
  sizes in the disasm confirm all three). Durability is uint16_t.
  DB::m_logger 880 and Transaction::db 512 measured with the
  explicit-instantiation member-pointer trick (both private).
- The `std::multimap<size_t,size_t>` size map decides placement: equal keys
  insert to the RIGHT (`_M_emplace_equal`: go left only on `k < key`),
  48-byte nodes, libstdc++ `_Rb_tree_insert_and_rebalance` /
  `_rebalance_for_erase`. Control flipping that to `<=` breaks diff-test.
- Vectors: emplace_back growth `n + max(n,1)`, reserve exact; local
  vectors freed at scope end (LocalVec). recreate_freelist sorts with
  libstdc++ introsort (copied for 24-byte FreeSpaceEntry).
- get_logger() copies a shared_ptr (refcount only) - mirrored as a pointer
  read. Logger::log(level, ...) uses the logger's own m_category.
- REALM_ASSERT_RELEASE[_EX] kept with the C++ strings/line numbers;
  REALM_ASSERT_3 / SimulatedFailure compile to nothing in this build.
- MaximumFileSizeExceeded (needs a size > 3/4 SIZE_MAX) builds its message
  in a stack buffer instead of the C++ string temporaries.
Gate: diff-test (every commit), plus `group_writer_checks()`: 3.2 MB of
blobs, delete with a pinned reader, a chain of 8 pinned versions released in
the middle (backdate), 120 commits through compaction ("Start compaction",
"New logical size", backoff stage), for a file DB and an in-memory DB
(InMemoryWriter). Prints stats, evacuation stage, file hash and the hash of
each commit's allocation sequence. GOTCHA: the oracle writes heap pointer
bytes into array padding at compaction, so the file hash is only stable
without ASLR: the check re-execs the probe (RGW_CHILD=1) under
personality(ADDR_NO_RANDOMIZE), like the diff-test's `setarch -R`.
Controls caught (4/4): multimap equal-key order (diff-test + unwind);
vector growth `n + 1` (unwind alloc hash); backdate disabled (unwind,
after adding the pinned-chain phase); evacuation limit `2*used`.

## Unit 84: alloc_slab.cpp
- All 64 T symbols of alloc_slab.o, plus Slab D1/D2, the SlabAlloc vtable/
  TI/TS, SlabAlloc::Retry TI/TS and the anonymous-namespace
  InvalidFreeSpace (vmi TI, TS `*N12_GLOBAL__N_116InvalidFreeSpaceE`).
  Layout from the probe: SlabAlloc 480, MapEntry 104 (xover at 56),
  OldMapping 56, OldRefTranslation 24, RefTranslation 56.
- InvalidDatabase moved to exceptions.rs (vtable/TI/D0-D2 + C1/C2): its ctor
  formats "Failed to open Realm file at path '%1': %2", or "Failed to memory
  buffer:" + msg for an empty path. Code 1021, errno 0.
- Typed catch clauses (validate_header's InvalidDatabase rethrow,
  attach_file's FileAccessError, DecryptionFailed) are global_asm catch
  frames: write the C++ with try/catch, `g++ -O2 -S
  -fno-reorder-blocks-and-partition -fcf-protection=full`, rename the labels,
  skip DW.refs another module already defines (codegen-units = 1 means one
  asm blob). do_free's read-only path is catch(...) -> try_catch_all.
- C++ destroys a throw operand's string temporaries BEFORE __cxa_throw (the
  exception object is allocated first). Checked in the oracle disasm.
- `new RefTranslation[n]()` = `_Znam(n*56+8)` with the count cookie first;
  delete[] = `_ZdaPvm(p-8, n*56+8)`.
- std::map<int|size_t, ...> helpers are generic over a Key trait; emplace
  allocates the node before finding the position (libstdc++ order).
- Probe: RaceDetector::busy is default-private (`#define private public`
  doesn't reach it) - reach it with reinterpret_cast<std::atomic<bool>*>.
Gate: diff-test, plus `alloc_slab_checks()`: churn through alloc/free/
realloc with the allocation hash, purge/reset, an invalid free space state,
a busy race detector, header validation of buffers, read-only frees, an
in-memory slab, file attaches (missing, new, empty read-only, junk, junk
cleared, small, unaligned, unaligned shared -> Retry, 64 MB), the streaming
form + conversion (file hash), and an xover mapping on a 128 MB sparse file.
Controls caught (3/3): grow_slab without the already-allocated floor
(unwind only - traces never grow a third slab); push_freelist_entry at the
tail (diff-test `mixed` + unwind); find_larger without the BB+FB overhead
(8 traces + unwind).

## Unit 85: group.cpp
- Every group.o symbol that anything else references is defined in Rust: all
  Group T functions, Group vtable/TI/TS, TableWriter TI, DefaultTableWriter
  vtable/TI/D0-D2, MemoryInput/OutputStream(+buf) vtables, VTTs, construction
  vtables, RTTI and D0/D1/D2/thunks, `Group::fake_target_file_format`.
  Comdats group.o first-defines that nobody else references
  (TransactLogBufferStream members, `read_int<>`, the map emplace, the
  `vector<Table*>` dtor) are simply not emitted. `Replication::
  get_history_type` already lives in replication.rs.
- STATIC INIT ORDER: group.o's initializer (cpuid_init + new 24, 24, 40 for
  the two table recyclers and their mutex) runs in the oracle after
  realm_coordinator/driver and BEFORE `_GLOBAL__sub_I_db.cpp`. Rust's own
  .init_array entry (`group_early_init`) parses `/proc/self/exe`'s ELF
  symtab with open/lseek/mmap (no malloc), finds `_GLOBAL__sub_I_db.cpp`,
  computes the load base from an anchor (`Group::size`, runtime address minus
  st_value), and swaps db's .init_array slot (mprotect) for a trampoline that
  runs the group init and then db's. Fallback: run the init immediately.
  Reuse for any unit whose static init must sit at a specific slot.
- advance_transact inlines `TransactLogParser::parse<TransactAdvancer>`.
  Mirrored in Rust: `new char[1024]` (zeroed) + SSO `m_string_buffer`;
  `read_int<T>` with the digit/overflow rules; dictionary keys only touch the
  string when they span two input blocks (clear + resize = `_M_create`
  doubling); `SelectCollection(ByPath)` builds a StablePath vector (8-byte
  elements, doubling, sized delete). Destruction: string, then delete[].
  The schema handler is `m_schema_change_handler`'s callable, vtable byte
  offset 16. `vfn(obj, off)` takes a BYTE offset.
- get_primary_key_columns_from_pk_table: `"class_" + std::string(sd)` - the
  rhs is built first (exact capacity), so operator+ always appends to the SSO
  lhs (cap max(total, 30) when > 15). map<TableRef, ColKey> emplace =
  lower_bound + node 0x38 + `_Rb_tree_insert_and_rebalance` at the unique
  slot (the hint slot equals the root-descent slot for a new key). Table
  iterators are 336 bytes; their dtor is `~Cluster` on m_leaf (+16).
- NEVER `drop(x)` a Rust struct that holds a live C++ object: `drop` MOVES the
  value first, so SSO/`ios_base::_M_word`/File-path self-pointers dangle
  (free(): invalid pointer in ~File during Group::write). End lives in place:
  `drop_in_place(&mut x)` + mark dead.
- Gate: diff-test (every trace without `nocompact` compacts through
  Group::write(File&)), plus
  `group_checks()` re-executed without ASLR (RGROUP_CHILD=1): catalogue
  errors (TableNameInUse, Name too long, NoSuchTable, CrossTableLinkTarget),
  ObjLink lookups, write_to_mem/write(path)/write(path, version)/write
  (ostream) hashes, Group(buffer/file/owned buffer), operator==, the pk-table
  helper, the 130-table accessor recycler, validate_top_array's messages,
  read_only_version_check, history helpers, and advance_transact with a
  schema handler over table/column/collection/dictionary/nested-Mixed logs.
  rename_table does NOT check the name length (70 chars crashes the oracle in
  ArrayStringShort::set) - left out of the probe.
Controls caught (3/3): TransactAdvancer column instructions not flagged
(unwind "notified" counts); pk map node size 0x40 (unwind alloc hash);
history version tag +1 in Group::write (diff-test, all traces + unwind file
hash).

## Unit 86: cluster_tree.cpp
- Chosen over db.cpp: same size, but only 27 symbols other objects need (db.o
  first-defines 195) and no static init. All 72 T symbols are exported from
  Rust: ClusterNodeInner, ClusterTree, ClusterTree::Iterator. The
  ClusterNodeInner and ClusterTree vtables/RTTI and the `_ZThn56_` thunks
  (ArrayParent sits at +56 in every ClusterNode) are emitted by global_asm.
- ClusterNodeInner layout: 200 bytes (Cluster 192); m_sub_tree_depth +0xc0,
  m_shift_factor +0xc4 (= depth * 8). m_keys is a ClusterKeyArray at +0x78
  whose parent is this+0x38. Iterator is 336 bytes; its dtor is `~Cluster` on
  m_leaf (+0x10).
- `insert_column`/`remove_column` hold each child in a `shared_ptr` built
  from a raw `get_node` result: node first, then the 0x18 control block; on
  release the node is deleted before the block. Mirror both orders.
- remove_all_links: `BPlusTree<ObjKey>` leaves are `ArrayKeyNonNullable`
  (`bplustree.hpp:269`): keys are stored AS-IS. Only scalar link columns
  (`ArrayKey`) store key + 1. Getting this wrong passed every trace (no trace
  clears a table that has list/set links) and left list/set backlinks behind;
  the probe's per-column backlink counts found it.
- `BPlusTreeBase::init_from_parent` is inline (no symbol): read the child ref
  through the parent's `get_child_ref` vslot, then `init_from_ref`.
- dump_objects writes to `std::cout` through `__ostream_insert`/`_M_insert<long>`
  with the hex/dec basefield flags set by hand; the child prefix
  `lead + "   "` is a scoped Rust-built std::string (never moved).
- PROBE GOTCHA: `write_to_mem` copies malloc'd array memory including
  padding. Even with ASLR off, the oracle and hybrid probe binaries differ in
  size, so their heaps start at different addresses and stale heap pointers
  in padding differ (seen as 1 byte at a padding offset). The cluster_tree
  child sets `mallopt(M_PERTURB, 0x5a)` so every fresh allocation is filled
  with a fixed byte, and is exec'd with GLIBC_TUNABLES=glibc.malloc.
  tcache_count=0 because tcache returns reused chunks WITHOUT the perturb
  fill. Use both in any probe child that hashes write_to_mem output.
- Typed-link columns cannot be created in v14.14 ("TypedLink properties not
  yet supported"), so the TypedLink branches of remove_all_links are only
  reachable through Mixed (covered: scalar, list and dictionary of Mixed).
- Gate: diff-test, plus `cluster_tree_checks()` re-executed without ASLR
  (RCT_CHILD=1): 70000-row depth-2 tree, Iterator `+=`/`++`/`go`/`+`/
  negative `+=`, advancing past a deleted object, StaleAccessor on deref,
  OutOfBounds from go(), KeyNotFound, KeyAlreadyUsed, erase in runs of 300
  (merges) and every 7th key, erase all (root collapse), clear() on a source
  with link/list/set/dictionary/Mixed/list<Mixed>/dictionary<Mixed> links and
  on a target, enumerate_string_column, dump_objects (258 rows: inner node).
Controls caught (5/5): erase merge threshold 3/4 -> 2/4 (probe only: no trace
erases ~300 rows); shift factor depth*9 (diff-test: binary_upgrade,
find_bits, int_nulls, queries, string_upgrades); split ref index off by one
(diff-test crash); inner node fan-out 256 -> 257 (probe only: needs > 65536
rows); BPlusTree<ObjKey> key - 1 (probe only, backlink counts).

## Unit 87: db.cpp

All-or-nothing: db.o strongly defines ~65 functions, so any one left to C++
re-extracts the object and every Rust definition becomes a duplicate. Split
into `db.rs` (helpers, exports, static init) and `db/{shared,txn,catch,
async_helper,open}.rs`.

- Init order: db.o's `.init_array` slot (`DBOptions::sys_tmp_dir`) disappears
  with the port. group.rs's early-init hook now patches the next C++ slot in
  oracle order, `_GLOBAL__sub_I_transaction.cpp` (query_value/object_id in
  between are ported), and runs group's then db's `init_statics` there.
- `History::no_pending_local_changes` is a header-inline virtual whose first
  definer in the archive was db.o (history.rs's vtable references it):
  defined in db.rs. `SlabAlloc::own_buffer` is inline (no symbol): one store
  of `attach_OwnedBuffer`.
- Typed catches (`SlabAlloc::Retry`, `InvalidDatabase` rethrow with path,
  `FileAccessError` in `needs_file_format_upgrade`) are g++ -O2 catch frames in
  `db/catch.rs` with LOCAL type-info slots (no `DW.ref` comdat clash with
  alloc_slab.rs). `catch (...) { close(); throw; }` in `open` is a drop guard.
- SELF-POINTER GOTCHA (bit twice): `util::File` holds a `std::string` path,
  so a File constructed and then returned by value frees a stack address on
  its first `open`. `LocalFile` now constructs lazily at its final address;
  `LocalString` may be returned by value because every access re-points a
  short string's data pointer (`addr` remembers the last address; a heap
  pointer never equals the dead slot's SSO buffer). DBOptions/BackupHandler
  locals have in-place `destroy()`: never `drop(x)` them (moves first).
- `get_evacuation_stage()` must be read AFTER `write_group` (it changes the
  limit/backoff); reading it with the earlier `get_evacuation_limit()` values
  passed every trace and was caught by the probe's per-commit stage line.
- `Group::s_hist_version_ndx` is 9 (not 7/8): `set_history_schema_version`
  grows top to 10 entries.
- `Replication::history_type_name` returns `const char*`, not string_view.
- std::function copy: call the SOURCE's `_M_manager(dest, src, __clone_functor)`
  then copy manager+invoker. Invoke = `_M_invoker(&functor, int&&, int&&)`.
- DB::DB zeroing, ~DB member order, SharedInfo dtor (5 condvars then 3 mutexes
  with destroy_failed on error), BackupHandler/DBOptions implicit dtors,
  NoClientFileIdWriter local class (TS starts with `*`: local, compared by
  address), DBLogger and the AsyncCommitHelper thread/deque are all mirrored
  from the oracle disasm (offsets in layout.rs DB_*/DBOptions_*).
- `EncryptedFile::get_key()` takes the file's mutex (CheckedLockGuard).
- Gate: diff-test (30 traces) + `db_checks()` in the unwind probe: life cycle
  with every Storage/Transaction log line (paths, durations and transaction
  log ids masked), compact (1 and 2 sessions, bump), write_copy (+ existing
  target), IncompatibleSession x2, BadVersion, close with open read,
  MultipleSyncAgents, IncompatibleHistories, immutable/no_create on a missing
  file, InvalidDatabase via junk, needs_file_format_upgrade, legacy corpus
  files (refused upgrade, upgrade with callback, unsupported version 2),
  in-memory + compact, create(BinaryData) owned and not, enable_async_writes
  with promote_to_async/async_complete_writes, call_with_lock, get_core_file,
  delete_files.
Controls: oldest_reachable_version - 1 (diff-test: 10 traces);
s_hist_version_ndx 9 -> 8 (probe crash); "Durability not consistent" text
(probe). NOT caught: `any_new_unreachables = false` in low_level_commit -
single-process traces never have unreachable versions to reclaim.

## Unit 88: transaction.cpp

All-or-nothing again (39 strong definitions). Split into `transaction.rs`
(life cycle, commit paths, async writes, upgrade, `cow_outliers`) and
`transaction/{import,replicate,statics,catch}.rs`.

- Init order: transaction.o's slot (`std::map log_stage`, 3 nodes of 0x30)
  goes away. Oracle `.init_array` after it: utilities, backup_restore (both
  ported), then `_GLOBAL__sub_I_s2cellid.cc`. group.rs's hook now patches the
  s2cellid slot and runs group, db, then transaction `init_statics` there.
  Check the order with the RELATIVE relocations of `.init_array` (PIE: the
  section itself holds zeros), not with a raw dump.
- Weak symbols only transaction.o emitted and someone else calls:
  `Group::get_table(TableKey) const` (sort_descriptor.rs) and its non-const
  twin are now exported from transaction.rs. The `--why-extract` relink found
  it on the first try.
- `log_stage[stage]` is a `const char*`: its Printable is a strlen view, not a
  `std::string` (db.rs `p_string` takes a std::string; using it segfaulted in
  the probe's logging DB). Same for `exception::what()`. Use `p_cstr`.
- Inline constructors mirrored store by store from the object code:
  `LnkLst()`, `LnkLst(obj, col)`, `LnkSet()`, `LnkSet(obj, col)` (throws
  InvalidArgument TypeMismatch "Property not a set" if the column is not a
  set), `Lst<Mixed>(obj, col)` (0xe0 bytes; third vptr at +0xb8 =
  Lst<Mixed> vtable+0x208, byte 1 at +0xd0), `Dictionary(obj, col)` (out-of-line
  `Dictionary(ColKey, 1)` + Obj copy of 0x3d bytes + parent/index/alloc +
  `get_key_type()`), the CopyReplication constructor in `copy_to`
  (layout in replicate.rs). LnkLst is 0xe8 bytes: 8 bytes after m_alloc.
- `Table::get_object(key)` inlines as `ClusterNode::get(key, State{.., mem
  {0,0}, index npos})` + `ClusterTree::get_table_ref()` + `Obj(...)`; the return
  value of `ClusterNode::get` is not checked there.
- `replicate`'s heap order: public-keys vector<u32> and every ColInfo vector
  grow by `_M_realloc_insert` (message "vector::_M_realloc_insert");
  `get_col_info(embedded_table)` runs before the 0x20-byte update_embedded
  SpecificImpl is allocated; dictionary keys become PathElement strings via
  `std::string(ptr, n)` (no SSO doubling).
- SELF-POINTER GOTCHA x3 in this unit alone: a PathElement with an SSO string
  returned by value, `drop(iterator)` (ClusterTree::Iterator holds a Cluster
  whose arrays point into it), `drop(copy_replication)` (map header and the
  encoder's stream pointer point into it). The probe caught the first as a
  "double free" in copy_replication_checks. Rule: C++ objects in Rust locals
  are built in place and die at scope end, never through `drop(x)`.
- Gate: diff-test (30 traces), format-compat, and `transaction_checks()` in
  the probe: stage errors, freeze/duplicate (read, frozen, write),
  commit_and_continue_as_read, commit size, every import_copy_of kind with
  allocation sequences (valid, null, owner deleted in the destination), Query
  and TableView handover, import after rollback (StaleAccessor), replicate's
  two BrokenInvariant messages, and a 1005-object copy that commits part way
  (commit count printed). copy_replication_checks already drove copy_to over
  embedded objects and nested Mixed collections.
Controls (caught): old read lock not released in commit_and_continue_as_read
(diff-test aborts); LnkSet default alloc +8 (probe alloc line);
OBJECTS_PER_COMMIT 1000 -> 500 (probe commit count); update_embedded never
recursing (probe copy output). NOT caught by diff-test: dropping
`flush_accessors_for_commit` or `do_end_read` in `Transaction::commit` - the
runner commits through the C API, i.e. `commit_and_continue_as_read`, never
`commit()`; the probe's db/transaction checks are the only callers.

## Unit 89: index_string.cpp

Ported to `crates/nmdb-core/src/index_string.rs` plus `index_string/`
(`column.rs` ClusterColumn, `find.rs` lookups, `modify.rs` insert/delete,
`fulltext.rs` the insert/set/erase dispatch, bulk inserts and full-text search,
`rtti.rs` vtables, `vec.rs` a libstdc++-shaped `std::vector`).
- index_string.cpp.o is the first archive definer of 95 symbols, among them
  the StringIndex/IndexArray/SearchIndex vtables and typeinfo (hidden weak in
  the object: they are `.data.rel.ro.local`), the IndexArray D0/D1/D2 and their
  `_ZThn56_` thunks, StringIndex D0/D1/D2, IntegerColumn's vtable and ctors,
  `Lst<StringData>::~Lst`, `vector<ObjKey>::reserve/push_back`, the
  `_Rb_tree<long>` inserts, `Array::create(Type,bool,size_t,int64)`,
  `get_direct`, `lower_bound<32>` and StringData `==`/`<`. The Rust defines the
  vtables/RTTI/dtors and avoids the rest: `IntegerColumn` locals use the
  `BPlusTree<int64_t>` vtable (array_backlink `BTree`, now crate-visible with
  `insert`/`for_all`), the `Lst<StringData>` dtor is written out inline (as in
  the oracle), vectors are `CVec` (`_M_realloc_insert` doubling, "vector::reserve"
  length error), `set<int64_t>` nodes are 40-byte `operator new` blocks linked
  with `_Rb_tree_insert_and_rebalance`.
- StringIndex vtable: TI, D1, D0, insert, set, find_first, find_all,
  find_all_no_copy, count, erase, clear, has_duplicate_values, is_empty,
  insert_bulk, insert_bulk_list, verify (no print in release).
- `~StringIndex` deletes only `m_array` (vslot D0); `m_root_array` is a raw
  alias. `~IndexArray` is empty.
- Release asserts are compiled out in this object (no `terminate` call in any
  index function), so none are mirrored.
- `leaf_insert`'s limit: `__cxa_allocate_exception` first, then
  `util::format("String of length %1 exceeds maximum string length of %2.")`
  (len = 0 for a null value), `LogicError(LimitExceeded 3018)`.
  `find_all_fulltext`: InvalidArgument("Missing search token") (code 3000) and
  IllegalOperation (2007) "Exclude by prefix is not implemented".
- `FindResWrapper` (intersect over a found column) reserves `end - start` but
  iterates the WHOLE `indexes` column; mirrored.
- `SearchList` (case-insensitive search): Rust drops fields in declaration
  order, so the struct lists the C++ members reversed. A hand-written `Drop`
  that `drop_in_place`d the fields was a double free (Rust drops fields again
  after `Drop::drop`); the probe caught it.
- A set<string> filled by `get_all_tokens()` (or the pair from
  `get_search_tokens()`) is armed for destruction only after the call
  returns: on unwind the callee has already freed what it built, and its
  header still points at freed nodes.
- Gate: diff-test (30 traces; they reach the index only through primary keys),
  format-compat, and `index_checks()` in the probe: 2600 objects over string /
  full-text / list<string> / Mixed / Int indexes with node splits, >200-byte
  common prefixes, duplicates, nulls and empty strings; set and erase; every
  lookup kind (count, find_first, find_all with and without [c], no_copy,
  full-text with prefix and excludes); both throws; rebuild (insert_bulk /
  insert_bulk_list) and clear. Index trees are hashed by content (width, size,
  flags, values; refs followed, not hashed - they vary between runs).
Controls (caught): lower_bound_int as upper bound (diff-test, backlinks);
row list built in reverse order (probe tree hash); full-text exclusion
matching `idx_val + 1` (probe full-text results).

## Unit 90: link_translator.cpp

Ported to `crates/nmdb-core/src/link_translator.rs`.
- link_translator.cpp.o is the first archive definer of 15 symbols: `run()`,
  the C1/C2 constructor, LinkTranslator TI/TS/vtable (7 `__cxa_pure_virtual`
  slots, no virtual destructor), `ObjCollectionBase<SetBase>` D0/D1/D2 plus the
  two `_ZThn16_` thunks, and `Set<Mixed>::get` (header-inline; the probe has to
  call it through a volatile pointer-to-member or GCC inlines its own copy and
  the Rust export is never reached). All are defined in Rust.
- The constructor takes `Obj` by value: 64 bytes, so it arrives on the stack
  (a `#[repr(C)]` 8-word struct by value) and `ColKey` is in `rsi`; the copy
  is all 64 bytes. Collection accessors copy only 0x3d bytes of `Obj`.
- `run()` inlines all four accessor constructors. What the oracle calls out
  of line differs per kind: `LnkLst` calls `Lst<ObjKey>(ColKey)` and
  `CollectionBaseImpl<LstBase>::set_owner`; `Lst<Mixed>` inlines `set_owner`
  (copy, `m_parent`, `build_index`, `get_alloc` only for a truthy Obj);
  `LnkSet` calls `check_column_type<ObjKey>` then `set_owner`; `Set<Mixed>`
  inlines `check_column_type<Mixed>` and calls `set_owner`. The "Property not
  a set" and InvalidColumnKey checks stay in the object even though the branch
  already proved them false; mirrored anyway.
- `Lst<ObjKey>::~Lst` and `ObjCollectionBase<LstBase>::~ObjCollectionBase` are
  first defined by copy_replication.cpp.o (ported): reached through weak-undef
  GOT thunks in link_translator.rs, like collection.rs's BPlusTree thunks.
- Unhandled column types throw `std::runtime_error(util::format(fmt, type))`;
  `operator<<(ColumnType)` prints `col_type_X` for the 14 valid types and the
  three `Old*` values, the plain number otherwise. Order: exception allocated,
  then the format string, the runtime_error string, the dispose.
- Probe: `link_translator_checks()` runs a LinkTranslator subclass over link,
  mixed, list/set of links and mixed, dictionary, and three unhandled column
  kinds, edits through each accessor, logs allocations, and reads the result
  back after commit. Controls: a misspelt type name, `Set<Mixed>::get` reading
  `ndx ^ 1`, and dropping `get_alloc` in the `Lst<Mixed>` path (segfault)
  were all caught.

## Unit 91 — object_converter.cpp

- object_converter.cpp.o first-defines all 23 exported symbols (EmbeddedObjectConverter
  track/process_pending, InterRealmValueConverter and InterRealmObjectConverter ctors and
  copy paths, and a weak `std::vector<size_t>::push_back`). Every weak callee it uses
  (cluster, obj, query, list, s2cellid) is first defined by an unported object, so they are
  called directly with no GOT thunks.
- Heavy inlining: `Lst<Mixed>`/`Dictionary`/`LnkLst` locals are built in place (CxxObj),
  `Lst<T>::size`/`get` (cached leaf at tree+0x50; unresolved links read as null),
  `LnkLst::remove` (update_if_needed, virtual2real, update_unresolved), column lookups,
  `check_attached` and `Table::create_object` are all re-derived from the oracle object.
  Offsets and vtable slots come from the layout probe (IRVC_*, IROC_*, LstMixed_*, ...).
- Argument evaluation order matters for allocations: the oracle evaluates dst `get_any`
  before src in the compare calls, and dst size before src size in `std::min`.
- The converter cache is a `std::vector<std::pair<TableKey, InterRealmObjectConverter>>`
  kept sorted (lower_bound + insert): the Rust mirror reproduces vector insert and
  `_M_realloc_insert` growth (allocate new storage before moving), or the heap log differs.
- Set copies erase indices in reverse order; a forward erase is caught by the probe.
- Diff-test never reaches this unit. Probe `object_converter_checks()` copies between two
  Realms (into empty, into differing, with a tombstone link, a repeat no-op, a shrink),
  within one Realm, into a table missing columns (throws "No such table exists"), and runs
  `set_table_type(Embedded, true)` over a table with multiple backlinks. dst P holds the
  same primary keys under different ObjKeys, otherwise a wrong-key bug is invisible.
  Controls caught: inserting the unconverted dictionary value (only after the ObjKey
  shuffle was added), forward set erase order, and an extra vector reserve.
- CI moved to rustc 1.100.1, which shifted the hybrid probe's heap layout. The group_writer
  probe hashed DBLogger's message buffers, whose size includes `gen_log_id(this)` (the DB's
  heap address, 1 to 5 digits), so the fingerprint differed by one byte between the two probe
  executables. Those sizes (msg.size() + 1, recorded by GwLogger without allocating) now hash
  as a fixed token. Run `rustup default` to CI's rustc before trusting a local unwind-check.

## Unit 92 — geospatial.cpp

- geospatial.cpp.o first-defines 46 symbols: the Geospatial/GeoRegion/GeoBox API, plus weak
  `Table::get_column_key(StringData)`, `GeoPoint::operator==`, `Status::ErrorInfo::unbind_ptr`,
  `~vector<vector<GeoPoint>>` and the `Printable(GeoPoint)` callback lambda (which builds a
  temporary `Geospatial(point)` and calls `operator<<`). The `D5` names are COMDAT group
  names, not symbols, and need no definition.
- S2 stays C++: every S2 call in the oracle is out of line (S2Polygon ctor/Init/IsValid/
  IsNormalized/GetLastDescendant, S2Loop ctor/IsValid/Normalize/Contains, S2LatLng
  Normalized/ToPoint, S2Cap::FromAxisAngle). The layout probe compiles with only
  `-I upstream/src`, so the S2 facts the oracle reads inline are hardcoded from its object
  code: S2Polygon 0x50 with `loops_` at +8, S2Loop 0xd8 with `depth_` at +0x4c, S2Cap 0x28,
  `VirtualContainsPoint` at vtable +0x38. S2LatLng and S2Point come back through sret.
- `Lst<double>` is inlined in point_from_obj / from_link; the out-of-line
  `Lst<double>(const Obj&, ColKey)` in list.o builds the same object (no allocation).
- Heap-order points that matter: `GeoBox::to_polygon` allocates the inner initializer-list
  vector (0x78), then the outer vector (0x18), then the copy (0x78), then frees the temporary;
  a polygon region allocates the S2Polygon before parsing and keeps it even when parsing
  fails; the circle path copies a stack S2Cap into `new(0x28)` and runs `~S2Region` on the
  stack copy.
- Probe gotcha: `S2Polygon::Init` keys a `std::map` by `S2Loop*`, so its node-free order
  follows heap addresses and differs between the two probe executables. Region-building
  alloc logs print each run of consecutive frees sorted (`geo_alloc_end`); allocation order
  is still compared exactly.
- Diff-test never reaches this unit. Probe `geospatial_checks()` covers to_string/<</
  get_type_string/is_valid/GeoRegion/contains for every variant and every GeoJSON error
  (out of bounds, NaN, not closed incl. altitude, <3 vertices, crossing edges, hole outside,
  nested holes, crossing/duplicate-edge holes, not normalized, no rings, empty ring, circle
  radius negative/NaN/zero, circle centre out of bounds), GeoBox<->polygon, is_geospatial,
  assign_to (2D/3D/over-write/remove/IllegalOperation/missing property), from_link,
  point_from_obj (case-insensitive type, bad type, short coordinates) and `geo_within`
  queries through query_expression. Controls caught: an extra rings reserve, `radius <= 0`,
  and freeing the to_polygon temporary before allocating the outer vector.

## Unit 93 — cluster.cpp

- cluster.o first-defines 180 symbols, 67 of them alone: every `Cluster` member, the
  `Cluster` vtable/typeinfo, `ClusterNode`'s typeinfo, `IteratorState::init/clear`,
  `ClusterNode::get/get_owning_table`, `FieldValues` C1/C2/insert and the FieldValue
  introsort. All are defined in `cluster.rs`, plus `ClusterTree::get(ObjKey)` (inline,
  but group.rs, object_converter.rs, copy_replication.rs and transaction import call it).
- Templates cluster.o merely emits first (`ArrayTypedLink` vtable/D1/get, `BPlusTree<ObjLink>`
  vtables/D1/get_uncached, `Lst<Mixed>` C1/D1, the `ClusterKeyArray` vtable) are reached
  through weak GOT thunks in `cluster.rs`; cluster_tree.rs and links.rs now use those. A
  `.weak` directive in global_asm makes *every* reference in the crate weak, so set.rs's
  direct `ArrayTypedLink::get` call no longer extracts cluster.o either. Find leftovers with
  `nm` on the Rust archive: undefined minus defined, joined with each symbol's first archive
  definer.
- Column leaves are built on the Rust stack with the classes' real vtables (cluster/leaf.rs).
  `ArrayFloatNull`/`ArrayDoubleNull` use the `BasicArray<T>` vtable: the two differ only in
  get_any, destructor and typeinfo, none of which these paths reach, and BasicArrayNull's
  vtable is first emitted by cluster.o itself.
- FieldValues sorts with `std::sort`; equal column keys are legal and their final order is
  part of the behaviour (insert_row takes the first one per column, then the cursor sticks
  on the duplicate). The libstdc++ introsort is mirrored step by step.
- `Cluster::create` ends with `ensure_size(m_size * 8)`: a copy-on-write to a capacity of
  8 bytes per slot. Dropping it diverges `int_nulls` and `string_upgrades` in diff-test.
- `dump_objects` is compiled in release builds and goes through the vtable, so it is ported:
  literals via `__ostream_insert`, `StringData` char by char, `std::hex`/`std::dec` as
  basefield bits, `endl` as `put(widen('\n'))` + `flush`, UUIDs through `operator<<(Mixed)`
  (the Optional<UUID> converts to Mixed), ColumnType through `Printable::print`.
- Probe `cluster_checks()` (child without ASLR, tcache off, M_PERTURB) covers every column
  type through create/insert_row/insert_column/remove_column/split-in-the-middle/erase,
  dump_objects of every type, FieldValues with 43 values and duplicates, string enum leaves,
  embedded cascades, tombstones, collection erase (link list/set/dict, Mixed list/dict,
  nested collections in Mixed), compact/general-form KeyAlreadyUsed, KeyNotFound, and the
  asymmetric/ephemeral IllegalOperation paths. Probe gotchas: `ObjectId::gen()` and the
  `ObjectId(Timestamp, ...)` ctor are random-seeded, so use fixed hex; `TypedLink` columns
  are refused by `add_column` ("TypedLink properties not yet supported").
  Controls caught: stable-ish partition in the introsort, skipping `ensure_size`, and
  printing dump keys in decimal.

## Unit 94 — dictionary.cpp

- dictionary.o first-defines 343 symbols. Rust defines every one no other linked member
  emits (`Dictionary`, `DictionaryLinkValues` and `ObjCollectionBase<CollectionBase>`
  members, their vtables/typeinfo, the `_Sp_counted_deleter<DictionaryLinkValues*>` control
  block, the non-virtual thunks, and `BPlusTree<StringData>::get`, which collection.rs
  calls). The header-inline `CollectionBaseImpl<DictionaryBase>` members and typeinfo, the
  `DummyParent`/`BPlusTreeMixed`/`Sp_counted_ptr_inplace<Dictionary|Lst<Mixed>>` vtables and
  the `BPlusTree<Mixed>::insert` FunctionRef thunk are also emitted by list.o/obj.o/to_json.o,
  so they are `.weak` references in dictionary/rtti.rs (that directive also makes set.rs's
  direct reference weak). Leftovers: `nm -u` of the Rust archive minus its definitions,
  joined with dictionary.o's first-defined list.
- `dictionary/rtti.s` is generated from the oracle object's relocations slot for slot
  (vtdump). `this`-adjusting thunks shift `%rsi` instead of `%rdi` for the sret members
  (`get_path`, `get_short_path`, `get_stable_path`, `get_object`, `clone_obj_list`,
  `get_owning_obj`).
- ABI traps found by the probe: `Dictionary::Iterator` is trivially copyable but 64 bytes
  (pair cache + list + ndx), so `erase(Iterator)` takes it by value in memory, not by
  pointer. The `get_shared` lambda in `do_get_collection` returns
  `shared_ptr<CollectionParent>`, so a fresh `make_shared<Dictionary>(*this)` must be
  handed on as `obj + 184`; passing the `Dictionary*` sends `set_owner`'s
  `get_object()` vcall to `is_null` in the primary vtable.
- `StableIndex` is one register: the salt in the high 32 bits. `build_index` returns the
  shifted value.
- Release build: every REALM_ASSERT is gone; only the two REALM_UNREACHABLE calls remain
  (lines 682 and 1129).
- `Dictionary::migrate()` (the legacy cluster-tree dictionary) runs during format-compat on
  `test_upgrade_database_{4,1000}_22`. Its local `DictionaryClusterTree` has a local vtable
  and typeinfo (`__si`, base `ClusterTree`), both defined in rtti.s.
- Fix to array.rs (unit 3): `Array::insert` with `ndx > size` must copy nothing, as
  `std::copy_backward` does with a negative range. `ArrayMixed`'s keys array only grows up
  to the last keyed row (`set_key`), so creating a row after a keyed row is removed gets
  there. The Rust version panicked on the subtraction.
- Probe `dictionary_checks()` (a child process with ASLR off, tcache off and M_PERTURB) covers:
  - Mixed, typed and int-keyed dictionaries.
  - insert: overwrite, same value, Obj, links, embedded objects.
  - erase by key and by iterator, try_erase, clear.
  - Lookups.
  - Aggregates: int wrap, NaN, null, Timestamp, Decimal.
  - sort/distinct on values and keys.
  - Nested collections in Mixed, including deep paths, replace and re-create.
  - to_json.
  - Link nullification on target removal and invalidation.
  - DictionaryLinkValues and clone_obj_list.
  - Copy, assign and clone; owner removal; stale accessors.
  - Every key/value validation error.

  Controls caught: creating the dictionary top with context flag set (diff-test, 9 traces),
  dropping the `pos++` in `erase(Iterator)`, and a saturating int sum.

## Unit 95 — query_engine.cpp

- Nothing here writes a realm file; diff-test only shows that queries still return the same
  rows. The unwind probe is the real gate. It checks counts, keys, `get_description()` text
  and the allocation log.
- `Table::get_alloc()` returns the table's own address. `WrappedAllocator m_alloc` is
  embedded at offset 0, so it is not a pointer to dereference. Dereferencing it gives
  "Invalid ref translation" in `StringNodeEqualBase::cluster_changed`.
- `describe()` of an IN list walks the `unordered_set<StringData>` needles in libstdc++
  bucket order (insert looks up before it allocates; rehash via `_M_need_rehash`). The set is
  mirrored block for block, so the order and the heap sequence both match. A consumed OR
  chain of more than 20 needles switches `find_first_haystack<20>` to the hash path.
- Link-extraction fixes found while linking without query_engine.o:
  - `Array::init_from_ref` pulls in cluster.o (its first archive definer), so stack Arrays
    use `ArrayPtr::init_from_ref`.
  - `BasicArrayNull<float/double>` vtables are reached through `.weak` GOT getters.
  - query_engine.o was the last C++ definer of `ClusterNode::ClusterKeyArray`'s vtable.
    Without it the weak reference was null and `ClusterTree::create_root_from_parent`
    aborted. The vtable, typeinfo and dtors now live in cluster.rs.
  - The `IntegerColumn` vtable's only other definer was index_string.o (ported). The
    evaluator's `shared_ptr<IntegerColumn>` uses the `BPlusTree<int64_t>` vtable, which has
    the same slots and size (0xc8).
- `size_of_list_from_ref` builds a stack `BPlusTree<T>` with the real vptr and only deletes
  the root afterwards. The leaf cache is never attached on this path.
- `LinksToNode` builds its `BPlusTree<Mixed>` through the collection.rs C1/D1 thunks, and
  its `BPlusTree<ObjKey>` through `construct_bptree`.
- Upstream bugs the probe works around (so they are not in the hybrid either):
  - `MixedNode<EqualIns>::find_first_local` on an indexed column ignores its index
    evaluator and reads the `m_leaf` that `cluster_changed` never set. `find()` segfaults
    in the oracle, while `count()`/`find_all()` take the index path and work.
  - `Query::eval_object` does not `init()` the nodes. Calling it before any
    count/find segfaults in the oracle.
- Probe `query_engine_checks()` (a child process, env `RQE_CHILD`, ASLR off, tcache off,
  M_PERTURB) runs about 120 parser and API queries covering:
  - String ==, IN and OR-consumption, indexed and not, including more than 20 needles.
  - `==[c]` with ß/Unicode.
  - Fulltext, directly and through links.
  - Mixed `==` and `==[c]` on string, binary, int and double, indexed and not.
  - NOT, expressions, `@count` on every list type, and two-column compares of every type.
  - `links_to`/`not_links_to` on a link, a list and a dictionary.
  - `Query::in`, eval_object and aggregates.
  - The Malformed UTF-8 and "No string arguments" errors.

  Controls caught: dropping the `-1` in `LinksToNode<NotEqual>`'s list compare, error code
  1009 changed to 1008, and the IN-list description separator.

## Unit 96 — to_json.cpp

- Only three symbols that to_json.o defined first were strongly needed by the rest of the link
  (`Obj::to_json`, `Mixed::to_json` and libstdc++'s `string::push_back`, which global_key.rs
  and tokenizer.rs called out of line). Those two now use `serializer::string_push_back`.
  The roughly 90 nlohmann template comdats are local to `Obj::set_json`, so nothing else
  links them.
- `Group::key2ndx_checked` is spelled `...Group15key2ndx_checked...`. The name is 15
  characters, so a hand-written `16` mangling fails to link.
- `Obj::get_collection_ptr` returns a `std::shared_ptr<CollectionBase>`, not a
  `unique_ptr`. It uses a 24-byte `_Sp_counted_ptr` and is released through
  `_Sp_counted_base::_M_release`.
- GOTCHA (seen again): `drop(x)` on a Rust value that holds a live libstdc++ string
  *moves* it first. A short string then frees a stack address ("free(): invalid
  pointer"). Scope the guard, or dispose in place (`Temp::dispose` in to_json/parse.rs).
- `set_json` = `nlohmann::json::parse(sv, nullptr, false)` plus a DOM walk. The parser
  is mirrored in to_json/{parse,dom}.rs at the allocation level:
  - DOM blocks: string 32, vector 24, map 48, map node 80. The map is a real libstdc++
    red-black tree (`_Rb_tree_insert_and_rebalance` / `_Rb_tree_increment`), because
    `_M_erase`'s free order follows the tree's shape.
  - `json_value::destroy` flattens onto a `std::vector<basic_json>` stack: it reserves
    the top container's size, children are pushed in iteration order, and each popped
    item is cleared and then destroyed.
  - Lexer: `token_string` is a `vector<char>`, and `token_buffer` is a string that grows
    through `_M_mutate`. Literals and structural tokens never `reset()`, so
    `token_string` keeps growing across them.
  - `states` is a `vector<bool>` (one 8-byte word, then 16...). `ref_stack` is a
    `vector<json*>`.
  - Even with `allow_exceptions = false`, every error builds its message strings and a
    `std::runtime_error`, whose COW string is libstdc++'s own (`-0` unsized frees in the
    log). Temporaries are made right to left: the context string, `exception_message`,
    then inside `create` the position string, `name()` and `w`, then the exception, then
    the outer `get_token_string()`. They are destroyed in reverse.
  - `parse(strict)` scans one more token after a failed `sax_parse_internal`, so a
    second error message is built. The probe's allocation log confirmed this order for
    every error path.
  - Unsigned overflow becomes a float, not an error. Only a non-finite float takes the
    406 path.
- `j.get<std::string>()` is `from_json`'s copy *assignment* into an empty string, so a
  16..29-byte value gets a 31-byte buffer. A `PathElement(const std::string&)` key copy
  is exact. The inline `Dictionary(obj, col)` and `Lst<Mixed>(obj, col)` constructors are
  shared with transaction/replicate.rs (`dictionary_finish`, `lst_mixed_finish`).
- Probe `to_json_checks()`: Obj/Table/Group/schema and 19 Mixed values in all three
  modes, including every link flavour, embedded objects, sets, dictionaries and nested
  Mixed collections. It also runs `set_json` over about 95 documents: scalars, number
  edges, escapes, surrogates, a BOM, nesting, duplicates and long keys, and every lexer
  and parser error. Each prints its full allocation log.

  Controls caught: an exact string copy instead of the `get<std::string>` assignment,
  `_M_erase` walking left-first, and moving the outer token string ahead of `create`. The
  last one needed a long overflowing float in the probe, because a short token string
  is SSO and invisible.

## Unit 97 — query_expression.cpp

- Picked by closure size (the bytes Rust must supply once the unit's object is gone, walked
  from the link roots through the oracle objects): 64 KB, smaller than obj, table, list,
  query or collection_parent.
- RTTI and vtables for the 134 classes the object first-defines are not hand-written.
  `migration/tools/gen_rtti.py` reads the oracle object and emits `query_expression/rtti.s`
  (typeinfo names, typeinfo objects, vtables with their slot relocations). Regenerate it
  after an upstream bump; never edit the .s.
- Layout facts (absolute offsets, asserted against abi/layout.rs):
  - `Value<int64_t>`: Subexpr vptr 0, ValueBase 8, `m_comparison_type` 225/226.
  - Classes with a `ColumnListBase` base have a second vptr at 8, pointing 240 bytes
    into their vtable.
  - `ColumnsCollection<Mixed>` is 616 bytes. Its copy constructor leaves `m_leaf`
    disengaged and default-constructs `m_list_refs`.
  - `Columns<Dictionary>` is 696 (key type 616, `QueryCtrlBlock` at 624), and
    `ColumnDictionaryKeys` is 392.
  - The `LinkMap` leaf is a variant: index 1 ArrayKey, 2 ArrayInteger, 3 ArrayList,
    4 ArrayBacklink. ArrayInteger keeps its Array first. The others keep the payload
    vptr first and the Array at +8.
- GCC evaluates the right operand of `operator+` first. `describe_columns` runs before
  `describe_expression_type`, and `to_string(path)` runs before
  `ColumnListBase::description`. With two rvalue strings, `operator+(string&&,
  string&&)` picks the operand whose capacity fits (`s_plus_rr`). The allocation log
  shows the order.
- GOTCHA: a local `std::string` in SSO form points into itself. Passing a `LocalString`
  to a helper *by value* moves its bytes, and the dispose then frees a stack address
  ("free(): invalid pointer" in `ColumnListBase::description`). String helpers take
  `&mut LocalString`.
- The `FunctionRef` trampoline of `BPlusTree<StringData>::find_first`'s lambda is a
  comdat first-defined by collection.cpp.o. Calling it re-extracted collection.cpp.o
  (duplicate symbols), so the lambda body is mirrored in Rust. The same applies to any
  `_FUN` of a header lambda: check the first definer before calling it.
- collection.rs had `.weak` directives for the BPlusTree<StringData>/<Mixed> C1 thunks.
  Now that the crate defines them strongly, the directives had to go ("changed binding
  to STB_GLOBAL").
- NOT ported: the 36 `Subexpr2<StringData/BinaryData/Mixed>` comparison builders
  (`equal`, `not_equal`, `begins_with`, `ends_with`, `contains`, `like`, for a constant
  and for an expression). Each is a thin wrapper around a header template (`create<Op>`,
  `string_compare`, `binary_compare`, `mixed_compare`) that only query_expression.cpp.o
  instantiates (about 7k disassembly lines, plus `make_expression<Compare<...>>`).
  Neither the parser, the C API nor object-store calls them, so nothing linked against
  the hybrid needs them. A C++ caller of the typed query API (`col.equal("x")`) would
  pull query_expression.cpp.o back in. That fails loudly with duplicate symbols, never
  silently. Port them with the pure-Rust query builder.
- Probe `query_expression_checks()` (child RQX_CHILD, no ASLR): about 130 RQL queries over
  single links, lists, sets and dictionaries of links, multi-hop `self.` chains,
  backlinks, `@count`, `@size`, `@keys`, `@values`, index paths, `[*]`, `[FIRST]`,
  `[LAST]`, `[SIZE]`, nested Mixed lists and dictionaries, `.length`, and the four
  aggregates over lists, dictionaries and links. Each query prints the parse's own
  allocation hash (the existing `qe_parse` reset the log before hashing, so parse-time
  allocations such as `init_path` were invisible), then count, keys, description and
  run-time allocation hash. It also runs the `Columns<Dictionary>` API builders
  (`keys()`, `size()`, `max()`, `key()`).

  Controls caught: `init_path` growing by 1 instead of doubling (needed paths of 3 or
  more elements), the `from_list` flag inverted in `Columns<Dictionary>::evaluate`, and
  an off-by-one in the `@avg` divisor.

## Unit 98 — obj.cpp

- obj.cpp.o was extracted for many reasons, so porting it means finding every symbol
  it is the FIRST archive definer of. Two surprises: `Group::table_name_to_class_name`
  (header-inline, first emitted by obj.o; transaction/replicate.rs now calls the Rust
  copy instead of the extern), and `Set<Mixed>::find` (weak hidden, obj.o is its only
  definer), now exported from obj/backlinks.rs.
- `ObjCollectionBase<LstBase>::~ObjCollectionBase()` (D2): obj.o was the last non-ported
  definer the unwind probe extracted. With it gone, link_translator.rs's weak GOT thunk
  resolved to 0 and hit `realm_rs_collection_weak_missing` at run time, not at link
  time. obj/rtti.rs now defines it strongly in global_asm. A `.weak` directive anywhere
  in the crate for a symbol the crate also defines makes it weak everywhere, so the
  `.weak` lines for it, Lst<Mixed> C1 (cluster.rs) and the BasicArrayNull<float/double>
  vtables (query_engine/rtti.rs) were dropped. The GOT thunks stay.
- Dead `T` symbols left C++-only (nothing linked calls them, and the probe must not):
  `get_fat_path`, `get_object_id`, `get_collection_ptr(StringData)`, `get_link_count`,
  `verify_backlink`, `operator<<(ostream&, const Obj&)`, the Geospatial set/get. The probe
  DOES call `get_dictionary(StringData)` and `get_dictionary_ptr(ColKey/Path)`, so those
  are ported.
- Linking a diagnosis relink with `--why-extract` needs `--allow-multiple-definition`
  too, or lld stops at the first duplicate and never writes the file.
- An `extern` declaration whose `link_name` is a function the crate itself exports is
  the same function to LLVM. Declaring it with a different layout is UB inside one
  crate: obj/path.rs had `Dictionary::Iterator` as {list, ndx, pair} (it is {pair, list,
  ndx}); LLVM inlined `begin()` and turned the loop into `ud2`. Prefer calling the crate
  function directly, and assert offsets against layout constants.
- Never `drop(buf)` a Rust buffer that holds a std::string: drop moves it first, and an
  SSO string's data pointer still points into the old slot, so the dtor frees a stack
  address. `PathElementBuf::clear()` destroys in place.
- `ArrayKey::is_null` is `!key || key.is_unresolved()`. The first port missed the
  unresolved half; diff-test never asks `is_null` of a link to a tombstone, the probe
  does (resurrect step).
- Replication vtable: `add_int` is slot 0x48 (dtor D1/D0, add_class, add_class_with_pk,
  erase_class, rename_class, insert_column, erase_column, rename_column, add_int).
- `get_id` returns `ostr.str()` and then destroys `path` (declared after `ostr`) before
  the stream: the alloc log shows the 40-byte path vector freed before the 513-byte
  stream buffer.
- Probe `obj_checks()` (child ROBJ_CHILD, no ASLR, tcache off): setters over every column
  type, same-value sets, add_int variants and errors, set_null, typed links, embedded
  objects and paths (get_path/traverse_path/get_id), Mixed collections by Path and by
  StablePath, backlinks (counts, views, has_backlinks strong/weak), nullify by remove and
  by invalidate, resurrection, Obj compare, migrate to embedded, short paths, add_index.
  Two oracle UBs avoided: `build_index` on a non-Mixed column (assert compiled out) and
  `set_any` of a string into an Int column (stores the pointer).

  Controls caught: the wrong Replication slot for add_int, the Iterator layout, the
  get_id free order, `drop(pe)` freeing a stack address, the `is_null` unresolved half,
  and an inverted `only_strong` test in `has_backlinks`.

## Unit 99 — collection_parent.cpp

- The unit is mostly template instantiation: it is the first archive definer of the 15
  scalar `Set<T>` classes (bool, int64, float, double, Timestamp, ObjectId, Decimal128,
  UUID, ObjLink and six optionals), their vtables, RTTI and `_Sp_counted_deleter`
  control blocks. The Rust side is one generic body per member over an `Elem` trait
  (`collection_parent/elem.rs`, `set_t.rs`). The 15 × ~25 exports are generated by
  `migration/tools/gen_set_exports.py` from the oracle object's symbol names, because
  the Itanium mangling substitutions differ per element type and are easy to get wrong
  by hand.
- `std::optional<Mixed> AverageHelper::eval` ends in `count == 0 ? util::none : result`.
  The conditional's type is `Mixed` (util::none converts to a null Mixed), so the
  optional is always engaged: an empty int/float/double/decimal set averages to
  `Some(null)`, not `none`. Read the disassembly, not the source.
- `SetBase::throw_invalid_null()` is a member (`this` in rdi), not a static: declaring
  it without `this` crashes inside `get_property_name()` when the throw builds its
  message.
- A Rust strong ref to a comdat that collection_parent.o also defines can extract that
  object in a link where nothing else pulled the comdat's other definers in first. The
  trace runner happened to link table.o first; the probe did not and hit duplicate
  definitions. Fix: `.weak` every crate ref that collection_parent.o defines but the
  crate does not (135 symbols in `collection_parent/rtti.s`); each has a definer that the
  hybrid always links (checked with nm against the trace runner). Compute the list as
  (crate undefined − crate defined − already weak) ∩ unit defined.
- `generate_key` keeps the single `static std::mt19937` (seed 5489) behind a mutex; the
  Rust state is a const-seeded `static mut` so no init slot is needed, and the probe
  prints 18 keys in a row to pin the sequence.
- The tree get inside insert/erase inlines BPlusTree's leaf cache; Rust reads through
  `BPlusTree<T>::get_uncached`, which returns the same value and allocates nothing.
- Coverage: the traces only create `Set<String>` columns (instantiated in table.o,
  not here), so diff-test never runs any of the Set<T> this unit defines. An append-instead-of-sorted-insert mutation passes diff-test; the
  probe catches it (and it also shows in to_json's set output).
- Probe `collection_parent_checks()` (child RCP_CHILD, no ASLR, tcache off): every
  Set<T> through volatile pointers-to-member (insert/erase with duplicates and nulls,
  typed insert of null into non-nullable sets, find, min/max/sum/avg with and without
  out-params (all four with nullptr since unit 100), sort/distinct, clone/clone_collection, out-of-range get, clear twice), a
  detached accessor, every list/set/dictionary factory including "Property not a set",
  Path/PathElement printing, `StablePath::is_prefix_of`, `generate_key` and the nesting
  limit. The oracle aborts on `Set<ObjKey>` aggregates, so the link set skips them.

  Controls caught: int16 key truncation done unsigned, `distinct` order flag inverted,
  append instead of sorted insert. Two real bugs found by the probe before the
  controls: the always-engaged avg and the missing `this` on `throw_invalid_null`.

## Unit 100 — table.cpp

- Scope: the hybrid still extracted table.o for 164 strong symbols (the probe pulled 66
  of them that no trace reaches). All are in Rust now, in `table.rs` plus
  `table/{aggregates,columns,index,json,migrations,misc,nullability,objects,queries,vec}.rs`.
  Set<StringData>, Set<BinaryData> and Set<Mixed> (whose next definer after
  collection_parent.o was table.o) went into `collection_parent/elem.rs` first.
- `vfn(obj, off)` takes a BYTE offset into the vtable. The deleting destructor is at 8,
  not 1. `virtual_d0` had 1 and segfaulted in `remove_search_index`; only the probe
  reaches it.
- Never return a C++ object by value from a Rust helper when it holds self-pointers:
  Query, Dictionary, Set, BPlusTree and an SSO std::string all break when moved. `where_`
  used to return a `CxxObj` and the move left a dangling inner pointer (free() of a
  stack address in `get_sorted_view`). Build in place in the caller's buffer
  (`where_(&mut q, t)`, `SdCopy::copy_from`).
  The same applied to the ClusterTree::Iterator in `Table::operator==` (its `m_leaf`
  pointer is self-referential); CodeRabbit caught that one, and the probe now compares
  600-row tables so a second leaf is loaded.
- `SearchIndex::insert_bulk_list` (vslot 0x68) takes `ArrayInteger&`, the Array base of
  the list leaf, not its payload: pass `payload - Array_SIZE`.
- `Table::aggregate<T>` loops `leaf.size()`, which differs per leaf type:
  `ArrayIntNull` hides its null slot (size − 1), `ArrayTimestamp` and `ArrayMixed` count
  `m_seconds` / `m_composite`, and `ArrayDecimal128`'s Array sits at +8. Using the top
  Array's size gave wrong sum/avg for `int?` and garbage for Timestamp/Mixed; only the
  probe's aggregate rows showed it (no trace aggregates a nullable column).
- `find_all_bool` const calls the int equal (an oracle bug that throws "Could not build
  query"); mirrored. `find_all_binary` throws IllegalOperation in both forms.
- Typed-link `Set<ObjLink>` columns can't be created in v14.14 (`add_column_set`
  throws "TypedLink properties not yet supported", table.cpp:396), so that Set is
  reachable only through Mixed. The PR 111 follow-up asking for a probe of it is
  answered by that.
- Migrations (`migrate_sets_and_dictionaries`, `migrate_set_orderings`) run when
  `Transaction::upgrade_file_format` opens a v21-v23 file. format-compat reaches them:
  with both bodies stubbed out, the four `test_upgrade_database_{4,1000}_{22,23}` corpus
  files diverge byte-wise after upgrade. The probe does not repeat that.
- Probe `table_checks()` (child RTBL_CHILD, no ASLR, tcache off): schema_to_json, every
  find_first<T> through leaf scan, search index and primary key, counts, find_all const
  and non-const, fulltext, sorted views, where(Dictionary), enumerate_string_column,
  incoming links, backlink origin, opposite column, GlobalKey creation with tombstone
  resurrection, bulk creation, remove_object_recursive, dump_objects, aggregates for 8
  column types, set_nullability for scalars and lists (including the throw), primary
  key changes, a free-standing `Table`, remove_search_index and clear.

  Controls caught: ArrayIntNull leaf size without the −1, count_string skipping the
  index fast path (allocation count 80 → 138), `isSet` written as 1 in schema JSON,
  and (format-compat) both migrations stubbed out.

## Unit 101 — list.cpp

- Scope: list.o was the next archive definer of 1,800 symbols once table.o was
  ported: `BPlusTree<T>` members and leaf vtables for 19 element types (step 1,
  `bpt.rs` + `bpt/exports.rs`), then `Lst<T>` for 18 element types (`lst.rs` generic
  members, `lst/exports.rs` generated by `migration/tools/gen_lst_exports.py` from the
  oracle object, which also reports members no macro covers), `Lst<Mixed>`
  (`lst/mixed.rs`), `LnkLst` and the string-index / backlink specialisations
  (`lst/links.rs`), aggregates (`lst/agg.rs`), `BPlusTree<ObjKey>` (`lst/key.rs`) and the
  out-of-line helpers list.o also supplied (`lst/misc.rs`: `CollectionBaseImpl<DictionaryBase>`,
  `DummyParent`, `make_shared<Dictionary>`'s control block, `BPlusTreeMixed`
  destructors, `vector<size_t>::_M_erase`, `_M_weak_release`). Vtables and RTTI come
  from `gen_rtti.py` (`lst/rtti.s`); the `.weak` references other modules held on
  those symbols had to go (a `.weak` plus a definition = "changed binding to
  STB_GLOBAL").
- The closure from the trace runner's link is not the whole unit. Linking with
  list.o deleted from a copy of librealm.a (`ar d`) gives the exact list for the
  trace runner, but the probe links in another order and used three more:
  `Lst<long>::add`, `Lst<StringData>::add` (header inlines it pulls by name) and
  `LnkLst::get_sorted_view`. Always also diff `nm -u probe.o` against the unit's
  defined symbols, and port every strong (`T`) symbol of the unit regardless of
  reachability (`Lst<Mixed>::operator=` and both `get_sorted_view`s were the only
  ones left).
- `SortDescriptor(const SortDescriptor&)` is a header inline whose definers were list.o
  and table.o: with list.o gone the link pulled table.o for it. It is exported from
  `sort_descriptor.rs` now.
- `Lst<Mixed>::operator=(Lst&&)` copy-assigns the bases (`CollectionBaseImpl` declares
  no move assignment): the shared parent's count goes up, not across. Only the tree
  pointer moves.
- `LnkLst::get_sorted_view(SortDescriptor)` copies the descriptor before
  `TableView::sort`, which copies it again (no implicit move: user-declared
  destructor). The `ColKey` overload builds `SortDescriptor({{col}}, {asc})` exactly
  like `TableView::sort(ColKey, bool)`, so that builder is shared
  (`table_view::with_sort_descriptor_col`); argument temporaries die after the view.
- `Lst<T>::sort` keeps the caller's existing indices (truncated to `size()`) and appends
  the rest: an out-of-range index left in the vector reads past the leaf in the
  oracle (UB). The probe passes `idx(12, 0)` to cover truncation with valid values.
- `transaction/import.rs` wrote `Lst<ObjKey>`'s `ArrayParent` vptr as vtable+0x1a0 in the
  default `LnkLst()`; the subobject's slots start at +0x190 (offset-to-top −8 at
  0x180). Fixed in passing.
- Probe `list_checks()` (child RLST_CHILD, no ASLR, tcache off): every element type,
  nullable and not, through the `LstBase` vtable (insert/set/null/move/swap/aggregates
  with and without index/sort/distinct/json/clone/resize/remove/out-of-range texts/wrong
  type/clear), aggregates on never-written lists (detached tree), the typed members
  through volatile member pointers, the string index kept in step, `Lst<Mixed>` with
  nested list and dictionary, links and JSON, both assignments, `LnkLst` with sorted
  views, invalidated targets (unresolved links) and resurrection, target-row removal,
  embedded lists, the "not a list" throw, both rows' JSON and the file image hash.

  Controls caught: string index insert skipped (probe crashes; diff-test passes, no
  trace uses an indexed string list), `resize` removing from the front, and the
  detached `min` index 0 instead of npos (needed the never-written-list block).

## Unit 102 — query.cpp

The last core unit. `query.rs` grew `q.rs` (layout, construction, copies/moves,
grouping, `add_node`, `and_query`, ordering), `q_build.rs` (`make_condition_node`
for every column type and condition, the exported builders, `in`, `fulltext`,
`links_to`), `q_exec.rs` (`init`, `find_best_node`, `aggregate_internal`, `find`,
`do_find_all`, `find_all`, `do_count`, `count`, the aggregates, the descriptions,
`get_outside_versions`, `sync_view_if_needed`), `catch.rs` (a g++ catch frame for
`get_description_safe`) and `rtti.s`.

- query.o was the last librealm member left, so it was also the definer the link
  fell back on for every weak vtable/typeinfo the crate references. `rtti.s` holds
  all of them (generated with `gen_rtti.py`, iterated until `nm -u` of the crate
  shows no `_ZT[VIS]` that query.o defines). 40 `.weak` lines in `bpt.rs` and
  `collection_parent/rtti.s` had to go (defining a `.weak` symbol is an error).
  `IntegerNode<ArrayInteger, Greater/Less>` (only `greater_equal/less_equal` with
  LLONG bounds use them) were appended to `gen_query_exports.py`'s input at the end
  so existing `VtN` indices stay put (input = `/tmp/l101/cq.txt` + new symbols).
- The trace runner's link and the probe's link pull different members: object-store
  supplies many weak comdats for the runner but not for the probe. Check both with
  `-fuse-ld=lld -Wl,--why-extract` (and `--allow-multiple-definition` so lld writes
  the file). The probe needed the builders the hybrid never calls (`links_to(ObjKey)`,
  `links_to(ObjLink)`, `equal/not_equal(int)`, `between` for int/float/double/Decimal,
  the Mixed `begins_with/ends_with/contains/like`). Not ported (unused by both links):
  `size_*`, the `ColKey`-vs-`ColKey` comparisons, `operator||/&&/!`.
- `TableView(const Query&, size_t)` is inline; `find_all` stores its members in a
  fixed order (`table_view_from_query` in `query/inline.rs`): `m_linked_obj` default
  is `{0,0,-1,0,0,-1,-1,0,0}` (the `.LC81` pair `{0,-1}` at 0x40).
- `ParentNode::aggregate_local` with one child must call the *virtual*
  `find_all_local` (`IntegerNode<Equal>` with needles overrides it): the Rust called
  the base. `find_all_haystack` ignores `match()`'s return, so an `IN` query's
  `find_all(3)` returns every match in the cluster, and the traverse goes on to the
  next cluster because `match_count == limit` never holds. Mirrored.
- `CaseMapped` (query/cond.rs) returned an SSO `std::string` by value: its data
  pointer pointed at the dead slot and `~basic_string` freed a stack address
  (`MixedNode<ContainsIns>`). It records whether the string was local and never
  frees then.
- `StringData::matchlike` used Rust `Vec`s; the oracle's two `std::vector<size_t>`
  go through `operator new` (thousands of allocs on a LIKE scan). `PosVec` in
  `string_data.rs` mirrors libstdc++ growth.
- `s + " and "` in `ParentNode::describe_expression` is `__str_concat` (reserve
  both, then append), not copy-then-append: the reserve doubles from 15.
- With the query category at debug the log messages carry real durations, so their
  allocation sizes vary: the probe prints those steps without an alloc hash.
- Oracle quirks kept: `eval_object` before any run crashes (no `init`), so the probe
  counts first.
- Probe `query_checks()` (child RQY_CHILD, no ASLR, tcache off): every builder against
  each column type (and the type-mismatch, bad-column and no-fulltext-index errors),
  `in` per kind, grouping/Or/Not/unbalanced `validate`, copies/moves/`and_query`,
  views over a TableView (with a deleted object) and a LnkLst, orderings (sort,
  limits, zero, distinct, `set_ordering`), index paths with limits, aggregates on all
  numeric kinds, `remove`, versions, the asymmetric throw, frozen import, a stale
  table and the debug log lines.

  Controls caught: TRUEPREDICATE text, the single-index-node count ignoring the limit,
  the index loop's `cnt == limit` break. `<=` in `find_best_node` and a smaller
  `bestdist` only change speed (no observable difference, as expected).

## Unit 103 — util/bson/bson.cpp

The last Storage unit. Nothing the trace runner links calls it, so the unwind probe
is its only gate (`bson_checks()`, in-process: the alloc log records sizes only).

- `Bson` (48 bytes: type u32, union at 8), `BsonDocument` (`IndexedMap`: libstdc++
  `_Hashtable<string, pair<const string, Bson>>` 56 bytes + `vector<string>` keys) and
  `BsonArray` live in `bson/value.rs` in their C++ layout. The hash table is mirrored
  node for node (bucket-begin insertion, `_M_assign` copying buckets then nodes in
  list order, `_M_need_rehash` called from the .so) because document copies and
  printing walk it.
- Printing (`bson/print.rs`) goes through libstdc++'s own inserters. Strings and keys
  pass through a temporary `nlohmann::json` and `dump()`; its serializer allocations
  (shared_ptr control block, 512-byte indent string, the escaping buffer) are
  mirrored, as is `type_error` 316 for invalid UTF-8.
- `Decimal128(StringData)` reads a NUL-terminated string: Rust byte literals passed
  to it need an explicit `\0`. Without it `D("-Infinity")` compared unequal and the
  hybrid printed `-Inf`.
- Parsing uses `basic_json<LinearMap>`. The nlohmann DOM and parser from unit 96
  (`to_json/dom.rs`, `to_json/parse.rs`) are now generic over the object type
  (`ObjKind`: `StdMap` for to_json, `LinearMap` here) and a mode (`Dom`, `DomThrow`,
  `Accept`). `LinearMap::operator[]` always appends, and because
  `pair<const string, basic_json>` is not nothrow-movable, every reallocation
  deep-copies the old pairs (key, then the whole value subtree through the
  `basic_json` copy constructor) and then destroys them in order. Inserting the
  second key of an object copies the entire first value.
- In `DomThrow` mode the parser throws a *copy* of the local `parse_error`
  (`out_of_range` 406 for number overflow). The locals (token string, the exception,
  `what`, `ctx`) and then `states`, `ref_stack`, the lexer buffers and the partial
  result are freed by unwinding, in that order.
- `out[k] = dom_elem_to_bson(v)` evaluates the right side first (C++17). `return
  out;` is `Bson(BsonDocument&&)` (`new` 80 bytes). There is no `Bson(vector<char>&&)`
  or `Bson(RegularExpression&&)`: `$binary` and `$regularExpression` copy.
- `get<std::string>()` is a default-constructed string plus `_M_assign` (doubling
  from 15, so 16..29 chars allocate 31). The 302 message is built and freed before
  `__cxa_throw`. `stoi`/`stoll`/`stod`/`stoul` keep libstdc++'s errno discipline and
  call `std::__throw_*` (and `__isoc23_strto*`). `get<uint32_t>` accepts booleans and
  truncates doubles through a 64-bit `cvttsd2si`.
- Oracle quirks kept: `$date` reads the union's first word whatever the type (never
  probe a string there), `$binary` subtype 4 copies 16 bytes without a size check,
  and a two-member object whose first key is `$date` recurses forever.
- Local `std::string`s held in Rust structs must never be moved (`drop(x)` moves):
  the probe caught a `munmap_chunk(): invalid pointer` from `drop(param)`. Values in
  `MaybeUninit` are never dropped, which leaked the 302/316 message strings until
  `Temp::unbuilt()` replaced them.
- Weak `basic_string::resize(n, c)` in bson.o: calling it from Rust re-extracted the
  member; `serializer::string_resize` mirrors it instead.

  Controls caught: moving instead of deep-copying on `LinearMap` reallocation,
  indexing the document before converting the value, and dropping `stoi`'s int
  range check.

### Unit 103 follow-up (PR 115 review)

- In-place C++ temporaries now get an owner as soon as they are constructed,
  so a throw (only `bad_alloc` here) destroys them the way C++ unwinding
  would. `exc::Slot` is an armed in-place `std::string`. `TmpGuard` holds only
  the address of a `Bson` built in zeroed storage, so dropping it never moves
  the value. `ObjCopyGuard`/`ArrCopyGuard` cover `json_copy`, and
  `ReallocGuard` mirrors `_M_realloc_insert`'s rollback order: the half-built
  pair's key, the completed copies, the new element, then the block.
- The upstream `noexcept` boundaries are kept with `cxx::noexcept`: the
  `Bson(BsonArray&&)`, `Bson(BsonDocument&&)`, `Bson(const vector<char>&)` and
  `Bson(const RegularExpression&)` constructors, `~basic_json`, and
  `RegularExpression::operator==` / `BsonDocument::operator==`.
- `h_find` scans linearly only up to libstdc++'s small-size threshold for
  `std::hash<std::string>` (20). Past that it walks the cached hash's bucket.
  Both return the same node and neither allocates. The probe now has a
  30-key document with duplicate keys past the threshold. Control caught: a
  wrong bucket index (the hybrid probe crashes).

## Unit 104 — object-store/collection_notifications.cpp

First ObjectStore unit. `harness/check_replaced.sh` already maps `object-store/*`
to `librealm-object-store.a`, and the hybrid links the Rust staticlib ahead of that
archive, so the usual "Rust defines it first" rule holds. Rust modules for this
library go in `src/object_store/`.

- `NotificationToken` is `{ AtomicSharedPtr<CollectionNotifier>, uint64_t }` (24
  bytes). On Linux `AtomicSharedPtr<T, true>` is a bare `shared_ptr` used through the
  `std::atomic_*` free functions. Each of those holds a `std::_Sp_locker` (two key
  bytes, ctor `_ZNSt10_Sp_lockerC1EPKv`) only while the two words are swapped. Any
  control block it releases is released after the unlock.
- `operator=` is `unregister()`, then `atomic_store(&m, atomic_exchange(&rgt, {}))`,
  then the token. The destructor wraps `unregister()` in `cxx::noexcept`.
  `suppress_next()` has no null check (upstream dereferences the loaded pointer).
- The diff-test never makes a token: the runner turns automatic notifications off.
  The unwind probe now links `librealm-object-store.a` on both stacks.
  `notification_token_checks()` opens a Realm with `Scheduler::make_dummy()` and
  exercises move, move-assign (including self-assign), unregister, and
  `suppress_next` both inside a write and outside one (where it throws). It prints
  the token's private words and the notifier's use count. A default-constructed
  token's `m_token` is uninitialized, so the probe never prints it.
- Controls caught: skipping `unregister()` in `operator=`, skipping
  `remove_callback`, and a move constructor that copies instead of nulling the
  source.

## Unit 105 — object-store/object_changeset.cpp

`ObjectChangeSet` is three libstdc++ hashtables: `unordered_set<ObjKey>` for
deletions, the same for insertions, and `unordered_map<ObjKey,
unordered_set<ColKey>>` for modifications (168 bytes in all). Its copy, move and
destructor are inline in every caller, so the Rust has to keep libstdc++'s exact
table and node layout. `src/object_store/hashtable.rs` is a generic GCC 13
`_Hashtable` for 8-byte identity-hashed keys, written from
`/usr/include/c++/13/bits/hashtable.h` and checked against the oracle object.

- `std::hash<ObjKey>` / `std::hash<ColKey>` are not `noexcept`, so the hash
  code is cached in the node: set nodes are `{next, key, hash}` (24 bytes) and
  map nodes are `{next, key, set(56), hash}` (80 bytes). They count as fast
  hashes, so the small-size threshold is 0. Only an empty table takes the
  linear-scan path.
- Insert builds the node before `_M_need_rehash`/`_M_rehash_aux`.
  `_Scoped_node` frees the node if the rehash throws, and the rehash restores
  `next_resize`. `merge` is `_M_merge_unique`: nodes are extracted and relinked
  without allocating, and `n_elt` starts at `src.size()` then drops to 1 after
  the first move. That `n_elt` feeds the rehash size, so it is format-visible
  in the allocation log.
- Upstream bug, mirrored: in `merge`, `it = m_deletions.erase(it)` erases a node
  of `other.m_deletions` from this `m_deletions`. `_M_get_previous_node` then
  walks this table's chain until it dereferences null. That happens whenever an
  insertion here is deleted in `other`. The probe keeps clear of it.
- Probe `object_changeset_checks()` prints iteration order (the bucket links)
  and the full allocation log. It covers rehash growth, erases from the middle
  of chains followed by lookups and re-inserts, merge with either side empty,
  and a two-sided merge.
- Controls caught: always passing `n_elt` = 1 in merge, a missing bucket-link
  fix-up on erase (caught only after the probe gained erase-then-lookup), and a
  missing before-begin bucket update in rehash.

## Unit 106 — object-store/util/scheduler.cpp

The scheduler factories, `InvocationQueue`, and the header-only
`GenericScheduler`, which this object instantiates first and is the only
linked definer of. Everything is in `src/object_store/scheduler.rs`.

- Each factory is one `std::make_shared` block: `[vptr, use=1, weak=1]`, then
  the object at +0x10. Block sizes: dummy 0x18, generic 0x20, frozen 0x28.
  `make_frozen` stores both eightbytes of the by-value `VersionID`, padding
  included. `make_generic` reads `pthread_self()` after it has stored the
  vptrs. `FrozenScheduler::is_same_as` compares `version` only, because
  `VersionID::operator==` does.
- `DummyScheduler`, `FrozenScheduler` and their control blocks live in an
  anonymous namespace. Their vtables, typeinfo and `*`-prefixed typeinfo names
  are hand-written local data in `global_asm!` that points at
  `realm_rs_sched_*` functions. `gen_rtti.py` refuses non-section local
  targets, so it can't produce them. The global RTTI (`Scheduler`'s vtable,
  whose two destructor slots are 0, `GenericScheduler`, and its control block)
  is generated into `scheduler_rtti.s`. Typeinfo that the oracle object also
  defines weakly (`_Sp_counted_base`, `_Sp_make_shared_tag`) is a `.weak`
  reference, so it can never pull scheduler.o back into a link.
- `s_factory` is constant-initialized (`.data.rel.local`, no init_array slot),
  so a `static mut` function pointer mirrors it. On Linux,
  `make_platform_default` is `REALM_TERMINATE` at line 142.
- `InvocationQueue::push` is `push_back` under a `lock_guard`. The growth path
  is `_M_realloc_insert` (size + max(size, 1), capped at max_size) and leaves
  the argument untouched if `operator new` throws. `invoke_all` swaps the
  vector out under the lock, unlocks, and calls each callable (vtable slot 2,
  no null check). The local vector's destructor then destroys every
  non-null callable (slot 1) and frees the buffer. It runs the same way when a
  callable throws, so later callables are destroyed without being called.
- Probe `scheduler_checks()` covers: typeid names; the is_same_as matrix across
  dummy, frozen (same and different version), generic (same thread and another
  thread) and a probe subclass; `invoke` dropping its function; custom and
  generic default factories; the platform-default terminate report in a child
  process; queue growth and order; a throwing callable; re-entrant push from a
  callable; and pending functions destroyed with the queue. Full allocation
  logs are printed.
- Controls caught: frozen `is_same_as` ignoring the version, growth by +1
  instead of doubling, and `invoke_all` skipping the callable destructors.

## Unit 107 — object-store/class.cpp

`realm::Class` is `{shared_ptr<Realm>, const ObjectSchema*, TableRef}` (40
bytes). All four functions are in `src/object_store/class.rs`. The object's
weak comdats (Array, ArrayBlob, File::Streambuf, TransactLogBufferStream and
others) all have other linked definers, so Rust supplies only the `Class`
symbols.

- The constructor moves the `shared_ptr` first. It then inlines
  `Group::get_table(TableKey)` (check_attached, key2ndx_checked, do_get_table,
  instance version) through `transaction::group_get_table`. If anything after
  the move throws (for example `read_group()` on a closed realm), it releases
  `m_realm`.
- `FieldValues{}` is built through the out-of-line initializer_list
  constructor in `create_object(Mixed)`. `create_object()` zero-fills it
  inline. In both, the destructor only frees the buffer. The pk overload uses
  `UpdateMode::all` (2).
- The probe `class_checks()` covers creation with pk, re-creation and lookup on
  int and string pk tables, objects in a table without a pk, five error paths,
  and the constructor on a closed realm (with `use_count` checked afterwards).
  It prints the full allocation log.
- Controls caught: `did_create` always false, the constructor's realm release
  skipped on throw, and `create_object()` passing key 7 instead of null.

## Unit 108 — object-store/impl/weak_realm_notifier.cpp

`_impl::WeakRealmNotifier` is `{weak_ptr<Realm>, void* key, bool cache,
shared_ptr<Scheduler>}` (48 bytes). The code is in
`src/object_store/weak_realm_notifier.rs`. Rust supplies the 8 exported
members plus the local `UniqueFunction` callable that `notify()` creates. The
rest of the object's weak comdats have other linked definers.

- The constructor copies the weak_ptr and then inlines `bind_to_scheduler()`:
  lock the realm, copy `Realm::m_scheduler` (+0x180), and release the old
  scheduler and the locked realm. `REALM_ASSERT(!m_scheduler)` is compiled
  out. A null or expired realm makes GCC emit `mov 0x180,%rax; ud2`, so the
  port traps with `ud2` as well.
- In `notify()` the order matters: the captured weak_ptr is add-ref'd before
  `operator new(24)` for `SpecificImpl<lambda>` (`{vptr, weak_ptr}`), and is
  released if the allocation throws. The local `UniqueFunction` is destroyed
  through slot 1 after `invoke` returns or throws. The callable's vtable
  (`[0, TI, D1, D0, call]`), typeinfo and `*`-name are local `global_asm!`
  data. `UniqueFunction<void()>::Impl`'s typeinfo is a `.weak` reference.
- Probe gotcha: closing the last Realm on a path destroys the coordinator. Its
  commit-helper thread then exits and frees its 16-byte `std::thread` state
  on that thread, at a racy point in the main thread's allocation log. The
  probe `weak_realm_notifier_checks()` keeps a second Realm on the same file
  open until the log is closed. It uses a queueing test scheduler to cover
  notify before and after the realm dies, invoke throwing, rebinding, the
  cached/uncached matrix and `scheduler_is_on_thread`.
- Controls caught: `is_cached_for_scheduler` ignoring `m_cache`, rebinding
  without releasing the old scheduler, and the capture missing its weak
  add-ref.

## Unit 109 — object-store/index_set.cpp

`IndexSet` is just `std::vector<Chunk>` (24 bytes), with
`Chunk { vector<pair<size_t,size_t>> data; size_t begin, end, count; }`
(48 bytes). The iterator `{outer, end, inner}` is 24 bytes and trivially
copyable, so it is passed and returned in memory. Release build: `max_size`
is 4096/16 = 256, `verify()` is empty and every `REALM_ASSERT` is compiled
out (no terminate calls in the oracle object).

- Every vector operation is inlined, so `index_set.rs` mirrors libstdc++ by
  hand: `_M_realloc_insert` growth (size + max(size, 1)), exact-size copy
  construction, `reserve` then `assign` within it (no heap), erase of a chunk
  frees its buffer by the move assignment over it (one free, before the
  tail moves down), and `m_data = builder.finalize()` destroys the old chunks
  in order and then frees the old outer buffer.
- `ChunkedRangeVectorBuilder`'s ctor is `resize(size/256 + 1)` on an empty
  vector (`_M_default_append`: exactly n chunks) and `reserve(256)` for all
  but the last. On overflow it pushes `{{range}, range.first, 0, 1}` (sic:
  end 0, count 1) — mirrored; the one-element inner vector is allocated
  before the outer reallocation.
- `insert_at(IndexSet)` on an empty set is `*this = positions`: copy
  assignment into `size() == 0`, which allocates only when the capacity left
  by `clear()` is too small.
- Probe `index_set_checks()` hashes ranges plus each chunk's
  begin/end/count/size/capacity (reached through `iterator::outer()`), with
  alloc logs for chunk fill, splits, builder overflow, copy assignment and
  erase-all.
- Controls caught: growth by +1, a chunk erase that leaks its buffer, and
  splitting at 129 instead of 128.

## Unit 110 — object-store/impl/object_notifier.cpp

`_impl::ObjectNotifier` is the `CollectionNotifier` base (0x228 bytes) plus
`TableRef m_table` (0x228), `ObjKey m_obj_key` (0x238) and
`TransactionChangeInfo* m_info` (0x240): 0x248 bytes. Only this object
defines its ctor, dtors, `run`, `reattach`, `do_add_required_change_info`
and the vtable/RTTI (`object_notifier_rtti.s`, from `gen_rtti.py`); the
vtable's two inline `CollectionNotifier` slots are `.weak` so they never pull
the C++ object back in.

- Two `unordered_map::operator[]` are inlined. `info.tables[key]` (TableKey →
  ObjectChangeSet): 0xc0-byte nodes, three empty tables at 0x10, cached hash
  at 0xb8, and a **4-byte key** — the oracle writes and compares only those
  bytes, so the padding after it is garbage in nodes other units create.
  `m_change.columns[col]` (int64 → IndexSet): 40-byte nodes and **no cached
  hash** (`std::hash<long>` is fast and noexcept). `hashtable.rs`'s `Kind`
  now has `CACHED` and `KEY32` for these.
- The ctor moves the realm into the base ctor's by-value parameter and
  releases it after the call; `m_description = obj.get_id()` is a string
  move-assign, and the debug log only happens if the notification category
  would log.
- `get_object_modification_checker` returns a `UniqueFunction`: a pointer to a
  polymorphic callable, slot 2 = call (sret vector, self, `ObjKey*`), slot 1 =
  deleting dtor. The vector is freed before the callable, both before the
  `NotifierRunLogger`.
- Probe `object_notifier_checks()`: plain, key-path filtered and linked-object
  filtered callbacks, deletions, and the logger branch. The DB logger prefix
  carries an address-derived id, so allocations are only logged while the
  notification category is below debug.
- Controls caught: dropping `modifications.add(0)` in the checker branch,
  skipping `update_related_tables`, and a wrong column key.

## Unit 111: object-store/impl/epoll/external_commit_helper.cpp

`ExternalCommitHelper` is `{RealmCoordinator& m_parent; FdHolder m_notify_fd}`.
Every helper registers its named pipe with one process-wide anonymous-namespace
`DaemonThread` (0x80 bytes): `std::thread` at 0, epoll fd 8, the self-pipe's read
and write ends at 0xc and 0x10, `m_mutex` at 0x18, the
`vector<RealmCoordinator*>` of live coordinators at 0x40, and
`m_running_on_change_mutex` at 0x58. The daemon is a function-local static: the
port keeps the `__cxa_guard_acquire/abort/release` and `__cxa_atexit`
sequence, and `~DaemonThread` runs inside `cxx::noexcept`.

- The listener's `std::thread::_State_impl<...DaemonThread()::lambda>` is
  local data: its vtable, typeinfo and the lambda's `_M_run` with its two
  catch clauses (`catch (const std::exception&)` prints the typeid name and
  `what()` and rethrows; `catch (...)` prints and rethrows) are in
  `external_commit_helper.s`. The catch frame is g++ `-S` output wrapped around
  the Rust `listen()`. The two LOGE lines are `__fprintf_chk`, as in the
  oracle.
- `epoll_event` is packed: 12 bytes.
- The object also emits the header-inline `util::normalize_dir` and
  `std::system_error(int, const error_category&)`. Nothing else defines either,
  so Rust exports both. `normalize_dir`'s `path + '/'` is `__str_concat`:
  `reserve(size + 1)`, append, push_back. The copy branch allocates exactly.
- In the ctor, the fallback fifo name is
  `format("%1realm_%2", dir, std::hash<std::string>()(config.path))`. The
  temporaries die in the oracle's order: format result, then `get_core_file`
  into a second temporary, move-assigned into `path` (the old buffer goes to the
  temporary). The second temporary is freed first, then the format result.
- The probe caught a pre-existing **fifo_helper** divergence (unit 45). Its
  error paths copied the C++ message strings into Rust `Vec`s, which freed the
  `std::string`s early. In the oracle, the formatted message is a temporary
  of the throw expression and outlives the exception's constructor. In
  `format_errno`, the errno message string lives until `util::format` returns.
  Both now stay in `StdStringObj`s for as long as they do in the oracle.
- Probe `external_commit_helper_checks()`: constructs helpers directly on a
  never-opened coordinator, covering the fifo next to the file, the
  `fifo_files_fallback_path` fallback (with and without a trailing slash), the
  `sys_tmp_dir` fallback, and both throwing ends. It also checks the
  drain-then-write of `notify_others`, and runs one end-to-end commit that
  the listener delivers to a counting scheduler. The directory is fixed
  (`/tmp/realm-rs-ech-probe`) because the hashed fallback name's length
  reaches the allocation sizes.
- Controls caught: `reserve(size + 2)` in `normalize_dir`, a listener that
  skips `on_change()`, and `notify_fd` without the drain.

## Unit 112: object-store/impl/collection_change_builder.cpp

`CollectionChangeBuilder` is a `CollectionChangeSet` (0xe8 bytes) plus
`m_track_columns` at 0xe8. The set's members are four `IndexSet`s (0, 0x18,
0x30, 0x48), `moves` (0x60), two bools (0x78, 0x79), `columns` (0x80) and
**`std::set<StableIndex> paths`** (0xb8, 40-byte nodes). `paths` is easy to
miss: it is why `m_track_columns` sits at 0xe8, not 0xb8.

- Every `IndexSet` operation calls the ported `IndexSet` members.
  `index_set.rs` now also has whole-set copy, move and destroy helpers, plus
  a range walk.
- `hashtable.rs` gained `set_insert_k::<K>`, `clear::<K>` and
  `move_construct::<K>`. `columns` is `unordered_map<int64_t, IndexSet>`
  (40-byte nodes, no cached hash, and the value is destroyed with its
  node). `merge`'s `col_keys` is `unordered_set<int64_t>` (16-byte nodes).
- **Never `drop()` a local hash table**: one that still uses its single
  bucket points into itself, so moving it into `drop` frees a stack address.
  The probe's column-less merge caught this. Let it drop in place at scope
  end.
- `std::sort` is `cluster::introsort` (now `pub(crate)`). Rows with equal keys
  must land where libstdc++ puts them, and the probe's random diffs check
  that.
- `merge` calls `f(columns[col], c.columns[col])`. GCC evaluates `c`'s
  `operator[]` first, and the port does the same. Only one side can be
  missing the key, so the order is not observable without exceptions.
- `remove_if` predicates mutate state (`clean_up_stale_moves`, `merge`'s
  move update), so the port mirrors libstdc++'s `__remove_if`: find the first
  match, then compact. Each element is tested exactly once, in order.
- `find_longest_matches` compares `m.i + m.size < end2`, which is upstream's
  typo for `end1`. It is mirrored deliberately.
- Both `calculate` overloads build the new rows' info first and free the old
  rows' first. `ret` is built by calling the exported constructor with empty
  temporaries. `FunctionRef` is trivially copyable, so it travels as two
  registers.
- Probe `collection_change_builder_checks()` covers:
  - `calculate`: duplicates, in-table order, 60 rows, and the `size_t`
    overload
  - the generic operations and the LinkList move operations
  - four merges: with columns on both sides, into an empty builder, with a
    column-less other side, and a move append past capacity
  - `finalize`, `clear`, and 300 random diffs reduced to a digest
- Controls caught: a stable sort in `build_row_info`, `end1` in the LCS
  recursion, and `size + n` growth in the move append.

## Unit 113: object-store/util/uuid.cpp

This is `realm::util::uuid_string()`, not the core `uuid.cpp` (unit 29).
`trace_runner` does not link it, so the unwind probe is the only gate.

- On first use, a function-local `std::mt19937` is seeded under
  `__cxa_guard`. The guard is aborted if seeding unwinds. `random_device`
  stays in libstdc++: `_M_init("default")` (an SSO temporary that never
  allocates), `_M_getval` and `_M_fini` are called out of line. The device
  is built in place and never moved.
- `uint_fast32_t` is 64-bit here, so the engine state is 624 x 8 bytes, and
  the seed array holds **1248** device words. `seed_seq(begin, end)`
  reserves exactly once (`+4992 -4992`). `seed_seq::generate` (t=11, p=306,
  q=317, m=1249) and `mt19937::seed(seed_seq&)` follow libstdc++. The
  default seed (5489) is overwritten, so it is not mirrored.
- `uniform_int_distribution<unsigned>(0, 255)` takes libstdc++'s Lemire path
  for a 32-bit engine: the byte is `(x * 256) >> 32`, and the threshold
  `-256 % 256` is 0, so it never rejects. The 36-character result is one
  `+37` allocation.
- Probe `object_store_uuid_checks()` defines `std::random_device::_M_getval`
  in the probe executable. While a flag is set it returns LCG words, so both
  stacks seed the same engine. It prints the seeding allocations, the
  number of words read, sample UUIDs, and a digest of 700 draws, enough to
  regenerate the state several times.
- Controls caught: `t = 7` in `generate`, `x >> 23` as the byte, the
  variant mask `0x7f`, an over-reserved seed vector, and an off-by-one in
  `_M_gen_rand`.
- The probe also gained the PR125 follow-ups. `calculate()` now has a
  callback that throws, with allocations logged across the catch, and the
  random-diff digest now marks the end of each index set.

## Unit 114: object-store/object.cpp

- `Object` is 0x68 bytes:
  - `shared_ptr<Realm>` at 0
  - `Obj` at 0x10, trivially copyable
  - `const ObjectSchema*` at 0x50; the default constructor leaves it
    uninitialized, and so does the port
  - `CollectionNotifier::Handle<ObjectNotifier>` at 0x58. Copying it
    gives null. `reset()` calls `CollectionNotifier::unregister()` before
    releasing. The destructor resets, then runs the `shared_ptr` destructor.
- Copy assignment copies the realm `shared_ptr` (add-ref the new block
  before releasing the old), copies `Obj` and the schema pointer, then
  resets the handle unless this is self-assignment. Move assignment resets
  the handle before taking the other's.
- Constructor shapes:
  - The `const shared_ptr&` delegating constructors inline the target.
  - The two template constructors (`ObjKey`, `size_t`) call the base
    constructor out of line, through a `shared_ptr` temporary that is
    released afterwards.
  - The `ObjLink` constructor calls `Group::get_object` before
    `Schema::find(TableKey)`.
  - Every `REALM_ASSERT` in `find_object_schema` is compiled out.
- Realm offsets used: `m_schema` at 0x1b0 and `m_in_migration` at 0x200.
  Others: `Property::is_primary` at 0x88, `ObjectSchema::table_key` at
  0x70, and `record_read` at vtable byte offset 0x18 (`VersionID` passed in
  two registers).
- `add_notification_callback`:
  - Token argument order: copy the token's `shared_ptr` first, then move the
    key paths, then the callback, into temporaries. Destroy them in reverse
    order.
  - `make_shared<ObjectNotifier>` allocates a 600-byte
    `_Sp_counted_ptr_inplace`, with counts `0x100000001` and no
    `enable_shared_from_this`.
  - If the constructor throws, the realm copy is released before the block
    is freed.
- Exceptions: each is a `LogicError` with `const std::string` members at
  0x10 and 0x30 (sizes 0x30 or 0x50).
  - Five use `util::format`. A temporary goes into the base, then the
    members are copy-constructed.
  - `InvalidatedObjectException` uses the inline `operator+` chain: reserve
    `max(25 + n, 30)`, append, then append the 38-byte suffix through
    `_M_mutate` (`max(size + 38, 2 * cap)`).
  - `property_for_name` allocates the exception before it builds the name
    temporary.
- Vtables and RTTI of the six classes and of the `_Sp_counted_ptr_inplace`
  are generated by `gen_rtti.py` (`object_rtti.s`). The weak
  `std::string(const char*, size_t)` that object.o emits is referenced by no
  other member, so it is not exported.
- Probe `object_checks()` covers:
  - each exception at seven name lengths, around the SSO and reservation
    edges
  - throw, catch and heap delete
  - every public constructor
  - copy, move and assignment with live notifier handles
  - `freeze`
  - `property_for_name` (private; reached with the explicit-instantiation
    access rule)
  - `validate_property_for_setter` outside a write, on a primary key, and
    on a deleted object

## Unit 115: object-store/schema.cpp

- `Schema` is a private `std::vector<ObjectSchema>`. Layouts:
  - `ObjectSchema` is 0x98 bytes: name 0, persisted 0x20, computed 0x38,
    primary_key 0x50, table_key 0x70, table_type 0x74, alias 0x78.
  - `Property` is 0x98 bytes: name 0, public_name 0x20, type 0x40 (`u16`),
    object_type 0x48, link_origin 0x68, flags 0x88..0x8b, column_key 0x90.
  - `SchemaChange` is 32 bytes: kind at 0, union words at 8, 0x10 and 0x18.
    `AddIndex::type` compares as 32 bits.
- schema.o is the only member that emits the `ObjectSchema` copy
  constructor, so Rust exports it. The `Property` copy constructor
  (object_store.o), its destructor and `~ObjectSchema` (object_schema.o), and
  the `SchemaValidationException` constructor, destructor and typeinfo
  (object_store.o) are called out of line.
- **`PropertyType ==` ignores the flags** (property.hpp `operator==` masks
  `Flags`). Three places depend on it:
  - `prop.type == Object` also matches nullable links and lists.
  - The `compare()` type check is followed by separate array, set and
    dictionary checks.
  - `string_for_property_type` prints `linking objects` for
    `LinkingObjects|Array`.
- GCC 13's `operator+(const string&, const char*)` is `__str_concat`: it
  reserves the total length (so the 30-capacity rule applies), then appends
  both parts. `+ string` on that rvalue appends in place
  (`max(n, 2 * cap)`).
- Moves into a moved-from `ObjectSchema` never exchange string buffers,
  because the destination's strings are always local. So `std::sort` and every
  vector relocation move elements as bytes:
  - Before the sort, local strings are marked with a null pointer. The
    comparator reads the local buffer through the element's current address.
    After the sort, the strings are repointed.
  - `set::cxx_sort` is the libstdc++ introsort.
- Containers:
  - `std::queue<CheckObjectPath>` is a deque of 40-byte elements (12 per
    480-byte node). `std::queue<const ObjectSchema*>` uses 512-byte nodes.
  - Both start with an 8-slot map, with the first node at slot 3.
  - `unordered_set<std::string>` caches the hash, with
    `_Hash_bytes(seed 0xc70f6907)`. Its 20-element small-size threshold changes
    only how lookups scan.
  - `unordered_set<const ObjectSchema*>` uses 16-byte nodes and no cached
    hash (`hashtable.rs` `Kind`).
  - Validation messages for orphans follow that set's iteration order.
- Probe `schema_checks()` covers:
  - sorts of 4, 42 and 60 types
  - copy, the three copy-assign cases, and move
  - every `find`
  - `operator<<` over every property type
  - duplicates, unknown targets, an embedded cycle, and 26 orphans with
    `RejectEmbeddedOrphans`
  - `compare` with every change kind, `AdditiveDiscovered`, and from an
    empty schema
  - `SchemaChange ==`
  - the four `copy_keys_from` subset modes

  `Schema`'s private vector base is reached with a C-style cast.

## Unit 116: object-store/object_schema.cpp

- All 25 strong symbols are ported in `object_store/object_schema.rs`:
  - every constructor
  - the destructor
  - both `from_core_type`s
  - the four property lookups
  - `property_is_computed` and `set_primary_key_property`
  - `validate`
  - `operator==` and `operator<<(ostream&, ObjectType)`

  The module reuses schema.rs's layouts and container helpers, which are now
  `pub(super)`.
- object_schema.o was the first archive member to emit three header-inline
  weak functions: `Property::~Property`, `Property::type_string` and
  `vector<StringData>::~vector`. They are mirrored in Rust rather than called.
  An undefined reference to one of them can make the linker extract
  object_schema.o again, which would clash with the Rust definitions.
  `schema.rs` now destroys a `Property` through
  `object_schema::property_destroy`.
- **Narrow argument registers.** GCC leaves the upper bits undefined when it
  passes a `uint8_t` enum or a `bool` in a register. rustc marks `u8` and
  `bool` parameters `zeroext`, so it assumes those bits are clear.
  - The probe caught this: `operator<<(ostream&, ObjectType)` matched
    `Embedded` as invalid.
  - Exported functions now take such parameters as `u32` and truncate them.
    That covers this unit and `Schema::compare` (unit 115).
  - The crate-wide sweep that followed (see "ABI: narrow argument
    registers" below) covers every older unit.
- `exceptions.emplace_back(fmt, args...)` formats into the slot after any
  reallocation. `emplace_back(util::format(...))`, used only by the sync and
  asymmetric messages, formats first and then moves the message in. Each
  order reaches the allocation log, so both are kept (`emplace_exception` and
  `push_exception`).
- The `type_string()` temporary is built before the emplace and freed after
  it. For `dictionary<string, X>` this is `std::string(prefix)` (20 bytes),
  then the append grows it to 39, then the old buffer is freed.
- Null `StringData` never equals a `std::string`, including an empty one.
  `property_for_name` and `property_for_public_name` must keep that, and a
  negative control drops it.
- The Group constructor reserves exactly `get_column_count()` properties. It
  builds each `Property` in a local and moves it in as bytes. Every
  `table->` is a checked `ConstTableRef::operator->`.
- The 5-argument constructor copies `primary_key` with `_M_assign`. For names
  of 16 to 29 bytes the capacity doubles to 30. A negative control catches
  construct-instead-of-assign.
- Probe `object_schema_checks()` covers:
  - all constructors, with heap aliases and names
  - lookups, including null and empty names and computed aliases
  - the `operator==` field matrix
  - `operator<<`, including invalid values with and without a field width
  - the Group constructor over every column type, collection, index and link
    kind, a missing type and a bad key
  - every `validate` message, with the error vector empty, reserved to 3 and
    reserved to 64
  - all four sync modes

## ABI: narrow argument registers (crate-wide)

- Every `extern "C"`/`"C-unwind"` function defined in the crate now takes
  its `bool`, `u8`, `i8`, `u16` and `i16` parameters as `u32` and truncates
  them on entry. That is 175 parameters in about 165 functions, rewritten by
  script, plus about 120 Rust call sites changed to `as u32`.
- Generic exports go through `abi_narrow::Narrow`:
  - `lst!` and `set_t!` element values, the `Table::find_first`/`find_all`
    exports, and the `Query` builders.
  - `<T as Narrow>::Reg` is the register type, and `from_reg` is the
    truncation.
  - For every type that is passed whole, these are the identity
    (`narrow_identity!`).
- Rule for new code:
  - Never declare a `bool` or sub-`int` parameter on a function that C++
    calls.
  - Return values and calls from Rust into C++ are fine as they are: the
    C++ side reads only the low byte, and Rust callers extend.

## Unit 117: object-store/impl/list_notifier.cpp

- All of `_impl::ListNotifier` is ported in `object_store/list_notifier.rs`:
  the constructors, destructors, `attach`, `reattach`, `release_data`,
  `do_add_required_change_info` and `run`. Its vtable and RTTI come from
  `gen_rtti.py` (`list_notifier_rtti.s`). Layout after the
  `CollectionNotifier` base: `m_type` u16 at 0x228, `m_list` at 0x230,
  `m_collection_parent` 0x240, `m_prev_size` 0x248, `m_info` 0x250; 0x258
  bytes.
- `PropertyType ==` masks the flag bits: the oracle compiles
  `m_type == PropertyType::Object` to `((t ^ 7) & 0xfc3f) == 0`.
- `Printable(CollectionType)` prints lowercase `list` / `set` /
  `dictionary` (the literals live in the lambda's own rodata section, not in
  `.rodata.str1.1`, so `strings` on the object is misleading).
- `path[0] = PathElement(prop_name)` is a copy assignment: `PathElement`
  declares a copy `operator=` only, so the temporary's string is copied
  (`_M_assign`, or a copy construct when `path[0]` is not a key) and then
  destroyed.
- `m_change = {}` reuses the builder's move assignment; the helper is now
  `collection_change_builder::builder_assign_empty`, shared with `merge`.
- `info.collections.push_back` mirrors `_M_realloc_insert` for the 0x30-byte
  `CollectionChangeInfo` (elements are relocated bitwise; the moved-in
  `StablePath` buffer is freed if the allocation throws).
- Probe `list_notifier_checks()` covers lists of links (modification checker
  and moves), primitives, sets, dictionaries, a Mixed list with a nested list
  (`paths` resolved through `CollectionParent::find_index`), a key-path
  filter, the debug descriptions, and the parent being deleted (deletions on
  the first run, `m_change = {}` after). A key-path filter must start at the
  list's target table, or `CollectionKeyPathChangeChecker` throws
  `InvalidTableRef` in the oracle too.

## Unit 118: object-store/collection.cpp

- `object_store::Collection` is ported in `object_store/collection.rs`:
  every constructor, the destructors, copy/move construction and assignment,
  the attachment and transaction checks, the audit hooks, `hash`, the nested
  collection accessors, the `Results`-backed calls and
  `add_notification_callback`. The vtable and RTTI of `Collection` and of
  `_Sp_counted_ptr_inplace<ListNotifier>` come from `gen_rtti.py`
  (`collection_rtti.s`). Layout: vptr, `m_realm` 0x08, `m_type` u16 0x18,
  `m_coll_base` 0x20, `m_object_schema` 0x30 (atomic, stored with `xchg`),
  `m_notifier` 0x38, `m_is_embedded` 0x48; 0x50 bytes.
- Porting it removed the archive's first definer of two libstdc++ weak
  helpers that Rust called by symbol (`vector<vector<ExtendedColumnKey>>`
  `~vector` and `_Bvector_base::_M_deallocate`, from `table_view.rs`), so the
  link re-extracted `collection.o`. `table_view.rs` now calls the Rust
  mirrors in `sort_descriptor.rs`. Finding it: relink with
  `-Wl,--why-extract=FILE -Wl,--allow-multiple-definition` (lld writes the
  file only when the link succeeds).
- A `Results` (0x2d0 bytes) is not relocatable: build it in place and never
  move the buffer afterwards. Both a `MaybeUninit::assume_init()` return and
  an explicit `drop(r)` move it, and `~Results` then frees a stack address.
- `sort(SortDescriptor)` copies the descriptor (no implicit move constructor;
  see unit 61); `sort_descriptor_copy` is now `pub(crate)`. The by-value
  `Results` constructor arguments are destroyed by the caller in the order
  realm, collection, query, sort descriptor.
- `get_list` / `get_dictionary` copy the realm before calling the virtual
  getter, then run the inline `Collection(realm, coll)` constructor and set
  the `List` / `Dictionary` vptr.
- `verify_attached` allocates the exception before calling `type_name()` and
  formatting the message; `validate`'s `ObjectTypeMismatch` message formats
  the class names through the out-of-line `Printable(StringData)` (`<null>`
  for a null name).
- `object.rs` shares its handle and `shared_ptr` helpers and the new
  `token_for_new_callback` (the token/add_callback tail of
  `add_notification_callback`) with this unit.
- Probe `os_collection_checks()` uses a `final` subclass of `Collection` to
  reach the protected members. It covers every constructor, copy/move/assign,
  the parent keys and hash, `validate`, the three exception messages,
  aggregates, both sorts, snapshot, nested accessors, insert/set collection,
  and re-adding a callback after all callbacks were removed (the notifier is
  replaced).

## Unit 119: object-store/list.cpp

- `realm::List` is ported in `object_store/list.rs`. It adds no fields to
  `Collection`; most members run `verify_attached` or
  `verify_in_transaction` (`operator==`, `std::hash` and `freeze` do not)
  and forward to the core list at `m_coll_base`
  (offset 0 of the `CollectionBase` object, so `as<T>()` is the pointer).
  `as<Obj>()` and `as<ObjKey>()` are both the `LnkLst`. The vtable and RTTI
  come from `gen_rtti.py` (`list_rtti.s`).
- The 80 primitive template instances (`get`/`find`/`add`/`insert`/`set` for
  16 element types) come from one macro, `list_prim!`, that builds the
  mangled name with `concat!` and calls the `lst::` generics. The `ObjKey`,
  `Obj` and `Mixed` instances are written by hand.
- `list.o` inlines `LnkLst::get`, `insert`, `set` and `get_object` (header
  inline). These are now `pub(crate)` mirrors in `lst/links.rs`
  (`lnk_get`, `lnk_insert`, `lnk_set`, `lnk_get_object`), including the
  "Cannot insert an already managed object into list of embedded objects"
  check. `list.o` was also the only weak definer of
  `util::format<StringData, StringData>`, which is exported here.
- `get<Obj>` gets the target table (virtual `get_obj`/`get_col_key`) before
  the key; `get_object` (`LnkLst::get_object`) gets the key first.
- `filter()` builds the `Results` arguments right to left (default sort
  descriptor, `get_query().and_query(q)` copied into the `optional<Query>`,
  `dynamic_pointer_cast<LnkLst>`, realm copy) and destroys them in the order
  realm, collection, optional query, the `get_query()` temporary, sort
  descriptor. A `Query` is not relocatable either: the first version
  destroyed the temporary through `mem::replace`, which moved it, and
  `~Query` freed a stack address.
- Probe `os_list_checks()` writes, reads and finds every element type,
  covers the `Obj`/`ObjKey`/`Mixed` paths, the embedded-object calls and
  their errors, `insert_any`/`set_any`, move/swap/remove, queries, `filter`,
  `==`, `std::hash`, copy/move/assign, `freeze` and the delete calls.
  (`insert_any` of a string into an int list writes the string's pointer as
  an int, so the probe leaves it out.)
- `collection::set_vptr` already adds the 16-byte offset-to-top/typeinfo
  header; the first version added it again, so copies, moves and frozen
  lists dispatched every virtual one slot off (CodeRabbit caught it). Direct
  calls hid it: the probe now calls `get_any`/`find_any` through a volatile
  `Collection*` on a moved copy and on a frozen list, and triggers the
  `type_name()` error message on a copy.

## Unit 120: object-store/dictionary.cpp

- `object_store::Dictionary` is ported in `object_store/dictionary.rs`. Like
  `List` it adds no fields; members forward to the core `realm::Dictionary`
  at `m_coll_base`. Directly, only `get_any(ndx)`, `get_pair`, `get_keys`
  verify attachment and only `erase`, `try_erase`, `remove_all` verify the
  write transaction (which also checks attachment); `snapshot` and
  `get_values` check attachment through `as_results`; `insert_any`, `insert_embedded`, `contains`, `find_any` and the
  const `get_object` do neither. The vtable and RTTI come from `gen_rtti.py`
  (`dictionary_rtti.s`).
- The file's anonymous classes are hand-written as in unit 106
  (`realm_rs_osdict_*`, hidden, `*`-prefixed type names):
  `DictionaryKeyAdapter` (0x18: vptr + `shared_ptr<realm::Dictionary>`, a
  35-slot `CollectionBase` vtable), its `make_shared` block (0x28) and its
  `make_unique`-then-`shared_ptr` deleter block (`clone_collection`, used by
  `Results::snapshot()` of `get_keys()`), and
  `CollectionChangeCallback::Impl<NotificationHandler>` with its
  `make_shared` block (0x48). The adapter's `get_col_key()` is the
  dictionary's column key with the key type spliced into bits 16..22.
- The adapter's `min`/`max`/`sum`/`avg` are `REALM_TERMINATE("not
  implemented")` and `Results` over `get_keys()` does reach them: the probe
  checks them with `report_terminate_full` (forked), outside the alloc log
  because the report buffer's size depends on the backtrace. `average()`
  did not terminate in the forked child, so it is left out.
- `NotificationHandler::operator()` builds `DictionaryChangeSet(max_keys)`
  (reserve of the string store), reads deleted keys from its dictionary in
  a duplicated read transaction, then advances that transaction with
  `Transaction::advance_read<NullInstructionObserver>`. That template is
  defined only by C++ `dictionary.o` and `results_notifier.o`, so the crate
  references it `.weak`. On root deletion it drops the transaction instead.
- `DictionaryChangeSet` string keys get their own `std::string` in
  `m_string_store`, and the `Mixed` is pointed at it (`use_buffer`).
  `operator=` reserves first, then clears; the copy constructor reserves
  the source's string count. Both run every key through `add()`.
- `.weak` in a crate `global_asm` turns a symbol the crate *defines* weak
  too (`_ZTISt16_Sp_counted_base...` is defined in `query/rtti.s`). Only
  mark symbols weak that no crate module exports.
- `add_key_based_notification_callback` on a default-constructed
  `Dictionary` crashes the oracle (null `m_coll_base`), so the probe leaves
  it out.
- Probe `os_dictionary_checks()` covers every member, `get_keys()` results
  (index_of, sort, distinct, snapshot, frozen), copies and moves (the virtual
  calls go through a volatile `Collection*` to the moved-into copy), key-based notifications (insert, modify, erase,
  clear, root deletion) and `DictionaryChangeSet` copy and assignment.

## Unit 121: object-store/impl/results_notifier.cpp

- Layouts. `CollectionNotifier` base is 0x228 bytes (change set at 0x40,
  `m_change.paths` at 0xf8, realm at 0x188, transaction at 0x1a0,
  `m_has_run` 0x1c8, `m_have_callbacks` 0x208). `ResultsNotifier` is 0x468:
  query 0x228, ordering 0x230, `m_target_is_in_table_order` 0x270, run
  `TableView` 0x278, handover transaction/TableView 0x3f8/0x408, delivered
  0x410/0x420, last-seen versions 0x428, previous objs 0x440, info 0x458,
  `m_results_were_used` 0x460. `ListResultsNotifier` is 0x2e8: list 0x228,
  `optional<bool>` sort order 0x238/0x239, distinct 0x23a, run indices
  0x240, handover version/indices 0x260/0x270, delivered 0x290/0x2a0,
  previous indices 0x2c0, info 0x2d8, used 0x2e0. `optional<vector>` keeps
  its engaged byte at +0x18.
- `Query` and `TableView` temporaries are built and destroyed in place
  (`MaybeUninit` plus a pointer guard), never moved: both hold
  self-pointers, and the first draft crashed with `free(): invalid pointer`
  in the constructor. `TableView` move-assignment mirrors the oracle's
  member order, and a fresh `TableView` stores `.LC24` = `{0, -1}` at +0x40.
- `m_previous_indices.resize(n, npos)` is followed by a copy over every
  element, so its fill value never shows: a negative control on it is an
  equivalent mutant.
- `Transaction::advance_read<NullInstructionObserver>` (a comdat) was
  defined only by C++ `dictionary.o` and `results_notifier.o`. With both
  ported, nothing in the hybrid defined it: the trace runner held it as a
  weak undefined (`w`) symbol, a null call waiting to happen. The probe
  hid it because the probe executable defines its own copy. It now lives in
  `transaction/advance_read.rs`, together with the header-only
  `ChangesetInputStream` (0x1b8 bytes, eight `BinaryIterator` buffers) that
  feeds `Group::advance_transact`. Every caller passes a null observer, so
  the inlined `parse_transact_log(in, NullInstructionObserver&)` pass is
  not mirrored; that branch ends in `REALM_UNREACHABLE()`. The `.weak` line
  in `dictionary.rs` is gone.
- When a unit is the last definer of a header template that other ported
  code calls, check `nm` on the hybrid trace runner for `w` entries after
  linking, not just the probe.
- Probe `results_notifier_checks()`: table Results (plain, a sorted query,
  distinct), list Results (plain, ascending, descending, distinct), a list
  Results whose callback is dropped before anything reads it (the notifier
  must stop running), and a `Mixed` list holding a nested list (changes
  inside arrive as paths and map back to the parent index through
  `find_index`). Creation descriptions are logged at debug; every step runs
  under the alloc log; evaluating after the list owner is deleted throws
  "Access to invalidated Results objects", so `show()` catches.

## Unit 122: object-store/set.cpp

- `object_store::Set` adds no fields to `Collection` (0x50). `as<T>()` and
  `set_base()` are `m_coll_base` itself. The `SetBase` vtable slots used:
  `get_any` 0x18, `clear` 0x60, `find_any` 0xa0, `insert_any` 0x120,
  `erase_any` 0x128, and `LnkSet::get_mutable_tree()` 0x158.
- The typed `get<T>` does not check the accessor; `get<Obj>`, `get<Mixed>`,
  `get_any` and every `find`/`insert`/`remove` do. `get<Mixed>`, `get_any`
  and `get<Obj>` record an audit read.
- `LnkSet` is all inline, so its members are mirrored in `set.rs`:
  `update_if_needed` (Detached clears the unresolved vector, Updated
  recomputes it from the virtual `get_mutable_tree()`), `size` (tree size
  minus unresolved count, re-checking `m_set.update_if_needed()`), `get`
  (bounds error "Invalid index into set: %1" built after the exception is
  allocated), `find` (an unresolved key returns npos before any update),
  `insert` and `erase` (out-of-line `Set<ObjKey>` calls, then
  `update_unresolved` only when something changed, and `real2virtual`).
- `find(Query&&)` runs `get_query().and_query(q).find()` and maps the key
  through `LnkSet::find`; a null key returns npos without touching the set.
- `insert<int>`/`remove<int>`/`find<int>` sign-extend to `int64_t`.
- LINK GOTCHA: `WrappedAllocator::do_alloc` is header-inline, and
  object-store `set.o` was the first member of its archive to emit it. The
  `WrappedAllocator` vtable in `table/rtti.s` references it, so after this
  unit was registered, lld pulled `set.o` back in and every `Set` symbol
  became a duplicate. `--why-extract` blamed `Set::find_any`, which Rust
  defines; the real trigger was found by deleting `set.o` from a copy of
  the archive and reading the why-extract of that link (it showed
  `thread_safe_reference.o` providing `do_alloc`). `do_alloc` is now in
  `alloc.rs`. Recipe for the next "duplicate symbol after porting":
  `ar d` the ported member from a scratch copy of the archive, relink with
  `--why-extract`, and look for a symbol the ported object also defines.
- Probe `os_set_checks()`: every typed `insert`/`remove`/`get`/`find` over
  19 element types (including `int`, with a negative value), `ObjKey`,
  `Obj` and `Mixed`; the any-forms; link sets with a tombstoned target (so
  the unresolved index list is live); query find and filter; all ten set
  algebra members; `==`, hash, copy/move, freeze, `remove_all`,
  `delete_all` on primitive and link sets; and the error paths (outside a
  write, blank accessor, out of bounds, wrong target table, primitive
  `get_table`/`get_query`/`find(Query)`/`filter`). Freezing a blank `Set`
  segfaults the oracle (`import_copy_of` on a null collection), so it is
  not probed. Inserting a string `Mixed` into an int set through
  `insert_any` stores a heap address in the oracle, so it is not probed.
- Negative controls: 10 of 12 caught. Two are equivalent mutants.
  Skipping `update_unresolved` after a successful `LnkSet::insert` changes
  nothing, because unresolved keys sort before every live key, and the only
  unresolved key a caller can hold is the tombstone already in the set, so
  inserting it is a no-op. (Unit 123 fix: the first probe fixture
  invalidated an object with no backlinks, which yields a null key, not a
  tombstone; core refuses the null key with InvalidArgument.) Dropping the audit read
  in `get_any` changes nothing without an audit context. The probe gained
  `get<ObjKey>(size())` after the first round missed an off-by-one bound.

## Unit 123: object-store/impl/collection_notifier.cpp

- `CollectionNotifier` is 0x228 bytes: logger 0x8, description 0x18,
  run time 0x38, change builder 0x40, `m_did_modify_callbacks` 0x130,
  callback mutex 0x138, realm mutex 0x160, realm 0x188, `m_is_alive` 0x198,
  transaction 0x1a0, related tables 0x1b0 (0x20 elements), `m_has_run`
  0x1c8, key-path array 0x1d0, all/any filtered 0x1e8/0x1e9, callbacks
  0x1f0, `m_have_callbacks` 0x208, callback index 0x210, count 0x218, next
  token 0x220. Virtual slots: `reattach` 0x20, `do_prepare_handover` 0x28,
  `do_add_required_change_info` 0x30, `prepare_to_deliver` 0x38.
  `NotificationCallback` is 0x220: fn 0, accumulated 0x10, to-deliver 0x100,
  optional key paths 0x1f0 (engaged 0x208), token 0x210, two bools 0x218.
- This object file was the first definer of several inline members and
  templates that other ported units relied on as weak symbols:
  `do_prepare_handover`, `prepare_to_deliver`, `CollectionChangeSet::empty`,
  `DeepChangeChecker`'s move constructor and destructor, the three
  `UniqueFunction` `SpecificImpl` wrappers of the change checkers, the
  `unordered_set<ObjKey>` and `vector<Move>` destructors. All are defined
  in Rust, and the `.weak` lines for the first two were removed from the
  list and object notifier `.s` files (a `.weak` on a symbol the crate
  defines makes the crate's copy weak).
- `all_have_filters` is `all_of(!cb.key_path_array)`, despite its name (the
  upstream comment above the call also reads the other way). Mirrored as is.
- The three `get_modification_checker` lambdas are local types, so their
  vtables and RTTI are hand-written in `collection_notifier_rtti.s`.
- `m_callback_index` and `m_callback_count` are `size_t` and wrap: removing
  the callback being delivered at index 0 makes the index `npos`, and the
  loop's `++` brings it back to 0. Rust uses wrapping arithmetic (the first
  unwind run panicked on the subtraction).
- The probe's logger strips the DB logger's `DB: <hash> Thread <id>: `
  prefix and replaces every `<n> us` timing with `N`; storage and
  notification are set to trace only around steps that do not log
  allocations.
- Probe `collection_notifier_checks()`: filtered and unfiltered callbacks
  on one notifier (lambda pair path), an all-filtered notifier (key-path
  checker), a notifier without links (single-table lambda), an object
  notifier with a key path, trace logging of ranges/single indices,
  "No changes", "collection cleared" and "collection deleted",
  `suppress_next` inside and outside a write, callbacks that drop tokens or
  add callbacks during delivery, and removing filtered callbacks.
- Negative controls: 12 of 12 caught. Two needed probe cases: skipping
  `m_did_modify_callbacks` in `add_callback` (caught by adding the first
  filtered callback to an unfiltered notifier and logging the next run's
  allocations), and `>=` to `>` in `remove_callback`'s index adjustment
  (caught by a callback that drops itself followed by another callback).

## Unit 124 — object-store/sectioned_results.cpp

- `SectionedResults` is 0x3d0 bytes: the mutex `unique_ptr` at 0, the
  initial-evaluation flag at 8, the `Results` at 0x10, the key function at
  0x2e0, `m_sections` at 0x2e8 (56-byte `Section`: index, `Mixed` key,
  `vector<size_t>`), the previous index-to-key vector at 0x300, the current
  and previous `unordered_map<Mixed, size_t>` at 0x318 and 0x350, the row
  path vector at 0x388 and the previous and current `std::list<std::string>`
  key buffers at 0x3a0 and 0x3b8.
- The `Mixed` map does not cache hashes: libstdc++ skips the cache when the
  hasher is fast (not marked slow) and its `operator()` is `noexcept`, which
  `std::hash<Mixed>` is (upstream `mixed.hpp:861`), so the node is 0x28 bytes and every rehash calls `Mixed::hash()`
  again. `hashtable.rs` gained an `uncached_hash` hook on `Kind`, a `find_by`
  that, like `_M_find_tr`, never hashes when the table is empty, and
  `swap` / `copy_assign` mirrors (`_M_assign_elements` with
  `_ReuseOrAllocNode`, which frees the old buckets before the leftover
  nodes).
- Binary keys are buffered in a `new char[size]` that is zero-filled and
  then `strncpy`'d. `strncpy` stops at the first NUL, so a binary key with
  an embedded NUL is truncated in the buffer while keeping its size. That
  is mirrored by calling `strncpy` rather than copying.
- `CollectionChangeCallback::Base`'s typeinfo was defined only by
  `dictionary.o` and `sectioned_results.o`. With both ported, the crate now
  defines it in `sectioned_results_rtti.s`, and the `.weak` line for it in
  the dictionary `.s` was removed.
- The `FirstLetter` lambdas are local types; their vtables and RTTI are
  hand-written, as for the collection notifier.
- `ResultsSection::add_notification_callback` is `&`-qualified, so the probe
  keeps a named section before registering.
- Probe `sectioned_results_checks()`: `FirstLetter` over objects and over a
  list of strings, user key functions (ints, long and empty strings,
  binaries, null and bool, links that throw), lookups by index and key and
  their errors, snapshot, freeze, whole and per-section notifications with
  key paths (rows moving between sections, sections appearing and
  disappearing, bulk inserts), a stale section accessor and
  `reset_section_callback`. The PR 137 follow-ups are in
  `collection_notifier_checks()`: a callback at index 0 that drops itself
  during delivery, and the sorted `columns` keys in the change log.
- A section-filtered callback stores the `ResultsSection`'s key `Mixed`,
  whose string points into that section's own key buffer. Destroying the
  `ResultsSection` while the token lives leaves the filter dangling (in
  upstream too), so the probe keeps every filtered section alive.
- Negative controls: 12 of 12 caught. Three needed probe cases: the
  section-at-`size()` lookup (`>=` to `>`), and a fresh `SectionedResults`
  with only filtered callbacks for a section that disappears and comes
  back (section insert) and for a modified row whose section moves to a
  lower index (old versus new index in `populate`).

## Unit 125 — object-store/impl/deep_change_checker.cpp

- Only Rust calls into this unit (the collection notifier's checkers), so
  the port defines the seven symbols the crate already referenced plus the
  other out-of-line members. The `DeepChangeChecker` is 0xf0 bytes: three
  references, the root's `ObjectChangeSet*`, two `vector<ColKey>` filters,
  the related tables, the `unordered_map<TableKey, unordered_set<ObjKey>>`
  not-modified cache at 0x58 (both levels cache their hash), and four
  `{ObjKey, ColKey, bool}` path entries whose bool the constructor never
  writes.
- `find_related_tables` copies the first non-empty key path (the `any_of`
  lambda takes `auto key_path` by value), so the oracle allocates and frees
  `16 * size` bytes for nothing. LLVM knows `_Znwm`/`_ZdlPvm` and deleted
  that unused pair in the Rust; the probe's allocation log caught it.
  `core::hint::black_box` on the pointer keeps the pair. Any mirrored
  allocation whose memory is never read needs the same treatment.
- The `LinkInfo` vector grows by `_M_default_append` (`size + max(size, n)`)
  and the work list by `_M_range_insert` with the same rule; the
  `backlinks` pointer is taken before the backlink loop and is not refreshed
  if `get_mapping` regrows the vector (upstream does the same).
- `find_changed_columns` builds the inline `LnkLst`, `Lst<Mixed>`, `LnkSet`
  and `Set<Mixed>` accessors exactly as `link_translator.cpp` does, so
  `link_translator.rs` now exposes `with_lnklst` / `with_lst_mixed` /
  `with_lnkset` / `with_set_mixed`. `Dictionary::for_all_values` is inline:
  a `BPlusTree<Mixed>` on the stack over `m_dictionary_top->get_as_ref(1)`,
  traversed leaf by leaf. The `Mixed` tree is 0x488 bytes, larger than
  `table::nullability::StackTree`, so the unit has its own 0x500-byte one.
- `REALM_UNREACHABLE` lines: 242 (`do_check_for_collection_modifications`)
  and 522 (`find_changed_columns`).
- PR 138 follow-ups: `hashtable::copy_assign` now restores the former bucket
  array (and frees the copied and leftover nodes) if a node allocation
  throws; `calculate_sections` frees a new section's index buffer if growing
  the section vector throws; size asserts on the sectioned-results ABI
  structs; the Unit 124 note on uncached `Mixed` hashes is corrected.
- Probe `deep_change_checker_checks()` drives the checkers directly with a
  hand-built `TransactionChangeInfo`: related tables with and without key
  paths (including backlink paths), then every object of a schema with a
  link chain longer than the depth limit, a two-node cycle, a self-link,
  lists, sets and dictionaries of links, and `Mixed` (single, list, set,
  dictionary) holding typed links. Each change set runs through the deep
  checker (forward, then in reverse to reuse the cache), the collection
  key-path checker and the object key-path checker, with allocation logs.
- Negative controls: 12 of 14 caught. The backlink-table match needed a
  probe case (a key-path pair naming N's backlink column under another
  table), visible only in the allocation log. Not caught, and not reachable
  through the public API: accepting an untyped `Link` in
  `do_check_mixed_for_link` (collections of `Mixed` store typed links) and
  following a null key in a link list or set (neither can hold one).

## Unit 126 — object-store/object_store.cpp

- `CollectionType` is `List = 19, Set = 20, Dictionary = 21` (the values
  follow `DataType`), not 0/1/2. With the wrong values `add_column` built
  plain columns and diff-test failed on "Type mismatch for property
  'R.links'". `std::optional<CollectionType>` comes back in one register:
  the `i32` value in the low half and the engaged flag at byte 4.
- `table_name_for_object_type` is `std::string(prefix) + std::string(name)`.
  GCC evaluates the right operand first, and libstdc++'s
  `operator+(string&&, string&&)` inserts into the right operand when the
  total fits its capacity but not the left one's; otherwise it appends to the
  left one. The probe's capacity line (15 / 30 / 38) shows which.
- Functions taking `Property` by value (`make_property_optional`,
  `add_search_index`, ...) copy it before the call. GCC evaluates arguments
  right to left, so the copy happens before the `TableHelper` lookup. The
  port exports `Property`'s copy constructor (C1 and C2), whose first
  definer in the archive was this unit.
- `InvalidSchemaVersionException`'s vtable is defined by this unit and
  referenced by unported ones; without it lld re-extracted
  `object_store.cpp.o` and the link failed on duplicates. It and the five
  `SchemaValidationException`-family classes now go through
  `exceptions.rs`'s `exception_class!` (the version exception is 16 bytes
  larger: the two versions sit at 0x10 and 0x18).
- `ObjectSchemaValidationException` vectors grow by relocating elements
  with the string move constructor, so a byte relocation is the same, and
  `emplace_back(fmt, args...)` formats straight into the new slot after any
  reallocation.
- `apply_schema_changes` takes the transaction's logger by value (a
  `shared_ptr` copy of `DB::m_logger`) and logs through it unchecked: a DB
  opened without a logger crashes the oracle, so the probe always gives one.
  Manual mode re-reads the schema and compares it in Automatic mode with no
  table removals.
- `SchemaChange` vectors from `Schema::compare` point into both schemas: the
  probe keeps the `schema_from_group` result alive while the changes are used.
- Carried PR 139 Minor: `find_related_tables` keeps owning a table's
  forward links until the push into `out` succeeds.
- Probe `object_store_checks()`: table names (SSO, boundary, heap) and back,
  every schema exception's message, creation in each mode, the accessors,
  `is_empty` (hidden and plain tables), every verifier on a change list with
  every change kind and on accepted subsets, migrations in each mode (with
  and without rows, a migration function, same-version index changes), every
  `rename_property` outcome inside and outside a migration (since unit 127
  the "rename removed type" and "other object type" cases use targets
  without `Opt` and `R.o`, so they reach the removed-type and object-type
  guards instead of an earlier one), a top-level
  to embedded change with a shared and an orphan child (with and without
  backlink handling), and the debug log lines with timings stripped.
- Negative controls: 12 of 14 caught. The two misses are equivalent: the
  copy `make_property_optional` marks nullable is discarded (only its column
  key is used), and `table_name_for_object_type`'s insert-into-rhs branch is
  unreachable, because a string built from exactly `n` bytes has capacity
  `max(n, 15)`, so the right operand never has room the left one lacks.
  The `handle_backlinks` control needed the top-level-to-embedded case.

## Unit 127 — object-store/impl/transact_log_handler.cpp

- Every class in the file is in an anonymous namespace, and the
  `Transaction` templates it instantiates (`advance_read<O>`,
  `promote_to_write<O>`, `rollback_and_continue_as_read<O>`,
  `parse_history<O>`, `internal_advance_read<O>`) and
  `parse_transact_log<H>` are inlined into this object. They live in
  `transaction/observe.rs` as functions that take the observer's parse step
  as a closure over the `InputStream*`, plus an `InstructionHandler` trait
  for the parser. `TlParser` in `group.rs` gained an in-place `init` (its
  1024-byte `new[]` buffer is allocated first) and crate-visible readers.
  `parse_complete()` runs before the parser and its buffer are freed.
- `TransactLogParser::parse_one` reads the instruction codes 1-3 (table
  insert, erase, rename), 10-13, 20-22, 30-45. Dictionary instructions skip
  the key string (`skip_string`), and `SelectCollectionByPath` builds a
  `StablePath` that doubles its storage on each push.
- `StableIndex(ColKey, salt)` packs `m_is_column`, `m_is_collection` (set
  when the column's attributes have list, set or dictionary bits), the
  16-bit column index and the 32-bit salt. `operator<` compares the index
  when the left one is a column, the salt otherwise. `paths.insert` is
  `_Rb_tree::_M_insert_unique` with a 40-byte node.
- The KVO adapter's change info, its list builders and every
  `ObserverState`'s map point into themselves (single-bucket hashtables, an
  empty `std::set` header). They are built in place and never moved, and
  `vector<ListInfo>` relocation move-constructs each builder.
- Heap order in the `KVOAdapter` constructor: the `tables_needed` pushes,
  `realm.lock()`, every `ListInfo` push (a default builder temporary moved
  in), `tables.reserve` and `operator[]` per table, then per list an 8-byte
  path and the `collections` push. The realm reference is released before
  `tables_needed` is freed.
- `remove_object` moves the last collection into the erased slot and then
  `continue`s, so the moved element is not checked (upstream behaviour).
- `KVOAdapter::before` returns before `will_change` when the change info
  has no tables, and `after` reports a version change only if `before` ran
  and the version moved (`VersionID ==` compares the version only).
- `~KVOTransactLogObserver` calls `after()`, which also runs when the parse
  throws (`UnsupportedSchemaChange`); `KvoScope` mirrors that with a drop
  guard that runs only once the observer is fully built.
- `UnsupportedSchemaChange` (a 16-byte `std::logic_error`) gets its vtable,
  constructors and destructors here; its typeinfo stays weak in the
  unported units that catch it. `~ObjectChangeSet` (D1/D2) was first
  defined by this object, so `object_changeset.rs` now exports it.
- Carried PR 140 review items: size asserts on `ObjBuf`, `MemRef` and
  `OptCollectionType`, and the two `rename_property` probe cases now reach
  their own guards.
- Probe `transact_log_handler_checks()`: a printing `BindingContext` on a
  Realm refreshed after another Realm's writes (no observers, a set and a
  delete, every list change kind including moves, swaps, clears and no-ops,
  another object, the observed object deleted), begin with pending changes,
  cancel with and without observers (rollback swaps insert and remove and
  invalidates new objects), additive and removed columns, and the change
  info gathered directly with `parse` and both `advance` overloads
  (nested collection paths, removed objects with collections, a new table),
  a rename that throws, and advancing backwards.
- Negative controls: 14 of 14 caught (rollback kind swap, rollback
  invalidation, the collection swap on object removal, nested path
  insertion, dropping empty tables, the no-op list erase, the move-to-set
  shift test, the SetAll rule, the version-changed flag, `schema_changed` on
  a new table, the empty `did_change` on advance, `tables_needed` dedupe,
  the validator's rename refusal, cancel without observers).

## Unit 128 — object-store/shared_realm.cpp

- `Realm` is 0x2a8 bytes and its `RealmConfig` copy (0x148) sits at 0x20.
  The layout was read with an offsetof probe linked against the oracle
  libraries; the offsets are in `shared_realm.rs`. The Rust is split into
  `shared_realm.rs` (lifecycle, accessors), `schema.rs` (update_schema, the
  migration wrapper, schema change handler), `writes.rs` (synchronous and
  async writes, notify, refresh, convert, delete_files), `key_path.rs`
  (`KeyPathResolver` and the `PropId` tree) and `config.rs`.
- lld picks the FIRST archive member that defines a weak inline symbol the
  crate references. `shared_realm.o` was the first definer of
  `RealmConfig(RealmConfig&&)`, `RealmConfig(const RealmConfig&)` and the
  vtable of `_Sp_counted_ptr_inplace<Realm>`, so registering the unit
  re-extracted it and produced duplicate symbols. `config.rs` mirrors the
  copy and move constructors member by member and the control block's
  vtable, typeinfo and members. A typo in a mangled name (`RKS5_` for
  `RKS4_` in `ThreadSafeReference::resolve<shared_ptr<Realm>>`) did the
  same; `--why-extract` found all three.
- Every `global_asm!` in the crate assembles as one unit, so the
  `DW.ref.__gxx_personality_v0` labels in `shared_realm_catch.s` are local
  (`.Lsrc_dwref.*`) instead of the usual weak hidden comdat symbols.
- The async write queue is a `std::deque<AsyncWriteDesc>` (16-byte
  elements); `Dq` in `schema.rs` gained `size`, `at`, `pop_back`, `erase`
  (moves the shorter side, as libstdc++ `_M_erase` does) and `clear`.
  `run_writes` allows 20 commits without a full sync; exceptions from a
  write block cancel the transaction, go to the exception handler if one is
  set, and are otherwise rethrown after `end_current_write`.
- `Group::get_replication()` is `*get_repl()`: the virtual (slot 0x28 on
  `Transaction`) returns `Replication* const*`, so `convert` dereferences it
  before calling `get_history_type` (slot 0xf0). The probe's `convert` case
  crashed until that was fixed.
- `create_key_path_array` resolves each path into a `PropId` tree (0x40
  bytes per node). `*` adds persisted then computed properties after one
  `reserve`; a `LinkingObjects` property resolves to the opposite column of
  its origin link. Each expanded `KeyPath` starts with `reserve(4)`.
- Found by this unit's probe in the earlier `db.cpp` port:
  `AsyncCommitHelper::blocking_begin_write` checks
  `!InterprocessMutex::is_thread_confined` first, and that is `true`
  everywhere but Apple platforms. On Linux the worker thread always takes
  the write lock (it is started by the first write), so the 16-byte thread
  state shows in the heap log. The Rust had only the Apple path.
- Probe `shared_realm_checks()` keeps computed properties in the
  `ObjectSchema` constructor's third list: a `LinkingObjects` property in
  the persisted list reaches `REALM_COMPILER_HINT_UNREACHABLE` in
  `to_core_type` (undefined behaviour in both stacks). `compact()` logs a
  line with the pid, so it is called outside the heap log, and the
  temporary directory is replaced before an error message is printed.

## Unit 129 — object-store/impl/realm_coordinator.cpp

- Rust: `object_store/shared_realm/coordinator.rs` (statics, the path map,
  construction and destruction, `set_config`, the `get_realm` family,
  `open_db`, cache clearing, schema cache, `async_request_write_mutex`)
  and `coordinator/notify.rs` (`register_notifier`, `on_change`,
  `run_async_notifiers`, `package_notifiers`, `advance_to_ready`,
  `advance_to_latest`, `promote_to_write`, `commit_write`).
  `coordinator_rtti.s` holds the vtables and typeinfo of
  `RealmCoordinator`, `_Sp_counted_ptr_inplace<RealmCoordinator>` and the
  two `UniqueFunction` lambda wrappers.
- The unit has a static initializer (`_GLOBAL__sub_I_realm_coordinator.cpp`):
  `new` 0x28 bytes (the zeroed map mutex) then `new` 0x38 bytes (the
  `unordered_map<std::string, weak_ptr<RealmCoordinator>>`, single bucket
  pointing into itself). Those two allocations reach every file's heap
  history, so they must happen at the same point. The oracle runs it just
  before `driver.cpp`'s initializer; an `.init_array` entry in the crate
  (`rc_early_init`) finds `driver.cpp`'s slot with
  `group::find_local_function` and redirects it to a function that runs
  the coordinator's statics and then the original initializer. Verified
  with gdb that it runs from `call_init` in the same order.
- `trace_runner` reaches the coordinator through the C API (`realm_open` ->
  `Realm::get_shared_realm` -> `get_realm`), so every trace exercises it.
- The map is keyed by `std::string` with `_Hash_bytes(seed 0xc70f6907)`
  and cached hashes (node 0x40: next, key 8, weak_ptr 0x28, hash 0x38).
- Never `drop()` a local that points into itself (an SSO `std::string` in
  a `DBOptions` or `RealmConfig`, a single-bucket hashtable): the move
  leaves a pointer to the old stack slot and the destructor frees it. The
  first diff-test run crashed in `~DBOptions` for this reason; locals are
  destroyed in place.
- `run_async_notifiers` builds a `vector<TransactionChangeInfo>` with
  `reserve` and fills it in place only: each element points into itself,
  so it is never relocated.
- Every `global_asm!` assembles as one unit, so a `.weak` directive for a
  symbol another file now defines makes that definition fail ("changed
  binding to STB_GLOBAL"). The `.weak` lines for
  `UniqueFunction<void()>::Impl`'s typeinfo were removed from `writes.rs`,
  `schema.rs` and `weak_realm_notifier.rs`.
- `cxx.rs` gained `try_catch_with!` for catch frames with more than one
  typed handler (`open_db` catches `FileFormatUpgradeRequired` and
  `UnsupportedFileFormatVersion`, then `std::system_error`).
- `realm_coordinator.o` was the first definer of `~RealmConfig` and
  `RealmConfig::operator=(const RealmConfig&)`, so both are mirrored in
  `config.rs`.
- Probe `realm_coordinator_checks()`: every `set_config` argument and
  mismatch error, coordinator lookup, schema cache, freeze, frozen and
  unbound realms, `begin_read`, `compact` while busy, notifiers through
  `on_change`, compaction on launch, soft reset, `clear_all_caches`.
  `get_realm()` without a scheduler uses `Scheduler::make_default()`,
  which terminates on Linux (no event loop), so the probe passes one.
  `compact()` logs "DB compacted ... in N us" at info level; the timing
  changes the message length, so the probe raises the default logger to
  warn for that case.
- Negative controls: 11 of 12 caught. The probe needed a second Realm
  writing (so `notify()` reaches `advance_to_ready` instead of
  `process_available_async`), a notifier that dies after a commit set the
  skip version, and an `advance_schema_cache` call with `previous` above
  the cached maximum (the `REALM_ASSERT` is compiled out) before the
  minimum version became observable. The one equivalent: dropping the
  `has_run` test from `package_notifiers`' filter, because every
  notifier's `prepare_to_deliver` already refuses before its first run.

## Unit 130 — object-store/results.cpp

- `Results` is 0x2d0 bytes: realm 0, object_schema 0x10, query 0x18, table 0xa0,
  table_view 0xb0, ordering 0x230, collection 0x270, list_indices 0x280, notifier
  handle 0x2a0, mode 0x2b0, update_policy 0x2b4, last_content_version 0x2b8,
  table_iterator 0x2c0, mutex 0x2c8. It points into itself (the query and the
  table view hold pointers to each other), like `Query` and `TableView`, so every
  temporary `Results` is built in place (`ResultsBuf`/`ResultsAt`) and never moved
  or `drop()`ped by value.
- The Rust is split four ways under `object_store/results/`: construction, copy,
  move and the lock (`core_impl.rs`); validation, size and element access
  including the ~70 `get`/`first`/`last`/`try_get`/`index_of` template instances
  (`access.rs`); derived Results, keypath parsing, clear, snapshot, freeze and
  notifications (`ops.rs`); aggregates plus the `Sp_counted_ptr_inplace` vtables
  for both notifier kinds (`aggregate.rs`, RTTI in `results_rtti.s`).
- Argument order follows the C++ exactly where it decides allocation order:
  `sort`, `limit` and `apply_ordering` take the lock before copying the
  ordering; `distinct` and `filter_by_method` copy and append first, then lock.
  `parse_keypath` copies the object schema's name into a `std::string` for every
  error check that formats it, before the test.
- An initializer-list temporary lives to the end of the full expression.
  `distinct(DistinctDescriptor({{ColKey()}}))` frees its inner
  `vector<ExtendedColumnKey>` only after `distinct()` returns; the first port
  freed it before the call, and the dictionary block of the existing probe
  caught the 48-byte free out of place.
- With results.o gone the hybrid still extracted it: it was the last member of
  `librealm-object-store.a` that defined `std::vector<ExtendedColumnKey>::~vector`,
  `vector<vector<ExtendedColumnKey>>::~vector` and `_Bvector_base<bool>::_M_deallocate`,
  which the crate and the parser call by name. `--why-extract` blamed
  `Results::is_valid` (wrong again). What found it: `--trace-symbol` for every
  global results.o defines that the crate does not, then keep the ones whose only
  definition comes from results.o. The three are now exported from
  `sort_descriptor.rs`.
- A typo'd mangled name (`_ZNK5realm13TableRefptEv`: length 13 for an 8-letter
  name) linked fine against the oracle archive because results.o was always
  extracted anyway; it surfaced only once results.o was removed. Call crate
  functions directly instead of re-declaring their symbols.
- Probe `results_checks()`: unbacked Results, table/query/view/collection modes,
  out-of-bounds and type-mismatch errors, every keypath error (missing property,
  link to list, backlinks, object as last element, trailing dot, primitives with
  two keypaths or a non-`self` keypath), sort/distinct/limit/filter chains,
  `filter_by_method`, `apply_ordering`, aggregates on int/double/date/string and
  on empty results, primitive and dictionary collections, snapshot of every mode,
  freeze (including notifications on a frozen Results), clear on link lists,
  queries and tables, copy/move/assign, deleted parents and invalidated or closed
  realms. Two upstream crashes kept out of the probe: sorting an unbacked
  `Results` and `get_dictionary_element` on a list both dereference null.
- Negative controls: 12 of 12 caught (LnkLst clear path, filter-with-limit
  check, snapshot mode switch, table clear, the initializer-list free order,
  the primitive one-keypath check, `is_in_table_order`, the index_of type
  check, the dictionary-element bounds check, the null-key mapping in
  index_of, average routed to sum, and the aggregate's operation name).
- Review fixes (PR 144): `PropertyType::Data` is 3 (4 is Date), so keypath
  sort/distinct had rejected date properties; `import_copy_of(Query&)` returns a
  `unique_ptr<Query>` and Query has no virtual destructor (delete with `~Query`
  plus a sized delete, never through a vtable); the key `PathElement` from
  `get_path_element` is destroyed where it was built (SSO). Constructor guards
  now stay armed through `init_tail()` (it allocates the mutex for a frozen
  realm). The probe gained date sort/distinct, freezing an unevaluated query
  Results, and nested lists/dictionaries reached through a Mixed list and a
  Mixed dictionary with short and long keys; the first two fail on the
  pre-review code. Not changed: copy-assigning a Results keeps the
  destination's table view table, because upstream's
  `TableView::operator=(const TableView&)` never assigns `m_table`.

## Unit 131 — parser/keypath_mapping.cpp

- First parser unit. `KeyPathMapping` is two GCC 13 `unordered_map`s back to
  back: `m_mapping` at 0 (key `pair<TableKey, string>`, custom
  `TableAndColHash`, node 0x58 with the hash cached at 0x50) and
  `m_table_mappings` at 0x38 (`unordered_map<string, string>`, node 0x50, hash
  at 0x48). Both reuse `object_store/hashtable.rs`; `erase_at` is now
  `pub(crate)` for the erase paths.
- The small-size threshold differs between the two maps. A custom hasher counts
  as "fast", so `m_mapping` has threshold 0 (an empty map is never hashed).
  `std::hash<string>` is not fast, so `m_table_mappings` scans linearly up to 20
  elements (`cmpq $0x14` in the `find` comdat). Neither path allocates, so only
  `insert` mirrors the scan; lookups always use the bucket.
- Both `insert`s take a braced `value_type` temporary, so the node is built
  before the key is looked up: `add_mapping` copies `name` into the inner pair,
  copies that again into the outer pair, copies `alias`, then allocates the
  node, copies the (const) key and moves the value. A duplicate frees the node's
  value, key and node, then the temporaries. `add_table_mapping` is the same
  with one pair level less.
- `get_mapping`'s temporary key dies at the end of the `find` statement, before
  the value is copied into the returned optional. The first port freed it after
  the copy; the probe's `lookups` and `translate` blocks caught the out-of-order
  free.
- `translate_table_name` with no substitution builds `"class_" + name` (name
  truncated to 57 bytes; the `REALM_ASSERT` is not in this build) as a
  `std::string` temporary and move-assigns it, so the alias's former heap
  buffer is freed with the temporary.
- `throw MappingError(util::format(...))` allocates the exception first, then
  builds the Printables (`translate` calls `table->get_class_name()` there),
  then the message. MappingError's vtable, typeinfo and name are weak comdat
  data in the oracle and are emitted the same way from `global_asm`.
- First hybrid run crashed `free(): invalid pointer` in `translate(LinkChain)`:
  `drop(guard)` moves a guard holding an SSO string. String guards here are
  destroyed in place with `destroy()`, never `drop()`.
- Probe `keypath_mapping_checks()`: empty-map lookups, short and long
  aliases (including long names on an empty map, which must not allocate), duplicates, other tables, growth past rehash (43 and 34 entries),
  erase, translate through ConstTableRef and LinkChain, chains, the 51-hop limit
  and the substitution-loop errors for both maps, class-name fallback (empty,
  null `string_view`, 70-byte names), real queries through the driver with
  property and `@links` class aliases, and a stale table ref.
- Negative controls: 10 of 10 caught (loop limit off by one, alias==real check, temp free order, class-name truncation, has_mapping empty shortcut, remove result, class prefix, value copy instead of move, get_mapping key lifetime, move-assign vs copy).

## Unit 132 — parser/generated/query_flex.cpp

- The flex scanner is generated code: 1.4k lines of DFA tables plus the flex
  skeleton. `migration/tools/gen_flex_tables.py` reads the oracle's
  `query_flex.cpp` and `query_bison.hpp` and writes `parser/flex_tables.rs`
  (yy_accept/ec/meta/base/def/nxt/chk, rule line numbers, a per-rule action
  table and bison's `yytranslate_` table). Regenerate it if the grammar changes;
  never edit it by hand.
- `yylex` returns `yy::parser::symbol_type` by sret: 64 bytes, align 16, kind
  (`yytranslate_(token)`) at 0, a 32-byte value buffer at 0x10 and the
  `yytypeid_` pointer at 0x30. Tokens without a value zero the buffer and leave
  the typeid null; every valued token holds a `std::string` and points the typeid
  at `typeid(std::string)`.
- `typeid(std::string)` and its name were defined only by query_flex.o in the
  oracle link, so they are weak comdat data in `global_asm` now.
- The invalid-character rule builds `std::string(yytext)`, inserts
  `"invalid character: "` at 0, moves it into a second string and constructs a
  `syntax_error` (runtime_error) from it. The first port called libstdc++'s
  out-of-line `string::insert(size_t, const char*)`; in the unwind probe's link
  that instantiation resolved from query_flex.o and pulled the whole C++ object
  back in (duplicate definitions). The insert is now `serializer::s_prepend`.
- flex allocates with `malloc`/`realloc`, which the probe's alloc log does not
  see. The first control run missed buffer-stack growth, read-chunk size and
  buffer growth. The probe now mirrors `yy_buffer_state` and the head of
  `yyguts_t` and prints stack top/max, buf_size and n_chars at fixed points.
- Probe trap: `yy_scan_string` replaces the current buffer, so pushing the
  buffer it returns puts it on the stack twice; the oracle double-freed under
  gdb. Pushed buffers come from `yy_create_buffer(fmemopen(...))`.
- `yy_scan_buffer` never sets `yy_bs_lineno`/`yy_bs_column`; printing them reads
  uninitialised heap.
- Probe `query_flex_checks()`: every keyword and operator, numbers, dates,
  uuid/oid, B64, escaped strings and identifiers, UTF-8, long values, embedded
  NULs through `yy_scan_buffer`, invalid characters (including one past the
  printable range), switching and flushing buffers, FILE input past 16 KiB with
  a 20 KB string token (buffer doubling), `yyrestart`, an interactive buffer
  (line-at-a-time `getc`), 11 pushed buffers, flex debug output to stderr, and
  queries through `Table::query` for `scan_begin`.
- Negative controls: 10 of 13 caught (stack grow size, read chunk, buffer growth
  factor, scan_bytes size, skip rule, prefix text, debug message, meta-state
  test, initial buffer size, interactive newline). 3 equivalent: destroying a
  moved-from SSO string, `yytranslate_` for tokens past the table (none exist),
  and `yy_at_bol` (no rule is anchored with `^`).
- Also fixed a flaky probe case from unit 128: "compact on launch" created,
  closed and tore down the coordinator inside the alloc log, and the helper
  threads' frees raced the main thread's (swapped `-29 -64`, about one run in
  three today). The setup and the final release now happen outside the log.

## Unit 133 — parser/generated/query_bison.cpp

- Bison 3.8.2 `lalr1.cc` with variant values, `parse.trace` and verbose errors.
  `migration/tools/gen_bison_tables.py` writes `parser/bison_tables.rs`: the LALR
  tables under their C++ names, `yytname_` as C strings, the table limits and a
  per-kind value type (`KIND_VT`) read from the `stack_symbol_type` move
  constructor's switch. Regenerate it with the grammar; never edit it by hand.
- Layouts (GCC 13, x86-64): `yy::parser` is 0x40 bytes (vptr, `yydebug_` at 8,
  `yycdebug_` at 0x10, the `std::vector` stack at 0x18, `drv` at 0x30, `scanner`
  at 0x38). A stack symbol is 0x40, align 16: state byte at 0, the variant's
  32-byte buffer at 0x10, `yytypeid_` at 0x30. The constructor builds the stack
  as `vector(200)` (one 12800-byte allocation); `push` is
  `push_back(T())` + `move`, and growth doubles with the new element first.
- `yytypeid_` is only read under `YY_ASSERT`, compiled out here; the port writes
  `typeid(std::string)` for strings and distinct dummies for the rest so null
  versus non-null still matches.
- `operator()` and every debug hook go through the vtable (`parse`, `error`,
  `yysyntax_error_`, `yy_reduce_print_`, `yy_stack_print_` are virtual).
- The node constructors are inline in driver.hpp and run inside
  `ParserNodeStore::create<T>`: `operator new` first, then the arguments a
  constructor takes by value (`std::string` copies), then the members, then
  `m_store.push_back`. `PathNode(const std::string&)` builds its temporary
  `PathElement` after the allocation and destroys it after the constructor.
  `PathNode` and `PostOpNode` have no key function, so their vtables, typeinfo and
  destructors were emitted only by query_bison.o; they are weak comdat here too,
  like `syntax_error`'s and the parser's own.
- The two `catch (const syntax_error&)` blocks in `parse()` (around `yylex` and
  around the actions) use `cxx::try_catch_with!`, so `error(yyexc)` runs while
  the exception is alive; the outer `catch (...)` cleanup is a drop guard.
- Two bugs the probe found that diff-test could not: (1) moving a Rust value that
  holds an SSO `std::string` (a `PathElement` temporary returned by value, and
  `drop(x)` on a lookahead) leaves the string pointing at the old stack slot, and
  disposing it frees a stack address. Every such holder is now filled in place
  and dies at scope end. (2) `yypush_(m, stack_symbol_type&&)` prints a stack
  symbol, whose kind comes from `yystos_[state]`, not a lookahead kind.
- `yytnamerr_` on a quoted name with no closing quote reads past the string in
  the oracle too (it appends the NUL and keeps going); the probe does not call
  it that way.
- Probe `query_bison_checks()`: about 180 queries through `query_parser::parse`
  with the whole parse tree and the node store printed (logic, string ops, `[c]`,
  arithmetic, lists with ANY/ALL/NONE, every constant kind, obj()/binary(), path
  indexes/keys/arguments/`[*]`, `@size`/`@type`, `@links` chains and the
  "An ID must follow @links" error, keywords used as identifiers, aggregates,
  SUBQUERY, every geo shape, SORT/DISTINCT/LIMIT, 25 syntax errors, 300-deep
  nesting for stack growth), the debug trace of a parser object of our own with
  pointers masked, the private helpers (`yytnamerr_`, `expected_tokens`,
  `yysyntax_error_`, goto/pact/table helpers, `error(syntax_error)`) reached by
  explicit-instantiation access, and queries through `Table::query`.
- Negative controls: 15 of 16 caught (stack growth factor, initial stack size,
  the 3-argument error format, the backlink counter, `[c]` on `==`, the
  `obj()` table substring, sort direction, the double printer, `[LAST]`, the
  `ANY/ALL/NONE` property comparison, the reduce-print rule number, node-store
  growth, the `GeoWithinNode` argument, path and descriptor vector growth). One
  is equivalent: dropping `x != YYerror` in `expected_tokens`, since the grammar
  has no `error` rules and `yycheck_` never names the error token.

## Unit 134 — parser/driver.cpp

- The largest unit by far (855k of `.text`), and about 80% of it is
  `query_expression.hpp` template instantiations (`Compare<Cond>` for 16
  conditions, `Columns<T>`, `CollectionColumnAggregate`, `SubColumns`,
  `ColumnsCollection`, `Value<T>`, operators, `BacklinkCount`, `SubQueryCount`,
  geo). Those are in `src/parser/qe/*.rs` with the exports generated by
  `migration/tools/gen_driver_exports.py`. They were ported while driver.o was
  still linked (Rust's strong definitions win over its weak comdats), one
  generator at a time, each step at 30/30 diff-test plus unwind agreement. Then
  driver's own code went in (node visitors, `ParserDriver`, `LinkChain`,
  `Table::query`), and only then was driver.o dropped.
- **lld extraction after the drop.** Once driver.o was gone, lld pulled ported
  members (query.o, query_expression.o, exceptions.o, query_bison.o) back in for
  symbols that only driver.o used to supply: header-inline weak symbols such as
  `std::string::_M_assign` and `~basic_string`,
  `Expression::collect_dependencies`, `throw_bad_variant_access`, the
  `NoArguments` and `FalseExpression` vtables, and the `KeyPathMapping` D1/D2.
  The only fix is to define each one in Rust (`parser/driver/linkage.rs`). The
  list came from a loop: link, read the duplicate-symbol errors, add the
  definitions, link again. `--why-extract` names the wrong symbol here as well.
- **Default statics and init order.** `ParserDriver::s_default_args` (a
  `NoArguments`) and `s_default_mapping` (a `KeyPathMapping`, 0x70 bytes) must
  be exported data symbols, because the probe's default `ParserDriver()`
  references them directly. In the oracle, realm_coordinator.cpp's initializer
  runs before driver.cpp's. `rc_early_init` now runs the coordinator statics
  and then `parser::driver::init_statics()`, which constructs both statics and
  registers their destructors with `__cxa_atexit`, as the C++ does. That
  replaced unit 129's `.init_array` slot redirection.
- `Columns<Mixed>` has its secondary (`ObjPropertyBase`) vptr at primary+0xb0,
  not +0xa8 like every other `Columns<T>`, because its `has_path` override adds
  a primary slot (`Col::SECONDARY_VPTR`). With the wrong value, the probe
  crashed in a typeinfo walk.
- **Allocation order: `make_unique` versus clone.** `std::make_unique<T>(args)`
  allocates first and then constructs in place. `T(args).clone()` builds a
  stack temporary, then allocates and copy-constructs. The probe found six
  places where the order was wrong: the `Columns<T>` factories (make_unique, so
  construct in place, including the secondary vptr and `m_list_refs`), unary
  operators (clone of the operand), the `LinkCount` temporary, the `SubColumns`
  temporary (unique_ptr assignment deletes the old pointee before the
  temporaries die), `GeospatialNode`'s `m_points({{p}})` (inner vector first,
  then outer storage, then the copy, then the temporary is freed), and
  `LinkChain::link(std::string)`, whose by-value argument is a copy.
- **Out-of-line `print_value<std::string>`.** The string-operator branch of
  `Compare<Cond>::description` (BeginsWith, EndsWith, Contains, Like and their
  `Ins` forms) calls the out-of-line instantiation, which destroys its
  `std::stringstream` through libstdc++'s `~basic_stringstream`, an unsized
  free. Elsewhere, inlined copies free the buffer with a sized delete, which is
  what `release_stringstream_buf` mirrors. The probe saw `-0` against `-513`
  for `bin BEGINSWITH 'he'`.
- Probe `driver_checks()`: about 180 queries on a table with every column
  kind, links, lists and dictionaries. They cover constants decoded against
  each type (timestamps in all three syntaxes, base64, oid/uuid, numeric limits
  and overflow, typed links), string operators with `[c]`, `@size`/`@type`/
  `@count`/`@keys`/`@values`, list indexes, ANY/ALL/NONE, aggregates,
  backlinks, SUBQUERY, SORT/DISTINCT/LIMIT, and about 30 visitor error texts.
  On top of those: every `Table::query` overload (Mixed args, list args, mapping
  with and without args), `NoArguments` through `Table::query` and through
  every virtual accessor, `query_parser::parse` alone, and `FALSEPREDICATE`.
  `obj('class_U', 3)` on a table with no primary key segfaults the oracle in
  `find_primary_key`, so the probe leaves it out.
- Negative controls: 4 of 4 caught (the `NoArgsError` text, `FalseExpression`'s
  description, the BETWEEN list-size message, and the sized-free regression
  in `print_value<std::string>`).

## Unit 135 — object-store/c_api/util.cpp

- First C API unit. **Link order:** `harness/CMakeLists.txt` linked
  `RealmFFIStatic` before the Rust staticlib, even though its comment says Rust
  links first. A `realm_*` symbol that trace_runner references directly
  therefore always pulled the C++ member, and Rust's definition collided with
  it. Satish approved moving `target_link_libraries(... RealmFFIStatic)` after
  the hybrid block. It is the only harness change. The oracle's link line is
  unchanged.
- The unwind probe now links `librealm-ffi-static.a` on both stacks, after the
  Rust lib inside the hybrid's `--start-group`, so the probe can call the C API.
- `util.cpp` only dispatches through the `WrapC` vtable:
  `[D1, D0, clone, is_frozen, equals, get_thread_safe_reference]`. The release
  build compiles `cast_ptr`'s cookie `REALM_ASSERT` out, so the Rust omits it.
  `realm_release` tail-calls the deleting destructor.
- `wrap_err` (`c_api::wrap_err`) uses `shared_realm_catch.s`'s
  `realm_rs_catch_all_with`. The handler runs inside the catch, so
  `std::current_exception()` sees the exception. `set_last_exception` takes
  its `exception_ptr` by value, which the ABI passes as a pointer to a
  caller-owned temporary; the caller then releases that temporary.
- Probe `c_api_util_checks()`: clone of a clonable schema and of a
  non-clonable config (whose "Not clonable" lands in the last error),
  `is_frozen`, `equals` (same pointer, nulls, equal and unequal schedulers),
  a thread-safe reference of a config (a LogicError), and release and free.
  `realm_scheduler_make_default()` terminates in the probe's configuration
  (no default factory registered, no `REALM_USE_UV`), so the probe builds its
  own schedulers.
- Negative controls: 3 of 3 caught (the `is_frozen` slot, dropping
  `set_last_exception`, and `equals` on two null pointers).

## Unit 136 — object-store/c_api/scheduler.cpp

- `scheduler.o` was the only definer of the header-inline `realm_scheduler`
  wrapper (`c_api/types.hpp`): its vtable `[D1, D0, clone, WrapC::is_frozen,
  equals, WrapC::get_thread_safe_reference]`, its `__vmi_class_type_info`
  (bases `WrapC` at 0 and `shared_ptr<Scheduler>` at 0x10) and the
  `shared_ptr` / `__shared_ptr` / `__shared_ptr_access<Scheduler>` typeinfo
  chain. All of it is generated into `c_api/scheduler_rtti.s` by
  `gen_rtti.py`. The `WrapC` members and typeinfo stay `.weak` references:
  every other C API object defines them too.
- `CAPIScheduler` is 0x78 bytes (vptr, userdata, free, notify, is_on_thread,
  is_same_as, can_invoke, then the `InvocationQueue` at 0x38) inside a 0x88
  `make_shared` block. Its destructor calls `m_free(m_userdata)` first, then
  destroys pending queued callables, then `~Scheduler()`. The anonymous
  vtables and typeinfo are local, named with a leading `*` (type_info equality
  by address); the control block reuses unit 106's `realm_rs_sched_nop` and
  `realm_rs_sched_sp_get_deleter`.
- `realm_scheduler_new` allocates the block before the wrapper. If the wrapper
  allocation throws, the shared pointer is released, which runs `m_free`.
  `realm_scheduler_make_default` allocates the wrapper first, then calls
  `Scheduler::make_default()`, and frees the wrapper if that throws.
- `realm_scheduler::equals` devirtualises `is_same_as` for a `CAPIScheduler`
  in the oracle; calling the virtual is equivalent.
- Probe `c_api_scheduler_checks()` reaches the `shared_ptr<Scheduler>` at
  wrapper+0x10 to call `invoke`, `is_on_thread`, `can_invoke` and
  `is_same_as` directly. It covers queued work and `perform_work`, invoke with
  no notify callback, pending callables destroyed with the scheduler, the
  free callback on the last release, and `make_default` through a registered
  `make_dummy` factory (restored to `make_platform_default` afterwards).
- Negative controls: 5 of 5 caught (`can_invoke` default, `m_free` order,
  dropping `m_is_same_as` from the callback comparison, a double reference in
  `clone`, and leaking pending callables).
- Also narrows unit 135's note: `realm_scheduler_make_default()` terminates
  only without a registered factory or `REALM_USE_UV`.

## Unit 137 — object-store/c_api/logging.cpp

- **Logger vtable re-extraction:** after `logging.cpp` was registered, lld
  pulled `logging.o` back in for `vtable for realm::util::Logger`. `logger.rs`
  references it, and the ffi archive now comes right after the Rust lib, so
  `logging.o` was the first archive member to define it. `c_api/logging_rtti.s`
  now defines `util::Logger`'s vtable, typeinfo and typeinfo name, copied by
  `gen_rtti.py`. The vtable is `[0, TI, 0, 0, __cxa_pure_virtual]`: the
  abstract class's destructor slots are null in the oracle too.
- `CLogger` is 0x38 bytes: the 0x20-byte `Logger` base (`logger_base_ctor` /
  `logger_base_dtor` from unit 58), then the `UserdataPtr`
  (`unique_ptr<void, free_func>`: deleter at 0x20, pointer at 0x28), then the
  callback at 0x30. It sits in a 0x48 `make_shared` block. The deleter runs
  only when both the pointer and the deleter are non-null. Its vtable is
  `[0, TI, D1, D0, do_log]`, local, as in the oracle.
- `realm_set_log_callback(nullptr, ud, free)` builds no `UserdataPtr`, so it
  never frees `ud`.
- The `noexcept` entry points wrap their bodies in `cxx::noexcept`. An unknown
  category name (`map::at` throwing `out_of_range`) therefore terminates
  exactly as in the oracle; the probe checks this with `report_terminate_full`.
- `realm_get_log_level_category` reads `m_level_thresholds[cat.m_index]` of
  the default logger directly (the header-inline `get_level_threshold`).
- Probe `c_api_logging_checks()`: messages through the C callback (category
  name, level, formatted text), level and category setters and getters, the
  free callback on replacement, a held logger outliving its replacement, a
  null userdata, the noexcept terminations, and `realm_get_category_names`.
  Every threshold it touches is restored afterwards.
- Negative controls: 4 of 4 caught. The null-userdata deleter mutant was missed
  at first; the probe gained the null-userdata case to catch it.

## Unit 138 — object-store/c_api/set.cpp

- `c_api/conversion.rs` holds the header-inline helpers the collection units
  share: `from_capi(realm_value_t)`, `to_capi(Mixed)`, `schema_for_table`,
  `report_type_mismatch` and both `check_value_assignable` overloads. The
  oracle emits `schema_for_table` and `report_type_mismatch` as weak
  out-of-line copies in dictionary, list, object, schema and set. They stay
  crate-private: an exported definition would be fine, but a strong
  reference would pull one of those objects into the link.
- `from_capi` returns `Mixed()` for null string or binary data, the null
  float (`0x7fc000aa`) and double (`0x7ff80000000000aa`) bit patterns, a null
  `Decimal128`, and a link with table key `0x7fffffff` or object key -1. An
  unknown type terminates at conversion.hpp:152. `RealmValue`'s payload is
  `MaybeUninit` and `from_capi` reads only the bytes of the active member,
  because C callers initialize nothing else. `to_capi` terminates for
  `type_Link` (line 205) and `type_Mixed` (line 227). Any other type without
  a case (such as `Set`) leaves `type` unset in the oracle.
- `check_value_assignable(Collection&, Mixed)` copies the realm `shared_ptr`
  first, then `get_parent_table_key`, `read_group().get_table(key)` and
  `get_parent_column_key`. On the error paths `schema_for_table` runs first,
  then the exception is allocated, and only then are the column name read
  and the message formatted.
- `realm_set` is `WrapC` + `Set`: 0x60 bytes, with the `Set` vptr at 0x10
  pointing to the secondary address point (`vtable for realm_set` + 0x50).
  object.o also emits that vtable and the `realm_set::thread_safe_reference`
  typeinfo, so they are weak references, read through a data word so that a
  missing definition reads as null. `new realm_set_t{std::move(set)}`
  allocates first, then moves into the by-value argument, then into the base,
  then destroys the argument.
- `catch (A) ... catch (B)` on one `try` becomes two nested
  `try_catch_type!` helpers. This is safe because NotNullable and
  PropertyTypeMismatch are unrelated, and so are NoSuchTable and KeyNotFound.
- Probe `c_api_set_checks()` exercises sets of every element type: insert,
  find and erase with assignable and non-assignable values (allocation
  counts and order are hashed), get through `to_capi`, size, clear and
  remove_all, thread-safe references (round trip, mismatch, null),
  resolve_in a frozen realm, a deleted parent, and both terminations. It
  includes `c_api/types.hpp` to build `realm_t` and `realm_set_t`
  directly.
- Negative controls: 6 of 6 caught (nullable bit, null-float pattern, typed-link
  check, find's not-found index, resolve_in's catch, timestamp nanoseconds).
  The resolve_in catch mutant was missed at first. An object missing from the
  frozen version, or a table key that lands on another table, only makes
  `freeze` return an invalid `Set`. The probe now resolves into a frozen
  *empty* file, where `Group::get_table` throws `NoSuchTable`.

## Unit 139 — object-store/c_api/error.cpp

- `ErrorStorage` is 0x70 bytes. It holds `Optional<realm_error_t>` (32 bytes,
  with the engaged flag at 0x20), `m_message_buf` at 0x28, `m_path_buf` at
  0x48 and `m_user_code_error` at 0x68. The optional is trivially copyable, so
  every copy and move copies all 0x28 bytes, engaged or not.
- The copy and move constructors leave `m_path_buf` empty, and copy-assign
  does not touch it. `m_err->path` is still copied, so a copy's (or a
  `realm_async_error`'s) `path` points into the *source's* buffer. The probe
  checks this aliasing. A self move-assign empties the message, as libstdc++
  does (it skips the copy, then clears the source).
- The default constructor, which only builds the thread-local, never writes
  `m_user_code_error`; thread-local storage starts zeroed. The thread-local
  is a std `thread_local!` with a const initializer and a constructed flag,
  standing in for the C++ guard variable. The first access builds the two
  empty strings, and thread exit destroys them.
- `assign` rethrows the `exception_ptr` into one hand-written catch frame,
  `realm_rs_capi_error_classify`. Its single call site chains eight action
  records in C++ clause order: `realm::Exception`, `invalid_argument`,
  `out_of_range`, `logic_error`, `runtime_error`, `bad_alloc`, `exception`,
  `...` (the last is the null type-table entry). The landing pad stores the
  adjusted object pointer, ends the catch and returns the selector. The
  handler bodies then run in Rust. The object is still alive because the
  caller's `exception_ptr` owns it; ending the catch only drops the dependent
  exception. The bodies run inside `cxx::noexcept`, so an exception leaving
  them terminates, as it would leave the `noexcept` C++ function.
- `populate_error` sets the code and categories, then copies `what()` inside
  a `catch (bad_alloc)` (`try_catch_type!`). On OOM the code becomes 1003,
  `message` points to a static string, and the buffer is left as it was.
  `catch (...)` sets error 2000000 and "Unknown error" but leaves categories
  at 0. For a `realm::Exception`, `CallbackFailed::user_code_error` and
  `FileAccessError::get_path()` both sit at +0x10. The path is copied only
  when the code's categories include `file_access` (0x10).
- `realm_async_error` (0x80 bytes: `WrapC`, then the storage at 0x10) had its
  only vtable, typeinfo and name in error.o. `error_rtti.s` was generated by
  `gen_rtti.py`, and D0/D1/D2, clone and equals are in Rust. As in the other
  C API units, the `WrapC` members and typeinfo stay `.weak`.
  `realm_wrap_exceptions` has C++ linkage (`_Z21realm_wrap_exceptionsPFvvE`).
- Probe `c_api_error_checks()` throws each clause's type and some neighbours
  through `realm_wrap_exceptions`: realm LogicError and InvalidArgument, std
  invalid_argument, out_of_range, logic_error, runtime_error, range_error,
  bad_alloc, bad_cast, an `std::exception` subclass, `int`, CallbackFailed,
  and FileAccessError with two codes. It also covers message-buffer reuse
  (allocations hashed), the user-code-error slot, async errors (new, get,
  clone, equals across code, message and path, release), every
  `ErrorStorage` constructor, assignment, comparison and self-assignment,
  `set_last_exception`, and a second thread's slot. Watch out: printf
  arguments are evaluated right to left, so take every getter result in its
  own statement before printing it.
- Also carried: `c_api_logging_checks()` prints every category name (promised
  on PR151).
- Negative controls: 6 of 6 caught (code for `invalid_argument`, categories
  written by `catch (...)`, `path` not reset by emplace, equality ignoring
  the message bytes, move constructor not disengaging the source,
  `get_and_clear_user_code_error` not clearing). Equality was missed at
  first because every unequal message pair in the probe had different
  lengths. The probe now compares two messages of the same length.

## Unit 140 — object-store/c_api/config.cpp

- `realm_config` is 0x188 bytes: `WrapC` (vptr, cookie), the `RealmConfig`
  (0x148) at 0x10, then `std::map<void*, realm_free_userdata_func_t>` at
  0x158 (header node 0x160, count 0x180). `realm_config_new` zero-fills all
  0x188 bytes, then sets `backup_at_file_format_change` and
  `automatic_change_notifications` to 1, `schema_version` and
  `max_number_of_active_versions` to -1, the two string SSO pointers, the
  vptr and the map header's left/right links.
- **Link surprise: first archive member.** config.o is the first member of
  librealm-ffi-static.a, so it was the first definer of 263 header-inline
  members the crate references (`LnkLst`/`LnkSet`, `Set<ObjKey>`,
  `BPlusTree<ObjKey>`, `File::Streambuf`, `TransactLogBufferStream`,
  collection bases, `Array::~Array`, ...). Any strong undefined reference
  re-extracted config.o and every Rust `realm_config_*` became a duplicate.
  Fix: `config_weak.s` makes all 263 weak references (the crate is one
  codegen unit, so one `.weak` list covers every use). A weak undefined
  reference never extracts a member; they bind to the identical copies in
  dictionary.o, list.o, object.o, which trace_runner links anyway. Checked
  that none stays undefined in trace_runner. `Array::~Array` (D0/D1/D2 and
  the `_ZThn56_` thunks) is now defined in `c_api/config.rs`. The list was
  made as: crate undefined symbols, minus crate definitions, intersected with
  config.o's global and weak definitions. Expect the same at the next
  first-member unit. `lld --why-extract` writes nothing when the link fails;
  add `--allow-multiple-definition` to see why a member was extracted.
- The three lambdas capture `{func, userdata}`, so `std::function` stores
  them in place. Their managers return local typeinfo (names start with `*`),
  `&src`, a 16-byte copy, and nothing to destroy. Setting a function is
  `function(lambda).swap(f)`, then the temporary is destroyed through the old
  manager. Setting null calls `manager(f, f, 3)`, then clears manager and
  invoker. `free_functions.emplace` keeps the first callback for a userdata
  (lower_bound, then `_M_emplace_hint_unique` only when absent).
- The migration and init invokers move their `shared_ptr` arguments into
  locals, build stack `realm_t` copies and a non-owning `realm_schema`, and
  throw `CallbackFailed`. The exception storage is allocated *before*
  `get_and_clear_user_code_error()` is evaluated. should_compact reads the
  user code error after the callback and throws only when it is non-null,
  whatever the callback returned. `CallbackFailed` (0x18: RuntimeError, then
  `user_code_error`) had its vtable and typeinfo only in config.o.
- `to_capi(SchemaSubsetMode)` tests AllClasses, AllProperties, Complete,
  Strict in that order on the two flag bits. `from_capi` writes only those
  bits; the oracle leaves the padding bits as whatever was in a register.
  `SchemaSubsetMode::Complete` is `inline constexpr {true, true}`, so it is a
  literal 3 rather than a reference to the gnu_unique global (which would
  have needed one more weak reference).
- `set_encryption_key` clears the vector and push_backs byte by byte, so
  capacity grows 1, 2, 4, ... 64 on first use (the probe prints capacity).
- Probe `c_api_config_checks()`: defaults, path and fifo (SSO and heap),
  encryption key sizes 64/10/65/0 with errors and capacity, schema
  set/get/reassign/reset, every schema mode and subset mode, all flags,
  scheduler use counts, the three callbacks (true, false, false with a user
  code error, a copied `std::function`, the lambda type names), re-setting
  with the same and new userdata, clearing, clone/equals, file format upgrade
  on a missing and a fresh file, and the free-function order at release.
  Watch out: `Realm::get_shared_realm` without a scheduler terminates on
  Linux, so the fresh file comes from `Group::write`.
- Also carried (promised on PR153, CodeRabbit Minor): `ErrorStorage::assign`
  now runs its handler bodies inside the catch. The classify frame calls
  `handler(sel, obj)` between `__cxa_begin_catch` and `__cxa_end_catch`, and a
  cleanup pad ends the catch if the handler unwinds. The probe's `CeActive`
  case checks `std::current_exception()` inside `what()`.

## Unsafe cleanup pilot: array.rs and abi/array.rs

Not a port: the same unit, rewritten so that the format decisions are safe Rust.
The rules are in `.claude/rules/unsafe-rust.md`.

- `format.rs` (new, `#![forbid(unsafe_code)]`) holds the node header, the element
  packing, widening and the searches, over byte slices. It needs no C++, so
  `cargo test` and Miri run it directly.
- `abi/array.rs` names the C++ fields through a `#[repr(C)]` `ArrayRepr`, checked
  against `layout.rs`, and turns node memory into slices once. It defines what
  *valid*, *attached* and *writable* mean for the safety comments.
- A read view is as long as the elements in use, rounded up to 8. A write view is
  as long as the header's capacity. The capacity bytes are only real for a
  writable node: in the file they hold the checksum `"AAAA"`, so never read them
  before `copy_on_write`.
- **Bug found by the bounds checks.** `ArrayMixed::erase(ndx)` also erases from
  its keys array, which can end before `ndx`. `Array::move` then gets `begin >
  end`. The C++ passes a negative count to `std::copy_n`, which copies nothing.
  The first port passed the same count to `ptr::copy` as a `usize`, an
  out-of-bounds copy of almost 2^64 bytes that happened not to crash. It now
  copies nothing. No trace reaches this; `dictionary_checks` in the unwind probe
  does. The C++ still shrinks the keys array by one afterwards, and so does the
  Rust.
- Speed against the old build, on two throwaway traces (30,000 rows with 200 range
  queries, and 150,000 random list inserts): within 2% on both.
- Negative controls: 5 of 5 caught. Widening from the bottom up, a short sub-byte
  mask and an unrounded payload length fail the unit tests and diff-test. Keeping
  the width after `truncate(0)` fails diff-test. An off-by-one `upper_bound_int`
  is not caught by diff-test, only by the unwind probe.

## Unit 141 — object-store/c_api/list.cpp

- `realm_list` and `realm_dictionary` are 0x60 bytes: `WrapC`, then the
  0x50-byte accessor, whose vptr is the wrapper vtable's address point
  +0x40. `realm_object` is 0x78: `WrapC`, then `Object` (0x68, no vptr).
- Allocation order: every `new realm_X_t{expr}` allocates the wrapper
  *before* `expr` runs (`get_list`, `get_dictionary`, `insert_embedded`,
  `set_embedded`) and frees it (sized delete) if `expr` throws. `set_embedded`
  and `get_linked_object` call `verify_attached` before that; `insert_embedded`
  does not. `get_linked_object` fetches the `Obj` first and allocates only
  when its `TableRef` is non-null (pointer or instance version). Nested
  lists and dictionaries go straight from `get_list` into the by-value
  constructor argument (one move); `from_thread_safe_reference` and
  `resolve_in` move a named list into it first (two moves), as in set.rs.
- `insert_list`/`set_list` build a `PathElement(index)` (type Index = 2,
  0x28 bytes) for `insert_collection`/`set_collection`, destroy it, then
  build another for `get_list`. The Dictionary move is the inline
  `Collection` move; the wrapper's vptr stores replace the Dictionary vptr.
- `realm_list_find` resets `*out_index = not_found` and `*out_found = false`
  *before* `wrap_err`, and a value the list cannot hold is an error (unlike
  `realm_set_find`, which catches it). The value is passed by pointer.
- **Link surprise: handle classes nobody else defines.** The handle classes'
  members, vtables and typeinfo are header-inline, so each c_api object that
  creates one has a weak copy. The probe was the first program to hit the
  gap: it makes a dictionary handle with `realm_list_insert_dictionary` and
  an object handle with `realm_list_insert_embedded`, but links neither
  dictionary.o nor object.o, so the weak vtable reference was null and
  `realm_release` crashed. trace_runner was unaffected (it links both).
  Fix: `c_api/handles.rs` defines `realm_list`, `realm_dictionary`,
  `realm_object`, their nested `thread_safe_reference` classes and
  `realm_thread_safe_reference` as *weak* definitions: data from
  `gen_rtti.py` with `.globl` turned into `.weak` (`handles_rtti.s`, also
  `WrapC`, `Object` and `ThreadSafeReference` typeinfo), and Rust functions
  under their C++ names through `.weak X` + `.set X, rust_fn` aliases. Weak
  lets an unported object's identical copy win without a clash. The `WrapC`
  base members that `realm_thread_safe_reference` inherits (`clone` throws
  `NotClonable`, `is_frozen`, `equals`, `get_thread_safe_reference` throws a
  `LogicError`) are defined the same way (CodeRabbit Major on PR156), and
  `NotClonable` now lives in exceptions.rs. `clone` copies the source's cookie;
  `realm_object::equals` compares table version, table pointer and key
  without short-circuiting; the collection `equals` compares the other's
  parent keys first.
- The same gap exists for `realm_schema`, which `realm_config_get_schema`
  (unit 140) creates through a weak vtable reference. It needs schema.o in
  the link today; define it in handles.rs when schema.cpp is ported.
  `realm_set` is safe: a set handle can only come from object.o or from a
  set thread-safe reference, which needs a set handle first.
- `set.rs` now shares `try_catch2`, `catch_resolve_errors`,
  `throw_tsr_mismatch` and `Ptr` with list.rs. list.rs and handles.rs follow
  the new unsafe rules: `#![deny(unsafe_op_in_unsafe_fn)]`, a `// SAFETY:`
  comment on every unsafe block, `# Safety` docs, `repr(C)` handle structs
  with size and offset asserts, and direct calls to the ported Rust
  accessors.
- Probe `c_api_list_checks()`: insert/set/move/erase/clear/remove_all on
  int, nullable int, string, link, embedded and Mixed lists (in and out of a
  write transaction, out of range, wrong type, null), find with and without
  out-parameters, nested lists and dictionaries (insert, set, get, wrong
  kind, out of range), embedded objects and linked objects, clone, equals
  and is_frozen of every handle kind, thread-safe references of list,
  dictionary and object handles (and a mismatch), resolve_in (frozen, newer
  object, other file, deleted parent), and is_valid. Also carried (CodeRabbit
  Minor on PR154): the config probe's second 64-byte key is now its own
  64-byte array instead of `key + 1`.

## Unit 142 — object-store/c_api/notifications.cpp

- Handles: `realm_key_path_array` and `realm_notification_token` are 0x28
  (`WrapC` + a vector / a `NotificationToken`), `realm_object_changes` and
  `realm_collection_changes` 0xf8 (`WrapC` + `CollectionChangeSet`),
  `realm_dictionary_changes` 0x78 (`WrapC` + `DictionaryChangeSet`).
  notifications.o is the only archive member with their vtables and
  typeinfo, and with the typeinfo of the bases they name (`NotificationToken`,
  `CollectionChangeSet`, `DictionaryChangeSet`, `KeyPathArray` and its
  `_Vector_base`, `UniqueFunction<void(DictionaryChangeSet)>::Impl`), found by
  checking every `_ZT[VIS]` symbol of the object against the non-ported
  archive members. They are copied by `gen_rtti.py` into
  `notifications_rtti.s`, `.globl` turned into `.weak` as in unit 141, and
  the members (D1/D2/D0, the three `clone`s) are weak aliases of Rust.
- Callbacks: `{UserdataPtr (deleter, pointer), on_change}` 0x18. Object, list,
  set and results callbacks become `CollectionChangeCallback::Impl<T>` (0x20)
  in a 0x30 `make_shared` block; dictionary callbacks a 0x20
  `UniqueFunction::SpecificImpl<T>`, released after the call through its
  virtual deleting destructor (slot 1) if the callee left it. If allocating
  the callback object throws, the moved callback's destructor frees the user
  data. Order in every entry point: key paths moved into a local optional
  (source vector emptied), callback block, accessor call, callback released,
  optional destroyed, then token handle `new` (0x28) and two token moves
  through a by-value temporary.
- Delivery: `realm_*_changes_t c{changes}` copies the change set into a
  temporary, moves it into the handle and destroys the temporary before the
  user function runs; `c` is destroyed after it (and on unwind). The
  dictionary move leaves the temporary's four vectors empty, so its
  destructor frees nothing; `clone()` skips that destructor entirely.
- Getters: `std::distance` over an `IndexSet` counts ranges; `count()` is
  `IndexSet::count(0, npos)`; `get_modified_properties` walks the `columns`
  hash table's node list (key at node+8); `get_changed_keys` writes nothing
  but `*n = 0` when the vector is empty or the buffer too small.
  `get_num_changes` writes `collection_was_cleared` before
  `collection_root_was_deleted` (argument order).
- Negative controls (unwind probe): skipped user-data free, wrong deleting
  size of a collection-changes handle, swapped cleared/deleted flags, off by
  one in each of the range, index, move and modified-property copies, and
  the dictionary room check.

## Unit 143: object-store/c_api/dictionary.cpp

- `realm_dictionary` has the `realm_list` layout (`WrapC`, then the 0x50-byte
  accessor, its vptr at the wrapper vtable's secondary address point), so
  `construct_wrapper`, `new_object` and `build_object` are shared with
  `list.rs`.
- Nested collections are addressed by a key `PathElement` holding a
  `std::string`. The `new`-expression order is: wrapper `operator new(0x60)`,
  then the key string (heap for keys over 15 bytes), then `get_list`. On
  unwind the key is disposed before the wrapper is freed. `insert_list` and
  `insert_dictionary` build and dispose a first key element around
  `insert_collection` before the wrapper is allocated.
- `get_linked_object` tests only the `Obj`'s table pointer (`Obj::operator
  bool`) before allocating the 0x78 `realm_object`.
- `get_keys`: `*out_size` is stored before the 0x2e0 `realm_results` is
  allocated. The by-value argument is copy-constructed from the named `keys`
  and moved into the base, and `*out_keys` is stored before both temporaries
  are destroyed. Both out-parameters are written unchecked.
- `find`, `erase` and `contains_key` differ on non-string keys. `find` returns
  not found before `wrap_err`, `erase` reports nothing erased, and
  `contains_key` reads the string member of the union whatever the type.
  `contains_value` does not run `check_value_assignable`.
- No orphan data: every `_ZT[VIS]` and inline symbol of the object is also
  defined by `c_api/object.cpp` or `c_api/query.cpp`. The orphan check must
  qualify members by archive. A basename-only filter counts `c_api/object.cpp`
  as ported because `object-store/object.cpp` is ported.
- Fix to unit `dictionary/nested.rs` (core `Dictionary::do_get_collection`):
  when `make_shared<Lst<Mixed>>` throws `InvalidColumnKey` (a deleted
  parent), the oracle builds the exception while the 240-byte block is still
  allocated and frees the block during unwinding. The port freed it first.
  The new probe case (get_list on a dictionary whose object was deleted)
  caught the difference.
- Probe: callback sampling now nests (`cn_nested_sample`). The outer
  "initial run" sample keeps its records and gains the inner ones (CodeRabbit
  on PR 157). `index_set::for_each_range` now has a `# Safety` section and
  SAFETY blocks.

## Unit 144: object-store/c_api/object.cpp

- The 32 entry points are in `src/c_api/object.rs`. `realm_object` is
  `WrapC` + `Object` (0x68: realm, `Obj` at 0x10, schema 0x50, notifier
  0x58), mirrored as named `repr(C)` structs.
- Allocation order depends on how the `new`-expression's argument is spelled.
  `new realm_object_t{std::move(object)}` for a named `Object`
  (`get_object`, `create`, `get_or_create`, `from_thread_safe_reference`,
  `resolve_in`) builds the `Object` first, then `operator new(0x78)`, then
  moves twice (into the by-value argument, then into the base).
  `new realm_object_t{Object{...}}` and `({realm, obj})` (`get_parent`,
  `find_with_primary_key`, `set_embedded`, `get_linked_object`) allocate
  first and build the `Object` straight into the argument. `set_embedded`
  allocates before `create_and_set_linked_object` runs. The collection
  creators (`set_list`, `get_list`, `get_set`, `get_dictionary`,
  `set_dictionary`, `find_all`) allocate, copy the `shared_ptr<Realm>` for
  the by-value constructor argument, build the accessor, and destroy the
  accessor before the moved-from realm argument.
- `realm_object_create_with_primary_key` deletes an existing object through
  the vtable, then throws `ObjectAlreadyExists` inside a fresh `wrap_err`.
  The exception object is allocated before `from_capi(pk)` and
  `Group::get_class_name` run (key2ndx_checked, then the table name with
  `class_` stripped). `table/objects.rs` gained
  `throw_object_already_exists_in` for that caller-allocated case.
- `realm_get_values` checks every scalar column through `Obj::get_any`
  (`Table::check_column`), even when `out_values` is null. A collection key throws
  before `get_any`:
  `PropertyTypeMismatch` (schema, allocate, column name). A null key also has
  the collection bits set, and the oracle reads its column name out of
  bounds and crashes, so the probe never passes one. Out-values are
  converted through `objkey_to_typed_link`: a `type_Link` value becomes
  `Mixed(ObjLink)`, which is null when either key is null. With no
  out-array only the out-value conversion is skipped; the column check still
  reads the table.
- `realm_set_values` validates everything first: `check_column`, the
  collection check, then `check_value_assignable`. Only then does it write
  each value into a copy of the `Obj`.
- `find_with_primary_key` reports not found, without searching, for a null
  key on a non-nullable PK column, and for a type mismatch unless the PK
  column is `Mixed`.
- Link trap: `std::vector<FieldValue>::~vector()` was referenced strongly by
  `object_converter.rs`, and `c_api/object.cpp.o` was its first archive
  definer (librealm-ffi-static.a comes before librealm.a). With the unit's
  entry points in Rust, lld still extracted object.o for that symbol, which
  gave duplicate `realm_*` definitions. The vector destructor is now Rust
  (`cluster::field_values_d1/d2`), and object_converter calls it directly.
  `--why-extract` named `realm_get_num_objects`, which is wrong. Tracing
  every global the .o defines (`--trace-symbol`), and taking the first
  lazy definer of each, found the real trigger.
- Probe bug caught: `drop(arg)` on a stack `Results` moves it before
  destroying it, so its self-pointing members free a stack address. The
  stack accessors are now only dropped in place, in reverse declaration
  order.
- `realm_set` handles (vtable, typeinfo, D0/D1/D2, clone, equals,
  get_thread_safe_reference and the nested `thread_safe_reference`) moved
  to `handles.rs`, because object.o was their last definer.

## Unit 145: object-store/c_api/realm.cpp

- Ported to `src/c_api/realm.rs`. It holds the 27 `realm_*` / `_realm_*`
  entry points, `c_api::CBindingContext` and the callback-token classes.
- `CBindingContext` is 0xc0 bytes: the `BindingContext` base (vptr, then
  `weak_ptr<Realm>`), then three registries of 0x38 bytes each. The
  registries are realm-changed, pending-refresh and schema-changed. Each
  registry is a `std::map<uint64_t, ...>` followed by `next_token`.
- The maps are mirrored node for node, and the rebalancing is left to
  libstdc++'s out-of-line `_Rb_tree_*` functions:
  - `add` is `emplace_hint(end(), ...)`. The node is built first. It goes
    right of the rightmost node when its key is larger; otherwise it is
    placed by `_M_get_insert_unique_pos`.
  - `remove` is `erase(key)`. When the range spans the whole tree, it takes
    the `clear()` path, which frees nodes in `_M_erase` order. Otherwise it
    takes the `rebalance_for_erase` path. The two free the nodes in
    different orders.
  - Function nodes are 0x30 bytes (the `UniqueFunction` at +0x28). Version
    nodes are 0x38 bytes (the version at +0x28, the function at +0x30).
- The registry walks keep the current node across each callback, exactly
  as upstream's range-for `invoke` does (`c_api/util.hpp`). A callback that
  releases its own token frees that node mid-walk, which is undefined
  behaviour in both stacks. The port keeps the oracle's free order rather
  than deferring the erase.
- `CBindingContext::get` is called from schema.o, so it keeps its mangled
  name. Its by-value `SharedRealm` is a pointer to the caller's temporary.
  - A Realm with no context gets `new CBindingContext`. Its constructor
    takes another by-value copy, which is released after
    `m_binding_context.reset()`.
  - The result is `__dynamic_cast` of the re-read context.
    `REALM_ASSERT(ctx)` is compiled out.
- `did_change` runs the pending-refresh callbacks first, but only when
  `realm.lock()` succeeds:
  - It reserves a `vector<uint64_t>` of exactly the map's size, so an empty
    map allocates nothing.
  - Each callback whose version is at or below the current read version
    runs, and its token is pushed to the vector.
  - Then each recorded token is erased.
  - After that, every realm-changed callback runs.
- The four lambda implementations (`UniqueFunction<...>::SpecificImpl`) are
  hand-written vtables and typeinfo in `global_asm!`, local as in the
  oracle. Each is `{vptr, callback, UserdataPtr{deleter, userdata}}`, 0x20
  bytes.
  - The outer lambda in `realm_async_begin_write` / `realm_async_commit`
    still owns the userdata if `UniqueFunction` was never built. That
    happens when `async_*_transaction` throws before taking it; the userdata
    is freed when the outer lambda goes out of scope, after `wrap_err`.
  - The commit lambda moves the `exception_ptr` argument into its
    parameter. It rethrows a copy and reports a `std::exception`'s `what()`.
- `BindingContext`'s inline members (D0/D1/D2, the no-op notifications, and
  `get_observed_rows`, which returns an empty vector) and its vtable and
  typeinfo are also emitted by schema.o, so they are weak. The
  `shared_realm` handle family moved to `handles.rs` (realm.o was its last
  definer). `clone` skips the intermediate `WrapC` vptr store, because
  `_ZTVN5realm5c_api5WrapCE` is defined only in query.o.
- `realm_open` / `realm_freeze` / `realm_from_thread_safe_reference`
  allocate the 0x20-byte handle at the point the oracle's `new` expression
  does:
  - `realm_open` allocates it before the by-value `RealmConfig` copy.
  - `realm_freeze` allocates it before `freeze()`.
  - `realm_from_thread_safe_reference` allocates it after
    `get_shared_realm`.
- `realm_convert_with_path` builds a default `RealmConfig` in place:
  - empty strings in their local buffers;
  - `schema_version` and `max_number_of_active_versions` set to -1;
  - `backup_at_file_format_change` and `automatic_change_notifications` set
    (`automatically_handle_backlinks_in_migrations` stays false).

  A non-null key is `vector<char>::assign`: exactly `size` bytes, and
  nothing for 0.
- `realm_remove_table` writes `*table_deleted = true` without checking the
  pointer, as upstream does. A table that is part of the Realm's schema
  throws `InvalidSchemaChange`.
- `_realm_*_native_ptr` check `n == 16` with `REALM_ASSERT_RELEASE` (lines
  109 and 116). Getting the pointer is `shared_ptr` copy-assignment: the
  new reference is taken before the old one is released, and nothing
  happens when the control blocks are equal.
- Gotcha hit twice in this unit: `drop(x)` on a stack `RealmConfig` or
  `std::string` moves it first, so a local-buffer string frees a stack
  address. The config is now destroyed at scope end. The path string is
  built in a never-moved buffer with a guard that holds only its address.
- Probe (`c_api_realm_checks`): the userdata free callbacks and the error
  messages are printed, and the temporary directory is masked in messages.
  `convert` with `merge_with_existing` opens the target with the default
  scheduler, which terminates on Linux, so it is not probed.
- Negative controls: 7 of 8 caught by unwind-check. They covered:
  - the `table_deleted` write;
  - skipping the pending-refresh invoke;
  - `<=` changed to `<` in the refresh-callback version check;
  - erasing the wrong token;
  - `found` forced true;
  - the missing add_ref in `_realm_get_native_ptr`;
  - allocating the handle after `get_shared_realm` in `realm_open`.

  The miss was the outer lambda's userdata free. It is equivalent: it is
  reachable only when the `UniqueFunction` allocation itself throws.
- Probe timing trap: `realm_async_commit` hands the sync to disk to a
  worker thread. Its allocations and its references to the Realm raced
  with later alloc-logged cases (`from tsr` differed once in about 15
  runs). The async commit case now runs last, just before `realm_close`,
  which waits for it.

## Unit 146: object-store/c_api/schema.cpp

- schema.o was the only definer of the `realm_schema` handle family
  (D0/D1/D2, `clone`, `equals`, vtable/TI/TS) and of the
  `UniqueFunction<void(const Schema&)>::Impl` typeinfo. The handle functions
  are weak Rust aliases in `handles.rs` and the RTTI is `.weak` in
  `handles_rtti.s`, as for the other header-inline handles (config.o also
  emits the `realm_schema` family). The schema-changed lambda's vtable and
  typeinfo sit with the other callback lambdas in `realm.rs`.
- Other sole symbols (`Property` move ctor and dtor, `vector<Property>::reserve`,
  `~vector<ObjectSchema>`, `Group::get_class_name`, `schema_for_table`) are
  referenced by no other unported object, so they stay internal Rust.
- `realm_schema_new` order: `reserve(num_classes)` (exact; nothing for 0),
  then per class a default `ObjectSchema`, `name` then `primary_key` via
  `assign(const char*)`, both property vectors reserved exactly, every
  `Property` built on the stack by `from_capi` and moved in, the
  `ObjectSchema` moved in. Then `new realm_schema` (0x20) before
  `make_unique<Schema>` (0x18); the vector goes through a by-value temporary.
  Because every vector is reserved to size, no push ever grows.
- `from_capi(property)` assigns name and public name before the type
  switch; an unknown type terminates ("Unsupported property type",
  conversion.hpp:394) after those strings are allocated. `RLM_CLASS_MASK`
  keeps 3 as a table type; `to_capi(ObjectSchema)` then terminates with
  "Invalid table type: 3" (line 501).
- `realm_get_property` with an unknown key allocates the `InvalidColumnKey`
  before reading the group, and the message uses `Printable(StringData)` of
  the class name (the table name without `class_`).
- `realm_get_persisted_schema_version` is not wrapped: errors reach the
  caller as C++ exceptions. It opens through a by-value copy of the config
  with the default scheduler, which terminates on Linux unless a default
  factory is registered; the probe registers `make_dummy` for that reason
  (its section runs last).
- `realm_update_schema` and `realm_schema_rename_property` pass a `Schema`
  copy by value; the caller destroys it after the call.
- Negative controls: 8 caught by unwind-check. They covered:
  - the nullable flag ignored in `from_capi`;
  - no `reserve(num_classes)` (the vector grows instead);
  - the fulltext flag dropped in `to_capi`;
  - `max + 1 >= n` in `realm_get_class_keys`;
  - every table type reported as normal;
  - the `class_` prefix kept in the `InvalidColumnKey` message;
  - `find_property` searching public names;
  - computed properties listed before persisted ones.

  A ninth mutation turned out to change nothing and is not counted.

## Unit 147: object-store/c_api/query.cpp (last C API unit)

- query.o was the only definer of the `realm_query` and `realm_results`
  handle families (with `realm_results::thread_safe_reference`), the
  `Results` typeinfo, and `WrapC`'s own vtable and D0/D1/D2. They are weak
  Rust aliases in `handles.rs` and `.weak` RTTI in `handles_rtti.s`, as for
  the other header-inline handles. Its other sole symbols
  (`populate_keypath_mapping`, `make_bind<DescriptorOrdering>`, the two
  keypath `_Hashtable` destructors, `~vector<variant<Mixed, vector<Mixed>>>`)
  are referenced by no unported object, so they stay internal Rust.
- `QueryArgumentsAdapter` is a local class: its vtable, typeinfo and the
  typeinfo name `*N5realm5c_api12_GLOBAL__N_121QueryArgumentsAdapterE` are
  private to `query.rs`, with the slots bound by `sym` in `global_asm!`. The
  last slot is the base `Arguments::mixed_for_argument`. `REALM_ASSERT`s
  are compiled out. `list_for_argument` reserves exactly `nb_args`
  (throwing `vector::reserve` above `max_size`), so no push grows.
  `geospatial_for_argument` allocates the exception before formatting its
  message; a NULL first value in `type_for_argument` terminates at line 146.
- `populate_keypath_mapping`: each class's table is looked up lazily, once.
  The by-value native-name `std::string` of `add_mapping` is built before
  `get_table()` (right-to-left argument evaluation). The linking-objects
  test is `(type ^ 8) & 0xfc3f == 0`, so the collection flags are ignored.
- `new realm_query_t{...}` and `new realm_results{...}` allocate the
  handle first, then build the by-value arguments (a `Query` moved in, the
  `bind_ptr`, a `weak_ptr` with one more weak count). The arguments are
  destroyed after the constructor. Where the source is a named local built
  earlier (`resolve<Results>`, `freeze`), that local comes first.
- `realm_query::get_ordering()` returns a function-local static empty
  `DescriptorOrdering` when there is no ordering. Here it is a read-only
  64-byte object holding only the vptr. It is only ever read (copied,
  counted, appended from), and its destructor would free nothing.
- `realm_query_find_first` copies a non-empty ordering into a fresh
  binding, then hands a second reference to `Query::set_ordering`. That
  releases the query's previous ordering.
- `realm_results_sort` / `distinct` build `"TRUEPREDICATE " + op + "(" +
  ordering + ")"`. `std::string(ordering)` is constructed before
  `std::string(op)`. The `string&& + string&&` step follows the libstdc++
  capacity rule. The string is parsed without the keypath mapping, so a
  public property name fails there (the probe checks this).
- `get_description` builds `" " + ordering_description` as
  `insert(0, " ")` and moves the result into a temporary before appending.
- `drop(x)` of a stack `Results` or collection moves it and breaks its
  self-pointers ("free(): invalid pointer" on the first trace with
  `realm_query_find_all`). `StackResults` and `StackColl` now have in-place
  `destroy()`.
- Probe `c_api_query_checks()` (before the schema section). A null
  `realm_results_t*` from a failed sort crashes the oracle in
  `realm_results_get_query`, so the probe checks each handle before using it.
- Negative controls: 9 caught by unwind-check. They covered:
  - `out_found` inverted in `find_first`;
  - `RLM_TYPE_FLOAT` mapped to `type_Double`;
  - the linking-objects test inverted in `populate_keypath_mapping`;
  - no space before the ordering description;
  - `[` for `(` in the sort string;
  - `out_found` inverted in `find`;
  - `out_found` inverted in `sum`;
  - the existing ordering not copied in `append_query`;
  - a handle allocation 8 bytes larger.

  A tenth mutation (`is_list || type == NULL` in `is_argument_null`)
  changed nothing: the parser asks `is_argument_list` first and never asks
  `is_argument_null` about a list. It is not counted.
- Carried from PR161: `property_from_capi` runs inside `cxx::noexcept`,
  like upstream's `noexcept` `from_capi`. The probe's schema section removes
  its directory with `remove_all`.

## Unsafe cleanup: direct calls in the storage half

Not a port. 668 `extern` declarations of functions that are already Rust are now
`use` imports, so the compiler checks each call against the real signature.

- Converted only where the two signatures agree, or differ only in what a pointer
  points to; those calls got a `.cast()` or `.cast_mut()`.
- 370 declarations are left because the types disagree: a struct against its split
  registers, `bool` against `u32`, private copies of the same struct, or a symbol
  declared only for its address (vtables). They need a shared type first.
- `db::{txn, async_helper}`, `dictionary::links` and `index_string::fulltext` are
  `pub(crate)` so other modules can import from them.

## Unsafe cleanup: shared value types

- `types.rs` replaces 35 private copies of `StringData`, `BinaryData`, `TableRef`,
  `MemRef` and `std::error_code`. Old names other modules import stay as aliases.
- That let 129 more declarations become direct calls, with `bool` and integer
  arguments converted explicitly where the port reads a full register.
- Trap: changing the pointee of a field can compile and still be wrong.
  `*code.category as *const u8` reads a vtable pointer from `*const *const usize`
  but a single byte from `*const u8`. Check every dereference of a retyped field.
- Still declared: symbols defined in `query/arrays.rs` (a private module), and
  functions that pass `Mixed`, `Obj` or `Decimal128`, which still have copies.

## Unsafe cleanup: Mixed, Timestamp, Decimal128, StringView and FunctionRef

- `types.rs` now also has `Mixed`, `Timestamp`, `StringView` and `FunctionRef`;
  storage code uses `abi::decimal::Decimal128` everywhere. 25 private copies are gone.
- `Mixed` keeps its 4 padding bytes in the field `_pad`, so a copy still moves all
  24 bytes as the `[u64; 3]` copies did.
- 41 more declarations became direct calls. About 200 are left in this half. Most
  are only addresses for a vtable, pass C++ results by return value where the port
  takes a pointer, or split a struct into registers (`ObjLink`, `Obj`).

## Unsafe cleanup: ObjLink, Obj, Printable, CascadeLink and std::optional

- `types.rs` now has the only definitions of `ObjLink`, `CascadeLink`, `Printable` and
  `std::optional` of int, bool, float and double. The five other views of `Obj` (four
  `[u64; 8]` aliases and a wrapper) are gone; everything uses `obj::Obj`.
- C++ passes an `ObjLink` by value in two registers, and leaves the 4 bytes after the
  table key unspecified. Exports that took `(key: i64, table: u64)` now take `ObjLink`.
  Its `_pad` field keeps those bytes on the way into a `Mixed` and back, as before.
- `OptBool` stores its payload as `u8`. C++ leaves the payload unspecified while the
  optional is empty, and a Rust `bool` that is not 0 or 1 is undefined behavior.
- Some inlined copies of `Obj::operator bool` test both words of the `TableRef`, while
  `Obj::truthy` tests the table pointer. Both forms were kept.

## Unsafe cleanup: the blob leaves, ArrayBinary and ArrayString

- `array_blob`, `array_blobs_small`, `array_blobs_big`, `array_binary` and
  `array_string` now follow `.claude/rules/unsafe-rust.md` in full. The inline
  members of the two blob leaves are methods of `SmallBlobs` and `BigBlobs`, which
  `ArrayBinary` and `ArrayString` share. Those two are `#[repr(C)]` structs with
  their offsets asserted, and the leaf's kind is read once into an enum.
- The order of the calls is part of the format, even where it looks free. Small leaves
  free blob, offsets, nulls and then the root; `clear` truncates blob, offsets, nulls,
  but `truncate` does offsets, blob, nulls. A different order reuses other free blocks.
- In `ArrayBlob::replace` the data is copied after the tail moves and before the
  terminator is written, as in C++. This does not make data that overlaps the blob
  safe, and `blob_replace` requires that it does not point into the blob.
- `ArrayBigBlobs::get` returns null for a value that is split over several nodes. That
  is upstream behavior; only `get_at` reads those.
- Fourteen more declarations became direct calls once `query::arrays` was visible to
  the storage half.
- `abi::array::vtable_fn` takes a byte offset, not a slot number. A slot number
  compiles and then jumps through a misaligned pointer.

## Unsafe cleanup: ArrayStringShort

- The block format (text, zero padding, padding count) is safe code over slices in
  `short_string.rs`, and `cargo test` checks its bytes without the C++ build.
- Widening goes back to front in place. Widths at least double, so a block's new place
  never covers an old block that has not moved yet.
- In a leaf of width 0, `find_first` compares `begin` with the size and ignores `end`.
  That is upstream behavior and is kept.

## Unsafe cleanup: ArrayInteger, ArrayIntNull, ArrayTimestamp and ArrayWithFind

- `NullableInts` is the shared handle for `ArrayIntNull`; it gives `Option<i64>`, whose
  order (null first) is not that of the query conditions, so `find` checks for nulls
  explicitly before `Greater` and `Less`.
- A search for the value that currently stands for null finds nothing, because that
  value cannot be an element. `can_use_as_null` relies on this.
- `ArrayTimestamp` searches compare (seconds, nanoseconds) in one pass. C++ finds a
  candidate by seconds and then checks nanoseconds, which selects the same index.
- `set` and `insert` choose a new null value before they store the seconds. The order
  matters: the null value is part of the file.

## Unsafe cleanup: ArrayUnsigned, ArrayDecimal128 and ArrayFixedBytes

- The element formats of `ArrayUnsigned` (`unsigned_ints.rs`) and `ArrayFixedBytes`
  (`fixed_blocks.rs`) are safe code over slices, and `cargo test` checks them without
  the C++ build.
- `ArrayDecimal128::erase` moves one element more than there is. Its bytes land in the
  slot that becomes unused, which can be in the file, so the port keeps the extra
  move. It can read past the node, so it stays a raw copy.
- `ArrayDecimal128::find_first` returns 0 for a hit in a leaf of width 0, whatever
  `start` is. That is upstream behavior and is kept.
- `ArrayFixedBytes::move` clears the null bits of the last new block only. Every other
  new block gets all of its 8 bits set, so clearing each new block gives the same bytes.
- `std::optional<ObjectId>` and `std::optional<UUID>` arguments are read through
  `Opt::read`, because C++ leaves the value of an empty one uninitialized.

## Unsafe cleanup: ArrayBacklink, ArrayMixed and the integer B+-tree handle

- `int_tree.rs` is the one handle for a C++ `BPlusTree<int64_t>` in Rust memory. It
  uses the operations in `bpt.rs`, so the private copies of them in `array_backlink.rs`
  are gone. The tree must not move: its leaf cache holds its address.
- Going from one backlink to two creates the tree, stores its ref and then adds the
  keys. That order decides where the nodes go in the file.
- `ArrayMixed` packs each element in a `Word`. An erased payload is replaced by the
  last one of its array, and the first word that refers to that last one is changed.
- `ArrayMixed::find_key` and `get_key` now treat a leaf without a key slot, as old
  files have, as one without keys. C++ reads past the array there.

## Unsafe cleanup: small utility files

- `abi/vtable.rs` has the one `Slot` type for vtable and typeinfo words, and
  `error_category.rs` has what the Rust subclasses of `std::error_category` share.
- A category in a function-local static is ready at compile time. Its guard is still
  used, because C++ registers the destructor on the first use.
- `base64_decode` can report one byte more than `base64_decoded_size` when a '='
  follows complete groups ("=" or "Zm9v="). C++ writes that byte, always 0, after the
  end of the buffer. The port reports the same size and leaves the byte out.
  `base64_decode_to_vector` then grows its vector, as `resize` does.
- `ErrorCodes::from_string` relies on the generated table being sorted, which is now
  checked at compile time.
- `ObjectId` and `UUID` text is parsed and written by safe code. `ObjectId` still uses
  `strtol`, whose result for digits that are not valid is upstream behavior.

## Unsafe cleanup: JSON parser, compression and ChunkedBinaryData

- `char_buffer.rs` has `util::Buffer<char>` and `util::AppendBuffer<char>`, which
  `load_file`, `compression` and `chunked_binary` each had their own code for.
- `compress` stores the compressed size even if `deflateEnd` then fails. The size is
  visible to the caller next to the error, and the unwind probe checks it.
- zlib's state points back to its `z_stream`, so a stream is used through one raw
  pointer and does not move between its init and its end.
- A decompressing stream whose `inflateInit_` fails without a message throws with an
  empty text. C++ crashes there, because it reads the null message.

## Unsafe cleanup: exceptions with a backtrace, threads, text, CLI arguments and timestamps

- `util_exception.rs` has `ExceptionWithBacktrace<E>` once, for `util::bad_alloc`,
  `util::runtime_error` and `util::invalid_argument`. `thread.rs`, `sha_crypto.rs` and
  `time.rs` each had a copy, because each of their objects was the first to define one.
- `Backtrace` is a Rust type with `Drop` and `Clone`. `capture` stays a function of its
  own that is not inlined: the result leaves out one frame, which must be that of
  `capture`.
- The LIKE matcher's two position stacks use `libstdcxx::LocalVec`, not `Vec`. `Vec`
  calls `malloc`, and the unwind probe logs calls of `operator new`, so it reported a
  difference.
- `ios::widen`, `ios::fill` and `use_facet<time_put>` are now calls to libstdc++, which
  exports them. The hand-inlined copies did the same through more offsets.
- `MemoryOutputStream` is `!Unpin`: its `ios` points to its streambuf, so libstdc++
  changes the streambuf while Rust has a `&mut` to the stream.
- A needle for `equal_case_fold` can be shorter than its size says: `IgnoreErrors` turns
  malformed UTF-8 into "". It is therefore read byte by byte, and only becomes a slice
  after that pass has read all of it.

## Unsafe cleanup: allocator, node, status, transaction log and platform info

- `format::Header` is now the only code that knows the bits of a node header. `node.rs`
  and `alloc.rs` go through it, also for a new header and for the capacity.
- `alloc.rs` has `Allocator`, `AllocatorMethods` (the vtable), `RefTranslation` and
  `WrappedAllocator` as types. The fields that other threads change are atomics, and no
  reference to a whole `RefTranslation` is made, because `get_or_add_xover_mapping` writes
  to its other fields.
- `TransactLogEncoder` has one safe `append_instr(instr, args)`. It reserves
  `1 + 10 * args` bytes before it writes, as `append_simple_instr` does, because that size
  decides when the stream's buffer grows. `select_table` and `select_collection` are safe
  functions.
- A `StableIndex` is 8 bytes: `is_column`, `is_collection`, `col_index` (i16), `salt`
  (i32). The first version of this change had it wrong and without an assert.
  `make diff-test` passed all the same. The unwind probe found it: the changesets of
  nested collections were 2 bytes shorter.
  Every `repr(C)` struct needs its size and offset asserts, also a small one.
- The unwind probe is not safe to run twice at the same time: both runs use the same
  temporary files, and then both report differences.

## Unsafe cleanup: enum mapper, global key, string output and file mapper

- `rb_tree.rs` has libstdc++'s red-black tree once, with a safe `find` and one `emplace`.
  Some 14 files still have their own copy, and can move to it.
- `memory_output_stream::Ios` now serves every stream: `ios_of` finds it through the
  vtable. The inlined `fill`, `imbue` and `exceptions` are methods that call libstdc++.
- All Rust callers of `util::format` in storage pass `types::Printable`. `Printable::view`
  gives the tagged value, so `print` has no field offsets.
- `util::format` aborts for a `%N` that has no value. C++ reads outside the list there,
  because its assertion is compiled out.
- `mmap_anon` and the functions that throw a system error are safe functions.

## Unsafe cleanup: tokenizer and search index

- `index_string.rs` has three small types that carry the contracts, so that most of the
  lookup code is safe: `Value` (a `Mixed` with a readable string), `Node` (a node that is
  read in place) and `KeyList` (an attached list of object keys). `Entry` says what a slot
  of a leaf is: one object, a list or a further index.
- Index data is `Option<&[u8]>`, where `None` is null. Its order is that of `StringData`.
- `DefaultTokenizer::next` reads the byte after the text when the text ends with the first
  byte of a 2-byte character. The result depends on that byte, so the port still reads it.
  This is why `Tokenizer::reset` asks for a readable byte after the text.
- The bytes in the key range of a prefix search are signed, as `char` is, but those in a
  key are not. Both are as in the C++.
- `rb_tree.rs` now also has `std::set<std::string>`, iteration, the structural copy and a
  guard. `emplace` looks first and `emplace_unique` makes the node first, as the two
  libstdc++ functions do. The difference shows in the sequence of allocations.
- `index_string/vec.rs` is gone. `libstdcxx::StdVec` has `push`, `reserve`, `truncate` and
  `erase` for every `std::vector` of `Copy` elements.
- `ClusterColumn::get_list` calls the ported `Lst<String>` constructor, where it had an
  inlined copy.

## Unsafe cleanup: URI, decimal and spec

- The BID library needs its operands aligned to 16 bytes (`BID_UINT128`), which
  `Decimal128` is not. The first port passed 8-byte aligned locals, which worked by luck of
  the stack layout. `decimal128.rs` now copies each operand to an aligned `BidUint128`, as
  the C++ does.
- `libstdcxx::StdString` has the members that change a string (`append`, `assign`,
  `reserve`, `move_assign` and so on) as safe methods, with the growth of libstdc++. The
  `s_*` functions of `serializer.rs` call them.
- `cxx::with_string` and `to_string::ostringstream_str_of` run a closure with a local
  `std::string` or stream, so that the object cannot move.
- `abi::array::Array` has safe methods for a reference to an array. They check the index,
  which the C++ does not. `ArrayStringShort` and `Spec` are built on it.
- `Decimal128` compares bits with `==`. `cxx_eq` and `cxx_cmp` are the C++ operators.

## Unsafe cleanup: JSON

- `to_json/dom.rs` is an enum, `Json<M>`, where `M` is the map of the instantiation:
  `StdMap` for `Obj::set_json`, and `LinearMap` for `bson::parse`. Each block has an owner
  that frees it when dropped (`libstdcxx::CxxBox`, `OwnedString`, `LocalVec`), so the
  document is destroyed by `drop`. `Json::drop` flattens it first, as
  `json_value::destroy` does, because that makes the sequence of allocations.
- `StdVec::emplace_back` takes a function that makes the element, which it calls after it
  allocated the new buffer. That is the order of libstdc++, and it shows when the element
  allocates too.
- `libstdcxx::Movable` marks the types that a vector may move. A `std::string` is not one of
  them, because a short one points to itself.
- `DomParser` and `Acceptor` are two implementations of one `Sax` trait, as in C++.
- C++ destroys `token_buffer` before `token_string`, so `with_parser` makes them in the
  opposite order.
- The writers use `MixedValue`, an enum with what a `Mixed` holds. Only `MixedValue::of` is
  unsafe: the data of a string must be readable.
- `Mixed::to_xjson_plus` writes no object key for a typed link, because a `Mixed` that is a
  link without a table writes nothing. This is as in the C++.
- `shared_ptr.rs` and `path_element.rs` each have the one definition of that C++ type.

## Unsafe cleanup: shared vector, catch, sort and callback types

- **One `catch`.** `catch.rs` has `catch::<E>(body, handler)`, a safe function. `catchable!` declares a C++
  exception type and its frame. The handler runs inside the `catch` clause: `Caught::rethrow` is `throw;`,
  and `std::current_exception()` is the caught exception. It replaces the hand-written frames of db.cpp and
  transaction.cpp. Those rethrew from the frame, and now the handler does. The other frames
  (`alloc_slab.rs`, `query/catch.rs`, object_store) can move to it when those files are converted.
- **One `std::sort`.** `std_sort.rs` is the introsort of libstdc++ over a slice, in safe code. The copies in
  `cluster.rs`, `set.rs` and `group_writer.rs` had the same steps. It panics where the C++ would read
  outside the range because `less` is not an order. `sort_descriptor.rs` still has its own.
- **`StdVec::resize` and `assign`** follow `_M_default_append` and `_M_fill_assign`: `resize` grows to
  `max(len, 2 * old)`, `assign` to exactly `len`. The table files used a second vector type, which is gone.
  A Rust struct drops its fields in the order of declaration, C++ in the reverse order, so a struct of
  vectors that stands for C++ locals must declare them the other way round (`EmbedCtx` in `table/misc.rs`).
- **`UniqueFunction`** owns a C++ callback and deletes it when dropped, `ExceptionPtr` a `std::exception_ptr`.

## Unsafe cleanup: the typed table

- **`Table` is a struct** with the layout of the C++ class. Every field is a cell, because C++ changes a table
  through several pointers to it. So the exported functions take `&Table` and are safe. Callers in files that
  are not converted yet use `Table::from_ptr`, which is where the unsafety is now.
- **Large results are returned by value.** `extern "C-unwind" fn(..) -> Obj` has the ABI of a C++ function that
  returns an `Obj` in memory, so the `ret: *mut Obj` parameters are gone.
- **Handles for the classes that are not converted yet**: `cluster_tree/handle.rs`, `group/handle.rs`,
  `replication/handle.rs` and `index_string/handle.rs`. Their methods are safe, and call the raw functions.
- **`throw.rs`** throws the exception classes that add nothing to `Exception`, with or without a format.
- **All table files use the typed `Table`.** The raw field offsets (`table/raw.rs`) are gone.
- **`table/leaf.rs` makes the array of a cluster for a column type.** `with_leaf` runs a closure with a `Leaf`, so
  that the aggregates, searches and index builds share one constructor and destructor per type. `init_leaf`
  attaches it to each cluster. The array of keys is at offset 8 of its object, not 0, and stores the key plus one.
- **`table/tree.rs` has `Tree<E>`,** a stack `BPlusTree<T>` for the closures of nullability and enumerated strings.
- **Search quirks that C++ has and we keep.** `find_all_bool` on a const table compares integers, the other one
  compares booleans. `find_first` on a float column never finds a NaN, also not when the value is null.
  A `SortDescriptor` that is passed by value and moved is copied, because the class has no move constructor.
- **A read past an array that C++ does.** `InterRealmValueConverter` asks for the opposite table of the null
  column key when the target table lacks the column. C++ then reads element 65535 of `m_opposite_table`, and
  `get_table` throws `NoSuchTable` for what it finds. A null result is wrong here, because then the object is
  updated before the copy throws. `get_opposite_table_key` returns a key that no table has, without the read.
- **`ensure_graveyard` relies on capacity.** For an old file it extends the top array to 13 elements and then
  sets number 13, which is one past the end. That write uses the unchecked setter, to give the same bytes.
- **B+ trees have two typed pointers,** `TreeRef` (a `BPlusTreeBase*`) and `NodeRef` (a `BPlusTreeNode*`) in
  `bplustree.rs`. Their promises make the methods safe. The vtables are structs of function pointers, so a virtual
  call needs no transmute. `NodeFn` is the `FunctionRef` that the trees take, and can be made from a closure.
  `construct_tree_base` is the one copy of the constructor code that comes before the leaf array.
- **The leaf of a column is `cluster::leaf::Leaf`,** with the class as a `Kind`. `LeafBuf` holds one on the stack.
  Methods that need a `BasicArray<T>` go through `basic_array.rs`, which has no `Array` part, so `Leaf::array`
  refuses a float or double leaf. A default value is added with `add`, not with `insert` at the end, for strings,
  binaries and `Mixed`: `ArraySmallBlobs` does different work for the two.
- **`bpt::Tree<E>` is a typed `BPlusTree<T>*`,** and the `Bpt` trait gives the leaf, vtables and size for an element
  type. Reads, `erase`, `clear` and `swap` are safe. `set`, `insert` and `find_first` are not, because a string or
  binary value is a pointer. Most files had their own copy of the inlined `get`, which read the cached leaf and then
  called `get_uncached`. These copies and the extern declarations for them are gone.
- **A leaf node's vtable holds the one of its array at 0x90,** with the same offsets as in the array's own vtable.
  So one constructor makes every kind of leaf, given the vtable to use.
- **`BPlusTree<StringData>::get` must stay exported.** No linked C++ object has it after dictionary.o is gone.
- **`collection/base.rs` has the state that every collection shares,** `CollectionBaseImpl`: the part after the
  collection's own vptr, which starts at the `ArrayParent` base. A set and a list have it at different offsets. `Set<E>`
  holds it as a field, and `SetElem` has the insert, erase and clear that differ for links and `Mixed`.
- **`create_collection` constructs a collection before it checks the column.** A wrong column therefore allocates,
  destroys the bases and frees, in that order. `CxxBox::construct` keeps this order.
- **`generate_key` uses mt19937 with libstdc++'s seeding.** The test checks the 10,000th number, which the C++
  standard gives. The generator is safe Rust behind a `Mutex`.
- **`Lst<E>` is a typed list,** with `LstE` for the insert, set and erase that differ. `lst/specialized.rs` has those of
  strings (the string index) and links (the backlinks).
- **A list's `to_json` reads the size before it writes `[`.** The first `size()` can create the tree, and that must
  come before the stream's buffer grows. The files are the same in either order; only `unwind-check` sees it.
- **`LnkLst` and `LstMixed` are typed,** and no caller uses their offsets any more. `with_owner(obj, col, f)` and
  `with_parent(parent, index, f)` run a closure with a list that stays in place and is always destroyed.
  `Lst<Mixed>::to_json` writes `[` before it reads the size, the other way round than the other lists.
- **`BPlusTreeMixed::get_key` accepts any index.** It gives 0 for one that is past the end, and the caller then throws
  for the element. `get_list` and `get_dictionary` on a list rely on this, so it must not check the index.
- **`InPlaceBlock<T>` is the block of `std::make_shared<T>`,** for every class whose vtable we have.
- **`Dictionary` is typed,** with the same `with_owner` and `with_parent`. `with_updated_owner` is `obj.get_dictionary(col)`,
  which updates the object first and then works on a copy of it. `dictionary/exports.rs` has only the C++ names.
- **A dictionary's `for_all_values` and `for_all_keys` read through a tree of their own,** which they attach to the
  ref in the top array. That tree allocates for its inner nodes, so the members `m_keys` and `m_values` cannot be used.
- **`distinct` on a dictionary keeps the first of equal values,** as `std::unique` does. On a list it is the smallest index.
- **The vtable of `make_shared<Dictionary>`'s block is read through a weak GOT entry.** Another linked C++ object also
  has it, and a strong reference would bring dictionary.o back.
- **`SetBase` and `LnkSet` are typed,** and `Set<E>::with_owner` and `LnkSet::with_owner` replace the stack buffers. A
  `LnkSet` starts with a `SetBase` of its own that never has a tree; the tree is in the `Set<ObjKey>` after it.
- **The algebra of sets reads sizes in the order of the C++.** The first size that is read creates that tree. If the
  other operand is not a set, it is copied into a sorted vector first.
- **`collection/unresolved.rs` maps between the indices with and without unresolved links,** for `LnkLst` and `LnkSet`.
- **Most members of `Set<ObjKey>` and `LnkSet` still come from thread_safe_reference.cpp.o.** Rust has its own code for
  them, but does not export the C++ names.
- **Only Rust code reads the changesets of a history,** so `ChangesetStream` and the parser of the transaction log are
  Rust types (`transact_log/parser.rs`), without a C++ layout. They still allocate as C++ does: a buffer of 1024
  bytes that nothing uses, a string for a key that is in two blocks, and one vector for each path.
- **`History` and `BinaryColumn` keep their C++ layout and vtables** (`history/`). `HistoryRef` calls the virtual
  functions. The vtable of `InRealmHistoryImpl` is a copy of that of `Replication` with its overrides.
- **`ReplicationBase` is the one constructor and destructor of `Replication`,** for the history and `CopyReplication`.
- **`CopyReplication` and `Transaction::replicate` are typed.** A new entry of `m_table_map` is allocated before the
  table accessor that it is for. The private helpers of the class and the type info of `UniqueFunction<void(Mixed)>::Impl`
  are not exported any more: only copy_replication.o and transaction.o used them, and both are ported.
- **The function for embedded objects in `replicate` is still in a block of 32 bytes,** made after the columns of the
  embedded table are read. It is a plain Rust struct, because only Rust calls it.
- **`Obj` keeps its state in cells,** because `const` members refresh it. It is not `Copy` any more: a copy that is made by
  accident would go stale on its own, so a copy is a visible `clone()`. The getters are in `obj/get.rs`, and
  `obj/exports.rs` has only the C++ names.
- **`Obj::_get_linked_object` accepts a value that is not a link.** It then throws because the column has no target table,
  so it must not assert the type first.
- **`Obj::is_valid` is false for a tombstone of a table that has no tree for them.** C++ would read through a null pointer.
- **The setters and backlinks of `Obj` are methods** (`obj/set.rs`, `obj/backlinks.rs`). `change_leaf` is the one place that
  opens the leaf of a column, changes it and stores the new ref of the cluster.
- **Reading or changing backlinks refreshes the accessor first.** C++ does not. It has no effect on an accessor that is
  current, and a stale one would read freed memory in C++. Counting the backlinks of a null column gives 0.
- **`link_translator::translate` takes a `LinkVisitor`.** The local subclasses of `LinkTranslator` in obj.cpp are Rust
  structs without vtables. Only the exported C++ function still calls a C++ subclass.
- **`Obj::drop_backlink` is the shared end of both `Cluster::remove_backlinks` functions:** it removes one backlink, then
  erases a tombstone that has no backlinks left, or queues the object for the cascade.
- **`Obj::with_owner_link` finds the owner of an embedded object** for `traverse_path` and `get_path`. The local
  `ostringstream` in `get_id` outlives the path, so `ostringstream_str_of` drops the result of its closure before it.
- **`PathElement::with_copied_key` makes two extra copies of a key.** `get_collection_by_stable_path` in C++ makes a
  temporary, assigns it, and returns it in a pair, and the unwind probe sees the allocations of long keys.
- **Comparing two `Mixed` lists or dictionaries returns the result of the first nested collection,** as C++ does, so later
  elements are not compared.
- **`get_collection_by_stable_path` returns null if a list on the path has no `Mixed` values.** C++ would use a null pointer.
- **`Mixed::compare`, `hash` and arithmetic are safe Rust without assembly** (`mixed.rs`). The bits of a NaN result are those
  of SSE, written out in the `Sse` trait. `INT64_MIN / -1` aborts with a panic, where C++ gets SIGFPE.
- **`print_value` frees the buffer of its `stringstream` without a size:** GCC calls the destructor there and has it inline
  in most other places. `stringstream_str_of_outlined` is for those functions. The unwind probe sees the difference.
- **`Cluster` is a typed struct with methods** (`cluster.rs`). `with_leaf` opens the leaf of a column by its stored kind, so
  the reads in the query and table files no longer choose the leaf class again. `cluster/field_values.rs`, `erase.rs`,
  `rtti.rs` and `dump.rs` hold the rest. The exported C++ symbols are the same.
- **`Cluster::dump_objects` prints `Error` for a typed link and nothing for a backlink column,** as C++ does.
- **Lists of links in queries use `bpt::with_tree`.** The tree is built once and attached to the list of each row, because C++
  also reuses one `BPlusTree<ObjKey>` and the unwind probe sees its leaf cache.
- **`cluster_tree::node::Node` is an enum of the two node classes.** It replaces the virtual calls between nodes. The vtable is
  still read to tell them apart, and accessors that C++ owns keep it. `NodeBox` is the `std::unique_ptr<ClusterNode>`.
- **`ClusterTree::init_from_parent` still calls `get_root_from_parent` through the vtable,** because the tree of an old
  dictionary overrides it.
- **A copied `ClusterTree::Iterator` starts with an empty leaf** that is attached at the next use, as in C++. The iterator
  points into itself, so it is constructed in place; `TreeIterator::with` is for a local one.
- **`ClusterTree::for_each_object` replaces the `for` loops over a table.** The end iterator of C++ has no side effects.
- **`geospatial.rs` has the shapes as Rust types.** A polygon that is not valid is a `Result` with a `Status`, not an exception.
- **`exceptions.rs` has one constructor for each kind of layout:** `construct` for `realm::Exception` and the classes that add
  no members, and `construct_file_error` for `FileAccessError` and its subclasses. The macro `constructors!` exports both C++
  names of a constructor. All these classes share two destructors.
- **A `std::string_view` with a null pointer and a length throws `std::logic_error`** in the constructors of exceptions, as the
  `std::string` constructor does.
- **`LogCategory` and the loggers are typed.** The categories, the default logger and the two mutexes are Rust statics with the
  C++ names and are still built at the place in `.init_array` where C++ builds them. The locks are released if a stream
  throws, as `std::lock_guard` does; the old code left them locked.
- **`Collection::get_any` is a `Search` over a borrowed path,** with one function for each kind of value. It uses
  `bpt::with_tree`, so the weak thunks for the C++ B+ tree classes are gone.
- **`CollectionBase::out_of_bounds` still copies the path elements when it removes the first one,** because `PathElement` has no
  move assignment in C++ and the unwind probe sees the allocations of long keys.
- **`File` and `File::MapBase` are typed structs** (`file.rs`). The fields of `File` are cells, because maps, streams and the
  allocator hold pointers to a file while it changes. `DirScanner` is the iterator of the directory functions.
- **`file_stream.rs` has the stream buffer of `File::Streambuf`** for its three users: the group writer, the file loggers and
  the backup log. It keeps the order in which C++ constructs and frees the buffer and the stream.
- **The backup prefix of an empty path is `.`.** C++ reads the byte before the path there, which is undefined behaviour.
- **`encrypted_file_mapping.rs` is typed.** The state of a mapping is behind the mutex of its `EncryptedFile`: `Access` is what a
  function has while it holds the lock, and only `Access` reaches the cryptor and the other mappings. The two page buffers of the
  cryptor are zeroed at first, and a page outside a mapping is a panic and not undefined behaviour.
- **`mutex.rs` has the one type for `std::mutex` and `util::Mutex`.** They have the same memory, but `lock` throws
  `std::system_error` as `std::mutex` does, and `lock_or_terminate` ends the process as `util::Mutex` does.
- **`libstdcxx::BitVec` is `std::vector<bool>`.** The or-node of the query engine uses it too.
- **`db/shared.rs` is typed: `SharedInfo`, the version list and the version managers.** A version list knows how many of its
  entries are in memory and checks each index. The version managers have no vtable: a `Kind` in the place of the vptr tells
  the class. A memory-only database with more than 32 live versions is a panic; C++ writes behind the object there.
- **`top_ref_map.rs` is the `std::map` of the reachable versions** that the database makes and the group writer takes over.
- **`db/commit_helper.rs` and `db/logger.rs` are the background thread and the logger of the database,** with `deque.rs` as the
  queue and `WeakPtr` as `std::weak_ptr`. If callbacks still wait when the helper is destroyed, the queue destroys them in
  order; C++ starts with the full nodes in the middle, which only differs with more than 64 of them.
- **`async_request_write_mutex` makes one weak pointer** where C++ makes a temporary one and moves it.
- **`DBLogger` keeps its string stream alive while it calls the base logger,** as C++ does. The unwind probe sees when the buffer
  is freed, so an earlier free is a difference (`to_string::with_ostringstream_str`).
- **`Db` is the typed `DB`,** with cells for what changes and `MemberCell` for the members that only `open` and `close` replace,
  while nothing else uses the database. Using a closed database is a panic; C++ dereferences a null pointer.
- **`db/open.rs` has the state of an `open` call in `Opening`:** each step of the C++ retry loop is one method.
- **`alloc_slab/handle.rs` is only a shell around the allocator** for the code that is converted already. It goes away when
  `alloc_slab.rs` is typed.
- **The callback for a write lock releases the transaction while it has the mutex of that transaction,** as C++ does.
- **`DB::create` for a database in memory does not make the temporary `unique_ptr` of the history.** It has no side effects.
- **`Transaction` is typed, with its stages as Rust enums.** A stage that C++ does not have is a panic. Its vtable and RTTI are
  Rust statics now, not assembly.
- **Using the database of a transaction that has ended is a panic.** Only `get_repl` accepts it, because in C++ it is an address
  calculation that always gives a result.
- **The committer of a commit lives until the read locks are released,** as in C++. The order of frees depends on that.
- **`advance_read` with and without an observer is one function** with an `Option`. The C++ templates differ only in calls to the
  observer, and to an empty one those calls do nothing.
- **Copies of the logger's `shared_ptr` during a call are not made.** The database keeps the logger alive.
- **`ReplicationBase` is the typed `Replication`,** with cells, because the encoder of the log reaches the stream by its own
  pointer. The data of an empty log stays a null pointer: null and empty binary data are different values in the file.
- **A path in the log starts with a column.** Another first element is a panic; C++ reads the wrong member of a union.
- **The "Linking object ... from" message of the log prints the key of the object with the link,** as C++ does.
- **The object converter keeps its converters in a sorted vector,** which is what the `FlatMap` of C++ is. Its list of embedded
  objects to check is taken out of a cell while it changes, because copying one object can add another.
- **`copy_list` uses ranges of `usize`** where C++ has `int`. A table without a group is a panic.
- **`TableView` is typed with cells and must stay in its place,** because its collection parents and iterators point to it. A null
  `IndexPair` writes only the key, the index and the type of its cached value.
- **A handover of a view imports the table once** where C++ does it twice. `distinct` and `limit` pass the descriptor on without
  the temporary object of C++. The aggregates work on `Mixed` values.
- **The versions of a view are taken out of their cell while they are collected.** A view of a query without a table throws the
  same exception as one with a null table.
- **The unwind probe kept a `ChunkStream` on a temporary string,** in the case of a truncated stream. The result depended on
  freed memory (`corrupt` or `unsupported compression`). The string has a name now.
- **`GroupWriter` is typed, with `group_writer/windows.rs` for the write windows and `committer.rs` for `GroupCommitter`.** The
  free chunks by size are a cursor over the `std::multimap` (`rb_tree::Cursor`), so a chunk is found, removed and inserted at the
  same places as in C++. Which chunk is found decides where a node is in the file.
- **The evacuation progress of the group is taken out of its cell while the writer moves data.** Without a limit or a backoff the
  state in the file is cleared, as in C++.
- **`WriteWindowMgr` moves the window that was used last to the front with a rotation.** The maps are used in closures, so that no
  window is used after another one replaced it.
- **`SlabAlloc` is typed. Its vectors are taken out of the allocator while they are used,** so that no reference into one of them
  is alive when a callback changes the allocator. The rings of free blocks are walked with a `Block` handle.
- **A new translation table is only swapped in when there is a place for the old one.** The place is reserved first, which keeps
  the order of allocations of C++. If the new table can't be allocated, the new slab is removed again. C++ keeps it without a
  translation, and reads after the end of the table when that was the first slab.
- **A C++ method that only reads must not write in the port either,** not even for a moment. Threads can call `get_allocated_size`
  and `is_in_sync` at the same time. Taking a vector out of its cell to read it is a write, and two threads then free it. `Member`
  and `VecCell` have methods that only read.
- **The `catch (...)` for "unknown error" when a file is opened is not there.** Nothing in that call throws anything but a
  `std::exception`.
- **`do_free` can unwind,** because the race detector throws. A ref out of range or an inconsistent slab is a panic.
- **`free_block` sets only the ref of a freed block, not its links.** A block that is merged keeps what was in its memory, and a
  later node can have those bytes as padding in the file. Clearing the links changed 5 bytes of the `mixed` trace, and nothing in
  the unwind probe.
- **`Group` is typed, with its parts in `group/`:** table accessors and their recycler, tables, top array, writing, and what runs
  before `main`. Its class objects are Rust statics, except those of the memory streams.
- **A slot of the table accessors is an atomic pointer.** Threads that share a frozen group read it without a lock. The code that
  runs before `main` and the recycler use `OnceLock`, which allocates nothing.
- **The search for `_GLOBAL__sub_I_s2cellid.cc` maps the executable and reads it as a slice,** with checked offsets.
- **`Group::table_name` has no check that the group is attached.** The key is not found then, as in C++.
- **The rules for unsafe code are denied in `lib.rs` for the whole crate.** `bson_regex.rs` was the last file without them. The
  `deny` lines in the other files are redundant now, and harmless.
- **Of the 51 extern declarations of ported functions that are left, 45 are addresses for vtables and type information.** They have no
  signature and are never called from Rust. They go away together with the C++ memory layouts.
- **`Printable` borrows what it prints, with a lifetime.** The compiler checks the byte slices and the values that are printed by
  a function (`Printable::with`). A `StringData` has no lifetime, so nothing checks those yet.

## Comparing files without their padding

- **Every byte of a file has an owner:** the header, a node that can be reached from the top array, a block in the free list, or
  the footer of a file that was written in one go. This holds for the files of all traces and for the old files in the corpus.
- **Only two kinds of bytes depend on the memory of the process before:** the 0 to 7 bytes after the last element of a node, and
  what is left in free blocks. `compare_realm.py --skip-padding` accepts differences there and nowhere else, and
  `make compare-check` tests that by changing each byte.
- **`diff-test` does not use the option yet.** It becomes necessary when objects in memory have ordinary Rust types, because their
  sizes decide which freed memory a node gets. When files differ, the comparison prints the path of the node from the top array.

## Before unit 152: the inline members that only thread_safe_reference.cpp.o defined

thread_safe_reference.cpp is the last object-store unit. Without its object in the hybrid link, 249
header-inline functions that other objects and vtables use had no definition left: weak references
went to address 0, and trace_runner crashed in diff-test. The unwind probe did not see it, because its
own translation unit emits the inlines. These now come from Rust, with the object still linked, so
that the unit itself can be dropped in its own commit.

- **How to find them:** the global symbols that only the unit's object defines (after the ported
  objects and the crate), against the relocations with value 0 in a hybrid trace_runner built without
  it (`readelf -rW`). Of 537 symbols only that object defined, 249 were used elsewhere. The list is
  `/mnt/project-files/tsr-port/inline_symbols_only_tsr_defined.tsv`.
- **Where they are:** next to the type they belong to, as child modules named `header_inline` (lists,
  link lists, link sets, `Set<ObjKey>`, `BPlusTree<ObjKey>`, the collection bases and
  `ObjCollectionParent`), and `src/header_inline.rs` for leaf arrays, buffers, streams and
  `std::shared_ptr`'s release. Each body is the header's.
- **A `.weak` reference in a `global_asm!` and a Rust definition of the same symbol cannot be in one
  crate:** the release build fails with "changed binding to STB_GLOBAL". The weak references in
  c_api/config_weak.s, collection_parent/rtti.s, bpt.rs and object_store/dictionary.rs for these
  symbols are removed.
- **A new Rust reference can pull an old object in.** `_M_release` calls `_M_release_last_use_cold`;
  config.cpp.o was its first definer in link order, and it came back with all its `realm_config_*`
  symbols (duplicates). The cold path is inlined into the Rust `_M_release` instead.
- **libstdc++ 12's `_M_release`** first reads both counts as one 64-bit word: if it is
  `1 + (1 << 32)` it zeroes them and calls `_M_dispose` and `_M_destroy` directly. A single-threaded
  process (`__libc_single_threaded`) decrements without a lock.
- **The control blocks of `clone_collection()`** of a `LnkLst`, a `LnkSet` and a `Set<ObjKey>` need
  their vtables, typeinfo and deleter names: `src/header_inline_rtti.s`, from gen_rtti.py.
- **`Set<T>`'s `CollectionBaseImpl<SetBase>` part is the same for every T:** the exports take a
  `SetHead` view (`SetBase` and `CollectionBaseImpl`). The virtual `update_if_needed()` of a set is at
  byte 0x140 from the vptr, of a list at 0x168.
- **`LnkSet::erase_any` does not update the set first,** unlike the other members; the port keeps that.
  `LnkSet::find_any` of null is `npos`, while `LnkLst::find_any` of null looks for the null key.

## Unit 152: object-store/thread_safe_reference.cpp (milestone 2)

- **The payloads are Rust structs** (`object_store/thread_safe_reference.rs`). No C++ code reads a
  `ThreadSafeReference::Payload`, so its first word points to a Rust `Kind` where C++ has the vptr.
  Each struct has the size of its C++ class (40, 64, 80, 168 and 56 bytes, asserted), so the
  allocations are those of the oracle. `is<T>()` compares the kind instead of a `dynamic_cast`.
- **The order of the C++ is kept:** the realm is copied and its thread verified before
  `operator new` of the payload; `m_payload.reset(p)` stores the new payload before it deletes the
  old one; the payload of `Results` releases its query, ordering, transaction and coordinator in
  that order; argument temporaries of the `Results` constructors are released as GCC does.
- **`Results::import_into` reads the table outside the `try`,** as upstream does: only
  `get_object` and `get_collection_ptr` fall back on `KeyNotFound`. The fallback collection is
  `collection_parent::new_empty_collection`: `Dictionary()`, or `Lst<T>()`/`Set<T>()` for
  `NonObjTypeT`, where a link column is `int64_t` and only the scalars that `switch_on_type` makes
  `Optional` are nullable. The control block is the `_Sp_counted_deleter` of the derived class,
  and `Lst<Mixed>` and `Dictionary` get `enable_shared_from_this`.
- **`refresh_target_realm` catches only `DB::BadVersion`,** around `begin_read`; `read_group`
  runs after the `try`, as in C++.
- **`resolve<std::shared_ptr<Realm>>` moves the realm out of the payload,** so a second resolve
  gets null, as in C++. It does not verify the thread.
- **The destructor leaves the reference without a payload,** so the exported constructors, the
  move assignment and the destructor are safe Rust functions. C++ cannot see the difference.
- The C API and the coordinator now call these functions directly instead of their C++ symbols.
  The unwind probe has a section for every kind: made in and out of a write transaction, resolved
  outside a read transaction, behind the source, and after the object was deleted.

## Random operations through the C API (milestone 3, tests first)

`make api-check` drives lists, sets and dictionaries at random with `migration/checks/c_api/collections_probe.cpp`,
which knows only `realm.h`. It stays valid when a class gets an ordinary Rust type. Each stack also prints the content
of the files that the other wrote. `API_SEEDS=1000 make api-check` runs more; one seed fails the same way each time.

- **First find: `BPlusTree::find_first` checks the index against the size of the leaf.** `ArrayDecimal128::find_first`
  returns 0 for the default value if the width is 0, also in an empty leaf. The port took that as found.
- **Files differ in more than the padding of nodes**, in the oracle too:
  - `ArrayIntNull` with 64 bits takes the address of a local variable as the number that means null. That is in
    columns of nullable integers, and in the seconds of all timestamps, also those that cannot be null.
  - An array with elements of 1, 2 or 4 bits leaves old bits after the last element in its last byte.
  - The file can be bigger than its logical size (slot 2 of the top array), with old bytes there.
  - `clear` of a list of mixed values that has or had a collection loses the node with the keys: it is neither used nor
    free. `realm_tree.py` calls that a lost node, and still compares it.
- **What the probe leaves out, because the C++ code damages memory or aborts** (the port does mostly the same):
  - aggregates of the keys of a dictionary, and filters of them; a `distinct` after `limit 0` on links;
  - getting a list or dictionary where the value is something else;
  - `remove_all` of links to the object that has the collection;
  - moving a collection inside a list of mixed values: it is freed, but still used;
  - links in a collection in a collection, when they are reset or erased;
  - deleting an object when a property of type mixed in the same leaf has a link or a collection.
    `ArrayMixed` keeps an array of keys that can be shorter than the leaf, and erases or inserts after its end;
  - `realm_dictionary_insert` outside of a write transaction: it frees the old value before it throws.
- The C API cannot sort plain values or make them distinct, so only the unwind probe covers that.

`handles_probe.cpp` covers what a handle does: copies, comparisons, thread-safe references, `resolve_in`, frozen copies
and callbacks, with two instances of the same realm and a frozen one. With `automatic_change_notifications` off,
`realm_refresh` runs the notifiers itself, so the output is the same each time. **It leaves out, for C++ bugs:**
- `Dictionary::clear` does not bump the content version. Another accessor of the same dictionary keeps the freed arrays,
  and an insert through it then uses them again (`BPlusTree::create` keeps a root that exists). The file is damaged.
  The probe makes another change after a clear, and reads the size before an insert.
- `Dictionary::insert` creates the empty dictionary before it rejects a key such as `a.b`, with the same result.
- `realm_get_set` for a list of mixed values (or the other way round) gives an accessor of the wrong type.
- `realm_is_frozen` for a handle that was resolved after its object was deleted reads a null realm.
- `realm_equals` and `realm_create_thread_safe_reference` for a handle that is not valid: the exception is not caught.

`objects_probe.cpp` covers objects: creating, finding, reading, writing, linking and deleting them, and what their
handles do. **It leaves out, for C++ bugs:**
- Changing a string, or a mixed value, through a handle outside of a write transaction can free the old value before it
  throws. That damaged the memory in about 1 of 500 runs.
- `realm_get_values` for a property with linking objects crashes.
- A thread-safe reference to an object that was deleted gives a handle without a realm. Later calls do not check that.
  The Rust `Object` does, and reports an error.
- A frozen realm keeps its version only once something is read from it.
- A link in a mixed property to an object that is deleted later damages the memory.
- `realm_get_linked_object` does not check the type of the property.
- `realm_list_get_property` and the same for sets and dictionaries stop the process: they are not implemented.

`notifications_probe.cpp` covers callbacks on objects, lists, sets, dictionaries and results, with and without key paths,
over one or more transactions. It prints everything that the getters for the changes return. **It leaves out, for C++
bugs:** results of a list of plain values whose object is deleted before the notifier runs for the first time.
`ListResultsNotifier` reads a list that is null then. There are at most 5 links in a collection, because the notifiers
follow them four levels deep, and at most 250 operations in a run: with more, one takes minutes in both stacks.

`realms_probe.cpp` covers realms and schemas: up to three realms of one file, all schema modes, schemas that change a
little each time, migrations with renames, first data, compaction, asynchronous writes, conversions, frozen copies and
the callbacks for a realm. **It leaves out, for C++ bugs:**
- `schema_subset_mode` where the file has to be changed. `Schema::copy_keys_from` adds classes and properties to the new
  schema, and the list of changes then has pointers into the vectors from before.
- `realm_update_schema` in the two modes that reset the file: the list of changes points into the schema that was replaced.
- A set or dictionary that becomes nullable, or not any more, and the rename of a collection to a value of the same type.
  `Table::convert_column` only knows lists and values, so it reads the refs as if they were values.
- Asynchronous writes after the file was compacted or reset while it was open: the `DB` opens again without its helper
  thread, and the lock of that is null. Also after a write that is over the limit of versions, which keeps the lock.
- A schema change that is refused while the realm is over the limit of versions: the cleanup throws in a destructor.
- An exception in `realm_scheduler_perform_work`, for example because of a schema that does not fit, stops the process.
- A function for compaction with an immutable realm, and `realm_convert_with_config` with `merge` and no read transaction.
- What needs the default scheduler, which Linux does not have: `realm_get_persisted_schema_version`, and
  `realm_convert_with_path` with `merge`.
- Finding objects by a new primary key in a migration, before the table has it.

The user data of a config is freed in the order of its addresses (`std::map<void*, ...>`), so the probe keeps it in one
array. A synchronous commit inside the callback of an asynchronous write, while another one waits, is a race in C++.
`realm_update_schema_advanced` and `realm_find_primary_key_property` are declared in `realm.h` but have no definition.

## Lists, sets and dictionaries as ordinary Rust types (milestone 3)

`object_store::{Collection, List, Set, Dictionary}` and their C API handles have no C++ layout any more. No C++ code
can use them: the unwind probe makes a `Results` where it had a `List`, and the two probes above cover the rest.

- `Kind` replaces the vtable of the accessors. Only `type_name` (for error messages) used it.
- A handle is `CollectionHandle<T>`: the `WrapC` base with one shared vtable, then the Rust value. The C API still
  tells handles apart by the vtable pointer of `WrapC`, since other handles are C++ types.
- **The gate now ignores unused bytes.** `make diff-test` passes `--skip-padding`. With this change exactly two bytes
  differed, in trace `mixed`: the padding of one array, which holds what the memory had before. The allocations of a
  handle have other sizes than in C++, so the heap has other old bytes. All other bytes, the free list and the file
  size must still be the same, and `make determinism-check` still compares all bytes.
- A `PathElement` can point into itself (short strings), so `results_get_nested` makes it in place.

## Objects as an ordinary Rust type (milestone 3)

`realm::Object`, `realm_object_t` and the references to one have no C++ layout any more.

- **The class is looked up when it is needed.** C++ keeps a pointer into the schema of the realm, which dangles if the
  schema changes. `Object` keeps the table key. Only an error message, a thread-safe reference and
  `realm_get_value_by_property_index` need the class.
- The exception classes of `object.cpp` are gone. The C API shows only the code and the message of an exception, so
  `LogicError` with the same two is enough. `Object::property_for_name`, `validate_property_for_setter` and
  `CreatePolicy` are gone too: only the C++ object accessor used them.
- `_realm_object_from_native_copy` and `_move` take what `_realm_object_get_native_ptr` returned. They cannot take a C++
  `Object`. They still check the size, which is the same as before (0x68).

## Notifications as ordinary Rust types (milestone 3)

`CollectionNotifier` and its subclasses, `NotificationToken`, the change sets, `IndexSet`, `CollectionChangeBuilder`,
`DeepChangeChecker`, the observers of the transaction log and the handles of `c_api/notifications.cpp` have no C++ layout
any more. About 730 unsafe functions went away. Units 104, 109, 124 and the other notes on these files describe the code
from before.

- **One `Notifier`, and the trait `Source`** for what differs between an object, a collection and results, instead of a
  base class with virtual functions. What the worker uses is in one mutex (`Worker`), what the thread of the realm
  takes over in another (`Delivery`). In C++ comments say which thread can touch which member.
- **An exception that leaves a callback poisons a `Mutex`.** That is allowed here, so use `collection_notifier::lock`.
- `Results`, `Object` and `Collection` hold an `Option<NotifierHandle>`, which unregisters the notifier when it is dropped.
- **Gone: `SectionedResults`, `RealmCoordinator::on_change` as a C++ symbol, and the `BindingContext` observers**
  (`get_observed_rows`). They cannot be reached from `realm.h`. The unwind probe no longer tests notifiers.
- **The port differs from C++ in two cases that damage memory or lose changes there:**
  - `IndexSet::count(start, end)` leaves out the last chunk if `end` is inside its first range. That needs more than
    256 ranges.
  - `create_key_path_array` with a class key that is not in the schema reads past the end of the schema. The port throws.
- Which one of several equal elements counts as moved depends on the order that `std::sort` gives to equal keys. So the
  builder calls the real `std::sort`.
- `CO_NOTIFIERS` in the coordinator is C++ memory of a fixed size that holds the Rust `Notifiers`. An assertion checks
  that it fits.

## A random query probe (milestone 3, query side, tests first)

`migration/checks/c_api/query_probe.cpp` runs random query strings through `realm_query_parse`, with the same command line
as the collections probe and in the same `make api-check`. Its class `Q` has a column of each type, lists, sets,
dictionaries and links; class `T` links to `Q`, so `Q` has backlinks. A seed picks which columns of `Q` have a search
index and whether `T.text` has a full-text index. Each query prints its description, count, first object, the objects
found, an aggregate of a column; the results are then sorted, made distinct, limited and filtered again through the API,
and `realm_query_append_query` and `realm_query_parse_for_list` get their turn. Writes come in between. Every 100
operations each object must be found by `==` on each indexed column, which shows an index that has lost an object.

- **Function arguments are evaluated right to left by GCC.** `Schema(unsigned(setup.next()), setup.one_in(2))` took the
  second random number for the index bits, so the printed bits were wrong. Evaluate into locals first.
- **A crash can depend on the path of the file.** The heap differs with its length, so a crash that comes from C++ reading
  memory it should not read can go away when the same seed runs with another path. Reproduce with the path that
  `api_check.py` uses.
- **What the probe leaves out, because the C++ code crashes, asserts or reads memory it has not set** (the port does mostly
  the same; the hybrid sometimes panics on a Rust bounds check where C++ reads past the end):
  - a link compared with an indexed property of any type: `Mixed::get_index_data` asserts;
  - `LIMIT(0)` and then a sort or distinct: the sorter reads an empty list of columns;
  - `==[c]` and `!=[c]` on an indexed property of any type: `MixedNode<EqualIns>` reads a leaf it has not set up;
  - a predicate of `Q` appended to a query of `T`: the parser accepts `@links.T.qs` there, and the description crashes;
  - an integer literal in the list after IN for a column of floats or doubles: it matches every object;
  - IN inside of an OR, for most types: the query of the OR is left broken, and the next `Query::Or()` crashes;
  - a float, double or decimal written to an indexed property of any type: `StringIndex::set` keeps the old entry when
    the new value equals the old one (1.5 as a float and as a double), though the index key has the type, so the object
    is no longer found and erasing it reads past the end of the list of keys;
  - a null bound of BETWEEN: it is read as a number or a timestamp from memory that the null value does not set.
- Known, but left out of the probe: `d IN {1}` with an integer literal matches every object, in both stacks (see the
  exclusion above). `realm_query_delete_all` is declared in `realm.h` but has no definition, so the probe deletes through
  `realm_results_delete_all`.

## Query with typed fields (milestone 3, query side, step 1)

`realm::Query` and `realm::QueryGroup` are now `#[repr(C)]` structs in `query/q.rs` with named fields. The size (0x88)
and layout stay the same as GCC's, so C++ code and the unwind probe that still hold a `Query` by value keep working.
`qp(q)` turns the `*mut u8` of the C++ calling convention into `*mut Query`. The `Q_*` and `G_*` byte offsets are gone, and
every offset is asserted with `offset_of!`. `table_view.rs` and `query/inline.rs` read `m_table`, `m_view` and
`m_source_table_view` through the struct.

- `m_pending_not` is a `bool` now. The vector of groups is still filled with zero bytes (`emplace_back`), which is a
  valid `false`.
- The move constructor used to copy the bytes from `m_groups` to the end in one call. It now copies field by field,
  which writes the same bytes.

## ParentNode with typed fields (milestone 3, query side, step 2)

`realm::ParentNode`, the base of every query node, is a `#[repr(C)]` struct in `query_engine.rs`: `vptr`, `child`,
`children`, `condition_column_key`, `dd`, `dt`, `probes`, `matches`, `table`, `cluster`, `state`. It is still 112 bytes,
with every offset asserted against the layout probe. `pn(p)` casts a node pointer of any class to its base fields. The
`PN_*` byte offsets are gone. The subclasses keep their own offsets for now and get structs next. In `parser/` the
`PN_*` names stand for the parser's `PathNode` and are not related.

## NOT, OR and expression nodes and the index evaluator with typed fields (milestone 3, query side, step 3)

`NotNode`, `ExpressionNode` (both in `query_engine.rs`) and `OrNode` (`query/or_node.rs`) are `#[repr(C)]` structs
that start with `base: ParentNode`. `IndexEvaluator` and `std::optional<IndexEvaluator>` (`OptIndexEvaluator`, with the
`engaged` flag after the 64 bytes) are structs too. `notn`, `exn`, `orn`, `iev` and `oiev` cast the pointers. Every
offset is asserted. The `shared_ptr` of `m_index_matches` is two fields (`index_matches`, `index_matches_cb`), because
the code sets and releases them separately. `OrNode` keeps `m_start`, `m_last` (`StdVec<usize>`) and `m_was_match`
(`BitVec`) as libstdc++ types. They are allocated as C++ allocates them, so the allocation order does not change.

## The query sections of the unwind probe moved to the C API probe (milestone 3, query side)

The unwind probe's `query_engine`, `query_expression`, `query` and `c_api_query` sections are gone. They built
`Query` objects and nodes in C++ and logged their allocations, so they would block giving those classes Rust layouts.
`query_probe.cpp` covers the same ground through `realm.h`, and it now also exercises
`realm_get_backlinks`, `realm_query_parse_for_set` (a new set of links `lset`), `realm_results_is_valid`,
`realm_results_find_object`, `realm_results_get_query` and `realm_results_resolve_in` on a frozen realm. Of the
`realm_*` functions that `c_api_query_checks` called, every one is now called by some C API probe.
`driver_checks` stays for now, with its helpers `qe_run` and `qe_parse`. Its fixed query strings cover parser errors on
a schema of its own, and it goes when the parser's types change.

## Exports that nothing links to any more (milestone 3, query side)

After the query sections left the unwind probe, 321 of the C++ symbols that the query side exports from Rust
(`query*`, `parser/`, `sort_descriptor.rs`, `table_view.rs`) had no reference left. The check: every undefined symbol
of the C++ objects that are linked (the hybrid's archives, `trace_runner`, the unwind probe and the four C API probes,
built with their own flags, since inlining decides what they reference), plus every symbol named in a `.quad`, `.weak`,
`.set` or `link_name` in the crate. A symbol that appears in none of them was unexported. The Rust function went too
when nothing in Rust called it (137), and it stayed as an internal function when Rust code calls it (184). Removing
them left 18 items unused (vtable markers, `extern` declarations, destructors), which went as well.
`query/exports.rs` and `parser/qe/exports.rs` are generated: a later run of their generators needs a symbol list
without these names.

## The TableView, DescriptorOrdering and Results sections of the unwind probe moved to the C API probe

`sort_descriptor_checks`, `table_view_checks` and `results_checks` held `TableView`, `DescriptorOrdering` and `Results`
objects by value in C++, so they would block giving those classes Rust layouts. `query_probe.cpp` now also:

- keeps up to three results (`realm_clone`) and reads them again after later changes (`held`), which makes the C++ code
  bring a view up to date, sort and distinct it again, and drop objects that were deleted;
- makes results of a collection of one object (`realm_list_to_results`, `realm_set_to_results`,
  `realm_dictionary_to_results`). Results of objects go through the same sort, distinct, limit, filter and
  snapshot steps as query results. Results of primitive values print each value (`realm_results_get`), find the first
  one (`realm_results_find`) and aggregate (the column is ignored for those);
- passes results through a thread-safe reference (`realm_create_thread_safe_reference`,
  `realm_results_from_thread_safe_reference`).

The sections' own helpers (`sd_show`, `sd_try`, `tv_aggregates`, `tv_keys`, `tv_opt`) went with them.

## The last Query, TableView and Results values left the unwind probe, except in `driver_checks`

The unwind probe no longer holds a `Query`, `TableView` or `Results` by value outside `driver_checks`. Cases were removed
from five sections:

- `transaction_checks`: `import_copy_of` of a query and of a view;
- `index_checks`: three counts;
- `to_json_checks`: the `find_all_*` and `get_sorted_view` views and `where(Dictionary)`;
- `table_checks`: two index counts of a list of strings and the sorted views of a link list;
- `thread_safe_reference_checks`: the whole section, and the `results_of` helper with it.

The query probe now opens a second realm of the same file (`other`). It resolves the thread-safe references of results
there half of the time, and it passes a realm through a reference at the start.
It found one more crash of the C++ code: `>=` the smallest integer, or `<=` the largest, parses to TRUEPREDICATE, and
`Query::Or()` crashes when that is the first operand of an OR. The generator makes those `>` and `<`.

## The realm and schema sections of the unwind probe are gone (milestone 3)

The sections `class`, `weak_realm_notifier`, `external_commit_helper`, `object_schema`, `schema`, `object_store`,
`shared_realm`, `realm_coordinator` and `c_api_{config,object,realm,schema}` of the unwind probe read the C++ layout of
`Realm`, `RealmConfig`, `Schema` and `RealmCoordinator`, or logged their allocations. `realms_probe.cpp` covers these
through `realm.h`. It now also reads and writes every property of a config, says which function a user code error comes
from, and has a pair of realms with automatic change notifications, for the listener thread. When that thread calls is
not known, so this part prints only how many objects came, and checks the changes itself.

The `thread_safe_reference` section went too: it had `Results` in it, and the query probe covers the references. No
section opens a `Realm` any more. A new one must do that with `realm_open` and `_realm_get_native_ptr`, and use no more
than the pointer.

Nothing covers sort and distinct of a list or set of plain values any more, because the C API cannot reach them:
`realm_results_sort` and `realm_results_distinct` put their text into a query on the table of the results, and these have
no table (error 2015).

277 exported names in `object_store/` and `c_api/` had no reference left (same check as in the section above). They are
internal functions now, or gone if Rust does not call them. The modules in `lib.rs` are `pub(crate)` now. While they were
`pub`, the compiler took every `pub` function for used, and it did not report one that nothing calls.

## Schemas as ordinary Rust types (milestone 3)

`Schema`, `ObjectSchema`, `Property` and `SchemaChange` are ordinary Rust types (`object_store/{object_schema,schema}.rs`,
both without unsafe code). `object_store/object_store.rs` reads and changes a file with them. What to know:

- A name (`Name`) keeps a NUL after its bytes, because the C API gives out pointers to the names of the realm's schema. They
  are valid until the schema changes, as in C++.
- `Realm`, `RealmConfig` and `RealmCoordinator` still have their C++ layouts, and hold a `Schema` or `Option<Schema>` in the
  bytes where the C++ class has its vector. Zeroed memory is not `None`: whatever makes such a class must write it.
- `std::unordered_set<std::string>` decides the order in which `Schema::validate()` and `compare()` treat embedded orphans,
  and that order reaches the file. `NameSet` has the same order (its test has orders that libstdc++ printed).
- `std::sort` puts equal names in an order that the error messages show, so `std_sort` sorts them.
- `realm_schema_t` owns its schema or borrows that of a realm. The handle that a callback gets borrows it, and
  `realm_clone` of it makes a copy.
- The schema exceptions of C++ (`SchemaMismatchException` and so on) are `LogicError`s with the same code and message. The C
  API shows nothing else of them.
- Sort and distinct of `Results` by the names of properties are gone: the C API puts them into a query text instead.
- The unwind probe's section on `c_api/util.cpp` does not log the allocations of handles any more, because those of a schema
  are different now. It still tests what the functions give and the errors.
- `realm_set_find` and `realm_set_erase` catch the exact classes `NotNullable` and `PropertyTypeMismatch` in C++, so throwing
  their base class there was a bug that only the random tests of sets found. The check now returns why a column cannot have a
  value, and nothing is thrown and caught. Before an exception gets a simpler class, look for its `_ZTI` name in the crate.

## The settings of a realm as an ordinary Rust type (milestone 3)

`RealmConfig` is a Rust struct (`object_store/shared_realm/config.rs`), and so are `realm_config_t` and `realm_t`. What to know:

- `Realm` and `RealmCoordinator` still have their C++ layouts. They hold a `RealmConfig` in the bytes where C++ has its own.
- The functions of the user are `Arc<dyn Fn>`s. `realm_config_t` frees their `userdata` itself, once for each `userdata`
  address, also if two functions share it.
- The options that the C API cannot set are gone: sync, audit, a realm in a buffer, `clear_on_invalid_file`.
- The config of a new realm is copied, because the C API can open several realms with one config.

## The callbacks and the queues of a realm as ordinary Rust types (milestone 3)

`object_store/binding_context.rs` has the callbacks of a realm, and `callback_registry.rs` their order and tokens.
`AsyncQueues` (`shared_realm/writes.rs`) has the asynchronous writes and commits. What to know:

- C++ drops the callbacks of a closed realm from the last to the first, and the user sees that order when `userdata` is freed.
- A callback can add and remove callbacks. New ones run in the same round, as in C++. The registry is never borrowed
  while the user's code runs, which also holds for the function that frees `userdata`.
- `BindingContext` has only what the C API uses. Its other functions do nothing there, so nothing calls them any more.
- A callback token has a weak pointer to its realm. In C++ it has the address of the `realm_t`, so releasing that first
  was a use after free.
- If a realm without a read transaction is notified, C++ reads through a null pointer to find its version. Here it has none,
  so callbacks for a refresh wait.
- `UniqueFunction::new` and `UniqueFunction::once` make a C++ function object from a closure. No vtables by hand any more.

## Results exports that nothing links to any more

With the Results and thread-safe reference sections gone from the unwind probe, 58 exports of
`object_store/results/*`, `object_store/thread_safe_reference.rs`, `sort_descriptor.rs` and `table_view.rs` had no
reference left (same check as before, now with the six C API probes). 34 functions went, 24 that Rust calls stay
unexported, and 21 items that this left unused went too, with their imports.

## The scheduler, the realm and its coordinator as ordinary Rust types (milestone 3)

`Scheduler` is a trait (`object_store/scheduler.rs`), `Realm` a struct behind a `RealmRef` (`object_store/shared_realm.rs`), and
`RealmCoordinator` a struct in an `Arc` (`shared_realm/coordinator.rs`). References for other threads are Rust structs too. No
C++ class of the object store that is about a whole realm is left. What to know:

- A `RealmRef` is still a `std::shared_ptr` block, because `Results`, which have their C++ layout, copy the pointer.
- The thread that waits for new versions owns what it uses (`Shared`), not the coordinator. So the coordinator can be dropped on
  every thread, also on that one.
- What several threads read in a frozen realm is in a `SharedCell`, which is a lock around a value that is copied out.
- A realm is dropped on its own thread: a function for the scheduler moves its `RealmRef` out when it is called. Realms that the
  coordinator finds are declared before the lock guard, so that no realm is dropped under the lock.
- The entry points of the C API copy the `RealmRef` before they call something that can call the user, who can release the
  handle in the callback.
- `Realm::delete_and_reopen` closes the database first, which throws if other realms still read. The coordinator must keep its
  database then. The random test of realms found this.
- `realm_equals(a, b)` for schedulers calls the user's function with the data of `a` first.
- C++ stops the process if a reference to a closed realm is resolved, so `realms_probe` does not do that. A second
  `realm_from_thread_safe_reference` of one reference gives an error here, where C++ reads a null pointer.
- The functions for audits and for sync are gone, because the C API cannot reach them. At the start of the process nothing is made
  for the coordinators any more, so the unwind probe does not compare the allocations from before `main` now.

## Storage exports that nothing links to any more

The hybrid has no realm-core C++, so a C++ name is only needed if the unwind probe, `realm.h`, a vtable in an `.s` file, or a
Rust `extern` block has it. In the storage code about 1,500 names had none of these. Their functions are deleted, or are ordinary
Rust functions now if Rust calls them. The names of type information (`_ZTI`, `_ZTS`, `_ZTV`) stay: a `catch` compares them.

- A Rust function that is called through a vtable keeps `extern "C-unwind"`. One that is `extern "C"` keeps it too, because that
  stops the process if something is thrown, as `noexcept` does.
- `lst/exports.rs`, `bpt/exports.rs` and `collection_parent/exports.rs` are edited by hand from now on. The scripts that made them
  needed the names in the oracle's object files, and are deleted.
- Whole features went, because `realm.h` cannot reach them: the switch that turns off fsync, waiting for a change of a `DB`, and
  sync agents. The Rust API can bring back what it needs from the history of the repository.

## `driver_checks` moved to the query probe: no Query is held in C++ any more

The unwind probe's `driver_checks` (with `qe_run` and `qe_parse`) was the last code that held a `Query` by value in
C++. Its fixed query strings now run in `query_probe.cpp` (`fixed_queries`), on `Q` after the first objects are made in
every seed: one for each part of the grammar (literals of every type, aggregates, subscripts, dictionaries, backlinks,
SUBQUERY, SORT, DISTINCT, LIMIT) and one for each parser error, plus five with arguments (the wrong type, out of range, a
list for `==` and IN, and an argument as a list index). Each prints its description and count, or the error.
They leave out what the C++ code does not survive with a search index: `==[c]` on an indexable column, and a link
compared with `mixed`. Not moved: key path mappings (the C API builds them from the schema), `query_parser::parse` on
its own, and the accessors of `NoArguments`, which the C API cannot reach.

## Random operations on large content and on documents

Two more probes know only `realm.h`, so that the storage classes can become ordinary Rust types. `storage_probe.cpp` makes
tables, lists and texts so large that they need many nodes, and keeps old versions, compacts, copies, encrypts and reopens the
file while it changes. Every hundredth run (seed 7, 107, ...) has a list of a million numbers and a table of 75,000 objects, for the
third level of the trees. `documents_probe.cpp` has JSON, nested and embedded values, full text search, migrations, and
two files that are merged into each other. One run in eight prints the log messages about objects.

- **The port had one mistake that they found:** the messages about tombstones had the level `warn`, not `debug`.
- **What the probes leave out, because the C++ code damages memory:**
  - An index of mixed values is not updated if the old value equals the new one but has another type (1 and 1.0). The next
    erase then looks for a value that is not in the index.
  - `Obj::set(col, Mixed(list or dictionary))` calls `ArrayMixed::set_key` without `ensure_keys`, so the array of keys ends at
    that object. `ArrayMixed::insert` and `erase` for an object further back then write outside of it. That is the most
    likely of these to happen in an app: a list in a mixed property, and later a new object.
  - `Table::set_nullability` for a set or dictionary (`Table::convert_column` asks only for `is_list()`) reads the refs of the
    collections as plain values.
  - A migration that makes a text property full text indexed gives it an index of the other kind
    (the last `AddIndex` in `object_store.cpp` ignores `op.type`).
  - `Cluster::insert_column` for a list, set or dictionary does not fill a gap before it, unlike `do_insert_column`. A new
    tree for tombstones in a table with a gap (after `set_nullability`) then has a write outside of the node.
  - `Mixed::to_string` of a binary reads before `hex_chars` for a byte from 0x80. The port writes the right digit there.
- **Also left out:** changing the type of a property together with its index, or whether it can be null together with its
  index, fails with "Invalid column key". `realm_convert_with_path` with an existing file stops the process on Linux,
  because C++ has no scheduler to make there; `realm_convert_with_config` works.
- A merge adds the elements of a list in a mixed property to those that are there, so they double each time.

## The search index as Rust types

`StringIndex` is a root node (`ArrayCell`) and the column that it is for. The virtual `SearchIndex` and the templates for the kinds of
search are gone: `find.rs` has one function that looks up the entry for a value, and each search does the rest with that entry.
- All changes go through `Node`, which is one node with the column. The order of the changes is that of C++, because the order in which
  nodes are allocated decides where they are in the file. So a new key goes in before the node for the rest of the string is made.
- A node keeps an array of keys in its first slot. A slot is a tagged object key, a list of object keys, or another index.
  The last two are both refs: the context flag in the header of the node tells which one it is.
- The keys are signed 32-bit numbers, so a string that starts with a byte from 0x80 comes before the others. A search for all strings
  with a prefix has to calculate its range in the same way.

## Where the port no longer damages what C++ damages

The port first did the same as C++ in these places, or stopped the process there with an assertion. Now it does what C++
means to do. The bytes of the files change only where C++ writes outside of an array.

- **A list or dictionary in a mixed property, and then a new or deleted object further back.** `ArrayMixed` can have fewer keys than
  elements. An element after the end of the keys has none, so `insert` adds a 0 at the end, `erase` does nothing, and `move`
  copies a 0. Making the array of keys one longer in `insert` is what C++ does too, but there the new last element has what
  was in the memory before. Mostly that is 0, sometimes an old key. The `objects` probe found such a file, so it no longer
  creates objects of a class after one of its mixed properties has had a list or dictionary.
- **A migration that makes the elements of a set or dictionary optional** (`Table::convert_column`). Sets are now copied like
  lists. Dictionaries are moved, because their values are mixed values anyway. The new column also keeps the type of the
  keys, which C++ sets to 0.
- **A new column for a collection after a gap** (`Cluster::insert_column`), such as in the tree for the first tombstone of a
  table after such a migration. The gap is now filled for collections too.
- **`Dictionary::clear` with a second accessor of the dictionary.** C++ does not tell the others that the content changed, so they go on
  with the freed nodes. The port does. And a tree or dictionary that is created never keeps the nodes of an old one.
- **A string of more than 200 bytes for the index of a list of strings, or a word of that length for a full-text index.** The error
  that it is too long comes at the last level of the index in C++. The first level then has a key without a slot, so that every
  later change of the index writes to the wrong slot, or past the end of the array. `Lst::set` has also removed the old string from
  the index by then. The port checks the length before it changes anything. The `realms` probe found this in 1 of 1,800 runs. It now
  has only short strings in such a list, because the transaction can go on after the error.
- **A full-text search for the start of a word, when a word in the index ends with a level** (`helpe*` and the word `help`: a level is for 4
  bytes). C++ takes the key of the object for the ref of the next level, and reads the memory there. The port finds nothing there.
- **An insertion into a new nested list or dictionary that fails,** because of an index that is too large or a link to an object that does
  not exist. `ensure_created` has made the root by then, and its ref is written to the collection around it. C++ tells the other accessors
  of that only at the end of `insert`. So the list around it goes on with old nodes, and the next change damages the file. The
  `collections` probe found this in 1 of 2,000 runs, and now makes no such mistake. The port tells the others when the root is new.
- `repairs_probe.cpp` does all this at random. Only the port can run it, so it has its own model of the content. `api-check` then
  checks that no node of the file is used twice or lost, and that C++ reads the same content in it. Without these changes
  each of 20 seeds stopped the process.
- **Two things in the index of a list of strings are wrong in C++ but damage nothing,** so the port does the same. A string that the
  list has already is added again if the object is the last one with that string, and only one of the two entries goes away
  later. And a search for a string also finds an object that only has another string with the same first 4 bytes, if no other
  object has one. `repairs_probe` avoids both, and also searches for whole words in a full-text index, which have the second problem.
- **Setting a mixed or decimal property to a value that is equal but not the same** (-0 and 0, or 10 and 1.0e1) changes nothing. That is
  how realm-core works, so the probe has only one form of each value.

## The query probe covers geoWithin, public names and strings that do not parse

The unwind probe's `keypath_mapping_checks`, `query_flex_checks` and `query_bison_checks` are the last sections that
reach the parser directly. Before they go, `query_probe` runs fixed queries over a new class `G` (with an embedded
`Loc` of `type` and `coordinates`) once per seed:

- geoWithin with circles, boxes and polygons with holes, written as text. The C API has no geospatial argument
  type, so `loc GEOWITHIN $0` only reaches the "no arguments" error. Points that are not points (no location,
  another type, one or three coordinates) are in the data.
- Rings that `parse_ring`/`parse_polygon` turn away: not closed, too few distinct vertices, crossing edges, a hole
  outside the shell, a duplicate edge, a coordinate out of range. The grammar has no sign on an integer inside a
  shape: `geoBox([-180, -90], ...)` is a syntax error, `[-180.0, -90.0]` parses.
- `n` and `loc` have the public names `num` and `where`; the description prints the internal names.
- About 40 strings that do not parse: unterminated strings and escapes, missing operands, bad SORT/LIMIT/DISTINCT,
  bad literals. `num => 1` parses as `n > 0`, and `@links.G.loc.num > 0` fails with code 2015 and the message
  "null" in both stacks.

## TableView: one typed lifecycle instead of four copies by byte offset

`TableView` was built, copied, moved and destroyed in four places: query/inline.rs (copy, from a query, destructor),
results/helpers.rs (default, from a query, move assignment), results/core_impl.rs (from a table, move constructor),
each writing fields at `L::TableView_*` offsets. Only Rust reads the layout now (trace_runner and the probes use the C
API, and no linked C++ object touches a `TableView`), and unused bytes may differ, so the order of stores and of
allocations no longer has to match C++. All of them are now `TableView` methods over its typed fields:
`construct_default`, `construct_for_table`, `construct_from_query`, `construct_copy`, `construct_move`,
`move_assign`, `destroy`. The old names are thin wrappers for the callers that still pass raw pointers (Results, which
holds the view at `R_TV`, comes next). `DescriptorOrdering::move_assign` deletes the old descriptors. Stack views are
`MaybeUninit<TableView>`.

## The unwind probe is gone

`unwind_probe.cpp` called the C++ functions inside of realm-core, read C++ objects and logged allocations. So every class
that it touched had to keep its C++ layout, and every function its C++ name. Now the random tests of `api-check` cover the
same code through `realm.h`, and the probe is deleted with all that only it used.

- `interface_probe.cpp` is new. It has what no other probe had: errors (also ones that C++ code of the user throws through
  Rust frames), the log and its levels, copies and comparisons of all kinds of handles, aggregates, and reading by index.
- **What `realm.h` has but no probe can call:** `realm_list_get_property`, `realm_set_get_property` and
  `realm_dictionary_get_property` stop the process ("Not implemented yet"). `realm_scheduler_make_default` and
  `realm_get_persisted_schema_version` need a scheduler of the platform, which Linux does not have.
- **More mistakes in C++ that the probe stays away from:** `realm_get_value_by_property_index` checks no index, and does not
  set the type of the value for a set (the port gives an error, and null). A schema from `realm_get_schema` points into its
  realm, so copying it after that realm is gone reads freed memory (the port keeps the schema alive).
- **Code that is gone because nothing can reach it without the sync client:** BSON, the C++ name table of the error codes,
  zlib compression, and small tools (command line, resource limits, random numbers, timestamps in the log).
- `realm_set_json` has a new parser in safe Rust (`json.rs`). It accepts the same documents as nlohmann::json with the same
  values. The old one also made the same allocations and error messages, which nobody could see: the only error is "Illegal json".
- **A C++ name is needed only if** `realm.h` has it, a vtable or an `extern` block in the crate has it, or one of the 32
  objects from S2 and the decimal library needs it: `LogCategory::query`, `File::get_file_pos`, `File::seek`, `File::write`,
  `Mutex::init_failed`, `Mutex::lock_failed`, `Mutex::destroy_failed`, `Logger::get_default_logger` and `util::format`. Without
  one of these the linker takes members of `librealm.a`, which then define names twice.
- **The probes compare what every commit reserved in memory.** `DB` moves data from the end of the file when it can become
  smaller, and stops after an amount of work that depends on the size of all nodes that the commit made, also of those that
  are gone again. A node with too little room thus gives the same file almost always, and another one in about 1 of 200 runs
  of the `storage` probe. The sizes are in a debug message ("Commit of size"), so the probes print the sum.

## Arrays, trees, tables, cluster trees and history without virtual functions

These classes no longer start with a pointer to a C++ table of functions, and the tables and their type names are gone. What C++
chose through the table is now an `enum` or a trait: the width and kind of an array, the class of a leaf, the parent of an array
(one table for all), the history of a file.

- **How much room a node gets is part of the file.** An array that grows through a leaf class of C++ does not always ask for the
  same capacity as one that grows through `Array`: a decimal array always reserves 16 bytes per element. The file is almost always
  the same with the wrong capacity (see "The probes compare what every commit reserved in memory"), so compare the commit sizes.
- **An array operation that changes nothing can still copy the node**, because C++ calls `copy_on_write` before it looks. Leaving
  that out changes the refs of the file.
- **Allocating a node must also refresh the width that the accessor keeps.** With the table this was one store; now it is easy to
  forget, and the next read uses the old width.
- **`File::Streambuf` was still C++.** Its functions came from the S2 objects, whose compiler had made a copy of them. They are
  Rust now (`file_stream.rs`), so the linker cannot choose the copy in `librealm.a` and take more of it.

## Results is a Rust struct

- `object_store/results.rs` defines `Results` as a `repr(C)` struct of typed fields (`SharedPtr`, `Query`,
  `TableRef`, `TableView`, `DescriptorOrdering`, `StdVec<usize>` with its engaged flag,
  `Option<NotifierHandle>`, the mode, policy and version words, and the iterator and mutex pointers). The
  `R_*` offset table is gone. `rp(r)` turns a `Results*` into a pointer to the struct, and `field!(r, name)`
  gives the byte pointer of a member for the functions that still take one (the Query and TableView C++
  member functions).
- No C++ code reads a `Results` any more (the C API handle `realm_results` is Rust, and the probes use the C
  API), so the layout no longer follows GCC's: the `m_object_schema` slot is dropped, since nothing in the port
  ever fills it (it was always null), and the notifier takes one word instead of two. The struct is 0x2c0
  bytes instead of 0x2d0; `ResultsHandle` takes its size from the struct. Heap blocks of other sizes change only
  unused bytes of the file.
- Constructors write each field once through `&raw mut` (`ptr::write`), never by assignment: an assignment
  would drop the garbage that the storage held before. Copy and move are member by member as in C++; the
  shared pointers are copied with `SharedPtr::clone` and released by dropping the field, which is what
  `sp_add_ref` and `sp_release` did by hand.
- `DescriptorOrdering::take()` is the move constructor: a new ordering that takes both vectors.
- `TableView::destroy` hands the ordering's destructor a pointer that is not derived from a shared borrow,
  since the destructor writes the vtable.

## Results no longer sorts plain values itself

- `ensure_collection` (C++ `Results::ensure_up_to_date`, collection mode) ended with `m_collection->distinct()` or
  `sort()` on the list indices of a collection of plain values. No caller can get there with a sort or a distinct:
  the C API builds both from a string that it parses against `get_table()`, and a collection of plain values has no
  table, so `realm_results_sort` and `realm_results_distinct` fail before an ordering exists. Those calls are deleted.
- A limit does get there (`realm_results_limit` on such a collection). Upstream then leaves `m_list_indices` as it
  was, empty the first time, so the limited results are empty. The port keeps that.
- The notifier of such results had the same dead branch, so the `sort()` and `distinct()` of all collections are gone. Only the
  copy of a set to another file used one, and a set is in order already.

## Collections are `Arc<dyn CollectionBase>`

Lists, sets and dictionaries are Rust structs behind the traits `CollectionBase`, `ListBase`, `SetBase` and `CollectionParent`
(`collection/base.rs`). `std::shared_ptr` and `std::unique_ptr` to one are both `CollectionPtr = Arc<dyn CollectionBase>`, and
`collection_parent.rs` has the functions that make one for a column.

- **Results calls the aggregates**, so they are part of the trait, as one function with `Aggregate::{Min, Max, Sum, Avg}`. For a
  dictionary C++ stops the process there; the port gives no value.
- `Dictionary` had an adapter object that shows its keys as a collection. It is now the struct `Keys` in
  `object_store/dictionary.rs`.
- **The list of a `Mixed` list property is not the parent of the collections in it; a copy of it is.** `weak_from_this` is empty
  there, because the `shared_ptr` comes from a `unique_ptr` to the base class. The copy writes the ref of a nested collection, and
  the list itself can read an old one after that. When a nested list then becomes a dictionary, C++ does not free the old nodes, so
  the commit is larger. Seed 206 of the collections probe with 1200 operations shows it.
- **`ObjList` still has a table of functions** (`ObjListPart`), because the query code calls it through one.
- **Deleting an exported name can leave a table of functions that refers to it.** The assembler takes that, and the linker only
  complains when something needs the table. So after deleting names, link a program and look at every missing one.

## The group, the allocators and the file writer have no C++ function tables

- **There are three kinds of allocators** and nobody can add one, so `AllocatorKind` (`alloc.rs`) is an enum and `Allocator` matches
  on it.
- **What writes nodes is an `ArrayWriter`** (`output_stream.rs`): a stream for a copy of a file, `GroupWriter` for a commit.
- **A `Group` is always a part of a `Transaction`**, so it has a pointer to it in the place of virtual functions. A write of a whole
  file takes a `HistoryPart` in the place of the `TableWriter` classes.
- **A `Group` starts with an `ArrayParent`.** The top array of a table has the group as its parent, and a table finds its group with
  that pointer. Without it the first commit jumps to an address in the data of the group.
- **The order in which static objects are made does not matter any more.** `group/startup.rs` copied it from C++, because it changed
  what the heap returned later, and only unused bytes of the file depend on that.
- The log of a backup gets one write for each line now. C++ wrote each part of a line on its own; the file has the same text.
- `utilities.rs` does not ask the processor for SSE and AVX any more, because nothing used the answer.

## The logger is a Rust struct

`Logger` (`logger.rs`) has its thresholds in an `Arc`, which a logger and everything made from it share, and an `Output`: stderr, a
callback of the user, or a database with its number. `LogCategory` (`log_category.rs`) is an enum.

- **S2 has its own loggers.** `base/logging.h` makes a `CategoryLogger` in each file of S2 at its first message. It keeps the logger that
  was the default one then, also after the default changes. `s2/log.rs` does the same. `query_probe.cpp` has polygons with errors that
  check it.
- **S2 also needs `File::write`, `seek` and `get_file_pos`, `Mutex::init_failed`, `destroy_failed` and `lock_failed`, and
  `util::format`.** Nothing in the crate calls the C++ names, so they look unused.
- **The function that frees the data of a log callback runs at exit**, through `atexit`, because Rust drops no statics.

## The small function tables: write monitor, tokenizer, commit thread

- **`VersionManager` and its two C++ subclasses are one struct** (`db/shared.rs`), with an optional file mapping. What pages of a file
  ask before they read or write is a `WriteMonitor`, which holds the manager weakly, as C++ does with its raw pointer.
- **`tokenizer.rs` is safe Rust** on byte slices, so its unit tests run now. The set of tokens is a `BTreeSet`, in the same order as
  `std::set<std::string>` (bytes without a sign).
- **The thread for asynchronous commits is a `std::thread`** and its queue a `VecDeque`. The helper stays in its box, because the
  thread has a pointer to it; the destructor waits for the thread.
- **Nothing sets the cascade notification handler of a group** (only tests of realm-core do), so it is deleted, with the list of links
  to nullify. `array_backlink.rs` still read it at the C++ offset in the group, which has a Rust layout now, so it read another field.
  Before a layout changes, search for its offsets (`L::Group_m_`) in the whole crate, not only for uses of the type.

## format-compat ignores unused bytes too

`make format-compat` compared upgraded files with every byte, while diff-test and api-check use `--skip-padding`. The two failures
that it had (4 bytes of `test_backup-olden-and-golden` on GitHub, 2 bytes of `test_upgrade_database_4_22` on one machine) were in the
padding of a node, which depends on what the heap had there. It uses `--skip-padding` now. `harness/realm_tree.py` with the
upgraded files shows that a change in any other byte is found.

## Errors are a Rust type, not C++ exceptions

The port threw objects of the C++ exception classes, with their vtables, typeinfo and destructors, and caught them with assembly.
Nothing in C++ needs those classes now, because only `realm.h` faces C++.

- `error.rs` has no unsafe code. An `Error` holds a `Class`, a code, a text and, for some classes, a path or an errno.
  `Error::throw` unwinds with it as a Rust panic, `attempt` and `catch(class, body)` stop it. `Class::is_a` has the inheritance of the
  C++ classes, because `catch (const InvalidArgument&)` also catches what derives from it. `throw.rs` has a function for each kind
  of error. New code uses `crate::throw` and `crate::error`, nothing else.
- `what()` ends at the first NUL, as in C++, where the text goes through a `const char*`.
- A function of the user can throw a C++ exception. `c_api/user_code.rs` calls it in one assembly frame that has the clauses that
  the C API had, and makes an `Error` of the exception. A Rust error that comes through the same frame (a callback that calls the API
  again) goes on as it is: the frame compares the exception class with the one of the Rust runtime.
- A function of `realm.h` that has no error result is not wrapped in C++ either. An error in one leaves it as a Rust panic, which
  a C++ caller can only catch with `catch (...)`.
- Trap: a handle of the C API is cast from `&WrapC` to its real type. When the real type changes itself through a `Cell` and
  `WrapC` has none, the compiler assumes that the memory behind `&WrapC` does not change, and a released handle was used again.
  The base type must have a `Cell` too. valgrind found it.
- Trap: memory that C++ code frees with `delete[]` must come from `operator new[]`, not from `operator new`.

## DescriptorOrdering and its descriptors are Rust types

- No C++ code reads a `DescriptorOrdering`, a descriptor or a `Sorter` any more, so `sort_descriptor.rs` now
  holds ordinary Rust types: `Descriptor` is an enum (`Sort`, `Distinct`, `Limit`), a column path is a
  `Vec<ColumnKey>` (a column and, for a dictionary, the key of the value), and the ordering keeps its
  descriptors and dependencies in `Mutex<Vec<_>>`. Not a `RefCell`: copies of a frozen `Results` and of
  query handles read one ordering from several threads at once, as C++ reads a `std::vector`, and the
  borrow count of a `RefCell` is not atomic. The descriptor vtables and RTTI, the
  `DescriptorOrdering` vtable, RTTI and destructors, the libstdc++ introsort copy and the byte-level
  vectors of descriptors are gone.
- A `Query` still shares its ordering as `util::bind_ptr` does: `DescriptorOrdering::into_shared` boxes it
  with no owner, `bind` and `unbind` count owners, and the last `unbind` drops the box. The parser's
  `unique_ptr` is released by a bind and an unbind. A `realm_query` with no ordering uses an empty
  ordering per thread, where the C API had a static of C++ layout.
- What decides the result is upstream's, step for step: the checks of the `Sorter` and their messages
  (error 3013), unresolved links counted as null, null links last when ascending, the cache of 256 values
  per column after the first, the index in the view as the last tie-break (so the algorithm cannot change
  the order; `crate::std_sort` is still used), distinct keeping the first of each run in sorted order and
  then restoring the order of the view unless a sort follows, the sorted insert when a limit follows and
  is below a sixteenth of the size, and the `SORT(a ASC, b.c DESC)`, `DISTINCT(a)`, `LIMIT(n)`
  descriptions, with a dictionary key as `['key']`.
- The parser only ever merges sorts with `MergeMode::prepend`, so `prepend_sort` is the only merge.
  `FilterDescriptor` is never made in the port, so `count(ordering)` does not check for one.
- `TableView` no longer asserts its C++ size and the C++ offsets after the ordering: the ordering is 80
  bytes, not 64, and only Rust reads a view.
- `sort_descriptor/cxx.rs` keeps the `ExtendedColumnKey` and `vector<bool>` of C++ layout that the parser
  nodes and the link chains of query expressions still use.

## The handles of the C API are one Rust type

`Handle<T>` in `c_api/handle.rs` replaces the class `WrapC`, six function tables and their typeinfo.

- A handle starts with two function pointers: one gives its value as `&dyn Content`, the other deletes it. `Content` has what
  `realm_clone`, `realm_is_frozen`, `realm_equals` and `realm_create_thread_safe_reference` do, with the defaults of `WrapC`. The type of
  a handle is found with `Any`, not with the address of a table.
- `AnyHandle` keeps the pointer of the user. It is never made from a `&Header`, which would allow access to the header only, so the
  `Cell` that `WrapC` needed is gone.
- Trap: a copy of a query is visible. The values of `s IN {..}` are in a hash set, and a copy of it has another order, which the
  description shows. So the number of copies in C++ must stay (`Query::and`, `Results::filter`).

## Object lists, queries, table views and results are ordinary Rust types

`ObjList` is a trait. `Query`, `TableView` and `Results` are values that can be moved, cloned and dropped. Their function tables, typeinfo
and the constructors with C++ names are gone, and so are their constants in `abi/layout.rs`.

- C++ has a pointer `m_view` in a query, to the collection or the view that it owns. `Query::list` computes it. The view comes first,
  unless `and_query` or an import gave the query a collection later.
- `Query` still has room for a query of C++ size, because the query nodes and the parser construct queries in buffers of that size.
  `qp` and the functions with raw pointers in `query/q.rs` are for them only.
- What `Results` find is in a `RefCell`, because reading them changes them. Results of a frozen realm are for all threads, so they have
  a mutex too, and a copy takes it. Nothing may call the user while the `RefCell` is borrowed, so a callback is added after that.
- `realm_results_filter` takes the conditions out of the query of the user, and `realm_query_find_first` puts the ordering in it. So the
  query of a handle is in an `RwLock`.
- C++ sorts and deduplicates plain values in `Results`. Nothing can ask for that through `realm.h`: the parser needs a table, and such
  results have none. The port does not have that code.
- Only 200 seeds of the query probe found that `filter` made one copy of the query more than C++ (the order in `s IN {..}`).
  12 seeds did not.

## Text is written to a Rust buffer, not to C++ streams

`util::format`, the descriptions of queries and JSON wrote to a `std::ostream`. They write to an `OStream` (ostream.rs) now: a
`Vec<u8>`, with the precision and `std::scientific` of the stream. `Printable` is an enum, and what has `operator<<` in C++
implements `Print`.

- A floating point number is as in `printf`: `%.*g`, or `%.*e`. A unit test compares this with `snprintf`, also for halves of the
  last digit, which both round to even.
- `Obj::to_json` sets `std::scientific` and never resets it, so a stream keeps it after the first number.
- In C++ the function that `to_json` calls for a link has a reference to the stream, while the collection writes to it too. In Rust
  that would be two `&mut` to one stream, so the function gets the stream as an argument (`LinkPrinter`).
- S2 is still C++ and calls `util::format`, for one message with values that print themselves (`S2LatLng`, when the edges of a
  polygon cross). Only that function still makes a `std::ostringstream`, for such a value.
- Every `std::error_category` that realm-core uses has the text of `strerror`. Rust has it too, with the number at the end.
- `terminate` takes `&CStr` and `&[Printable]`, and is safe to call. C++ reports to `std::cerr`, which also flushes stdout. The
  port does not flush that.

## The arguments and the name mappings of a query are Rust types

`Arguments` had a virtual function for each type, and three classes. Only two kinds are left, because all queries come from the C
API: `Arguments::Given`, a slice of `realm_query_arg_t`, and `NotAllowed`, for the text of a shape that is itself an argument.
`KeyPathMapping` has two `HashMap`s in place of the copy of `std::unordered_map` (`object_store/hashtable.rs`, which is gone).

- The type of an argument is looked at late: a value with an unknown type is an error only where the query uses it.
- An argument can never be a geospatial value or a typed link: `realm_value_t` has no shape, and the table of a link is dropped.
- Loops of names (`Substitution loop detected`) cannot be made with `realm.h`: the schema is not valid if a public name is also the
  name of a property.
- `ParserDriver` is still a block of raw memory. The scanner and the parser had their own copies of its offsets; they use the ones
  of `driver/mod.rs` now.

## What a query does with its matches is one Rust type

`QueryState` in `query/state.rs` replaces the C++ base class `QueryStateBase` and its derived classes with their function tables.

- `Collect` says what happens with a match: count it, keep its key, add its value or keep the best value. One `match` does what the
  virtual functions `match(size_t)` and `match(size_t, Mixed)` did, so the type information of the templates is gone.
- The state owns the leaf of the column that an aggregate reads, and attaches it to each cluster (`set_cluster`). A node gives it only
  the cluster and the index of a row.
- `aggregate_local` of a node has one implementation, so it is a plain function and its place in the function tables is empty.

## The query parser is a syntax tree, a scanner, a grammar and a driver in Rust

The parser was a copy of what flex and bison generate, with the nodes of the tree and `ParserDriver` as raw memory with function tables.
Now `parser/syntax.rs` has the tree (enums, with ids in place of pointers), `lexer.rs` and `grammar.rs` run the tables of flex and bison
(`migration/tools/gen_*_tables.py`), and `driver/` makes the query. Only the expressions that it makes are still C++ objects (`Subexpr`).

- bison accepts texts that a parser written by hand would turn away, and the message of a syntax error has the tokens that it expects.
  So the tables stay.
- Numbers go through `std::istream` in C++, which reads the start of a text and ignores the rest. `read_float` does the same.
- The number of copies of a `Query` can be seen: the order in which `s IN {..}` compares its values is that of a hash set, and a copy
  turns it around. `Driver::with` makes the copy that C++ makes.
- `[LAST]`, `[0]` and `[*]` in SORT and DISTINCT: C++ takes the index for a text and reads an address. The error of the port is the one
  that C++ gives for `[0]`.
- The release build of C++ has no assertions, so a query like `ts < T0:1000000000`, with too many nanoseconds, is possible. The old
  copy of the parser stopped the process there.
- Not as in C++, which reads memory that it does not own: `link != {}`, an empty argument in a list, `list + list` where the second one
  is shorter, a sort through a set or a dictionary of links, and texts or null as limits of `BETWEEN` for integers and timestamps. These
  are errors, or give what other queries of the kind give.
- An empty slice must not come from a null pointer: `Option<&[T]>` is then `None`. That gave wrong results for `link == {}`.

The strings of a generator found all of this, not the random runs of the query probe. It made 90,000 strings, a third of them valid,
and compared the description, the count, the results and the error. Some of its strings are now in the query probe.

## The conditions of a query are Rust types

`query/nodes/` replaces `ParentNode`, its derived classes and their function tables. A condition implements the trait `Condition`. A
`Query` has a group of conditions, and an "or" or a "not" has groups of its own. `query/q_exec.rs` runs them.

- The conditions take turns: the one with the lowest cost looks for matches, and the others test them. The costs and the statistics must
  be those of C++, because they decide the order in which an aggregate or a limit sees the rows.
- C++ runs a const `Query` that changes its nodes. Several threads can have the same query, so the group is in a `Mutex`.
- `IN` compares with the values in the order of a `std::unordered_set`, and the description of the query shows it. `needles.rs` puts new
  values where libstdc++ puts them. A copy of the set of the text condition inserts them anew, which turns the order around. So the
  number of copies of a query still counts.
- The condition for texts without case has zeros in place of a text that is not UTF-8. C++ has an empty string there, but still reads as
  many bytes as the text has.
- A query without conditions has no condition to ask for the best one. Every row matches then.
- An index on a column gives the matches of `==` at once (`All::take_indexed`), but only when that condition has the lowest cost.
- `ExpressionNode` and the path of a full text search hold the Rust `Expression` and `LinkMap` of the next section.

The layouts of the replaced classes are gone from `abi/layout.rs` and from the layout probe.

## The expressions of a query are Rust types

`expr/` replaces the C++ objects of `query_expression.hpp` that the parser made (`parser/qe`, `query_expression/`, about 31,000
lines with their function tables). A `Subexpr` gives the values of an object into `Values`; an `Expression` is what
`ExpressionNode` asks for the first match. The driver holds a `Box<dyn Subexpr>` and asks it what it is with `class()`,
`as_property()`, `as_column_list()` and `as_sub_columns()`, or downcasts it, where C++ has `dynamic_cast`.

- Several C++ classes are slices of others: `ColumnListSize`, `ColumnListElementLength` and `CollectionColumnAggregate` copy only
  the `ColumnsCollection<T>` part of a `Columns<Lst<Mixed>>` or `Columns<Dictionary>`, so their description has no path.
  `Collection::sliced()` does the same. `ColumnsCollection<Mixed>` is also what a list of `Mixed` and a dictionary are.
- `Compare` changes its constant operand: it sorts the values, makes them unique, and for an ordered comparison of a list keeps one.
  So `find_first` takes `&mut self`.
- `Average` adds in `double` for each element, `Sum<int>` wraps, and `Sum` and `Average` of `Mixed` add in `Decimal128`. A list is
  walked with a 32-bit index, as in C++.
- A subquery copies its query twice, as C++ does (argument and member): a copy turns the order of the values of `IN` around.
- An empty `SerialisationState` for the text of an aggregate of linked objects and of `GEOWITHIN` is built by
  `text::with_empty_state`; the group stays null there, as in C++.
- The full-text node and the link maps of the expressions now share `expr::LinkMap`, so no C++ `LinkMap` is left.
- `QueryCtrlBlock::path_only_unary_keys` starts false, so the values of a path are those of a list unless the path has only
  keys (`init_path`). With true, `dm.@values IN {..}` compared one by one and matched every object.
- `Columns<Dictionary>` is a `ColumnsCollection<Mixed>`: its type is `Mixed` whatever its values are. With the type of the
  values, an argument of another type was refused ("Cannot compare argument $0 ... to a int").
- A copy of a constant list shares the texts of its values. `Compare` sorts the values in place, so a copy that pointed each value
  to its own copy of the text by index gave a value the text of another (`links.b == ANY {'true', 'x', false}` after a count).
- Both sides of a `Compare` can be constant, because `property.@type` is one (`oid.@type LIKE binary('ab')`). C++ has an assertion
  against that, but only in debug builds, so the port must not stop there.
- A dictionary that `with_ref` attaches has no owner, so `len()` and `for_each_string_key` see it as empty; `@keys` reads the
  tree of keys of its top array directly, as C++ does.

## The leaves of a cluster are Rust types

`leaf/` replaces the C++ leaf classes (`ArrayString`, `ArrayBinary`, `ArrayMixed`, `ArrayTimestamp` and so on) for clusters, objects,
tables, indexes and query conditions. `Leaf` is an enum with one variant for each `Kind` of column. It owns its accessors, which have no
C++ layout and can be moved.

- `Cluster::leaf(column)` gives a leaf to change, with its parent. `Cluster::attach_leaf(column, &mut leaf)` attaches one to read, and
  panics if the leaf is not of the kind for the column.
- A text or binary leaf reads the format of its node each time that it is attached: small (offsets), medium or big. A change of the
  format makes the new node before it frees the old one, as in C++. The order of these calls decides where nodes are in the file.
- The array of nulls of small blobs starts with an element width of 1, not 0. `create` in C++ gives it a value to say so. With width 0,
  the first null makes the array grow, and all refs after it differ.
- `ArrayMixed::clear` leaves the slots for texts, pairs and refs that were not read since the leaf was attached. They stay in the file,
  and the port leaves them too.
- Decimals: `erase` in C++ copies one element too many, from after the end. The port does not.
- `ArrayMixed` in C++ can write a collection key past the end of the array of keys, if this array is too short. The port adds the
  missing elements first.
- `@links.Table.property == link` compares the key with an encoded backlink (`key * 2 + 1`, or a ref), because C++ reads the leaf with
  the class for links. The port does the same. The query strings of the generator found this, and the query probe has it now.
- A condition with an index counts its matches without reading their keys, if no other condition is left. C++ does it too.

## The maps of the allocator, the group writer and the versions are sorted vectors

`rb_tree.rs` was libstdc++'s red-black tree, with its nodes from `operator new` and its balancing functions. With no C++
linked, the order of the values is all that counts: it decides which free block is used. `RbTree<T>` is now a sorted
`Vec<T>`. A value equal to others goes after them (`std::multimap::emplace`), and `Cursor::seek` is `lower_bound`, so the
free lists and the file are the same. `VersionInfo` lost the reachable blocks, which only a debug check of C++ uses.

## The trees of values are one Rust type

`btree.rs` replaces `BPlusTree<T>` for lists, sets, dictionaries, the history, backlinks and the key lists of an index. `BTree<E>` has no
C++ layout and can be moved. `Element` says how a type of values is stored in a `Leaf`. The nodes are in a `RefCell`, so a function that
visits the elements must not use the same tree.

- A node knows its parent only for the time of a change. Then a new ref goes up to the root, and from there to the owner of the tree.
- A tree does not own its nodes. Dropping it frees nothing, and `destroy` does.
- The accessor keeps the leaf that was used last, with the range of its elements. Each change that can move an element ends that range.
- `clear` of a tree with inner nodes gives the parent the new ref twice, as in C++. The second time changes nothing in the file.
- An inner node with offsets for its children writes them only when one is needed. When that happens decides the bytes in the file:
  `insert` at the end of a full tree makes a root without them, any other one a root with them.
- Lists of optional ids and lists of ids use the same leaves, because the leaf has a place for nulls in both.
- With `btree.rs` and `leaf/` complete, `bpt.rs`, `bplustree.rs`, `cluster/leaf.rs` and all `array_*.rs` are gone. The names of tables and
  columns are a `leaf::ShortTexts` that is not nullable: it reads a null as "", as in C++.

## The system is called through the `libc` crate

Threads, mutexes, condition variables, files and the commit helper had their own declarations of the C functions and copies
of `struct stat`, `struct statvfs`, `epoll_event` and the sizes of the pthread types. They use `libc` now, which has them for
each target, so an ARM build gets its own layouts. The mutexes and condition variables in the lock file are the same
`pthread_mutex_t` and `pthread_cond_t`. A trap: `readdir64` gives a `*mut dirent64` now, so an offset from the layout probe
added to it counts in entries, not bytes; the name is read as `(*entry).d_name`.

## A file is a Rust struct, and paths are byte slices

`File` holds its descriptor, its lock flag, its `EncryptedFile` and a `Vec<u8>` path; `File::new()` and
`File::open_new(path, mode)` make one, and `Drop` closes it, so it may move. The path functions (`file_exists`,
`file_remove`, `file_move`, `file_copy`, `try_make_dir`, `resolve`, ...) take `&[u8]` and give the system the bytes up to
the first zero, as `c_str()` did. The error texts keep the C++ names of the calls (`stat() failed`), not `libc::`.

## Texts and values have a lifetime

`StringData` and `BinaryData` are `Option<&[u8]>`, where `None` is null, and `Mixed` is `Mixed<'a>`: its text or binary can be read
during `'a`. It has no C++ layout, and only its own methods see the type number and the two words.

- `Mixed::data_type()` is the `DataType`, or -1 for null. C++ has a number that is one higher in `m_type`, and 0 for null.
- `Mixed::new` is for values without data elsewhere. A text needs `Mixed::text`, a binary `Mixed::binary`.
- The value of an object borrows the accessor of the object, although the data is in the file. `ClusterTree::value(key, column)` gives one
  that borrows the tree. The few places that keep a value for longer (`Mixed::outliving`) are unsafe, and say why the data stays: a sort,
  an aggregate and the values of an expression all run while nothing changes the file.
- A value from an accessor with interior mutability (a list, a dictionary) can still be there when the accessor changes. As in C++, the
  code must not use it after a change of the same node.
- The conditions between two expressions and those of columns have the same operators (`query::nodes::Op`). A needle that is not UTF-8
  matches as if it had only zeros, because C++ reads the empty result of its case mapping for the length of the needle.

## Accessors of nodes, and the handle of an allocator

`Node` (`node.rs`) has the memory of one node: it attaches, copies a node of the file before a change, grows and frees. `Array` has the
elements on top of it, `UnsignedCell` those of the index, and the leaves use `Array`. None of them has a C++ layout.

- `AllocRef` is a handle that can be copied. Making one is the promise that the allocator outlives every accessor that has it, so
  allocating, constructing an accessor and creating a node are safe. What is unsafe is to say that a number is the ref of a node.
- `Place` is the parent and the index of the ref there, and `ArrayParent` a trait with two methods: read the ref, and set it. A group, a
  collection and an array are parents.
- The table of a file from before tombstones has a shorter top array, but its tree of tombstones reads and sets element 13 of it. C++
  reads and writes after the last element then, in the room that the node has. `ArrayParent for ArrayCell` does the same.
- A node that moves while it has no parent sets a flag. The next parent asks for it (`take_missing_parent_update`).
- `write` with `only_if_modified` looks at the node itself too: one that is in the file keeps its ref.
- The state of a compaction is written without the nodes below it, because it has none.
- The assertions on the C++ layout of the allocators, the mappings, the writer and `Obj` are gone, as no C++ object reads them.

## Nodes of the tree of clusters

`Cluster` (a leaf) and `Inner` (a node above leaves) both have a `ClusterNode`: the accessor of the node, its keys, its offset, and an
`Owner` with the table and the allocator. `Node` is an enum of the two. All of them can move, and have no C++ layout.

- C++ gives the array of keys a pointer to its parent, which is why a cluster could not move. Here the keys have a parent only during a
  change (`change_keys`), as they need it only when their node moves.
- An `Owner` is a handle like `AllocRef`: making one is the promise that the table and the allocator outlive the nodes.
- Reading a child of a node is safe, because a node that is attached has only refs of nodes. `Node::at` with a ref from anywhere else is not.
- An iterator of a tree has the keys of its leaf and the position. It gets the tree with every call, so it has no pointer to it.
- The functions that print a tree for a debugger are gone, as nothing calls them.

## Tables, and refs to them

The accessor of a table was never deleted once it was in a group: a group that is done with it puts it in a list, and another group takes
it from there. So `Table::new` returns a `&'static Table`, and a `TableRef` has one of those and a version. Using a ref is safe then, because a
stale one is found out by the version (`table_ref.rs` forbids unsafe code).

- The arrays that are the parent of others (`top`, the refs of the indexes, the top array and the enumerated values of the spec) and
  the allocator of the table are never deleted either. So the places in them are safe to give away (`ArrayCell::static_place`).
- An accessor whose `init` throws goes to the same list. C++ deletes it.
- The tree of tombstones is always there, and `has_tombstones` says whether it is in use.
- `get_repl()` asks the group. A table that is not attached has no replication. `is_replication_disabled` replaces the pointer to
  `g_dummy_replication`.

## A ref in Rust says that there is a node

`NodeRef` is the ref of a node, and `MemRef` its address and ref. Their constructors are unsafe, and ask for a node of the kind that
the accessors are for. After that, `init_from_ref`, `BTree::at`, `Cluster::at` and the like are safe functions. "No node" is
`Option::None`, not 0.

- A number becomes a `NodeRef` only where it is read from a node, or comes from the allocator: `if_ref` in `Place::child`, `child_at`,
  the leaves, and a few places with a ref from a lock file.
- A nested collection in a `Mixed` is made with `CollectionType::mixed(root)`, and read with `root()`. `Obj::value` gives such a value for a column of collections too, also for one that is not of `Mixed`.
- A table finds its group with `ArrayParent::as_group`, not with a cast of the parent.
- `DescriptorOrdering` is shared with `Arc`, in place of its own count.

## `Mixed` is an enum

`Mixed` had the layout of the C++ class: a type and two words. It is now an enum with a variant for each type.

- A float or a double is stored as it is, so the bits of a NaN stay the same. `Mixed::Float` and `Mixed::Double` with the NaN for null are
  not null: `mixed_float` and `mixed_double` turn that NaN into `Mixed::Null`, where C++ does so.
- There is a variant `TypeOfValue`, because a constant like `'int'` in a query for `@type` goes through the same functions as the values.
- `Timestamp` is never null. A place that can have none has an `Option<Timestamp>`.
- `realm_value_t` is a type of its own in `c_api/conversion.rs`, and only that file reads its union.

## The table of `translate` is a vector

Other threads read the table with the addresses of the sections without a lock. `SlabAlloc` has it as a `Vec`, and an atomic pointer to its
first entry for `translate`. A vector can move without moving its entries, so a table that is replaced goes to the list of old ones,
and what a thread has read stays valid.

- `free_extra_slabs` makes only `translation_table_size` smaller. The vector then has more entries than the size says, as in C++.
- The memory for new nodes is not initialized. `Memory::new` throws if there is none, where a plain `Vec` would stop the process.

## The paths of a database are byte vectors

`DB::m_db_path`, `DBOptions::temp_dir` and the paths of the lock file, the management directory and the compaction file
are `Vec<u8>`; `DbOptions::new()` replaces its in-place constructor. `call_with_lock` takes a closure. The strings that C++
builds for named pipes (`lockfile_prefix`, `temp_dir` + name) are not made, since this build has none and the order of
allocations no longer counts. `attach_file`, `read_only_version_check` and the header checks take the path as `&[u8]`.

## The encryption of a file is in Rust types, and system constants come from `libc`

`AESCryptor` keeps its IV tables in `Vec<IvTable>` and the read blocks in `Vec<bool>`; `reserve` of `std::vector` (room for
n in all) is `reserve_exact(n - len)`. `EncryptedFile` and `EncryptedFileMapping` are boxed, and a mapping registers the
address of its box. Times are `CLOCK_MONOTONIC` (`db::monotonic_nanos`). errno values, open, flock and mmap flags, `SEEK_*`
and `_SC_PAGESIZE` come from `libc`, since they differ between targets.

## Path elements are an ordinary enum

`PathElement` was a C++ `mpark::variant`-like union (a `std::string` or a word, then a type tag at offset 32),
and `Path` a `std::vector` of them grown as libstdc++ grows it. No C++ reads either any more, so
`PathElement` is `enum { Column(i64), Key(Vec<u8>), Index(usize), All }` and `Path` a `Vec`. The copies that C++
made on the way (`with_copied_key`, `erase(begin())` copy-assigning each element) only fixed the order of heap
allocations, which no longer reaches a compared byte. The dead `StdString` growth members went with it.

## No C++ interfaces left for realm-core's own objects

With S2 and the decimal library in Rust, the only C++ in the hybrid link is the trace runner and the probes, and they
call the C API alone. So `util::format` (with its `std::ostringstream` callbacks and the ARM trampolines), the
`File::write`/`get_file_pos`/`seek` and `Mutex::*_failed` exports, `StdString`, `StdVec`, `LocalVec`, `CxxBox`,
`CxxObj` and the `operator new`/`delete` imports are gone. `std::hash<std::string>` is libstdc++'s `_Hash_bytes`
written in Rust (MurmurHash64A with seed `0xc70f6907`, the tail loaded little end first): the fallback name of the
commit helper's named pipe, `realm_<hash>`, must stay what C++ gives, because both stacks can open the same realm.
It agrees with libstdc++ on 4,000 random inputs of 0 to 199 bytes. `realm_wrap_exceptions` keeps its C++ name: it is
part of the C API.

## File modes are enums

`File::AccessMode`, `CreateMode` and `Mode` were the C++ enum values from `abi/layout.rs`; they are the Rust enums
`file::{Access, Create, Mode}` now, and `File::open` lost its flags argument, which every caller passed as 0. Only
`Mode::Append` (the backup log) sets a flag, and nothing truncates. `MapBase` is no longer `repr(C)`.

## Only the lock file keeps a C++ layout in db/

`Transaction`, `ReadLockInfo`, `VersionId` and the `unique_lock` of the control mutex are no longer `repr(C)`, and
`std::optional<ReadLockInfo>` is an `Option`. `SharedInfo`, the version list (`Readers`, `ReadCount`) and the mutexes
and condition variables in it keep their C++ layout and asserts: they live in the `.lock` file, which a C++ process
can share with a Rust one.

## Databases, transactions and realms are in `Arc`

`DbRef`, `TransactionRef` and `RealmRef` hold an `Arc`, and `Db`, `Transaction`, `Group` and `SlabAlloc` have a `Drop`. The control blocks of
`std::shared_ptr` with their function tables are gone, except in `shared_ptr.rs`: `_realm_get_native_ptr` still gives the user a
`std::shared_ptr`. C++ code can only keep it or give it back, because there is no C++ `Realm` behind it.

- These objects must stay in place, so they are constructed in the memory of the `Arc`.
- The fields of a struct are dropped from the first to the last, and those of C++ the other way around. So the fields of `Db` are in the
  opposite order. A `Transaction` must start with its `Group`, which goes last in C++, so its `Drop` empties the other fields first.
- The thread of the asynchronous commits gives up its reference to a transaction while it has the mutex of the transaction, as in C++. So
  it never has the last one.
- The callback for upgrades of the file format is gone: `realm.h` cannot set one.

## ARM

The C++ stack for ARM writes the same files as the one for x86-64 for every trace, and so does the hybrid.

- The frame that catches exceptions of the user (`c_api/user_code.rs`) has its code twice, and one table of call sites.
- `layout.rs` must be the same for both. The size of a `pthread_mutex_t` is not: 40 bytes on x86-64, 48 on ARM.
- To try ARM on another machine: cross-compile with `aarch64-linux-gnu-g++` and run the binaries with `qemu-aarch64-static -L
  /usr/aarch64-linux-gnu`. Encrypted realms are slow there, so a seed can need some minutes.
- The number that means null in an array of nullable integers can have 49 bits on ARM: a stack address with 48 bits, plus a multiple of a
  number just below 2^32. The comparison (`with_null_of`) knows that. Before, `api-check` failed on a real ARM machine.
- GitHub runs `make verify` on ARM too, as the check `verify-arm`.

## Speed

`make speed` compares both stacks for common operations. What made the port slow, up to 4 times the time of C++:

- **An accessor for each node on the way to an object.** An accessor of a cluster has three nodes and is moved a few times.
  `ClusterTree::locate` reads the nodes only.
- **The width of an array was looked at for each element.** `Elements::try_each`, `find_first`, `partition_point` and
  `format::copy_to` look at it once. `find_first` compares 32 elements, or 64 bits of small ones, at a time.
- **New memory for the values of an expression for each object.** `Compare` and `Operator` keep theirs.
- **A `Mixed` for each value of a sum.** `QueryState::match_rows` adds the numbers of a leaf directly, in the same order, so the
  sum of doubles is the same to the last bit.
- **Locks and reference counts for checks.** A lock that no other thread holds still costs about 20 ns here, and C++ has none.
  The mode of a realm and whether it delivers notifications are atomics; `DescriptorOrdering` keeps its length in an atomic,
  so an empty one is seen without its lock; `can_invoke` of a scheduler is still called without any lock, because it can call
  the user.
- **Large values that are moved.** A `Leaf` had the size of its largest kind, `MixedValues` (672 bytes), and was copied each
  time that a cluster gave one out. That kind is boxed now (a leaf is 320 bytes). The string index boxes the list of keys that
  it finds (a tree of about 1.4 KB) instead of moving it from level to level.
- What is left: a list takes the lock of the scheduler and of the transaction of its realm for each element, which C++ reads
  without one. A frozen realm is read by several threads, and closing it replaces both, so the locks stay.

## The API for Rust

`crates/realm` is a crate for programs in Rust. It has `src/api/` of `nmdb-core`, and no C++ stack is needed to build it.

- What reads borrows the realm, what changes it needs `&mut`. So a value can be a `&str` in the file, without a copy. There is one unsafe
  call for that (`Mixed::outliving`) in `Object::get` and one in `List::get`. The crate `realm` has `forbid(unsafe_code)`, and its doc
  tests have the programs that the compiler must reject.
- An `ObjectKey` (class and key) is what survives a write.
- `Obj::set_value` lets a program change the primary key, as in C++. The API does not, because two objects could have the same key.
- A program in Rust links nothing but the C library ("Files, memory and encryption without C").
- The feature `abort-on-panic` is on for the hybrid only. A panic in a program in Rust unwinds, and the transaction is rolled back.
- The realm changes only when the program calls `refresh` or `write`. Its scheduler drops the function that it should run, and sets a signal.
  `Realm::changed` waits for that, as a future or with `wait`, and then compares the versions, so an own write or an old signal wakes it but
  does not end it. It takes no function from the program, because the core would call it while a mutex of the file is locked, and a
  function that opens a realm would wait for ever.
- `automatic_change_notifications` is on, although the realm does not change by itself. Without it, other processes do not hear of a write.
- `crates/realm` is not in `default-members`, so `make hybrid` and `cargo test` do not build it. `cargo test --release -p realm` does.
- A migration gets the old realm as a `View` and the new one as a `Migration`, which is a transaction that the function cannot end. After
  `rename_property`, the realm gets a changed copy of its schema, because the column key of the property is another one. The C API gives
  that copy to nobody, so a program in C must look up the key again.
- A `Frozen` realm is `Send` and `Sync`. ThreadSanitizer finds no race in the tests of the API. It must know the locks in `std`, or it
  reports races that are none: `rustup component add rust-src`, then `RUSTC_BOOTSTRAP=1 RUSTFLAGS=-Zsanitizer=thread cargo test -Zbuild-std
  -p realm --test api --target x86_64-unknown-linux-gnu`.
- Valgrind reports uninitialised bytes for an encrypted realm only. They are the padding of arrays, which the file has too.
- An embedded object for an index past the end of a list, or for a key that starts with `$`, stays in the file without a link to it, as
  in C++. The API checks the index and the key first.
- **Changes come from a `Watch`, not from callbacks** (`api/watch.rs`). A callback runs inside of `refresh`, when the realm is borrowed, so
  it could not use the realm. `Watch` has a callback that puts the changes into a list, and `changes()` returns them after `refresh`.
  It owns a copy of the results or the accessor, because a notifier ends with its owner. The first element is empty, as the first call in the
  C API: what changed before the notifier ran for the first time is in no element.
- **`Value::List` and `Value::Dictionary` only say what a value is.** The function `list` or `dictionary` of the same object or collection
  reads it, and checks first what the value is now, because the core finds a wrong kind only at the first use. Such a value cannot be
  written or compared with. `set_list` and `insert_list` keep a list that is there, as in C++.
- `any` is a word of the query language, so a query as a text cannot name a property like that. The typed API can ("Structs are classes").

## The sample app

`examples/notes` is a program for notes, in the terminal and in the browser, that was written to try the API for Rust. `cargo test --release -p
notes` runs it as several programs at once, kills it during imports, and opens a file of its first version.

- It needed things that the API did not have: the index for `TEXT` queries, `SystemTime`, `objects()` of lists and sets, `ListMut::object`, `min`, `max`, `sum`
  and `average`, `find_mut`, `index_of`, `delete_where`, `write_copy` and `compact`. All are in `src/api/` now.
- **A full-text index that a migration adds was empty if the migration had no function.** `apply_post_migration_changes` makes the changes a
  second time then, and C++ (`object_store.cpp`, `AddIndex` there) adds a general index instead, which takes the place of the first one. The
  column keeps both attributes, so nothing complains, and a search finds nothing. The port passes the type of the index, so its file is
  another one than that of C++ in this case. A file that has such an index already stays as it is: remove the index and add it again.
- `Realm::compact` first goes to the newest version, and returns false as long as there is a `Watch` or a `Frozen` realm.
- `write_copy` syncs the new file, which the core does not, and deletes it after an error such as a full disk.
- The core wrote to `stderr` when it compacted a file. The API sets the default level to warnings.

What was awkward in real code, for a later API:

- **Names are texts.** Each property is named in the class, in the migration, at each read and write, and in queries. A wrong name shows only when
  the line runs. About 60 lines of `store.rs` only copy objects into structs.
- **An `ObjectMut` borrows the transaction.** To set the tags of a note, the program makes the tags, keeps their keys, and then finds the note
  again. The compiler explains it, but the order of the code is not the natural one.
- **The indexes in `Changes` need the old list.** To print the title of a deleted note, the program keeps a copy of the list. If there are several
  steps at once, the indexes of those in the middle belong to lists that nobody has. `wait`, `refresh` and `changes` must also come in this
  order.
- A closure for `write` often needs `Ok::<_, Error>(())`. (An error was only a number and a text. It has a kind now: "The kinds of errors".)
- **Conditions are joined as text,** and the numbers of `$0` and `$1` are counted by hand.
- There are no automatic keys. The program takes the largest one plus 1, which is safe because only one transaction writes at a time.
- Comfortable: a realm per request or thread, `ObjectKey` between writes, texts without copies, and a transaction that an error takes back.

## S2 in Rust

`src/s2/` has the part of the S2 library that queries for places use: `S2Loop`, `S2Polygon`, `S2Cap`, and below them the predicates, cells
and the index of edges. It has no unsafe code. With it the crate needs no C or C++ object of `src/external`.

- **It does the same operations in the same order as C++.** The last bits decide on which side of an edge a point is, and whether two edges
  cross. A test program outside of the repository gave 360,000 random polygons to both libraries: with holes, up to 2400 points, points on a
  grid, edges over the poles and the date line, polygons of a size from 10^-9 to 120 degrees, common points, and points that are nearly the
  same. The bounds had the same bits, and the reasons, the depths and the answers for points on and near the edges were the same.
- `api-check` fails now if the probes have any C or C++ object of realm-core. Before, those of S2 and Intel's library were allowed.
- **The index of edges can change an answer,** so it is there with the same rule for when it is made: more than 100 edges and more than 30
  questions. It finds only the edges near to another one, and the order of the edges changes what is rounded.
- `S2CellId::FromFaceIJWrap` computes `2^30 << 1` in an `int`, which overflows and wraps around twice, so the result is right. In Rust the
  subtraction comes first.
- `remainder` of C is not in Rust. The result is always exact, so the few lines in `rect.rs` have the same bits.
- On ARM, GCC joins a multiplication and an addition to one operation that rounds once, so S2 in C++ has other last bits there than on
  x86-64. The port has the bits of x86-64 on both.

## Decimal arithmetic without Intel's library

`decimal_arithmetic.rs` computes exactly with 256-bit integers and rounds once, instead of the tables of reciprocals in the library. It is
not a translation of the C code, but has the same bits as results. A test program outside of the repository compared all functions with
the C ones for 16 million random pairs: numbers near the limits, invalid encodings, NaNs with payloads, ties, and texts.

What the comparison found is about texts:

- The library reads `.` as 0, and ignores what is after the exponent (`1e5abc`). `5snan` is a signaling NaN.
- `-.0.` is a NaN with a sign, `-..` one without.
- A text with more than 34 digits whose exponent is 33 below the lowest one: if its first 17 digits are more than 5 * 10^16, the library
  forgets the digits after the 34th, so an exact half is rounded to an even digit though the number is larger. The port does it too.
- For a text with more than 100 digits, the library reads past the end of a buffer to round. The port uses the digits of the text.

## Crashes, and many threads and processes with one file

`make crash-check` has two probes, which know only `realm.h`:

- `powercut_probe` has its own `msync`, `fsync`, `ftruncate` and so on. At each of these calls it makes the files that would be there if
  the process ended, or if the power failed and the disk had only some of the changed blocks. Each must open with the content of before
  or after the commit. It also lets the calls fail. Both stacks must print the same. Without both syncs before the new version is
  selected, it finds damaged files in the first commits.
- `crowd_probe` runs processes with three threads that write and one that listens, and checks that no money is lost, no commit is missing
  and no thread goes back in time. Some processes are killed, half of them in the middle of a commit.

What they found is in C++ too, by its code. The port does something else now:

- **A process that is killed can stop all others for ever,** in three ways. All were seen as hangs or in the state of the lock file.
  1. A condition variable of glibc in shared memory has a lock inside that is not robust. `pick_next_writer` is not used for waiting any
     more: writers wait for the number `next_served` itself, with a futex. For processes with the C++ code the port still signals it.
  2. `unlock` of a robust mutex wakes one thread. If that is killed before it has the lock, and a third one took the lock in between, that
     one does not know that others wait, and nobody wakes them. `robust_mutex_low_level_lock` looks again after 100 ms.
  3. `RobustMutex::is_valid` keeps the lock if the last owner died, and `DB::open` then waits for itself. (From the code, not seen.)
- **An encrypted file with several processes** gave `Decryption failed`, or old data. C++ (`AESCryptor::read`) fails if the page was written
  between the read of its IV and that of the page, when the writer is done at the time of the check. The port fails only if the IVs and
  the page are the same six times. A page that was read with its previous IV, while the write was under way, was later taken as
  current; now the cached IVs differ from those of the file then.
- **An encrypted file with several threads of one process** gave old data after a commit. If one thread reads a page from the file while
  another one has changes of it that are not written yet, the page in the first mapping lacks them. After the commit the cached IVs are those
  of the new page, so nothing notices. The state `INCOMPLETE` is for that. This was not seen with C++, but only in the port, after another
  fix had made it more likely.
- **Two crashes in the write of the same encrypted page** would destroy it: after the first, the page has the previous IV, and the next
  write replaced that one. `interrupted` has these pages. A process that is killed in a commit leaves the old version, so the next writer
  would not look at the pages again. `WriteMonitor::others_have_written` tells it to. (From the code and a review, not seen.)
- **Two commits in a row that do not come to their end** lose the file. The header is changed before the new version is in the lock file.
  If the process is killed between the two, or the last sync returns an error, the header has a version that nobody knows, and the next
  commit writes into its part of the file. If that one is not finished either, the file does not open or has mixed content. The same
  happens to a process that opens the file for the first time while that commit is under way. Now the next commit first makes the header
  select the latest known version again (`top_ref_before_unfinished_commit`), which costs three syncs and is only done in this case.
  `powercut_probe retry` tests it, only with the port: C++ loses the file there.
  A process can also be killed after it changed the header and before the sync. The others then see the new header, but the disk has the
  old one, and its version must stay until the sync. So a commit calls `fdatasync` first if the version before it is not from the same
  `DB` (`own_version`). The probe has its own `fdatasync` that prints nothing, because C++ never calls it. In half of the double
  failures of `retry`, nothing after the second one gets to the disk, as after a kill: without the `fdatasync`, 7 of 200 runs fail.
- `SlabAlloc::header()` is the start of the mapping that the file was attached with. If the first mapping was replaced by a larger one, that
  memory is gone, so only the code that attaches a file may use it. `current_header` takes the first mapping of now, also for
  `get_committed_file_format_version`, which reads the old memory in C++ if another process has made the file larger. (From the code.)
- `copy_changes` writes only the words of a decrypted page that differ, because other threads read nodes in it. C++ does this only for the
  thread sanitizer.
- `FileStream` encrypted a page several times when it was written in parts.

What stays as in C++:

- An encrypted file is not safe in C++ if the power fails. The port is not like that any more: "Encrypted files and power failures".
- If C++ and Rust processes have a file open at once and a C++ one is killed, the others can hang.
- A crash in the first moments of a new file can leave one that does not open. It has no data yet.
- A commit that returns an error can still be in the file. An error of `msync` ends the process.
- After a kill, writers wait up to 0.5 s for the turn of the dead one.

The thread sanitizer needs no change of the build: `RUSTC_BOOTSTRAP=1 RUSTFLAGS=-Zsanitizer=thread cargo build --release -Zbuild-std --target
x86_64-unknown-linux-gnu -p nmdb-core`, and then `clang++ -fsanitize=thread` with `crowd_probe.cpp` and that library. It reports nothing
for two processes, with or without encryption.

The comparison of files took the values of a dictionary of optional integers for null numbers if they were between 2^40 and 2^49. A
dictionary has mixed values, which have no null number, so `realm_tree.py` skips these columns now, and its self test has such a file.

## The parser writes both bytes of a disengaged comparison type

- `ListNode::m_comp_type` and `ConstantNode::m_comp_type` are `std::optional<ExpressionComparisonType>`:
  a value byte and an engaged byte. The bison actions wrote only the engaged byte when there is no
  comparison type, as C++ does, but the visitors copy the two bytes as one `u16`, which a Rust read of an
  uninitialized byte makes undefined. Valgrind showed the copy reaching `Value<..>::description` and
  `Compare<Equal>::find_first` for `mixed.@type IN {'int', 'null'}`; the oracle has no such report.
  Both bytes are now zero, as for `PropertyNode`. Valgrind on the query probe (seeds 1-4, 7) now reports
  only the `msync` of pages the oracle reports too.

## Errors without unwinding

An error of the engine is an `Error` that unwinds (`Error::throw`) to the next `attempt`, as an exception does in C++. A program
built with `panic = "abort"` cannot unwind, so it ended for a mistake in a query. The port changes to `Result`, module by module:

- A converted function returns `Result<_, Error>` and has no `throw`. A call in it that can still unwind keeps its `// Throws`, so the
  comments show what is left.
- A caller that is not converted yet uses `or_throw()`.
- The errors, their order and their classes stay as they are, because `make api-check` compares them. Where C++ catches one class and
  throws another (`ListNode` with types, `IN` with a list of other types), the port looks at the class of the `Err`.
- Done: what reads a query and builds it (`parser/`, `query/q_build.rs`, `expr/geo.rs`), and what opens a file: `file.rs`,
  `file_mapper.rs`, `encrypted_file_mapping.rs`, attaching and mapping in `alloc_slab/`, `db/open.rs`, `backup_restore.rs`, the pipe for
  notifications, and `RealmCoordinator`, and the schema: `object_store.rs`, `shared_realm/schema.rs`, and what a function for a migration
  returns. Also reading and writing: objects, properties, lists, sets, dictionaries, results and aggregates, in `obj/`, `table/objects.rs`,
  `lst/`, `set/`, `dictionary/`, `object_store/` and `c_api/conversion.rs`. And saving: `group_writer/`,
  `group/write.rs`, commits, copies and `compact`. And going to a version in which another process has changed the classes, `watch`, and
  what adds classes, columns and indexes (`group/tables.rs`, `spec.rs`, `table/`). Not done: errors while a query runs.
- Some errors of reads and writes still unwind, because the safe API cannot cause them: a stale accessor, a write outside of a write
  transaction, no memory, a failed mapping, and a broken encrypted page. `StringIndex::set` unwinds too: its text is at most 64 bytes.
- An `Error` is one pointer, so a `Result` with a small value stays small. The setters are called for every value.
- **A text or binary over 16,777,199 bytes in an `Any`, a list, a set or a dictionary was lost without an error**, as in C++: only the
  setters of a property with one text or binary check the length. `Value::to_mixed` refuses it for the Rust API. The C API is as before.
- `noexcept` stays where C++ has it, except where the disk can fail. **C++ ends the process when a page of an encrypted file cannot be
  written or its IVs cannot be read**, such as for an encrypted copy on a full disk. The port returns the error. A destructor of a map
  cannot return one, so whoever has written to a map calls `flush` or `sync` first. After an error, the page counts as interrupted, as
  if the process had ended there, so that the next write keeps the IV that the page has.
- **An encrypted commit said that it was on the disk when `fsync` had failed**, as in C++: the mapping did not look at the result, and
  Linux reports such an error only once, so the `fsync` after it was fine.
- **`make crash-check` accepts one difference** after a call to the system has failed (`only_fails_better` in `crash_check.py`): C++ ends
  with signal 6 and the port goes on. The error must be exactly that of the call that failed, and the probe checks in both stacks that
  the file has the old or the new content. A second one was that C++ ignores a failed `fsync` of an encrypted commit. Encrypted commits
  with failing calls are only tested for the port now ("Encrypted files and power failures").
  Decided on 2026-12-31 by the coordinator, after Satish had left the open decisions to Claude. To undo it, remove that function and its
  call: then the port must end the process for these errors again.
- C++ writes each window once more in its destructor, when everything is on the disk already. `WriteWindowMgr::finish` does this only so
  that the calls to the system stay the same.
- An error in `compact` after the old file is closed left the database without a file. Now it tries to open the file again, which is the old
  or the new one, and then returns the error. If the file does not open, the database stays without one.
- **The next commit after one that failed could end the process** (since the change that takes back an unfinished commit). It reads the top
  array of that version, to see whether it is newer. The array can start in a free block at the end of what is mapped, and end behind it.
  `SlabAlloc::has_whole_node` looks at its header first: what is mapped only in part is newer. Another process that was killed can leave
  the same. Only 1 of 2,000 failures had it, and `crash_check.py` runs that one. After the fix, 12,000 others had nothing like it.
- If the page of an interrupted write cannot be read, the page still counts as interrupted.
- **C++ ends the process when another process changes the classes while something is watched**: the thread that finds the changes cannot go
  to that version, and nothing catches its exception. In the port that thread stays at the version that it has, and the thread of the
  realm gets the error from `refresh`, `begin` or `compact`. New notifiers stay new then, because they have not run yet.
- `examples/bad_saves.rs` uses `ulimit -f`. By hand, 80 runs on a small `tmpfs` with 0 to 39 free pages, and runs with the n-th `fsync` or
  `msync` failing (`LD_PRELOAD`), for every n of a commit and of `compact`: always an error, no data lost, also with `panic = "abort"`.
- A guard that cleans up only while something unwinds (`OnUnwind`) does nothing for an `Err`. Look for them in what you convert. `OnDrop`
  with `cancel()` is right for both.
- `GeoWithinCompare::new` looks for the columns of the place, which C++ does in `set_base_table`. The driver gives the expression to a
  query right after that, so the user sees the same error.
- `crates/realm/tests/abort.rs` runs `examples/bad_queries.rs`, `bad_opens.rs`, `bad_schemas.rs`, `bad_writes.rs`, `bad_saves.rs` and
  `bad_updates.rs` built with `panic = "abort"`. Add an example for each part that is done.

## The license, and the sort without the text of libstdc++

- realm-core is under Apache 2.0, and a translation is a derivative work, so the port is under Apache 2.0 too. `NOTICE` says where the code
  comes from and that it was changed. `THIRD-PARTY-NOTICES` has the notices of what realm-core itself took from others and the Rust code
  still follows.
- **Do not translate the source of libstdc++.** It is under the GPL, and its exception covers programs that are compiled with it, not a
  translation of its text. Copy only its behaviour: describe the method, and write it down again. `std_sort.rs` was close to the original,
  function by function, so it is written anew.
- The new sort asks `less` the same questions in the same order as the old one. A test program outside of the repository compared both for
  60,000 lists, 15,000 of which were made to need the heap. The unit tests have numbers from `std::sort` of GCC 13.

## The name nmdb

The project and the crate for programs in Rust are called `nmdb` now, and the crate is in `crates/nmdb`. Entries above call it `realm`.

- The engine was in `crates/realm-core-rs` and is in `crates/nmdb-core` now. Comments in `harness/` still have the old name: only Satish
  allows changes there, and these change nothing.
- The names in the C API (`realm_*`), the symbols of C++, and all that is in a file stay, because the comparison with C++ needs them.
- The types of the API (`Realm`, `Object`) stay until the new API.

## The C API is only for the comparison

(Later it became a crate, see "The C API is a crate of its own".) `c_api/` is behind the feature `c-api` of
`nmdb-core`. It is on by default, so that `make hybrid` has it. The unit tests do not compile it. `nmdb` takes the engine without it, so a program in Rust has no `realm_*` functions and none of their unsafe code.

- A crate of its own for `c_api/` was the first idea. It uses 55 modules of the engine, so all of these would have to be public, and the
  compiler would no longer find code that nothing uses. The feature gives a program the same.
- The engine does not use the C API any more. `object_store/values.rs` has the checks of a value that both APIs need, and the arguments of a
  query are `QueryArg`s with a `Mixed`, not C structs. The C API reads all arguments first now, also those that the query does not use.
- `cargo check -p nmdb` allows code that is never used, because what only the C API uses is still in the engine: JSON, asynchronous
  commits, copies without the history, key paths. Without `allow(dead_code)` in `lib.rs`, that check prints the list. It says what the new
  API can still offer.

## The kinds of errors

`nmdb::Error` has an `ErrorKind`, the path of the file, and the `io::Error` of the operating system. The numbers of the C API are not public.
The errors of the engine keep the texts and numbers of C++, because the comparison sees them. `api/error.rs` makes the other ones.

- C++ has the same number for a wrong key and a damaged file. The engine marks an error of the key (`with_wrong_key`), and the C API ignores it.
- An encrypted file without a key looks like any file that is no database. This is `InvalidFile`.
- The text of a system error in C++ has its cause twice, such as `write() failed: File too large: File too large (27)`. The engine keeps the
  number now, and the text for the user is made from that.

## Encrypted files and power failures

In C++, an encrypted file can be lost if the power fails. A page can only be read with one of the two IVs that the file has for it, and
C++ writes the IVs and the page without a sync between them. The disk can have the new page and not the new IV. In 10 of 10 runs of 40
commits, `powercut_probe run .. encrypted-any` found such a file.

`EncryptedFileMapping::do_flush` keeps two rules now. The format is the same, and C++ reads the files.

- The new IVs are on the disk before a page is written. A flush writes all IVs, calls `fdatasync`, and writes all pages.
- A page is on the disk before its IVs change once more, because the second change removes the IV of the page before. `unsynced` has the
  pages that were written since the last sync.
- A page that is new since the last sync has nothing to lose, so it needs no sync between its IV and itself. But of three versions, only
  two can be read, so the third one also waits for a sync.

What to know:

- One checksum is for 4096 bytes, so the disk must write a block of 4096 bytes whole or not at all. A disk that can write half of one can
  still damage a page. Only another format could change that.
- A commit has up to three more syncs. Here it is 5 to 10% slower, and a commit of one small object takes 0.6 ms and not 0.45 ms.
- `crash-check` compares the calls of encrypted commits with C++ without the order of the writes between two syncs. Failing calls and
  power failures of encrypted files are only tested for the port, because another write fails than in C++.
- `encrypted-any` does not use `ends_at_failure` of the probe: it says that a sync worked and does not do it, and the process goes on.

## Compacting right after a watch is dropped

`Realm::compact` of the Rust API returned false now and then, though nothing used the file: the thread that runs notifiers was still busy with
one whose `Watch` was gone, and its transactions counted. It happened in 1 of 12 runs of all tests together, and never alone. `compact` of
the API now waits for that thread and removes the dead notifiers first. The C API does as C++ does, and can still return false then.

## The C API is a crate of its own

`crates/realm-capi` has the C API (`realm_*`), and `make hybrid` links it. `nmdb-core` has nothing of it, so it can move to a repository of
its own while the comparison stays here.

- `realm-capi` does not depend on `nmdb-core`. It includes the file `nmdb-core/src/modules.rs`, so it compiles the same source files as its own
  modules. The C API can then use what is private in the engine, one object has everything for the linker, and the compiler finds code that
  nothing uses. `nmdb-core` allows such code, because only the C API uses some parts yet. A new module belongs in `modules.rs`.
- What only the comparison needs is in `realm-capi` too: `ported_units.txt`, the paths of the C++ files (`build.rs`), and the hook that ends the
  process at a panic. The feature `c-api` and `abort-on-panic` are gone.
- Each crate has its own `names.rs`. The engine says "database" and "nmdb", and marks such a text with `text!` or `c_text!`. In `realm-capi`,
  these macros make the text of C++ from it when they compile: the name becomes "Realm", and a table has the texts that differ in more. The
  comparison sees all texts of C++ as before. A text that says "database" in C++ too must not have the mark.
- `cpp_file!` is the C++ file of an assertion. In `nmdb-core` it is empty, and the report has the place in Rust (`#[track_caller]`).
- These names stay, because other programs see them: `T-DB` in the header, tables in the file, `v<version>.backup.realm`, and the pipes
  `realm_<hash>`, with which processes tell each other about a new version.

## Databases and transactions are ordinary values

`Db` and `Transaction` were built in place, field by field, as C++ constructors do, and destroyed the same way. Now `Arc::new_cyclic` makes
them, and dropping the last `Arc` closes them.

- `Db` keeps what belongs to an open file in one `Session`: the lock file with its memory, or for a database in memory the same struct on the
  heap. The `Session` unlocks the file when the last user of it is gone, so that nobody has a pointer to memory that is not mapped any more.
- The mutexes of the lock file give a guard (`RobustLocked`). `InterprocessMutex` and `InterprocessCondVar` of C++ did nothing else here.
- A `Transaction` starts in the stage `Ready` and gets its real stage at the end. So if something fails before that, its destructor does
  nothing, and the caller still has the read lock.
- A `Group` has pointers to itself (the parents of its arrays), so `attach_shared` sets them, when the group is where it stays.
- An encryption key is `Option<&[u8; 64]>` and not an address.

## Files, memory and encryption without C

A program with `nmdb` does not link OpenSSL or the C++ standard library any more. What is left of the system is the C library, for what
Rust has no function for: `mmap`, `msync`, `posix_fallocate`, `statvfs`, `sysconf`, `mkfifo`, `epoll`, and the mutexes in the lock file.

- **`file.rs`** uses `std::fs`. The errors have the same texts and numbers, because the comparison looks at them. `File::lock` of Rust is
  `flock`, as in C++. The file stays open as long as a mapping of it can grow, but its lock ends with `close`.
- **`file_mapper.rs`** has the type `Region`, which owns pages of memory. `replace` says "no" for a range that does not start with a page:
  a mapping ends where the file ends, so it can only grow if that is the end of a page. The system said so before.
- **`encrypted_file_mapping.rs`**: a file has the state of all its mappings behind one mutex, and a mapping is only a number for it. In C++
  they have pointers to each other. A mapping gets its pages as a slice of atomic words, so the only unsafe code is where `MapBase` makes that.
- **Encryption and hashes** come from the crates `aes`, `cbc`, `hmac`, `sha1` and `sha2` (RustCrypto, MIT or Apache 2.0). They use the
  instructions of the processor. For 100,000 objects in 5 commits, and for 500 small commits, the times are the same as with OpenSSL, and
  opening and searching an encrypted file is up to 15% faster.
- `shared_ptr` and the vtables of C++ are in `realm-capi` now.

## macOS, iOS and Android

The engine builds for these systems now. `verify.yml` runs all Rust tests on macOS, and on Linux with the locks of Android. It only checks
that the code compiles for iOS and Android. The comparison with C++ still runs on Linux only.

- **Locks between processes** (`process_locks.rs`). C++ has robust mutexes in the memory of the lock file: the system tells the next one if
  the owner died. Only Linux has them. Everywhere else, a lock is `flock` on a small file in `<database>.management`, which the system frees
  when the process ends. The owner of such a lock is the open file and not the thread, so there is a flag for the threads of a process too,
  and another thread can release the lock (`IS_THREAD_CONFINED`).
- **The lock file of these systems has version 1000**, and that of Linux has 14, as in C++. So a Realm app on an iPhone that opens the same
  file at the same time gets an error and does not write without the lock. After the last process closed the file, any of them can open it.
- `RUSTFLAGS="--cfg nmdb_locks_in_files"` chooses the locks in files on Linux. `crates/nmdb/tests/processes.rs` kills writers at any moment, and
  runs with both. If one is killed, the others can wait up to half a second for its turn, as in C++.
- **Syncs on Apple systems** are `F_BARRIERFSYNC` in a commit, as in C++: the order is safe, but the last commits before a power failure can be
  lost. `fsync` alone does not promise the order there, and `F_FULLFSYNC` is much slower.
- macOS can wait forever for a shared lock on a file, says C++, so there the code asks again until it has it.
- Notifications use `kqueue` on Apple systems (`object_store/poller.rs`). There is no `posix_fallocate`, so the engine writes zeros, because a
  write to memory without space on the disk would end the process.
- **Pages of 16 KiB.** A Mac with an Apple processor has them, so the smallest file is 16 KiB. That showed an error that Linux has too: with a
  key, a plain file whose first bytes look like an interrupted encrypted one was `InvalidFile` and not `WrongKey`. To test such pages on
  Linux, let `page_size()` return 16384 for a while.
- `Mutex` and `Condition` are those of the standard library, and `backtrace.rs` too. A wrong key does not put the stack in the message any more.

**`make hybrid` could link an old library.** CMake remembers the path of the Rust library. When the crate got another name, the old file was
still in `target/`, and a build folder from before linked that again. Every guard passed, because the old library was a good one. The other
checks (`api-check`, `crash-check`) and CI were not affected. Now `make hybrid` compares the path that CMake has.

## No name of Realm in the engine

The type `Realm` of the API is `Database`, and so are the names inside: `RealmRef` is `DatabaseRef`, `RealmCoordinator` is `Coordinator`,
`object_store/shared_realm.rs` is `shared_database.rs`. Sections above have the old names. The database of the storage layer is still `Db`, and one
`Database` is what one thread sees of it.

What stays in the engine: comments that name a file, type or macro of realm-core (the license asks for the origin), the constants of
`abi/layout.rs`, which are compared with C++, and the names that other programs see (section "The C API is a crate of its own"). Examples
and tests call a file `.nmdb` now. The engine does not look at the name.

## The engine has a repository of its own

`crates/nmdb`, `crates/nmdb-core` and `examples/notes` are in https://github.com/satishbabariya/nmdb now, with a new history that starts after
commit 5010a02 of this repository. It is the submodule `nmdb/` here. Paths in the sections above are from before that.

- `realm-capi` still compiles the source files of the engine (`include!` of `nmdb/crates/nmdb-core/src/modules.rs`).
- nmdb is not a member of the workspace here: it has a workspace and a `Cargo.lock` of its own. Two lock files can have different versions of
  the few dependencies (`aes`, `sha2` and so on), so update both together.
- The unsafe count, the layout check and the generators stay here, and read and write files in `nmdb/`.

## A writer that is killed in a commit

In C++, a writer that is killed between the start and the end of `low_level_commit` blocks all others: they get "session restart required"
until every process has closed the file at the same moment. That was the failed first CI run in nmdb ("nobody writes any more").

Now the next writer completes it (`finish_dead_commit` in `db/txn.rs`), which is a difference from C++. The version list says what
happened: either it names the new version, and only `latest_version_number` is missing, or it does not, and the entry is free. So
`latest_version_number` is set before the flag `commit_in_critical_phase` is cleared, or a death between the two would hide the version. The
bytes of the database file do not change, and the file comparison cannot see any of this. A C++ process that finds the flag still refuses.

The version is counted and announced like any other, so those that wait for a change wake up also if the next writer saves nothing.

## Windows

`system/` in nmdb has what differs between Unix and Windows. The job `windows` there runs the tests on a real machine.

- **A file in memory grows in place**, so the engine reserves addresses with placeholders (`VirtualAlloc2`, `MapViewOfFile3`) and replaces
  them. Windows 10 has them since version 1803, and there is no code for older versions.
- **Locks** are the ones in files, with version 1000 of the lock file, as on macOS. Windows refuses ordinary reads and writes of a part
  that another handle has locked. The engine only uses the memory of the lock file, but a test that changes the file must be for Unix only.
- The last page of a file can be mapped only if the file ends at the end of a page, which a copy of a database does not until it is opened.
- **A file that is mapped cannot be cut.** So a session unmaps the lock file before it releases the lock, because the next process empties it.
- **A changed page gets to the disk for sure only if it is mapped** (`FlushViewOfFile`, then `FlushFileBuffers`). A writer that died has no
  mapping any more, so the next one maps the header for its sync (`sync_header`).
- **Notifications:** a commit changes the time of a small file, and the others wait for a change in that directory. If the directory is
  deleted, waiting is an error ("Access is denied"), and the thread ends. Wine has no error there.
- Wine can run most tests, but it needs an empty environment (`env -i`). It is no proof: only the CI job is.
- Unsafe functions went from 175 to 172, because the memory knows which of its pages are only reserved.

## Tests on Android and iOS

The jobs `android` and `ios` in nmdb run the tests in an emulator and in the simulator of an iPhone. On Android, the user of `adb shell`
must not make a FIFO or lock some files, and a real app may. So `.github/run-on-android.sh` installs an app without code and runs the
tests as its user, in its directory (`run-as`). Tests that start cargo do not run on either.

## The engine stays one crate

It has 60 modules that need each other in circles: the tables know the transactions, and the queries know both. A split would need traits
or public internals only for the borders. It would save little, because a check takes 1.3 s and a release build 23 s. Only the macro is a
crate of its own (`nmdb-macros`), because Rust wants that.

## Structs are classes

`#[derive(Model)]` makes a class of a struct (`api/typed/` and `nmdb-macros` in nmdb). The API with names as texts is `nmdb::dynamic`.

- **A condition is a closure, not a macro.** `|p| p.age.gt(30)` gets a struct with a column for each field. So it is ordinary Rust, it can
  use values of the program, and the compiler's messages point at the right place. The macros of SwiftData fail on some captured values.
- **A condition becomes a query as a text with arguments** and goes through the parser. So there is one way into the engine, and it is the
  one that the comparison with C++ tests.
- **A `Key<T>` borrows nothing.** A link in a struct is an `Option<Key<T>>`, because the object can be deleted. In a list or a set, the
  link goes away with the object. In a dictionary, the key stays and has no value.
- **Names that are words of the query language** (`any`, `nil`) get an alias in the schema for queries, `nmdb_name_` and the name in
  hexadecimal. It is the `public_name` of the property, which is not in the file.
- **A condition in `any_is` cannot use the outer object.** In a subquery, the language looks up every name in the inner class, so such a
  condition would mean something else without an error. The typed API finds it and the query fails.
- **`SUBQUERY` works on a set of links**, where C++ has an error. No probe has this case. The engine had all it needs for it.
- A key that is missing in a dictionary is not null in a query, so `is_none` is the opposite of `is_some` and not a comparison with null.

## Swift and Kotlin

They are in `swift/` and `kotlin/` in nmdb. What both need is in the crate `nmdb-bridge`, which only uses the public API.

- **One call carries a whole result.** A call between two languages is what costs time, so there is no function for a single property. Objects
  are copies in bytes, and a `struct` or a `data class` in the program.
- **Reads use the newest `Frozen`,** which all threads can have. One thread waits for changes, goes to the new version and runs the live queries
  again. It must do that before it gives the first answer too, or a view shows data from before the last write of its own program.
- **A watch does not see all that an answer has.** `DeepChangeChecker` stops at depth 4, as in C++, so parts of parts of parts of parts change
  without a word. For such classes, the bridge compares the bytes after every commit.
- **An empty dictionary has no value for a key, not even null,** so `counts["x"] != 9` is false for it. Both languages ask for the opposite
  of `==` there.
- **Do not name a type in Swift as one of SwiftUI** (`Link`, `Transaction`): the compiler may take the other one without an error.
- **The macro writes the types of properties inside the struct.** In an extension, Swift does not find a type beside a nested struct, or finds
  another one with its name.

## Queries from strangers

`nmdb-server` in nmdb takes the texts of queries from anyone with a token, so a query must not be able to end the process. In C++, a text can use
up the stack or run without an end. The engine has limits instead, and a query above them is an error:

- **100 levels** of conditions, calculations and the brackets that change something. That fits in a thread with 512 KB of stack, and in one with 2 MB in a build for debugging.
- **100 links in a path, and 1,048,576 visits of objects for each object** that a path with more than one link starts from. `best.@links.Person.best`
  doubles what it visits with every repetition, so the length alone is no limit.
- **32 properties** in the `SORT` and `DISTINCT` of a query.
- **`LIKE` goes back only to the last `*`.** C++ tries all of them, which takes exponential time. The answers are the same: all 76,422,255
  pairs of short texts and patterns that were tried agree with the old code.

These are differences from C++ only for queries that nobody writes by hand. The files do not change.

Within these limits, a query can still take long, such as `LIKE` with a long pattern on a long text. So `time_limit.rs` has a limit for the time of
a thread, which C++ does not have. Nothing sets it in the C API.

- What a query does many times calls `step`, which counts down in a variable of the thread and looks at the clock every 4096 steps. It throws
  `ExecutionTimeLimitExceeded` when the time is over. **Only code of queries may call it**, and nothing that changes nodes: an error in the middle of a
  change would leave a tree that does not fit together.
- A new loop in a query needs a `step`. Where the loop runs for each byte or each row, one for a whole leaf or a long value is enough. `LIKE` took five
  times as long with one for each byte, so it has two versions of its loop, and only the one for long texts counts.
- The notifiers never have a limit (`without_time_limit`). They can run in the thread that has one, such as in a refresh or at the start of a write, and
  after an error in them their changes would be lost, also those for other threads. So a live result has no limit, and a store of `nmdb-bridge` with a time limit
  does not use one, and makes the answer again after each commit.

## WebAssembly

The engine runs in web browsers as `wasm32-wasip1` (`system/wasi.rs` in nmdb), and the package for JavaScript is in `web/` there. `make wasm-check`
compares its files with those of a 64-bit computer.

- **An address is in the file.** The integer that stands for null in a list of 64-bit integers comes from the address of the list, if the list has
  no free one. Addresses of 32 bits gave other values, so there the engine sets a bit that makes them look like those of a 64-bit
  computer. `compare_realm.py` already accepts any such value, and did not have to change.
- **There are no maps of files.** The used parts of the file are copies in memory, and each write barrier writes to the file. That is the order in
  which the engine already says what it changed, for encrypted files. Parts that overlap have to get the change too.
- **There is no lock file.** One instance has the file, and the list of versions is in its memory. That list could not grow without a file; C++ writes
  behind its end then. Now it moves to a larger copy.
- **A file must be claimed before it is opened**, because a database in memory empties the file. The review of nmdb 7 found that.
- **Errors need unwinding**, and the standard library for the target has none. `web/cargo.sh` compiles it again (`-Zbuild-std`).
- **`malloc` grows the memory by 64 KB each time**, and V8 looks for garbage after each. 100,000 new objects took 3 s with that and 0.75 s without.
- **Node.js 22 crashes** in its own WASI code while a program writes some megabytes. Version 24 does not.
- Computers with 32 bits (`i686`) are still not possible: the alignment of 64-bit integers is 4 there.
