//! Port of `upstream/src/realm/util/random.cpp`:
//! `_impl::get_extra_seed_entropy`.
//!
//! The three outputs, as in the oracle object: the low 32 bits of
//! `system_clock::now()` (`high_resolution_clock` is `system_clock` in
//! libstdc++), `getpid()`, and the post-incremented value of a file-local
//! atomic counter (`lock xadd` + 1, wrapping).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::sync::atomic::{AtomicU32, Ordering};

static G_COUNTER: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" {
    #[link_name = "_ZNSt6chrono3_V212system_clock3nowEv"]
    safe fn system_clock_now() -> i64;
}

/// `void _impl::get_extra_seed_entropy(unsigned&, unsigned&, unsigned&)`
#[export_name = "_ZN5realm5_impl22get_extra_seed_entropyERjS1_S1_"]
pub extern "C" fn get_extra_seed_entropy(e1: &mut u32, e2: &mut u32, e3: &mut u32) {
    *e1 = system_clock_now() as u32;
    *e2 = std::process::id();
    *e3 = G_COUNTER.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
}
