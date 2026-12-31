---
description: Rules for unsafe code in the Rust crate. New code follows all of them; existing code is converted module by module.
paths:
  - "crates/**/*.rs"
  - "nmdb/crates/**/*.rs"
---

# Unsafe Rust

These follow Google's published guidance
([Chromium](https://chromium.googlesource.com/chromium/src.git/+/main/docs/rust/unsafe.md),
[Fuchsia unsafe](https://fuchsia.googlesource.com/fuchsia/+/HEAD/docs/development/languages/rust/unsafe.md),
[Fuchsia rubric](https://fuchsia.googlesource.com/fuchsia/+/main/docs/development/api/rust.md) and
[Comprehensive Rust](https://google.github.io/comprehensive-rust/unsafe-deep-dive/rules-of-the-game/3-shapes-of-sound-rust.html)),
Microsoft's ([safety](https://microsoft.github.io/rust-guidelines/guidelines/safety),
[FFI](https://microsoft.github.io/rust-guidelines/guidelines/ffi/index.html)) and the
[Rustonomicon](https://doc.rust-lang.org/nomicon/working-with-unsafe.html).
Byte-identity and allocation order still come first.

- **Decide in safe code.** Turn a C++ pointer into a slice or a reference once,
  then compute in safe functions. `src/format.rs` is the model: it packs every
  array element and forbids `unsafe`.
- **Say why each block is sound.** Every `unsafe` block and `unsafe impl` has a
  `// SAFETY:` comment that names the facts it relies on.
- **Say what callers must guarantee.** Every `unsafe fn` has a `# Safety` section.
  `src/abi/array.rs` defines the terms to reuse: valid, attached, writable.
- **Keep unsafe operations in `unsafe` blocks,** even inside an `unsafe fn`.
  `src/lib.rs` denies `unsafe_op_in_unsafe_fn`, `clippy::undocumented_unsafe_blocks`
  and `clippy::missing_safety_doc` for the whole crate. Do not opt a module out.
  The first is checked by every build, the others by `cargo clippy`.
- **Call ported code directly.** Do not declare the C++ symbol of a function that
  already exists in Rust: the compiler cannot check that signature.
- **Name fields, do not add offsets.** Mirror a C++ object as a `#[repr(C)]`
  struct with `size_of` and `offset_of` asserts against `abi/layout.rs`.
- **Do not make a function safe if a caller can misuse it.** A safe function must
  be sound for every argument.
- **Do not make a function `unsafe` if misuse cannot cause undefined behaviour.**
- **Keep logic apart from the C translation.** An exported function turns its
  pointers into references, slices or handles, then calls Rust that does the work.
  Skip this where it would change allocation order or exception behaviour.
- **Keep raw pointer fields private** to the module that upholds their invariants.
- **Run modules that need no C++ under Miri:**
  `cargo +nightly miri test <module>::`.
- **Use the shared value types.** `src/types.rs` defines `StringData`, `BinaryData`,
  `TableRef`, `MemRef` and `ErrorCode` once. Do not write a private copy.
- **The unsafe count must not rise.** CI runs `migration/tools/unsafe_count.py`.
  After lowering a count, run it with `--update` in the same PR.
