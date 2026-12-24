//! Port of `upstream/src/realm/disable_sync_to_disk.cpp`.
//!
//! One process-wide flag that turns off fsync. No on-disk layout: it only decides
//! whether pages are flushed, never what is written, so diff-test can confirm the
//! link but cannot judge the logic. The logic is a single atomic.
//!
//! C++: `std::atomic<bool> g_disable_sync_to_disk(false)` with default
//! (`seq_cst`) loads and stores. Mirrored with `SeqCst`.

use core::sync::atomic::{AtomicBool, Ordering};

static G_DISABLE_SYNC_TO_DISK: AtomicBool = AtomicBool::new(false);

/// `void realm::disable_sync_to_disk(bool disable)`
#[export_name = "_ZN5realm20disable_sync_to_diskEb"]
pub extern "C" fn disable_sync_to_disk(disable: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let disable: bool = disable as u8 != 0;
    G_DISABLE_SYNC_TO_DISK.store(disable, Ordering::SeqCst);
}

/// `bool realm::get_disable_sync_to_disk() noexcept`
#[export_name = "_ZN5realm24get_disable_sync_to_diskEv"]
pub extern "C" fn get_disable_sync_to_disk() -> bool {
    G_DISABLE_SYNC_TO_DISK.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        assert!(!get_disable_sync_to_disk());
        disable_sync_to_disk(1);
        assert!(get_disable_sync_to_disk());
        disable_sync_to_disk(0);
        assert!(!get_disable_sync_to_disk());
    }
}
