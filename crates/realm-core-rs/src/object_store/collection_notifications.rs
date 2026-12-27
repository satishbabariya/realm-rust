//! `object-store/collection_notifications.cpp`: `NotificationToken`.
//!
//! The token is `{ util::AtomicSharedPtr<CollectionNotifier> m_notifier;
//! uint64_t m_token; }`. On this platform `AtomicSharedPtr<T, true>` is a
//! bare `std::shared_ptr<T>` reached through the `std::atomic_*` free
//! functions, which lock libstdc++'s `_Sp_locker` mutex pool keyed by the
//! `shared_ptr`'s address. The lock is held only while the two words are
//! swapped; a released control block is released after the unlock.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::db::{sp_add_ref, sp_release};
use crate::object_store::collection_notifier::{
    collection_notifier_remove_callback, collection_notifier_suppress_next_notification,
};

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
}

/// The `shared_ptr` words `[ptr, control block]` of a token.
#[inline]
fn words(this: *mut u8) -> *mut [*mut u8; 2] {
    this.cast()
}
/// # Safety
///
/// `this` points to a live `NotificationToken`.
#[inline]
unsafe fn token(this: *const u8) -> u64 {
    // SAFETY: the caller guarantees a live token; m_token is its u64 at +16.
    unsafe {
        *(this.add(M_TOKEN) as *const u64)
    }
}

/// Runs `f` with `_Sp_locker(p)` held (the locker's constructor and
/// destructor do not throw, and nothing inside `f` does).
///
/// # Safety
///
/// `p` is the address of a live `shared_ptr` (the lock pool key); `f` does not
/// unwind.
#[inline]
unsafe fn locked<R>(p: *const u8, f: impl FnOnce() -> R) -> R {
    // SAFETY: the locker is a local; the ctor/dtor pair locks and unlocks the pool mutex for `p`.
    unsafe {
        let mut l = SpLocker([0; 2]);
        sp_locker_ctor(&mut l, p);
        let r = f();
        sp_locker_dtor(&mut l);
        r
    }
}

/// A `shared_ptr<CollectionNotifier>` local: releases its control block
/// when dropped (on the normal path or on unwind).
struct Local([*mut u8; 2]);
impl Drop for Local {
    fn drop(&mut self) {
        if !self.0[1].is_null() {
            // SAFETY: the local owns one reference to this control block.
            unsafe { sp_release(self.0[1]) }
        }
    }
}

/// `std::atomic_exchange(&m_ptr, {})`
///
/// # Safety
///
/// `this` points to a live `NotificationToken`.
unsafe fn exchange_null(this: *mut u8) -> Local {
    // SAFETY: the caller guarantees a live token; its words are swapped under the pool lock.
    unsafe {
        Local(locked(this, || core::mem::replace(&mut *words(this), [core::ptr::null_mut(); 2])))
    }
}

/// `NotificationToken(std::shared_ptr<CollectionNotifier>, uint64_t)`: the
/// by-value `shared_ptr` (passed by address) is moved from.
///
/// # Safety
///
/// `this` points to uninitialised `NotificationToken` storage; `notifier` points to a live
/// `shared_ptr<CollectionNotifier>` that is moved from.
#[export_name = "_ZN5realm17NotificationTokenC1ESt10shared_ptrINS_5_impl18CollectionNotifierEEm"]
pub unsafe extern "C" fn notification_token_ctor(this: *mut u8, notifier: *mut [*mut u8; 2], tok: u64) {
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        let w = core::mem::replace(&mut *notifier, [core::ptr::null_mut(); 2]);
        *(this.add(M_TOKEN) as *mut u64) = tok;
        *words(this) = w;
    }
}
/// # Safety
///
/// As [`notification_token_ctor`].
#[export_name = "_ZN5realm17NotificationTokenC2ESt10shared_ptrINS_5_impl18CollectionNotifierEEm"]
pub unsafe extern "C" fn notification_token_ctor2(this: *mut u8, notifier: *mut [*mut u8; 2], tok: u64) {
    // SAFETY: same contract.
    unsafe {
        notification_token_ctor(this, notifier, tok)
    }
}

/// `NotificationToken(NotificationToken&&) = default`: `AtomicSharedPtr`'s
/// move constructor (`atomic_exchange(&src, {})`), then the token.
///
/// # Safety
///
/// `this` points to uninitialised `NotificationToken` storage; `src` points to a distinct live token,
/// left empty.
#[export_name = "_ZN5realm17NotificationTokenC1EOS0_"]
pub unsafe extern "C" fn notification_token_move_ctor(this: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        let w = locked(src, || core::mem::replace(&mut *words(src), [core::ptr::null_mut(); 2]));
        *words(this) = w;
        *(this.add(M_TOKEN) as *mut u64) = token(src);
    }
}
/// # Safety
///
/// As [`notification_token_move_ctor`].
#[export_name = "_ZN5realm17NotificationTokenC2EOS0_"]
pub unsafe extern "C" fn notification_token_move_ctor2(this: *mut u8, src: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        notification_token_move_ctor(this, src)
    }
}

/// `void NotificationToken::unregister()`:
/// `if (auto notifier = m_notifier.exchange({})) notifier->remove_callback(m_token);`
///
/// # Safety
///
/// `this` points to a live `NotificationToken`.
#[export_name = "_ZN5realm17NotificationToken10unregisterEv"]
pub unsafe extern "C-unwind" fn notification_token_unregister(this: *mut u8) {
    // SAFETY: the caller guarantees a live token; a non-null notifier is kept alive by `notifier`.
    unsafe {
        let notifier = exchange_null(this);
        if !notifier.0[0].is_null() {
            collection_notifier_remove_callback(notifier.0[0], token(this));
        }
    }
}

/// `void NotificationToken::suppress_next()`:
/// `m_notifier.load()->suppress_next_notification(m_token);` (no null check).
///
/// # Safety
///
/// `this` points to a live `NotificationToken` with a non-null notifier (upstream does not
/// check).
#[export_name = "_ZN5realm17NotificationToken13suppress_nextEv"]
pub unsafe extern "C-unwind" fn notification_token_suppress_next(this: *mut u8) {
    // SAFETY: the caller guarantees a live token with a notifier; the added reference keeps it alive for the call.
    unsafe {
        let notifier = Local(locked(this, || {
            let w = *words(this);
            if !w[1].is_null() {
                sp_add_ref(w[1]);
            }
            w
        }));
        collection_notifier_suppress_next_notification(notifier.0[0], token(this));
    }
}

/// `~NotificationToken()`: `unregister()`, then `~AtomicSharedPtr()`. The
/// destructor is implicitly `noexcept`.
///
/// # Safety
///
/// `this` points to a live `NotificationToken`; it is not used again.
#[export_name = "_ZN5realm17NotificationTokenD1Ev"]
pub unsafe extern "C" fn notification_token_dtor(this: *mut u8) {
    // SAFETY: the caller guarantees a live token destroyed once.
    unsafe {
        crate::cxx::noexcept(|| notification_token_unregister(this));
        let cb = (*words(this))[1];
        if !cb.is_null() {
            sp_release(cb);
        }
    }
}
/// # Safety
///
/// As [`notification_token_dtor`].
#[export_name = "_ZN5realm17NotificationTokenD2Ev"]
pub unsafe extern "C" fn notification_token_dtor2(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        notification_token_dtor(this)
    }
}

/// `NotificationToken& operator=(NotificationToken&& rgt)`: `unregister()`,
/// then `std::atomic_store(&m_ptr, std::atomic_exchange(&rgt.m_ptr, {}))`
/// (the old value released after the unlock), then the token.
///
/// # Safety
///
/// `this` points to a live `NotificationToken`; `rgt` points to a live token
/// (it may be `this`).
#[export_name = "_ZN5realm17NotificationTokenaSEOS0_"]
pub unsafe extern "C-unwind" fn notification_token_move_assign(this: *mut u8, rgt: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees both tokens.
    unsafe {
        if this != rgt {
            notification_token_unregister(this);
            let w = locked(rgt, || core::mem::replace(&mut *words(rgt), [core::ptr::null_mut(); 2]));
            let old = Local(locked(this, || core::mem::replace(&mut *words(this), w)));
            drop(old);
            *(this.add(M_TOKEN) as *mut u64) = token(rgt);
        }
        this
    }
}

const _: () = assert!(TOKEN_SIZE == 2 * core::mem::size_of::<usize>() + 8);
