SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
.DEFAULT_GOAL := help

ROOT        := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
UPSTREAM    := $(ROOT)/upstream
HARNESS     := $(ROOT)/harness
BUILD       := $(ROOT)/build
ORACLE_DIR  := $(BUILD)/oracle
HYBRID_DIR  := $(BUILD)/hybrid
FAULT_DIR   := $(BUILD)/fault
OUT         := $(BUILD)/out
MIGRATION   := $(ROOT)/migration
CORPUS      := $(MIGRATION)/corpus
COMPARE     := python3 $(HARNESS)/compare_realm.py
TRACES      := $(sort $(wildcard $(HARNESS)/traces/*.trace))
JOBS        ?= $(shell sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)
BUILD_TYPE  ?= Release

# Architecture parity between the two toolchains.
#
# On this machine the shell runs under Rosetta (uname -m = x86_64) while rustc is a
# native aarch64 toolchain. CMake follows the shell; cargo follows rustc. The result
# is an arch-mismatched staticlib that ld DROPS WITH ONLY A WARNING -- the hybrid
# silently becomes pure C++ and diff-test passes while testing nothing.
#
# So the shell arch is the single source of truth, and cargo is told to match it.
HOST_OS     := $(shell uname -s)
HOST_ARCH   := $(shell uname -m)
ifeq ($(HOST_OS),Darwin)
  ifeq ($(HOST_ARCH),arm64)
  RUST_TARGET ?= aarch64-apple-darwin
  else ifeq ($(HOST_ARCH),x86_64)
  RUST_TARGET ?= x86_64-apple-darwin
  endif
else ifeq ($(HOST_OS),Linux)
  # No Rosetta-style split on Linux, but the same rule holds: the shell arch decides.
  ifeq ($(HOST_ARCH),x86_64)
  RUST_TARGET ?= x86_64-unknown-linux-gnu
  else ifeq ($(HOST_ARCH),aarch64)
  RUST_TARGET ?= aarch64-unknown-linux-gnu
  endif
endif
RUST_TARGET ?= $(shell rustc -vV | sed -n 's/^host: //p')
RUST_LIB    := $(ROOT)/target/$(RUST_TARGET)/release/librealm_capi.a

# Address-space randomisation off, for format-compat only.
#
# Upgrading a file-format-22 realm to 24 writes bytes derived from a process
# address into the file (observed on Linux: test_upgrade_database_{4,1000}_22,
# 5 bytes of 0x7f.. pointer material at body offsets 0x594 / 0x70c). With ASLR on,
# the ORACLE disagrees with ITSELF run to run, so a byte comparison of upgraded
# files measures the kernel, not the port. With ASLR off both stacks are
# repeatable and agree. This makes the comparison meaningful; it does not relax
# it -- every byte is still compared. macOS has no setarch; there the files
# happened to compare equal already, and NOASLR is empty.
ifeq ($(HOST_OS),Linux)
NOASLR      := $(shell command -v setarch >/dev/null 2>&1 && echo "setarch $(HOST_ARCH) -R")
else
NOASLR      :=
endif

# The symbol the probe in crates/realm-capi/src/lib.rs exports. Its presence in
# the linked binary is the only proof the Rust actually made it in.
RUST_PROBE  := realm_rs_units_ported

# Colour only when attached to a terminal, so logs stay greppable.
ifneq ($(shell test -t 1 && echo tty),)
  R := \033[31m
  G := \033[32m
  Y := \033[33m
  N := \033[0m
else
  R :=
  G :=
  Y :=
  N :=
endif

.PHONY: wasm-check layout-check compare-check api-check crash-check speed help doctor oracle hybrid harness traces determinism-check diff-test \
        format-compat verify corpus shim-report clean clean-out rust fault-check

help:
	@echo "nmdb migration harness"
	@echo
	@echo "  make doctor             preflight: toolchain, submodules, layout"
	@echo "  make oracle             build the C++ reference stack   (cold: 10-20 min)"
	@echo "  make hybrid             build the Rust-hybrid stack"
	@echo "  make determinism-check  oracle vs oracle — is the format even deterministic?"
	@echo "  make diff-test          oracle vs hybrid, every trace — THE GATE"
	@echo "  make format-compat      both stacks open every legacy realm in migration/corpus/"
	@echo "  make fault-check        prove the gate can FAIL (build a deliberately wrong stack)"
	@echo "  make api-check          random C API operations; each stack reads the files of the other"
	@echo "  make crash-check        crashes at each step of a commit, and many processes with one file"
	@echo "  make verify             everything above, in order"
	@echo
	@echo "  make corpus             seed migration/corpus/ from upstream test fixtures"
	@echo "  make speed              how long common operations take in both stacks (not a gate)"
	@echo "  make shim-report        how much C++ the hybrid still depends on"
	@echo "  make clean              remove build/"

# ---------------------------------------------------------------------------
# doctor — fail loudly and early, with the fix, rather than letting cmake fail
# 400 lines later with something less actionable.
# ---------------------------------------------------------------------------
doctor:
	@ok=0; \
	for t in cmake ninja python3 cargo rustc; do \
	  if command -v $$t >/dev/null 2>&1; then \
	    printf "  $(G)ok$(N)   %-8s %s\n" "$$t" "$$($$t --version 2>&1 | head -1)"; \
	  else \
	    printf "  $(R)MISS$(N) %-8s not on PATH\n" "$$t"; ok=1; \
	  fi; \
	done; \
	if [ ! -f "$(UPSTREAM)/CMakeLists.txt" ]; then \
	  printf "  $(R)MISS$(N) upstream/  -> git submodule update --init --recursive\n"; ok=1; \
	else \
	  printf "  $(G)ok$(N)   upstream %s\n" "$$(git -C $(UPSTREAM) describe --tags 2>/dev/null || echo '(detached)')"; \
	fi; \
	if [ ! -f "$(ROOT)/nmdb/Cargo.toml" ]; then \
	  printf "  $(R)MISS$(N) nmdb/  -> git submodule update --init --recursive\n"; ok=1; \
	else \
	  printf "  $(G)ok$(N)   nmdb %s\n" "$$(git -C $(ROOT)/nmdb rev-parse --short HEAD 2>/dev/null)"; \
	fi; \
	for s in src/external/sha-1 src/external/sha-2; do \
	  if [ -z "$$(ls -A $(UPSTREAM)/$$s 2>/dev/null)" ]; then \
	    printf "  $(R)MISS$(N) upstream/%s is empty -> git submodule update --init --recursive\n" "$$s"; ok=1; \
	  else \
	    printf "  $(G)ok$(N)   upstream/%s\n" "$$s"; \
	  fi; \
	done; \
	if [ "$$(uname -s)" != "Darwin" ] && ! pkg-config --exists openssl 2>/dev/null; then \
	  printf "  $(Y)warn$(N) no system OpenSSL; encryption on Linux needs it (upstream/CMakeLists.txt:297)\n"; \
	fi; \
	if [ $$(ls $(HARNESS)/traces/*.trace 2>/dev/null | wc -l) -eq 0 ]; then \
	  printf "  $(R)MISS$(N) no traces in harness/traces/\n"; ok=1; \
	else \
	  printf "  $(G)ok$(N)   %s traces\n" "$$(ls $(HARNESS)/traces/*.trace | wc -l | tr -d ' ')"; \
	fi; \
	exit $$ok

# ---------------------------------------------------------------------------
# Builds
# ---------------------------------------------------------------------------
$(ORACLE_DIR)/build.ninja:
	@echo "==> configuring oracle"
	@cmake -S $(HARNESS) -B $(ORACLE_DIR) -G Ninja \
	   -DCMAKE_BUILD_TYPE=$(BUILD_TYPE) -DHARNESS_STACK=oracle

oracle: $(ORACLE_DIR)/build.ninja
	@echo "==> building oracle (-j$(JOBS))"
	@cmake --build $(ORACLE_DIR) --target trace_runner -j $(JOBS)
	@cp $(ORACLE_DIR)/flags.sig $(BUILD)/oracle-flags.sig
	@echo "$(G)oracle ready$(N): $(ORACLE_DIR)/trace_runner"

rust:
	@if [ ! -f $(ROOT)/crates/realm-capi/Cargo.toml ]; then \
	  echo "$(Y)no Rust crate yet — hybrid will be identical to oracle$(N)"; exit 0; \
	fi; \
	if ! rustup target list --installed 2>/dev/null | grep -qx "$(RUST_TARGET)"; then \
	  echo "==> installing rust target $(RUST_TARGET) (must match the $(HOST_ARCH) shell)"; \
	  rustup target add $(RUST_TARGET); \
	fi; \
	echo "==> building crates/realm-capi for $(RUST_TARGET)"; \
	cargo build --release -p realm-capi --target $(RUST_TARGET) --manifest-path $(ROOT)/Cargo.toml

$(HYBRID_DIR)/build.ninja:
	@echo "==> configuring hybrid"
	@cmake -S $(HARNESS) -B $(HYBRID_DIR) -G Ninja \
	   -DCMAKE_BUILD_TYPE=$(BUILD_TYPE) -DHARNESS_STACK=hybrid \
	   -DRUST_STATICLIB=$(RUST_LIB)

hybrid: rust $(HYBRID_DIR)/build.ninja
	@# CMake remembers the path of the Rust library. If that changes, the old file is still there and would be linked again.
	@if ! grep -q '^RUST_STATICLIB:.*=$(RUST_LIB)$$' $(HYBRID_DIR)/CMakeCache.txt; then \
	  echo "==> configuring hybrid again for $(RUST_LIB)"; \
	  cmake -DRUST_STATICLIB=$(RUST_LIB) $(HYBRID_DIR); \
	fi
	@# Flag parity guard. Drift between the stacks produces byte divergence that
	@# is indistinguishable from a porting bug, and costs days to attribute.
	@if [ -f $(BUILD)/oracle-flags.sig ] && ! diff -q $(BUILD)/oracle-flags.sig $(HYBRID_DIR)/flags.sig >/dev/null; then \
	  echo "$(R)FLAG DRIFT$(N) — hybrid was configured differently from the oracle:"; \
	  diff $(BUILD)/oracle-flags.sig $(HYBRID_DIR)/flags.sig || true; \
	  echo "Reconfigure both (make clean && make oracle hybrid) before trusting any diff-test."; \
	  exit 1; \
	fi
	@echo "==> building hybrid (-j$(JOBS))"
	@cmake --build $(HYBRID_DIR) --target trace_runner -j $(JOBS)
	@# Link-drop guard. ld ignores an arch-mismatched or malformed archive with a
	@# warning and exits 0, leaving a "hybrid" that is pure C++. That produces a
	@# green diff-test that proves nothing, which is worse than a red one.
	@# (Not `grep -q`: under pipefail it closes the pipe early, nm dies of SIGPIPE
	@# on a large binary, and the guard reports a linked probe as missing.)
	@if [ -f $(RUST_LIB) ] && ! nm -g $(HYBRID_DIR)/trace_runner 2>/dev/null | grep "$(RUST_PROBE)" >/dev/null; then \
	  echo "$(R)RUST NOT LINKED$(N) — $(RUST_LIB) exists but $(RUST_PROBE) is absent from the binary."; \
	  echo "  ld almost certainly dropped the archive. Check architecture agreement:"; \
	  echo "    binary:    $$( (lipo -info $(HYBRID_DIR)/trace_runner 2>/dev/null || file -b $(HYBRID_DIR)/trace_runner) | sed 's/.*: //')"; \
	  echo "    staticlib: $$( (lipo -info $(RUST_LIB) 2>/dev/null || file -b $(RUST_LIB)) | sed 's/.*: //')"; \
	  echo "  A diff-test run in this state would pass while testing pure C++."; \
	  exit 1; \
	fi
	@# Replacement guard. For every unit the crate claims to serve, its C++ object
	@# must be absent from the link map, and the probe count must match the manifest.
	@# Otherwise the hybrid may be running the C++ and diff-test proves nothing.
	@$(ROOT)/harness/check_replaced.sh $(HYBRID_DIR)/trace_runner $(HYBRID_DIR)/trace_runner.map $(ROOT)/crates/realm-capi/ported_units.txt $(RUST_LIB)
	@echo "$(G)hybrid ready$(N): $(HYBRID_DIR)/trace_runner ($(RUST_TARGET))"

harness: oracle

traces:
	@for t in $(TRACES); do echo "  $$(basename $$t)"; done

# ---------------------------------------------------------------------------
# determinism-check — runs BEFORE any Rust exists, and gates everything.
#
# If realm-core does not produce byte-identical output for the same operation
# sequence run twice, byte-identity is not a usable acceptance criterion and the
# entire strategy needs rethinking. Better to learn that in minute five.
# ---------------------------------------------------------------------------
determinism-check: oracle
	@mkdir -p $(OUT)
	@fail=0; \
	for t in $(TRACES); do \
	  n=$$(basename $$t .trace); \
	  $(ORACLE_DIR)/trace_runner $$t $(OUT)/$$n.a.realm >$(OUT)/$$n.a.txt; \
	  $(ORACLE_DIR)/trace_runner $$t $(OUT)/$$n.b.realm >$(OUT)/$$n.b.txt; \
	  if ! diff -q $(OUT)/$$n.a.txt $(OUT)/$$n.b.txt >/dev/null; then \
	    printf "  $(R)NON-DETERMINISTIC$(N) %s (query output)\n" "$$n"; \
	    fail=1; \
	  elif $(COMPARE) $(OUT)/$$n.a.realm $(OUT)/$$n.b.realm --label-a run1 --label-b run2 >/dev/null 2>&1; then \
	    printf "  $(G)det$(N)  %s\n" "$$n"; \
	  else \
	    printf "  $(R)NON-DETERMINISTIC$(N) %s\n" "$$n"; \
	    $(COMPARE) $(OUT)/$$n.a.realm $(OUT)/$$n.b.realm --label-a run1 --label-b run2 || true; \
	    fail=1; \
	  fi; \
	done; \
	if [ $$fail -ne 0 ]; then \
	  echo; \
	  echo "$(R)The oracle is not deterministic for these traces.$(N)"; \
	  echo "Byte-identity cannot be the acceptance criterion until this is understood."; \
	  echo "Either the trace admits nondeterminism (fix the trace) or the format embeds"; \
	  echo "run-varying state (narrow the comparison). Do not port anything until then."; \
	fi; \
	exit $$fail

# ---------------------------------------------------------------------------
# diff-test — the real gate.
#
# Every byte that stands for something must be the same. Unused bytes may differ (see
# compare_realm.py): they are what the memory had before, so they depend on each allocation of
# the C++ classes, which Rust types do not repeat. compare-check checks this comparison.
# ---------------------------------------------------------------------------
diff-test: oracle hybrid
	@mkdir -p $(OUT)
	@fail=0; \
	for t in $(TRACES); do \
	  n=$$(basename $$t .trace); \
	  $(ORACLE_DIR)/trace_runner $$t $(OUT)/$$n.oracle.realm >$(OUT)/$$n.oracle.txt; \
	  $(HYBRID_DIR)/trace_runner $$t $(OUT)/$$n.hybrid.realm >$(OUT)/$$n.hybrid.txt; \
	  if ! diff -q $(OUT)/$$n.oracle.txt $(OUT)/$$n.hybrid.txt >/dev/null; then \
	    printf "  $(R)FAIL$(N) %s (query output differs)\n" "$$n"; \
	    diff $(OUT)/$$n.oracle.txt $(OUT)/$$n.hybrid.txt | head -20 || true; \
	    fail=1; \
	  elif $(COMPARE) --skip-padding $(OUT)/$$n.oracle.realm $(OUT)/$$n.hybrid.realm --label-a oracle --label-b hybrid >/dev/null 2>&1; then \
	    printf "  $(G)pass$(N) %s\n" "$$n"; \
	  else \
	    printf "  $(R)FAIL$(N) %s\n" "$$n"; \
	    $(COMPARE) --skip-padding $(OUT)/$$n.oracle.realm $(OUT)/$$n.hybrid.realm --label-a oracle --label-b hybrid || true; \
	    fail=1; \
	  fi; \
	done; \
	exit $$fail

# ---------------------------------------------------------------------------
# wasm-check — does the engine write the same files as WebAssembly?
#
# A program makes the same random changes on this computer and as WebAssembly in Node.js 24, and the files must be the same as in
# `diff-test`. The traces need C++, so they cannot run there. What needs a memory of 32 bits to go wrong is not in the other checks.
# It is not a part of `verify`, because it needs Node.js and the Rust target wasm32-wasip1 with the component rust-src.
# ---------------------------------------------------------------------------
WASM_SEEDS := 1 2 3 4 5 6
WASM_TARGET := $(BUILD)/wasm
WASM_PROGRAM := --release -p nmdb --example random_changes

wasm-check:
	@mkdir -p $(OUT)/wasm
	@cd $(ROOT)/nmdb && CARGO_TARGET_DIR=$(WASM_TARGET) cargo build $(WASM_PROGRAM)
	@cd $(ROOT)/nmdb && CARGO_TARGET_DIR=$(WASM_TARGET) web/cargo.sh build $(WASM_PROGRAM)
	@fail=0; \
	for seed in $(WASM_SEEDS); do \
	  rm -rf $(OUT)/wasm/$$seed.*; \
	  $(WASM_TARGET)/release/examples/random_changes $(OUT)/wasm/$$seed.native.nmdb $$seed 100 || exit 1; \
	  node --no-warnings $(ROOT)/nmdb/web/run-wasi.mjs $(WASM_TARGET)/wasm32-wasip1/release/examples/random_changes.wasm \
	    $(OUT)/wasm/$$seed.wasm.nmdb $$seed 100 || exit 1; \
	  if $(COMPARE) --skip-padding $(OUT)/wasm/$$seed.native.nmdb $(OUT)/wasm/$$seed.wasm.nmdb --label-a native --label-b wasm; then \
	    printf "  $(G)pass$(N) seed %s\n" "$$seed"; \
	  else \
	    printf "  $(R)FAIL$(N) seed %s\n" "$$seed"; fail=1; \
	  fi; \
	done; \
	exit $$fail

# ---------------------------------------------------------------------------
# compare-check — does the file comparison find a change in every byte that counts?
#
# `compare_realm.py --skip-padding` accepts differences in unused bytes. This changes
# each byte of a few files, one at a time, and checks that the comparison accepts the
# change only if the byte is padding or in a free block.
# ---------------------------------------------------------------------------
COMPARE_CHECK_TRACES := smoke rich_types rich_nocompact

compare-check: oracle
	@mkdir -p $(OUT)
	@for n in $(COMPARE_CHECK_TRACES); do \
	  $(ORACLE_DIR)/trace_runner $(HARNESS)/traces/$$n.trace $(OUT)/$$n.check.realm >/dev/null || exit 1; \
	done
	@python3 $(HARNESS)/realm_tree.py $(foreach n,$(COMPARE_CHECK_TRACES),$(OUT)/$(n).check.realm)

# ---------------------------------------------------------------------------
# format-compat — can both stacks still read files written by older realm-core?
# A port that only round-trips its own output has not preserved the format.
# As in diff-test, unused bytes of an upgraded file may differ.
# ---------------------------------------------------------------------------
corpus:
	@mkdir -p $(CORPUS)
	@n=0; \
	while IFS= read -r f; do \
	  cp "$$f" $(CORPUS)/ 2>/dev/null && n=$$((n+1)) || true; \
	done < <(find $(UPSTREAM)/test -name '*.realm' -not -name '*decrypt*' 2>/dev/null); \
	echo "seeded $$n legacy realm files into migration/corpus/"; \
	echo "(files with 'decrypt' in the name are excluded: encrypted realms cannot be byte-compared)"

format-compat: oracle hybrid
	@if [ -z "$$(ls -A $(CORPUS) 2>/dev/null)" ]; then \
	  echo "$(Y)corpus empty — run 'make corpus' first$(N)"; exit 0; \
	fi
	@mkdir -p $(OUT)/compat
	@# If setarch exists but cannot change personality (seccomp, container policy),
	@# both runners would fail identically, land in "both stacks reject it", and the
	@# whole corpus would skip -- a green that compared nothing. Refuse instead.
	@if [ -n "$(NOASLR)" ] && ! err=$$($(NOASLR) true 2>&1); then \
	  echo "$(R)ASLR CONTROL FAILED$(N) — '$(NOASLR) true' does not run here:"; \
	  printf '  %s\n' "$$err"; \
	  echo "  format-compat cannot compare upgraded files reproducibly; not skipping silently."; \
	  exit 1; \
	fi
	@fail=0; \
	for f in $(CORPUS)/*.realm; do \
	  n=$$(basename $$f .realm); \
	  cp $$f $(OUT)/compat/$$n.oracle.realm; \
	  cp $$f $(OUT)/compat/$$n.hybrid.realm; \
	  o=0; h=0; \
	  $(NOASLR) $(ORACLE_DIR)/trace_runner --open $(OUT)/compat/$$n.oracle.realm >$(OUT)/compat/$$n.oracle.txt 2>/dev/null || o=$$?; \
	  $(NOASLR) $(HYBRID_DIR)/trace_runner --open $(OUT)/compat/$$n.hybrid.realm >$(OUT)/compat/$$n.hybrid.txt 2>/dev/null || h=$$?; \
	  if [ "$$o" != "$$h" ]; then \
	    printf "  $(R)FAIL$(N) %-44s oracle exit=%s hybrid exit=%s\n" "$$n" "$$o" "$$h"; fail=1; \
	  elif [ "$$o" != "0" ]; then \
	    printf "  $(Y)skip$(N) %-44s both stacks reject it (exit %s) — agreement is the check\n" "$$n" "$$o"; \
	  elif ! diff -q $(OUT)/compat/$$n.oracle.txt $(OUT)/compat/$$n.hybrid.txt >/dev/null; then \
	    printf "  $(R)FAIL$(N) %-44s schema fingerprints differ\n" "$$n"; \
	    diff $(OUT)/compat/$$n.oracle.txt $(OUT)/compat/$$n.hybrid.txt || true; fail=1; \
	  elif ! $(COMPARE) --skip-padding $(OUT)/compat/$$n.oracle.realm $(OUT)/compat/$$n.hybrid.realm --label-a oracle --label-b hybrid >/dev/null 2>&1; then \
	    printf "  $(R)FAIL$(N) %-44s upgraded files diverge\n" "$$n"; \
	    $(COMPARE) --skip-padding $(OUT)/compat/$$n.oracle.realm $(OUT)/compat/$$n.hybrid.realm --label-a oracle --label-b hybrid || true; fail=1; \
	  else \
	    printf "  $(G)ok$(N)   %s\n" "$$n"; \
	  fi; \
	done; \
	exit $$fail

# ---------------------------------------------------------------------------
# fault-check — the check on the checker.
#
# Builds a third stack with one written integer deliberately off by one, and
# REQUIRES diff-test to catch it. A gate that has never failed on this machine
# proves nothing when it passes; this is what converts "all green" from a hope
# into evidence.
# ---------------------------------------------------------------------------
fault-check: oracle
	@echo "==> building deliberately-wrong stack"
	@cmake -S $(HARNESS) -B $(FAULT_DIR) -G Ninja \
	   -DCMAKE_BUILD_TYPE=$(BUILD_TYPE) -DHARNESS_STACK=oracle -DHARNESS_FAULT=ON >/dev/null
	@cmake --build $(FAULT_DIR) --target trace_runner -j $(JOBS) >/dev/null
	@mkdir -p $(OUT)/fault
	@caught=0; total=0; \
	for t in $(TRACES); do \
	  n=$$(basename $$t .trace); total=$$((total+1)); \
	  $(ORACLE_DIR)/trace_runner $$t $(OUT)/fault/$$n.good.realm 2>/dev/null; \
	  $(FAULT_DIR)/trace_runner $$t $(OUT)/fault/$$n.bad.realm 2>/dev/null; \
	  if $(COMPARE) $(OUT)/fault/$$n.good.realm $(OUT)/fault/$$n.bad.realm >/dev/null 2>&1; then \
	    printf "  $(R)NOT CAUGHT$(N) %s — injected fault produced an identical file\n" "$$n"; \
	  else \
	    printf "  $(G)caught$(N) %s\n" "$$n"; caught=$$((caught+1)); \
	  fi; \
	done; \
	echo; \
	if [ $$caught -eq 0 ]; then \
	  echo "$(R)THE GATE IS BLIND$(N) — a deliberately wrong stack passed every trace."; \
	  echo "Every green diff-test so far is meaningless. Fix the harness before porting."; \
	  exit 1; \
	fi; \
	echo "$(G)gate is live$(N): $$caught/$$total traces detected the injected fault."; \
	if [ $$caught -lt $$total ]; then \
	  echo "$(Y)Note:$(N) $$((total-caught)) trace(s) did not detect it. That is expected for"; \
	  echo "traces that write no integers through the faulted path, but if a trace you"; \
	  echo "expected to be sensitive is in that set, it is weaker than you think."; \
	fi

# ---------------------------------------------------------------------------
# layout-check — the C++ object layouts the Rust reads and writes by offset.
#
# nmdb/crates/nmdb-core/src/abi/layout.rs is generated by a probe compiled with
# the oracle's include paths and defines. If this toolchain lays the objects out
# differently (compiler upgrade, libc++ vs libstdc++, an upstream member change),
# the Rust would read the wrong fields and may still produce a plausible file.
# Fail instead. LAYOUT_UPDATE=1 rewrites the file; review the diff when it does.
# ---------------------------------------------------------------------------
LAYOUT_RS    := $(ROOT)/nmdb/crates/nmdb-core/src/abi/layout.rs
LAYOUT_PROBE := $(MIGRATION)/checks/layout/layout_probe.cpp
LAYOUT_LIBS  := $(if $(filter Darwin,$(HOST_OS)),-framework Foundation -framework Security -lz,-lcrypto -lz -lpthread)

layout-check: oracle
	@mkdir -p $(BUILD)/layout
	@# The probe needs the oracle's -D set. Ninja has no flags.make; read the -D
	@# flags off the oracle's own compile command for a Storage TU. Empty is an
	@# error, not a silent default.
	@defs=$$(ninja -C $(ORACLE_DIR) -t commands realm-core/src/realm/CMakeFiles/Storage.dir/array.cpp.o </dev/null \
	         | tail -1 | tr ' ' '\n' | grep '^-D' | tr '\n' ' '); \
	if [ -z "$$defs" ]; then echo "$(R)layout-check: could not read the oracle's compile flags$(N)"; exit 1; fi; \
	$(CXX) $$defs -I$(UPSTREAM)/src -I$(ORACLE_DIR)/realm-core/src -std=c++20 -O0 -DNDEBUG -w \
	  $(LAYOUT_PROBE) $(ORACLE_DIR)/realm-core/src/realm/librealm.a $(LAYOUT_LIBS) \
	  -o $(BUILD)/layout/layout_probe
	@$(BUILD)/layout/layout_probe > $(BUILD)/layout/layout.rs
	@if [ "$(LAYOUT_UPDATE)" = 1 ]; then \
	  cp $(BUILD)/layout/layout.rs $(LAYOUT_RS); echo "$(Y)layout.rs regenerated$(N) — review the diff"; \
	elif diff -u $(LAYOUT_RS) $(BUILD)/layout/layout.rs; then \
	  echo "  $(G)ok$(N)   C++ layouts match nmdb/crates/nmdb-core/src/abi/layout.rs"; \
	else \
	  echo "$(R)LAYOUT DRIFT$(N) — this toolchain lays out C++ objects differently from what the Rust assumes."; \
	  exit 1; \
	fi

# ---------------------------------------------------------------------------
# api-check — random operations through the public C API, and files read by the other stack.
#
# The probes know only `realm.h`, so they do not care how the classes of a stack look. They drive
# objects, lists, sets, dictionaries, their callbacks, copies and references of their
# handles, queries, schemas, migrations, documents, errors, the log and whole realms, at random, the same way in both
# stacks. Both must print the same outcomes and errors, and write the same file but for
# unused bytes. Then each stack prints all that is in the files of the other, also in those
# of diff-test.
#
# A probe in API_PORT_ONLY does what damages the memory in C++ (see the journal), so only the
# port runs it. It knows itself what must be in the realm, and the oracle reads the file.
# ---------------------------------------------------------------------------
# Each name is a file `<name>_probe.cpp`.
API_PROBES := collections documents handles interface notifications objects query realms storage
API_PORT_ONLY := repairs
API_SEEDS ?= 200

# $(call api_link,<name of the probe>,<build directory>,<libraries that come first>)
api_link = $(call probe_link,c_api/$(1),$(2),$(3))
define probe_link
$(CXX) -I$(UPSTREAM)/src -I$(2)/realm-core/src -std=c++20 -O1 -Wall -Wextra \
  $(MIGRATION)/checks/$(1)_probe.cpp \
  -Wl,--start-group $(3) $(2)/realm-core/src/realm/object-store/c_api/librealm-ffi-static.a \
  $(2)/realm-core/src/realm/object-store/librealm-object-store.a \
  $(2)/realm-core/src/realm/parser/librealm-parser.a \
  $(2)/realm-core/src/realm/librealm.a -Wl,--end-group $(LAYOUT_LIBS) -ldl
endef

api-check: oracle hybrid diff-test
	@mkdir -p $(BUILD)/api
	@$(foreach p,$(API_PROBES),$(call api_link,$(p),$(ORACLE_DIR),) -o $(BUILD)/api/$(p)-oracle && \
	  $(call api_link,$(p),$(HYBRID_DIR),$(RUST_LIB)) -Wl,-Map=$(BUILD)/api/$(p)-hybrid.map -o $(BUILD)/api/$(p)-hybrid &&) true
	@$(foreach p,$(API_PORT_ONLY),$(call api_link,$(p),$(HYBRID_DIR),$(RUST_LIB)) -Wl,-Map=$(BUILD)/api/$(p)-hybrid.map \
	  -o $(BUILD)/api/$(p)-hybrid &&) true
	@python3 $(MIGRATION)/checks/c_api/api_check.py --seeds $(API_SEEDS) --no-aslr "$(NOASLR)" \
	  --compare $(HARNESS)/compare_realm.py $(BUILD)/api $(OUT) $(API_PROBES) --port-only $(API_PORT_ONLY)

# ---------------------------------------------------------------------------
# crash-check — what is in the file after a crash, and with many processes at once.
#
# `powercut_probe` has its own `msync`, `fsync` and so on. At each of these calls it makes the files that would be there
# if the process ended or the power failed at that moment, and opens them. Each must have the content of before the commit or
# of after it. It also lets these calls fail, as with a full disk. Both stacks must do the same.
#
# In `crowd_probe`, some processes with some threads each write to one file, read it, and wait for changes. Some are killed.
# See `crash_check.py` for what C++ cannot do.
# ---------------------------------------------------------------------------
CRASH_PROBES := powercut crowd
CRASH_SEEDS ?= 10

crash-check: oracle hybrid
	@mkdir -p $(BUILD)/api
	@$(foreach p,$(CRASH_PROBES),$(call probe_link,crash/$(p),$(ORACLE_DIR),) -o $(BUILD)/api/$(p)-oracle && \
	  $(call probe_link,crash/$(p),$(HYBRID_DIR),$(RUST_LIB)) -Wl,-Map=$(BUILD)/api/$(p)-hybrid.map -o $(BUILD)/api/$(p)-hybrid &&) true
	@python3 $(MIGRATION)/checks/crash/crash_check.py --seeds $(CRASH_SEEDS) --no-aslr "$(NOASLR)" $(BUILD)/api

# How long common operations take in both stacks. Nothing depends on this: the times are those of this machine.
SPEED_OBJECTS ?= 100000
speed: oracle hybrid
	@mkdir -p $(BUILD)/api
	@$(call api_link,speed,$(ORACLE_DIR),) -o $(BUILD)/api/speed-oracle
	@$(call api_link,speed,$(HYBRID_DIR),$(RUST_LIB)) -Wl,-Map=$(BUILD)/api/speed-hybrid.map -o $(BUILD)/api/speed-hybrid
	@python3 $(MIGRATION)/checks/c_api/speed.py $(BUILD)/api --objects $(SPEED_OBJECTS)

verify: doctor oracle layout-check hybrid determinism-check compare-check diff-test api-check crash-check format-compat fault-check
	@echo
	@echo "$(G)VERIFY PASSED$(N) — oracle deterministic, hybrid byte-identical, corpus agrees."

# ---------------------------------------------------------------------------
# shim-report — the health metric. Should rise early, then fall.
# Rising across two consecutive reflection passes means the port is spreading
# rather than converging; stop adding units and consolidate.
# ---------------------------------------------------------------------------
shim-report:
	@total=$$(find $(UPSTREAM)/src/realm -name '*.cpp' | wc -l | tr -d ' '); \
	ported=$$(find $(ROOT)/crates/realm-capi $(ROOT)/nmdb/crates -name '*.rs' 2>/dev/null | wc -l | tr -d ' '); \
	shims=$$(grep -rn "TODO(shim)\|unimplemented!\|extern \"C\"" $(ROOT)/crates/realm-capi $(ROOT)/nmdb/crates 2>/dev/null | wc -l | tr -d ' '); \
	echo "  C++ translation units in upstream/src/realm : $$total"; \
	echo "  Rust source files here and in nmdb/         : $$ported"; \
	echo "  shim / extern-C boundary points             : $$shims"; \
	echo; \
	echo "  Watch the third number, not the second. A boundary count that grows for"; \
	echo "  two reflection passes running means the port is spreading, not converging."

clean-out:
	@rm -rf $(OUT)

clean:
	@rm -rf $(BUILD)
	@echo "removed build/"
