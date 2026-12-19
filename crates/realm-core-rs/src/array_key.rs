//! Port of `upstream/src/realm/array_key.cpp`.
//!
//! The TU holds only the two `ArrayKeyBase<N>::verify()` specialisations
//! (`N = 0` for link lists, `N = 1` for single links). Their bodies are
//! `#ifdef REALM_DEBUG`, and the stacks build without it, so in this build
//! both are empty (`endbr64; ret` in the oracle object). They are the object's
//! only sole-defined symbols. Everything else `ArrayKeyBase` does is inline in
//! `array_key.hpp` and is compiled into its callers, not into this unit.
//!
//! Nothing here reaches the file, so no negative control can see it. The gate's
//! evidence for this unit is that the C++ object is no longer linked
//! (`check_replaced.sh`) and that the traces stay byte-identical without it.

/// `void ArrayKeyBase<0>::verify() const` — empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm12ArrayKeyBaseILi0EE6verifyEv"]
pub extern "C" fn verify_0(_this: *const u8) {}

/// `void ArrayKeyBase<1>::verify() const` — empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm12ArrayKeyBaseILi1EE6verifyEv"]
pub extern "C" fn verify_1(_this: *const u8) {}
