//! `object-store/collection_notifications.cpp`: `NotificationToken`.
//!
//! The token is `{ util::AtomicSharedPtr<CollectionNotifier> m_notifier;
//! uint64_t m_token; }`. On this platform `AtomicSharedPtr<T, true>` is a
//! bare `std::shared_ptr<T>` reached through the `std::atomic_*` free
//! functions, which lock libstdc++'s `_Sp_locker` mutex pool keyed by the
//! `shared_ptr`'s address. The lock is held only while the two words are
//! swapped; a released control block is released after the unlock.

use crate::db::{sp_add_ref, sp_release};

/// `sizeof(NotificationToken)`: the `shared_ptr` (two words), then the token.
const TOKEN_SIZE: usize = 24;
const M_TOKEN: usize = 16;

/// `std::_Sp_locker`: two key bytes.
#[repr(C)]
struct SpLocker([u8; 2]);
const _: () = assert!(core::mem::size_of::<SpLocker>() == 2);

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt10_Sp_lockerC1EPKv"]
    fn sp_locker_ctor(this: *mut SpLocker, p: *const u8);
    #[link_name = "_ZNSt10_Sp_lockerD1Ev"]
    fn sp_locker_dtor(this: *mut SpLocker);
    #[link_name = "_ZN5realm5_impl18CollectionNotifier26suppress_next_notificationEm"]
    fn collection_notifier_suppress_next_notification(this: *mut u8, token: u64);
    #[link_name = "_ZN5realm5_impl18CollectionNotifier15remove_callbackEm"]
    fn collection_notifier_remove_callback(this: *mut u8, token: u64);
}

/// The `shared_ptr` words `[ptr, control block]` of a token.
#[inline]
unsafe fn words(this: *mut u8) -> *mut [*mut u8; 2] {
    this.cast()
}
#[inline]
unsafe fn token(this: *const u8) -> u64 {
    *(this.add(M_TOKEN) as *const u64)
}

/// Runs `f` with `_Sp_locker(p)` held (the locker's constructor and
/// destructor do not throw, and nothing inside `f` does).
#[inline]
unsafe fn locked<R>(p: *const u8, f: impl FnOnce() -> R) -> R {
    let mut l = SpLocker([0; 2]);
    sp_locker_ctor(&mut l, p);
    let r = f();
    sp_locker_dtor(&mut l);
    r
}

/// A `shared_ptr<CollectionNotifier>` local: releases its control block
/// when dropped (on the normal path or on unwind).
struct Local([*mut u8; 2]);
impl Drop for Local {
    fn drop(&mut self) {
        if !self.0[1].is_null() {
            unsafe { sp_release(self.0[1]) }
        }
    }
}

/// `std::atomic_exchange(&m_ptr, {})`
unsafe fn exchange_null(this: *mut u8) -> Local {
    Local(locked(this, || core::mem::replace(&mut *words(this), [core::ptr::null_mut(); 2])))
}

/// `NotificationToken(std::shared_ptr<CollectionNotifier>, uint64_t)`: the
/// by-value `shared_ptr` (passed by address) is moved from.
#[export_name = "_ZN5realm17NotificationTokenC1ESt10shared_ptrINS_5_impl18CollectionNotifierEEm"]
pub unsafe extern "C" fn notification_token_ctor(this: *mut u8, notifier: *mut [*mut u8; 2], tok: u64) {
    let w = core::mem::replace(&mut *notifier, [core::ptr::null_mut(); 2]);
    *(this.add(M_TOKEN) as *mut u64) = tok;
    *words(this) = w;
}
#[export_name = "_ZN5realm17NotificationTokenC2ESt10shared_ptrINS_5_impl18CollectionNotifierEEm"]
pub unsafe extern "C" fn notification_token_ctor2(this: *mut u8, notifier: *mut [*mut u8; 2], tok: u64) {
    notification_token_ctor(this, notifier, tok)
}

/// `NotificationToken(NotificationToken&&) = default`: `AtomicSharedPtr`'s
/// move constructor (`atomic_exchange(&src, {})`), then the token.
#[export_name = "_ZN5realm17NotificationTokenC1EOS0_"]
pub unsafe extern "C" fn notification_token_move_ctor(this: *mut u8, src: *mut u8) {
    let w = locked(src, || core::mem::replace(&mut *words(src), [core::ptr::null_mut(); 2]));
    *words(this) = w;
    *(this.add(M_TOKEN) as *mut u64) = token(src);
}
#[export_name = "_ZN5realm17NotificationTokenC2EOS0_"]
pub unsafe extern "C" fn notification_token_move_ctor2(this: *mut u8, src: *mut u8) {
    notification_token_move_ctor(this, src)
}

/// `void NotificationToken::unregister()`:
/// `if (auto notifier = m_notifier.exchange({})) notifier->remove_callback(m_token);`
#[export_name = "_ZN5realm17NotificationToken10unregisterEv"]
pub unsafe extern "C-unwind" fn notification_token_unregister(this: *mut u8) {
    let notifier = exchange_null(this);
    if !notifier.0[0].is_null() {
        collection_notifier_remove_callback(notifier.0[0], token(this));
    }
}

/// `void NotificationToken::suppress_next()`:
/// `m_notifier.load()->suppress_next_notification(m_token);` (no null check).
#[export_name = "_ZN5realm17NotificationToken13suppress_nextEv"]
pub unsafe extern "C-unwind" fn notification_token_suppress_next(this: *mut u8) {
    let notifier = Local(locked(this, || {
        let w = *words(this);
        if !w[1].is_null() {
            sp_add_ref(w[1]);
        }
        w
    }));
    collection_notifier_suppress_next_notification(notifier.0[0], token(this));
}

/// `~NotificationToken()`: `unregister()`, then `~AtomicSharedPtr()`. The
/// destructor is implicitly `noexcept`.
#[export_name = "_ZN5realm17NotificationTokenD1Ev"]
pub unsafe extern "C" fn notification_token_dtor(this: *mut u8) {
    crate::cxx::noexcept(|| notification_token_unregister(this));
    let cb = (*words(this))[1];
    if !cb.is_null() {
        sp_release(cb);
    }
}
#[export_name = "_ZN5realm17NotificationTokenD2Ev"]
pub unsafe extern "C" fn notification_token_dtor2(this: *mut u8) {
    notification_token_dtor(this)
}

/// `NotificationToken& operator=(NotificationToken&& rgt)`: `unregister()`,
/// then `std::atomic_store(&m_ptr, std::atomic_exchange(&rgt.m_ptr, {}))`
/// (the old value released after the unlock), then the token.
#[export_name = "_ZN5realm17NotificationTokenaSEOS0_"]
pub unsafe extern "C-unwind" fn notification_token_move_assign(this: *mut u8, rgt: *mut u8) -> *mut u8 {
    if this != rgt {
        notification_token_unregister(this);
        let w = locked(rgt, || core::mem::replace(&mut *words(rgt), [core::ptr::null_mut(); 2]));
        let old = Local(locked(this, || core::mem::replace(&mut *words(this), w)));
        drop(old);
        *(this.add(M_TOKEN) as *mut u64) = token(rgt);
    }
    this
}

const _: () = assert!(TOKEN_SIZE == 2 * core::mem::size_of::<usize>() + 8);
