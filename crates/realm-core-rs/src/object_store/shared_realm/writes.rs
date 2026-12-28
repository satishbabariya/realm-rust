//! `Realm`'s write transactions: the synchronous `begin`/`commit`/`cancel`,
//! the asynchronous write queue (`m_async_write_q`, a
//! `deque<AsyncWriteDesc>`) and commit queue (`m_async_commit_q`, a
//! `vector<AsyncCommitDesc>`), `run_writes` and its scheduling lambdas,
//! `notify`/`refresh`, `invalidate`, `convert` and `delete_files`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::libstdcxx::StdString;
use super::*;
use crate::object_store::schema::Dq;
use crate::group::write_path as group_write;
use crate::object_store::transact_log_handler::cancel as transaction_cancel;
use crate::transaction::{
    async_complete_writes as transaction_async_complete_writes,
    promote_to_async as transaction_promote_to_async, Transaction,
};
use crate::transaction::replicate::copy_to as transaction_copy_to;

core::arch::global_asm!(
    r#"


    .section .rodata.realm_rs_sr_writes_names,"a"
    .p2align 4
realm_rs_sr_rw_ts:
    .asciz "*N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZNS_5Realm27run_writes_on_proper_threadEvEUlvE_EE"
realm_rs_sr_ecw2_ts:
    .asciz "*N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZZNS_5Realm17end_current_writeEbENUlvE_clEvEUlvE_EE"
realm_rs_sr_ecw_ts:
    .asciz "*N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZNS_5Realm17end_current_writeEbEUlvE_EE"

    .section .data.rel.ro.realm_rs_sr_writes_rtti,"aw"
    .p2align 3
realm_rs_sr_rw_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_sr_rw_ts
    .quad _ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE
    .globl realm_rs_sr_rw_vtable
    .hidden realm_rs_sr_rw_vtable
realm_rs_sr_rw_vtable:
    .quad 0
    .quad realm_rs_sr_rw_ti
    .quad realm_rs_sr_rw_d1
    .quad realm_rs_sr_rw_d0
    .quad realm_rs_sr_rw_call
realm_rs_sr_ecw2_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_sr_ecw2_ts
    .quad _ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE
    .globl realm_rs_sr_ecw2_vtable
    .hidden realm_rs_sr_ecw2_vtable
realm_rs_sr_ecw2_vtable:
    .quad 0
    .quad realm_rs_sr_ecw2_ti
    .quad realm_rs_sr_ecw2_d1
    .quad realm_rs_sr_ecw2_d0
    .quad realm_rs_sr_ecw2_call
realm_rs_sr_ecw_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_sr_ecw_ts
    .quad _ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE
    .globl realm_rs_sr_ecw_vtable
    .hidden realm_rs_sr_ecw_vtable
realm_rs_sr_ecw_vtable:
    .quad 0
    .quad realm_rs_sr_ecw_ti
    .quad realm_rs_sr_ecw_d1
    .quad realm_rs_sr_ecw_d0
    .quad realm_rs_sr_ecw_call
    .text
"#,
    options(att_syntax)
);

extern "C" {
    static realm_rs_sr_rw_vtable: [*const u8; 5];
    static realm_rs_sr_ecw_vtable: [*const u8; 5];
    static realm_rs_sr_ecw2_vtable: [*const u8; 5];
}

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt17current_exceptionv"]
    fn std_current_exception(ret: *mut *mut u8) -> *mut *mut u8;
    #[link_name = "_ZNSt15__exception_ptr13exception_ptr9_M_addrefEv"]
    fn exception_ptr_addref(p: *mut *mut u8);
    #[link_name = "_ZNSt15__exception_ptr13exception_ptr10_M_releaseEv"]
    fn exception_ptr_release(p: *mut *mut u8);
}

/// `Transaction` virtual `get_repl()` and `Replication` virtual
/// `get_history_type()`.
const TR_GET_REPL: usize = 0x28;
const REPL_GET_HISTORY_TYPE: usize = 0xf0;

/// `RealmConfig::sync_config` (a `shared_ptr`, null without sync) and
/// `force_sync_history`.
const C_SYNC_CONFIG: usize = C_SYNC;

// ---------------------------------------------------------------------------
// The queues
// ---------------------------------------------------------------------------

/// `AsyncWriteDesc { UniqueFunction<void()> writer; bool notify_only;
/// unsigned handle; }`
const AW_WRITER: usize = 0;
const AW_NOTIFY_ONLY: usize = 8;
const AW_HANDLE: usize = 12;
const AW_SIZE: usize = 16;
/// `AsyncCommitDesc { UniqueFunction<void(std::exception_ptr)>
/// when_completed; unsigned handle; }`
const AC_WHEN_COMPLETED: usize = 0;
const AC_HANDLE: usize = 8;
const AC_SIZE: usize = 16;

/// # Safety
///
/// `p` points to a constructed `AsyncWriteDesc`, not used again.
unsafe fn aw_destroy(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        uf_delete(rd(p, AW_WRITER))
    }
}
/// `AsyncWriteDesc` move assignment.
///
/// # Safety
///
/// `dst` and `src` point to constructed `AsyncWriteDesc`s.
unsafe fn aw_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let old: *mut u8 = rd(dst, AW_WRITER);
        let v: *mut u8 = rd(src, AW_WRITER);
        wr(src, AW_WRITER, null_mut::<u8>());
        wr(dst, AW_WRITER, v);
        uf_delete(old);
        wr(dst, AW_NOTIFY_ONLY, rd::<u8>(src, AW_NOTIFY_ONLY));
        wr(dst, AW_HANDLE, rd::<u32>(src, AW_HANDLE));
    }
}
const WRITE_Q: Dq = Dq::new(AW_SIZE, aw_destroy);
const _: () = assert!(AW_SIZE == 16 && AC_SIZE == 16);

/// `m_async_write_q`'s constructor.
///
/// # Safety
///
/// `q` is storage for the `deque<AsyncWriteDesc>`.
pub(super) unsafe fn deque_init(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        WRITE_Q.init(q)
    }
}
/// `m_async_write_q`'s destructor.
///
/// # Safety
///
/// `q` points to the constructed `deque<AsyncWriteDesc>`, not used again.
pub(super) unsafe fn deque_destroy(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        WRITE_Q.destroy(q)
    }
}
/// # Safety
///
/// `this` points to a live `Realm`.
#[inline]
unsafe fn write_q(this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        this.add(R_WQ)
    }
}
/// # Safety
///
/// `this` points to a live `Realm`.
#[inline]
unsafe fn write_q_empty(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        WRITE_Q.empty(this.add(R_WQ))
    }
}

/// # Safety
///
/// `this` points to a live `Realm`.
#[inline]
unsafe fn cq_begin(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(this, R_CQ)
    }
}
/// # Safety
///
/// `this` points to a live `Realm`.
#[inline]
unsafe fn cq_end(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(this, R_CQ + 8)
    }
}
/// # Safety
///
/// `this` points to a live `Realm`.
#[inline]
unsafe fn commit_q_empty(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        cq_begin(this) == cq_end(this)
    }
}
/// `~vector<AsyncCommitDesc>()` on a `[begin, end, cap]` triple.
///
/// # Safety
///
/// `v` is the `[begin, end, cap]` of a `vector<AsyncCommitDesc>` whose elements are destroyed; not used again.
unsafe fn commit_vec_free(v: [*mut u8; 3]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = v[0];
        while p != v[1] {
            uf_delete(rd(p, AC_WHEN_COMPLETED));
            p = p.add(AC_SIZE);
        }
        if !v[0].is_null() {
            operator_delete(v[0], v[2] as usize - v[0] as usize);
        }
    }
}
/// `m_async_commit_q`'s destructor.
///
/// # Safety
///
/// `q` points to the constructed `vector<AsyncCommitDesc>`, not used again.
pub(super) unsafe fn commit_q_destroy(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        commit_vec_free(rd(q, 0))
    }
}

/// `std::exception_ptr` local.
struct ExceptionPtr(*mut u8);
impl ExceptionPtr {
    /// A copy of `p` (`_M_addref` when non-null).
    ///
    /// # Safety
    ///
    /// `p` is null or a live `exception_ptr` payload.
    unsafe fn copy_of(p: *mut u8) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let mut e = ExceptionPtr(p);
            if !p.is_null() {
                exception_ptr_addref(&mut e.0);
            }
            e
        }
    }
    fn current() -> Self {
        let mut e = ExceptionPtr(null_mut());
        // SAFETY: writes the current exception (or null) into the slot.
        unsafe { std_current_exception(&mut e.0) };
        e
    }
}
impl Drop for ExceptionPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the non-null pointer is a reference this value owns.
            unsafe { exception_ptr_release(&mut self.0) }
        }
    }
}

/// `m_async_exception_handler(handle, std::current_exception())`: a
/// `UniqueFunction<void(unsigned, std::exception_ptr)>`.
///
/// # Safety
///
/// `this` points to a live `Realm`.
unsafe fn call_async_exception_handler(this: *mut u8, handle: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut e = ExceptionPtr::current();
        let mut h = handle;
        let f: *mut u8 = rd(this, R_EXC_HANDLER);
        let call: unsafe extern "C-unwind" fn(*mut u8, *mut u32, *mut *mut u8) = core::mem::transmute(vslot(f, UF_CALL));
        call(f, &mut h, &mut e.0);
    }
}

// ---------------------------------------------------------------------------
// Completion callbacks and scheduling
// ---------------------------------------------------------------------------

/// `bool has_pending_async_work() const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm22has_pending_async_workEv"]
pub unsafe extern "C-unwind" fn has_pending_async_work(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        if !commit_q_empty(this) || !write_q_empty(this) {
            return true;
        }
        let t = tr(this);
        !t.is_null() && Transaction::from_ptr(t).is_async()
    }
}

/// `void call_completion_callbacks()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm25call_completion_callbacksEv"]
pub unsafe extern "C-unwind" fn call_completion_callbacks(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<usize>(this, R_RUNNING_COMPLETIONS) != 0 || commit_q_empty(this) {
            return;
        }
        let _sending_completions = CountGuard::new(at(this, R_RUNNING_COMPLETIONS));
        let error = ExceptionPtr(Transaction::from_ptr(tr(this)).take_commit_exception().into_raw());
        // auto completions = std::move(m_async_commit_q);
        struct Completions([*mut u8; 3]);
        impl Drop for Completions {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { commit_vec_free(self.0) }
            }
        }
        let completions = Completions(rd(this, R_CQ));
        wr(this, R_CQ, [null_mut::<u8>(); 3]);
        let mut cb = completions.0[0];
        while cb != completions.0[1] {
            let f: *mut u8 = rd(cb, AC_WHEN_COMPLETED);
            if !f.is_null() {
                // cb.when_completed(error): the by-value argument is a copy.
                let invoke = || {
                    let mut arg = ExceptionPtr::copy_of(error.0);
                    let call: unsafe extern "C-unwind" fn(*mut u8, *mut *mut u8) = core::mem::transmute(vslot(f, UF_CALL));
                    call(f, &mut arg.0);
                };
                if !rd::<*mut u8>(this, R_EXC_HANDLER).is_null() {
                    let handle: u32 = rd(cb, AC_HANDLE);
                    catch_all(invoke, |_| call_async_exception_handler(this, handle));
                } else {
                    invoke();
                }
            }
            cb = cb.add(AC_SIZE);
        }
        drop(completions);
        drop(error);
    }
}

/// `void run_async_completions()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm21run_async_completionsEv"]
pub unsafe extern "C-unwind" fn run_async_completions(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        call_completion_callbacks(this);
        check_pending_write_requests(this);
    }
}

/// `void check_pending_write_requests()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm28check_pending_write_requestsEv"]
pub unsafe extern "C-unwind" fn check_pending_write_requests(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !write_q_empty(this) {
            if Transaction::from_ptr(tr(this)).is_async() {
                run_writes_on_proper_thread(this);
            } else {
                coord_async_request_write_mutex(coord(this), this);
            }
        }
    }
}

/// `sizeof(SpecificImpl<lambda>)` of `run_writes_on_proper_thread`'s
/// `[self = shared_from_this()]` (vptr + the `shared_ptr`).
const RW_IMPL_SIZE: usize = 0x18;
/// `end_current_write`'s two lambdas: vptr + `self` + `this`.
const ECW_IMPL_SIZE: usize = 0x20;
const IMPL_SELF: usize = 8;
const IMPL_THIS: usize = 0x18;

/// A new `SpecificImpl` holding `self` (taken over) and, for the
/// `end_current_write` lambdas, `this`.
///
/// # Safety
///
/// `vtable` is the lambda class's vtable and `size` its size; `this` points to a live `Realm`, which `self_sp` owns.
unsafe fn new_impl(size: usize, vtable: *const [*const u8; 5], self_sp: SharedPtr, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = operator_new(size);
        let s = core::mem::ManuallyDrop::new(self_sp);
        wr(p, IMPL_SELF, s.0);
        wr(p, 0, (vtable as *const *const u8).add(2));
        if size == ECW_IMPL_SIZE {
            wr(p, IMPL_THIS, this);
        }
        p
    }
}
/// The lambdas' destructor body: release `self`.
///
/// # Safety
///
/// `p` points to a constructed scheduler lambda, not used again.
unsafe fn impl_release_self(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ctrl: *mut u8 = rd(p, IMPL_SELF + 8);
        if !ctrl.is_null() {
            sp_release(ctrl);
        }
    }
}

/// `void run_writes_on_proper_thread()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm27run_writes_on_proper_threadEv"]
pub unsafe extern "C-unwind" fn run_writes_on_proper_thread(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s: *mut u8 = rd(this, R_SCHED);
        let self_sp = db_shared_from_this(this);
        let impl_ = new_impl(RW_IMPL_SIZE, &raw const realm_rs_sr_rw_vtable, self_sp, this);
        sched_invoke(s, impl_);
    }
}

/// # Safety
///
/// `p` points to a constructed `run_writes` lambda, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_sr_rw_d1(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(p, 0, (&raw const realm_rs_sr_rw_vtable as *const *const u8).add(2));
        impl_release_self(p);
    }
}
/// # Safety
///
/// `p` points to a heap `run_writes` lambda, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_sr_rw_d0(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_rs_sr_rw_d1(p);
        operator_delete(p, RW_IMPL_SIZE);
    }
}
/// `self->run_writes();`
///
/// # Safety
///
/// `p` points to a constructed `run_writes` lambda.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_sr_rw_call(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        run_writes(rd(p, IMPL_SELF));
    }
}

/// `void end_current_write(bool check_pending = true)`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm17end_current_writeEb"]
pub unsafe extern "C-unwind" fn end_current_write(this: *mut u8, check_pending: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let check_pending = check_pending as u8 != 0;
        let t = tr(this);
        if t.is_null() {
            return;
        }
        let self_sp = db_shared_from_this(this);
        struct Uf(*mut u8);
        impl Drop for Uf {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { uf_delete(self.0) }
            }
        }
        let mut uf = Uf(new_impl(ECW_IMPL_SIZE, &raw const realm_rs_sr_ecw_vtable, self_sp, this));
        transaction_async_complete_writes(Transaction::from_ptr(t), &mut *(&raw mut uf.0).cast());
        drop(uf);
        if check_pending && commit_q_empty(this) {
            check_pending_write_requests(this);
        }
    }
}

/// # Safety
///
/// `p` points to a constructed `end_current_write` lambda, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_sr_ecw_d1(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(p, 0, (&raw const realm_rs_sr_ecw_vtable as *const *const u8).add(2));
        impl_release_self(p);
    }
}
/// # Safety
///
/// `p` points to a heap `end_current_write` lambda, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_sr_ecw_d0(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_rs_sr_ecw_d1(p);
        operator_delete(p, ECW_IMPL_SIZE);
    }
}
/// `m_scheduler->invoke([self = std::move(self), this]() mutable {...});`
///
/// # Safety
///
/// `p` points to a constructed `end_current_write` lambda.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_sr_ecw_call(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let this: *mut u8 = rd(p, IMPL_THIS);
        let s: *mut u8 = rd(this, R_SCHED);
        let self_sp = SharedPtr(rd(p, IMPL_SELF));
        wr(p, IMPL_SELF, [null_mut::<u8>(); 2]);
        let impl_ = new_impl(ECW_IMPL_SIZE, &raw const realm_rs_sr_ecw2_vtable, self_sp, this);
        sched_invoke(s, impl_);
    }
}

/// # Safety
///
/// `p` points to a constructed completion lambda, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_sr_ecw2_d1(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(p, 0, (&raw const realm_rs_sr_ecw2_vtable as *const *const u8).add(2));
        impl_release_self(p);
    }
}
/// # Safety
///
/// `p` points to a heap completion lambda, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_sr_ecw2_d0(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_rs_sr_ecw2_d1(p);
        operator_delete(p, ECW_IMPL_SIZE);
    }
}
/// `run_async_completions(); self.reset();`
///
/// # Safety
///
/// `p` points to a constructed completion lambda.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_sr_ecw2_call(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let this: *mut u8 = rd(p, IMPL_THIS);
        run_async_completions(this);
        let ctrl: *mut u8 = rd(p, IMPL_SELF + 8);
        wr(p, IMPL_SELF, [null_mut::<u8>(); 2]);
        if !ctrl.is_null() {
            sp_release(ctrl);
        }
    }
}

// ---------------------------------------------------------------------------
// Asynchronous writes
// ---------------------------------------------------------------------------

/// `void run_writes()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm10run_writesEv"]
pub unsafe extern "C-unwind" fn run_writes(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = tr(this);
        if t.is_null() {
            // Realm might have been closed
            return;
        }
        if Transaction::from_ptr(t).is_synchronizing() {
            // Wait for the synchronization complete callback before we run more
            // writes as we can't add commits while in that state
            return;
        }
        if is_in_transaction(this) {
            // A synchronous transaction was started in the meantime; we'll be
            // re-invoked when that transaction ends.
            return;
        }

        let running_writes = CountGuard::new(at(this, R_RUNNING_WRITES));
        let mut run_limit: i32 = 20; // max number of commits without full sync to disk
        while !write_q_empty(this) && !tr(this).is_null() {
            // We might have made a sync commit and thereby given up the write lock
            if !Transaction::from_ptr(tr(this)).holds_write_mutex() {
                return;
            }

            do_begin_transaction(this);

            // auto write_desc = std::move(m_async_write_q.front());
            let front = WRITE_Q.front(write_q(this));
            let writer: *mut u8 = rd(front, AW_WRITER);
            let notify_only: u8 = rd(front, AW_NOTIFY_ONLY);
            let handle: u32 = rd(front, AW_HANDLE);
            wr(front, AW_WRITER, null_mut::<u8>());
            struct Writer(*mut u8);
            impl Drop for Writer {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { uf_delete(self.0) }
                }
            }
            let writer = Writer(writer);
            WRITE_Q.pop_front(write_q(this));

            // prevent any calls to commit/cancel during a simple notification
            wr(this, R_NOTIFY_ONLY, notify_only);
            wr(this, R_BARRIER, 0u8);
            let prev_version = tr_version(tr(this));
            let mut rethrow = false;
            let mut handled = false;
            catch_std_exception(
                || {
                    let call: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(writer.0, UF_CALL));
                    call(writer.0);
                },
                |_| {
                    let t = tr(this);
                    if !t.is_null() {
                        transaction_cancel(t, rd(this, R_BINDING));
                    }
                    wr(this, R_NOTIFY_ONLY, 0u8);
                    if !rd::<*mut u8>(this, R_EXC_HANDLER).is_null() {
                        call_async_exception_handler(this, handle);
                        handled = true;
                        return;
                    }
                    end_current_write(this, 1);
                    rethrow = true;
                    cxa_rethrow();
                },
            );
            debug_assert!(!rethrow);
            if handled {
                continue;
            }

            // if we've merely delivered a notification, the full transaction will follow later
            // and terminate with a call to async commit or async cancel
            if rd::<u8>(this, R_NOTIFY_ONLY) != 0 {
                wr(this, R_NOTIFY_ONLY, 0u8);
                return;
            }

            // Realm may have been closed in the write function
            let t = tr(this);
            if t.is_null() {
                return;
            }

            let new_version = tr_version(t);
            // if we've run the full transaction, there is follow up work to do:
            if new_version > prev_version {
                // A commit was done during callback
                run_limit -= 1;
                if run_limit <= 0 {
                    break;
                }
            } else if tr_stage(t) == STAGE_WRITING {
                // Still in writing stage - we make a rollback
                let b: *mut u8 = rd(this, R_BINDING);
                transaction_cancel(transaction(this), b);
            }
            if rd::<u8>(this, R_BARRIER) != 0 {
                break;
            }
            drop(writer);
        }

        end_current_write(this, 1);
        drop(running_writes);
    }
}

/// `AsyncHandle async_begin_transaction(util::UniqueFunction<void()>&&
/// the_write_block, bool notify_only = false)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `the_write_block` points to a live `UniqueFunction`, which is moved from.
#[export_name = "_ZN5realm5Realm23async_begin_transactionEONS_4util14UniqueFunctionIFvvEEEb"]
pub unsafe extern "C-unwind" fn async_begin_transaction(this: *mut u8, the_write_block: *mut *mut u8, notify_only: u32) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let notify_only = notify_only as u8;
        check_can_create_write_transaction(this);
        if rd::<usize>(this, R_RUNNING_COMPLETIONS) != 0 {
            throw_wts(b"Can't begin a write transaction from inside a commit completion callback.");
        }
        if !sched_can_invoke(rd(this, R_SCHED)) {
            throw_wts(b"Cannot schedule async transaction. Make sure you are running from inside a run loop.");
        }

        // make sure we have a (at least a) read transaction
        transaction(this);
        let handle: u32 = rd(this, R_HANDLE);
        wr(this, R_HANDLE, handle.wrapping_add(1));
        // m_async_write_q.push_back({std::move(the_write_block), notify_only, handle});
        struct Desc(*mut u8);
        impl Drop for Desc {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { uf_delete(self.0) }
            }
        }
        let mut desc = Desc(core::mem::replace(&mut *the_write_block, null_mut()));
        WRITE_Q.push_back(write_q(this), &mut |p| {
            wr(p, AW_WRITER, core::mem::replace(&mut desc.0, null_mut()));
            wr(p, AW_NOTIFY_ONLY, notify_only);
            wr(p, AW_HANDLE, handle);
        });
        drop(desc);

        if rd::<usize>(this, R_RUNNING_WRITES) == 0
            && !Transaction::from_ptr(tr(this)).is_async()
            && tr_stage(tr(this)) != STAGE_WRITING
        {
            coord_async_request_write_mutex(coord(this), this);
        }
        handle
    }
}

/// `m_async_commit_q.push_back({std::move(completion), handle})`
///
/// # Safety
///
/// `this` points to a live `Realm`. `completion` points to a live `UniqueFunction`, which is moved from.
unsafe fn commit_q_push_back(this: *mut u8, completion: *mut u8, handle: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let end = cq_end(this);
        let cap: *mut u8 = rd(this, R_CQ + 16);
        if end != cap {
            wr(end, AC_WHEN_COMPLETED, completion);
            wr(end, AC_HANDLE, handle);
            wr(this, R_CQ + 8, end.add(AC_SIZE));
            return;
        }
        // _M_realloc_insert: the elements are relocated bitwise.
        struct Pending(*mut u8);
        impl Drop for Pending {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { uf_delete(self.0) }
            }
        }
        let pending = Pending(completion);
        let begin = cq_begin(this);
        let n = (end as usize - begin as usize) / AC_SIZE;
        const MAX: usize = usize::MAX / 2 / AC_SIZE;
        if n == MAX {
            crate::query_engine::throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let mut new_cap = n + n.max(1);
        if new_cap < n || new_cap > MAX {
            new_cap = MAX;
        }
        let buf = operator_new(new_cap * AC_SIZE);
        let pending = core::mem::ManuallyDrop::new(pending);
        let slot = buf.add(n * AC_SIZE);
        wr(slot, AC_WHEN_COMPLETED, pending.0);
        wr(slot, AC_HANDLE, handle);
        if n != 0 {
            core::ptr::copy_nonoverlapping(begin, buf, n * AC_SIZE);
        }
        if !begin.is_null() {
            operator_delete(begin, cap as usize - begin as usize);
        }
        wr(this, R_CQ, buf);
        wr(this, R_CQ + 8, slot.add(AC_SIZE));
        wr(this, R_CQ + 16, buf.add(new_cap * AC_SIZE));
    }
}

/// `m_async_commit_q.erase(it)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `it` points to an element of its commit queue.
unsafe fn commit_q_erase(this: *mut u8, it: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let end = cq_end(this);
        let mut p = it.add(AC_SIZE);
        while p != end {
            let dst = p.sub(AC_SIZE);
            let v: *mut u8 = rd(p, AC_WHEN_COMPLETED);
            let old: *mut u8 = rd(dst, AC_WHEN_COMPLETED);
            wr(p, AC_WHEN_COMPLETED, null_mut::<u8>());
            wr(dst, AC_WHEN_COMPLETED, v);
            uf_delete(old);
            wr(dst, AC_HANDLE, rd::<u32>(p, AC_HANDLE));
            p = p.add(AC_SIZE);
        }
        let last = end.sub(AC_SIZE);
        wr(this, R_CQ + 8, last);
        uf_delete(rd(last, AC_WHEN_COMPLETED));
    }
}

/// `AsyncHandle async_commit_transaction(util::UniqueFunction<void(std::exception_ptr)>&&
/// completion = nullptr, bool allow_grouping = false)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `completion` points to a live (possibly empty) `UniqueFunction`, which is moved from.
#[export_name = "_ZN5realm5Realm24async_commit_transactionEONS_4util14UniqueFunctionIFvNSt15__exception_ptr13exception_ptrEEEEb"]
pub unsafe extern "C-unwind" fn async_commit_transaction(this: *mut u8, completion: *mut *mut u8, allow_grouping: u32) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let allow_grouping = allow_grouping as u8 != 0;
        check_can_create_write_transaction(this);
        if rd::<usize>(this, R_RUNNING_COMPLETIONS) != 0 {
            throw_wts(b"Can't commit a write transaction from inside a commit completion callback.");
        }
        if !is_in_transaction(this) {
            throw_wts(b"Can't commit a non-existing write transaction");
        }

        transaction_promote_to_async(Transaction::from_ptr(tr(this)));
        // grab a version lock on current version, push it along with the done block
        // do in-buffer-cache commit_transaction();
        let handle: u32 = rd(this, R_HANDLE);
        wr(this, R_HANDLE, handle.wrapping_add(1));
        commit_q_push_back(this, core::mem::replace(&mut *completion, null_mut()), handle);
        catch_all(
            || coord_commit_write(coord(this), this, 0),
            |_| {
                // If the exception happened before the commit, we need to roll back the
                // transaction and remove the completion handler from the queue
                if is_in_transaction(this) {
                    cancel_transaction(this);
                    let mut it = cq_begin(this);
                    let end = cq_end(this);
                    while it != end && rd::<u32>(it, AC_HANDLE) != handle {
                        it = it.add(AC_SIZE);
                    }
                    if it != end {
                        commit_q_erase(this, it);
                    }
                } else if !tr(this).is_null() {
                    end_current_write(this, 0);
                }
                cxa_rethrow();
            },
        );

        if rd::<usize>(this, R_RUNNING_WRITES) != 0 {
            // we're called from with the callback loop and it will take care of releasing lock
            // if applicable, and of triggering followup runs of callbacks
            if !allow_grouping {
                wr(this, R_BARRIER, 1u8);
            }
        } else if allow_grouping {
            // we're called from outside the callback loop so we have to take care of
            // releasing any lock and of keeping callbacks coming.
            run_writes(this);
        } else {
            end_current_write(this, 0);
        }
        handle
    }
}

/// `bool async_cancel_transaction(AsyncHandle handle)`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm24async_cancel_transactionEj"]
pub unsafe extern "C-unwind" fn async_cancel_transaction(this: *mut u8, handle: u32) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        verify_open(this);
        let q = write_q(this);
        let n = WRITE_Q.size(q);
        for i in 0..n {
            if rd::<u32>(WRITE_Q.at(q, i), AW_HANDLE) == handle {
                WRITE_Q.erase(q, i, aw_move_assign);
                return true;
            }
        }
        let mut it = cq_begin(this);
        let end = cq_end(this);
        while it != end {
            if rd::<u32>(it, AC_HANDLE) == handle {
                // Just delete the callback. It is important that we know
                // that there are still commits pending.
                let old: *mut u8 = rd(it, AC_WHEN_COMPLETED);
                wr(it, AC_WHEN_COMPLETED, null_mut::<u8>());
                uf_delete(old);
                return true;
            }
            it = it.add(AC_SIZE);
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Synchronous writes
// ---------------------------------------------------------------------------

/// `void begin_transaction()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm17begin_transactionEv"]
pub unsafe extern "C-unwind" fn begin_transaction(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_can_create_write_transaction(this);
        if is_in_transaction(this) {
            throw_wts(b"The Realm is already in a write transaction");
        }
        // Any of the callbacks to user code below could drop the last remaining
        // strong reference to `this`
        let retain_self = db_shared_from_this(this);
        // make sure we have a read transaction
        transaction(this);
        do_begin_transaction(this);
        drop(retain_self);
    }
}

/// `void do_begin_transaction()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm20do_begin_transactionEv"]
pub unsafe extern "C-unwind" fn do_begin_transaction(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let sending_notifications = CountGuard::new(at(this, R_SENDING));
        catch_unsupported_schema_change(
            || coord_promote_to_write(coord(this), this),
            |_| super::schema::translate_schema_error(this),
        );
        super::schema::cache_new_schema(this);
        let t = tr(this);
        if !t.is_null() && !Transaction::from_ptr(t).has_unsynced_commits() {
            call_completion_callbacks(this);
        }
        drop(sending_notifications);
    }
}

/// `void commit_transaction()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm18commit_transactionEv"]
pub unsafe extern "C-unwind" fn commit_transaction(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_can_create_write_transaction(this);
        if !is_in_transaction(this) {
            throw_wts(b"Can't commit a non-existing write transaction");
        }

        let prev_version = tr_version_id(transaction(this));
        let audit = audit_context(this);
        if !audit.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, VersionId) = core::mem::transmute(vslot(audit, AUDIT_PREPARE_FOR_WRITE));
            f(audit, prev_version);
        }

        coord_commit_write(coord(this), this, 1);
        super::schema::cache_new_schema(this);

        // Realm might have been closed
        if !tr(this).is_null() {
            // Any previous async commits got flushed along with the sync commit
            call_completion_callbacks(this);
            // If we have pending async writes we need to rerequest the write mutex
            check_pending_write_requests(this);
        }
        let audit = audit_context(this);
        if !audit.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, VersionId, VersionId) = core::mem::transmute(vslot(audit, AUDIT_RECORD_WRITE));
            f(audit, prev_version, tr_version_id(transaction(this)));
        }
    }
}

/// `void cancel_transaction()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm18cancel_transactionEv"]
pub unsafe extern "C-unwind" fn cancel_transaction(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_can_create_write_transaction(this);
        if rd::<usize>(this, R_RUNNING_COMPLETIONS) != 0 {
            throw_wts(b"Can't cancel a write transaction from inside a commit completion callback.");
        }
        if !is_in_transaction(this) {
            throw_wts(b"Can't cancel a non-existing write transaction");
        }

        let b: *mut u8 = rd(this, R_BINDING);
        transaction_cancel(transaction(this), b);

        if !tr(this).is_null() && rd::<usize>(this, R_RUNNING_WRITES) == 0 {
            if write_q_empty(this) {
                end_current_write(this, 1);
            } else {
                check_pending_write_requests(this);
            }
        }
    }
}

/// `void invalidate()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm10invalidateEv"]
pub unsafe extern "C-unwind" fn invalidate(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        verify_open(this);
        if rd::<usize>(this, R_SENDING) != 0 {
            // Kept for compatibility: invalidating while sending notifications is
            // a no-op.
            return;
        }
        if is_in_transaction(this) {
            cancel_transaction(this);
        }
        do_invalidate(this);
    }
}

/// `void do_invalidate()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm13do_invalidateEv"]
pub unsafe extern "C-unwind" fn do_invalidate(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !immutable(this) {
            let t = tr(this);
            if !t.is_null() {
                transaction_prepare_for_close(Transaction::from_ptr(t));
                call_completion_callbacks(this);
                transaction_close(Transaction::from_ptr(transaction(this)));
            }
        }
        sp_reset(this.add(R_TR));
        WRITE_Q.clear(write_q(this));
        // m_async_commit_q.clear()
        let begin = cq_begin(this);
        let end = cq_end(this);
        let mut p = begin;
        while p != end {
            uf_delete(rd(p, AC_WHEN_COMPLETED));
            p = p.add(AC_SIZE);
        }
        wr(this, R_CQ + 8, begin);
    }
}

// ---------------------------------------------------------------------------
// Notifications and refresh
// ---------------------------------------------------------------------------

/// `void notify()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm6notifyEv"]
pub unsafe extern "C-unwind" fn notify(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if is_closed(this) || is_in_transaction(this) || frozen(this) {
            return;
        }
        verify_thread(this);

        // Any of the callbacks to user code below could drop the last remaining
        // strong reference to `this`
        let retain_self = db_shared_from_this(this);

        if !rd::<*mut u8>(this, R_BINDING).is_null() {
            binding_call(this, BC_BEFORE_NOTIFY);
            if is_closed(this) || is_in_transaction(this) {
                return;
            }
        }

        if !coord_can_advance(coord(this), this) {
            let sending_notifications = CountGuard::new(at(this, R_SENDING));
            coord_process_available_async(coord(this), this);
            drop(sending_notifications);
            return;
        }

        if !rd::<*mut u8>(this, R_BINDING).is_null() {
            binding_call(this, BC_CHANGES_AVAILABLE);
            // changes_available() may have advanced the read version, and if
            // so we don't need to do anything further
            if !coord_can_advance(coord(this), this) {
                return;
            }
        }

        let sending_notifications = CountGuard::new(at(this, R_SENDING));
        if rd::<u8>(this, R_AUTO_REFRESH) != 0 {
            if !tr(this).is_null() {
                catch_unsupported_schema_change(
                    || coord_advance_to_ready(coord(this), this),
                    |_| super::schema::translate_schema_error(this),
                );
                if !is_closed(this) {
                    super::schema::cache_new_schema(this);
                }
            } else {
                let b: *mut u8 = rd(this, R_BINDING);
                if !b.is_null() {
                    // m_binding_context->did_change({}, {});
                    let observers = [null_mut::<u8>(); 3];
                    let invalidated = [null_mut::<u8>(); 3];
                    let f: unsafe extern "C-unwind" fn(*mut u8, *const [*mut u8; 3], *const [*mut u8; 3], u32) =
                        core::mem::transmute(vslot(b, BC_DID_CHANGE));
                    f(b, &observers, &invalidated, 1);
                }
                if !is_closed(this) {
                    coord_process_available_async(coord(this), this);
                }
            }
        }
        drop(sending_notifications);
        drop(retain_self);
    }
}

/// `bool refresh()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm7refreshEv"]
pub unsafe extern "C-unwind" fn refresh(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        do_refresh(this)
    }
}

/// `bool do_refresh()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm10do_refreshEv"]
pub unsafe extern "C-unwind" fn do_refresh(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // Frozen Realms never change.
        if frozen(this) {
            return false;
        }
        if immutable(this) {
            throw_wts(b"Can't refresh an immutable Realm.");
        }
        // can't be any new changes if we're in a write transaction
        if is_in_transaction(this) {
            return false;
        }
        // don't advance if we're already in the process of advancing as that just
        // makes things needlessly complicated
        if rd::<usize>(this, R_SENDING) != 0 {
            return false;
        }

        // Any of the callbacks to user code below could drop the last remaining
        // strong reference to `this`
        let retain_self = db_shared_from_this(this);

        let sending_notifications = CountGuard::new(at(this, R_SENDING));
        if !rd::<*mut u8>(this, R_BINDING).is_null() {
            binding_call(this, BC_BEFORE_NOTIFY);
        }
        if !tr(this).is_null() {
            let mut result: Option<bool> = None;
            catch_unsupported_schema_change(
                || {
                    let version_changed = coord_advance_to_latest(coord(this), this);
                    if is_closed(this) {
                        result = Some(false);
                        return;
                    }
                    super::schema::cache_new_schema(this);
                    result = Some(version_changed);
                },
                |_| super::schema::translate_schema_error(this),
            );
            if let Some(r) = result {
                drop(sending_notifications);
                drop(retain_self);
                return r;
            }
        }

        // No current read transaction, so just create a new one
        transaction(this);
        coord_process_available_async(coord(this), this);
        drop(sending_notifications);
        drop(retain_self);
        true
    }
}

// ---------------------------------------------------------------------------
// convert / delete_files
// ---------------------------------------------------------------------------

/// `void convert(const Config& config, bool merge_into_existing = true)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `config` points to a live `RealmConfig`.
pub(super) unsafe fn convert(this: *mut u8, config: *const u8, merge_into_existing: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        verify_open(this);

        if merge_into_existing && file_exists(&*config.add(C_PATH).cast::<StdString>()) {
            let mut dest: Sp = [null_mut(); 2];
            {
                let mut cb = ConfigBuf([0; CONFIG_SIZE / 8]);
                let tmp = (&raw mut cb).cast::<u8>();
                realm_config_copy(tmp, config);
                struct Cfg(*mut u8);
                impl Drop for Cfg {
                    fn drop(&mut self) {
                        // SAFETY: the guard is armed only while it owns what it releases.
                        unsafe { realm_config_dtor(self.0) }
                    }
                }
                let tmp = Cfg(tmp);
                get_shared_realm(&mut dest, tmp.0);
            }
            let destination_realm = owned(dest);
            let d = destination_realm.get();
            begin_transaction(d);
            let destination = owned(sp_copy(d.add(R_TR)));
            {
                let arg = owned(sp_copy((&raw const destination.0).cast()));
                let source = crate::group::handle::Group::from_ptr(tr(this)).expect("the transaction is not null");
                transaction_copy_to(source, &arg);
            }
            commit_transaction(d);
            drop(destination);
            drop(destination_realm);
            return;
        }

        let key_begin: *const u8 = rd(config, C_ENC_KEY);
        let key_end: *const u8 = rd(config, C_ENC_KEY + 8);
        let key_len = key_end as usize - key_begin as usize;
        if key_len != 0 && key_len != 64 {
            throw_invalid_encryption_key();
        }

        let t = transaction(this);
        // Group::get_replication() is `*get_repl()`: the virtual returns `Replication* const*`.
        let get_repl: unsafe extern "C-unwind" fn(*mut u8) -> *const *mut u8 = core::mem::transmute(vslot(t, TR_GET_REPL));
        let repl = *get_repl(t);
        if !repl.is_null() {
            // src_is_sync only matters for sync builds, but the call is made.
            let get_history_type: unsafe extern "C-unwind" fn(*mut u8) -> i32 =
                core::mem::transmute(vslot(repl, REPL_GET_HISTORY_TYPE));
            let _ = get_history_type(repl);
        }
        let dst_is_sync = !rd::<*mut u8>(config, C_SYNC_CONFIG).is_null() || rd::<u8>(config, C_FORCE_SYNC) != 0;

        if dst_is_sync {
            let path = config.add(C_PATH);
            coord_write_copy(coord(this), rd(path, 8), rd(path, 0), key_begin);
        } else {
            group_write(t, config.add(C_PATH), key_begin, 0, 1);
        }
    }
}

/// `throw InvalidEncryptionKey()`
#[cold]
pub(crate) fn throw_invalid_encryption_key() -> ! {
    use crate::exceptions::InvalidEncryptionKey as T;
    /// The thrown exception's destructor.
    ///
    /// # Safety
    /// `p` points to the constructed exception, not used again.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: the runtime calls this once on the constructed exception.
        unsafe { T::d1(p) }
    }
    let pe = PendingException::new(crate::abi::layout::Exception_SIZE);
    let e = pe.ptr();
    let msg = b"Encryption key must be 64 bytes.";
    // SAFETY: `e` is fresh exception storage of the right size; the message
    // is a static byte string; the vptr store and throw match the class.
    unsafe {
        crate::exceptions::invalid_argument_c1(e, crate::error_codes::code::InvalidEncryptionKey, msg.len(), msg.as_ptr());
        *(e as *mut *const u8) = T::VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}

/// `static void delete_files(const std::string& realm_file_path, bool* did_delete_realm = nullptr)`
///
/// # Safety
///
/// `path` points to a live `std::string`. `did_delete_realm` is null or writable.
pub(super) unsafe fn delete_files(path: *const u8, did_delete_realm: *mut bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        /// The `[=](auto const& path) { DB::delete_files(path, did_delete_realm); }`
        /// lambda behind the `FunctionRef`.
        ///
        /// # Safety
        ///
        /// `obj` points to the lambda's `did_delete_realm` capture. `path` points to a live `std::string`.
        unsafe extern "C-unwind" fn thunk(obj: *mut u8, path: *const u8) {
            // SAFETY: the caller guarantees the pointers (see `# Safety`).
            unsafe {
                crate::db::db_delete_files(&*path.cast(), (*(obj as *const *mut bool)).as_mut(), 0);
            }
        }
        let mut lambda: *mut bool = did_delete_realm;
        let fref: [*mut u8; 2] = [(&raw mut lambda).cast(), thunk as *mut u8];
        let mut lock_successful = false;
        let caught = catch_file_access_error(
            || lock_successful = crate::db::db_call_with_lock(&*path.cast(), &*(&raw const fref).cast()),
            |e| {
                if crate::exceptions::exception_code(&*e.cast()) != crate::error_codes::code::FileNotFound {
                    cxa_rethrow();
                }
                // Thrown only if the parent directory of the lock file does not exist,
                // which obviously indicates that we didn't need to delete anything
                if !did_delete_realm.is_null() {
                    *did_delete_realm = false;
                }
            },
        );
        if caught {
            return;
        }
        if !lock_successful {
            throw_delete_on_open_realm(path);
        }
    }
}

/// `throw FileAccessError(ErrorCodes::DeleteOnOpenRealm, util::format(...), realm_file_path)`
///
/// # Safety
///
/// `path` points to a live `std::string`.
#[cold]
unsafe fn throw_delete_on_open_realm(path: *const u8) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::exceptions::FileAccessError as T;
        /// The thrown exception's destructor.
        ///
        /// # Safety
        /// `p` points to the constructed exception, not used again.
        unsafe extern "C" fn d1(p: *mut u8) {
            // SAFETY: the runtime calls this once on the constructed exception.
            unsafe { T::d1(p) }
        }
        let pe = PendingException::new(crate::abi::layout::FileAccessError_SIZE);
        let p = string_bytes(path);
        let mut msg = LocalString::format(
            c"Cannot delete files of an open Realm: '%1' is still in use.",
            &[crate::db::p_bytes(p)],
        );
        {
            let m = msg.bytes();
            crate::exceptions::file_access_error_c1(
                pe.ptr(),
                crate::error_codes::code::DeleteOnOpenRealm,
                m.len(),
                m.as_ptr(),
                p.len(),
                p.as_ptr(),
                0,
            );
        }
        msg.destroy();
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}
