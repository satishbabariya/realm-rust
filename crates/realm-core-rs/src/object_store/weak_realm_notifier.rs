//! `object-store/impl/weak_realm_notifier.cpp`: `_impl::WeakRealmNotifier`.
//!
//! Layout: `{ std::weak_ptr<Realm> m_realm; void* m_realm_key; bool m_cache;
//! std::shared_ptr<util::Scheduler> m_scheduler; }`, 48 bytes.
//!
//! `notify()` hands the scheduler a `UniqueFunction` whose callable is the
//! local `SpecificImpl<notify()::lambda>`: `{vptr, weak_ptr<Realm>}` (24
//! bytes). Its vtable and typeinfo are local data, as in the oracle object.
//! `UniqueFunction<void()>::Impl`'s typeinfo stays a weak reference (other
//! linked members define it).
//!
//! A null realm in the constructor or in `bind_to_scheduler()` makes the
//! oracle read `Realm::m_scheduler` through a null pointer, which GCC compiles
//! to `ud2`. The port traps the same way.

use crate::cxx::{operator_delete, operator_new};
use crate::db::{sp_add_ref, sp_add_ref_lock, sp_release, sp_weak_add_ref, sp_weak_release};

const M_REALM: usize = 0;
const M_REALM_KEY: usize = 0x10;
const M_CACHE: usize = 0x18;
const M_SCHEDULER: usize = 0x20;
/// `Realm::m_scheduler` (a `shared_ptr<util::Scheduler>`).
const REALM_SCHEDULER: usize = 0x180;
/// `sizeof(SpecificImpl<lambda>)`: vptr + `weak_ptr<Realm>`.
const IMPL_SIZE: usize = 0x18;
const IMPL_WEAK: usize = 8;

/// `util::Scheduler` vtable byte offsets (from the address point).
const SCHED_INVOKE: usize = 0x10;
const SCHED_IS_ON_THREAD: usize = 0x18;
const SCHED_IS_SAME_AS: usize = 0x20;
/// `UniqueFunction` callable: deleting destructor.
const CALLABLE_D0: usize = 8;

type Words = [*mut u8; 2];

extern "C" {
    static realm_rs_wrn_impl_vtable: [*const u8; 5];
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm5Realm6notifyEv"]
    fn realm_notify(realm: *mut u8);
}

core::arch::global_asm!(
    r#"
    .weak _ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE

    .section .rodata.realm_rs_wrn_names,"a"
    .p2align 4
realm_rs_wrn_impl_ts:
    .asciz "*N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZNS_5_impl17WeakRealmNotifier6notifyEvEUlvE_EE"

    .section .data.rel.ro.realm_rs_wrn_rtti,"aw"
    .p2align 3
realm_rs_wrn_impl_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_wrn_impl_ts
    .quad _ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE
    .globl realm_rs_wrn_impl_vtable
    .hidden realm_rs_wrn_impl_vtable
realm_rs_wrn_impl_vtable:
    .quad 0
    .quad realm_rs_wrn_impl_ti
    .quad realm_rs_wrn_impl_d1
    .quad realm_rs_wrn_impl_d0
    .quad realm_rs_wrn_impl_call
    .text
"#,
    options(att_syntax)
);

#[inline]
unsafe fn words(p: *mut u8) -> *mut Words {
    p.cast()
}
#[inline]
unsafe fn vslot(obj: *mut u8, off: usize) -> *const u8 {
    *((*(obj as *const *const u8)).add(off) as *const *const u8)
}

/// The oracle's null `Realm*` dereference (`mov 0x180, %rax`, then `ud2`).
#[cold]
fn null_realm() -> ! {
    unsafe { core::arch::asm!("ud2", options(noreturn)) }
}

/// A locked `shared_ptr<Realm>` (from `m_realm.lock()`), released on drop.
struct Locked(*mut u8);
impl Drop for Locked {
    fn drop(&mut self) {
        unsafe { sp_release(self.0) }
    }
}

/// `bind_to_scheduler()`: `m_scheduler = realm()->scheduler();`. The
/// `REALM_ASSERT(!m_scheduler)` is compiled out; the old value is released.
unsafe fn bind(this: *mut u8) {
    let w = *words(this.add(M_REALM));
    if w[1].is_null() || !sp_add_ref_lock(w[1]) {
        null_realm();
    }
    let _locked = Locked(w[1]);
    let s = *words(w[0].add(REALM_SCHEDULER));
    if !s[1].is_null() {
        sp_add_ref(s[1]);
    }
    let old = core::mem::replace(&mut *words(this.add(M_SCHEDULER)), s);
    if !old[1].is_null() {
        sp_release(old[1]);
    }
}

/// `WeakRealmNotifier(const std::shared_ptr<Realm>&, bool cache)`
#[export_name = "_ZN5realm5_impl17WeakRealmNotifierC2ERKSt10shared_ptrINS_5RealmEEb"]
pub unsafe extern "C-unwind" fn weak_realm_notifier_ctor2(this: *mut u8, realm: *const Words, cache: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let cache: bool = cache as u8 != 0;
    let r = *realm;
    *words(this.add(M_REALM)) = r;
    if !r[1].is_null() {
        sp_weak_add_ref(r[1]);
    }
    *(this.add(M_REALM_KEY) as *mut *mut u8) = r[0];
    *(this.add(M_CACHE) as *mut bool) = cache;
    *words(this.add(M_SCHEDULER)) = [core::ptr::null_mut(); 2];
    bind(this);
}
#[export_name = "_ZN5realm5_impl17WeakRealmNotifierC1ERKSt10shared_ptrINS_5RealmEEb"]
pub unsafe extern "C-unwind" fn weak_realm_notifier_ctor1(this: *mut u8, realm: *const Words, cache: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let cache: bool = cache as u8 != 0;
    weak_realm_notifier_ctor2(this, realm, (cache) as u32)
}

/// `~WeakRealmNotifier()`: `m_scheduler`, then `m_realm`.
#[export_name = "_ZN5realm5_impl17WeakRealmNotifierD2Ev"]
pub unsafe extern "C-unwind" fn weak_realm_notifier_d2(this: *mut u8) {
    let s = *words(this.add(M_SCHEDULER));
    if !s[1].is_null() {
        sp_release(s[1]);
    }
    let r = *words(this.add(M_REALM));
    if !r[1].is_null() {
        sp_weak_release(r[1]);
    }
}
#[export_name = "_ZN5realm5_impl17WeakRealmNotifierD1Ev"]
pub unsafe extern "C-unwind" fn weak_realm_notifier_d1(this: *mut u8) {
    weak_realm_notifier_d2(this)
}

/// `bind_to_scheduler()`
#[export_name = "_ZN5realm5_impl17WeakRealmNotifier17bind_to_schedulerEv"]
pub unsafe extern "C-unwind" fn weak_realm_notifier_bind_to_scheduler(this: *mut u8) {
    bind(this)
}

/// `is_cached_for_scheduler(std::shared_ptr<util::Scheduler> scheduler) const`
/// (the by-value `shared_ptr` arrives by address and stays the caller's).
#[export_name = "_ZNK5realm5_impl17WeakRealmNotifier23is_cached_for_schedulerESt10shared_ptrINS_4util9SchedulerEE"]
pub unsafe extern "C-unwind" fn weak_realm_notifier_is_cached_for_scheduler(this: *const u8, scheduler: *const Words) -> bool {
    if !*(this.add(M_CACHE) as *const bool) {
        return false;
    }
    let s = (*(this.add(M_SCHEDULER) as *const Words))[0];
    let other = (*scheduler)[0];
    if s.is_null() || other.is_null() {
        return false;
    }
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> bool = core::mem::transmute(vslot(s, SCHED_IS_SAME_AS));
    f(s, other)
}

/// `scheduler_is_on_thread() const`
#[export_name = "_ZNK5realm5_impl17WeakRealmNotifier22scheduler_is_on_threadEv"]
pub unsafe extern "C-unwind" fn weak_realm_notifier_scheduler_is_on_thread(this: *const u8) -> bool {
    let s = (*(this.add(M_SCHEDULER) as *const Words))[0];
    if s.is_null() {
        return false;
    }
    let f: unsafe extern "C-unwind" fn(*mut u8) -> bool = core::mem::transmute(vslot(s, SCHED_IS_ON_THREAD));
    f(s)
}

/// The `UniqueFunction` local of `notify()`: destroys its callable (slot 1)
/// on return or unwind.
struct LocalFn(*mut u8);
impl Drop for LocalFn {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(self.0, CALLABLE_D0));
                crate::cxx::noexcept(|| f(self.0));
            }
        }
    }
}

/// A weak reference taken for the lambda capture, dropped if `operator new`
/// throws before the callable owns it.
struct WeakRef(*mut u8);
impl Drop for WeakRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { sp_weak_release(self.0) }
        }
    }
}

/// `notify()`: `m_scheduler->invoke([weak_realm = m_realm] { if (auto realm =
/// weak_realm.lock()) realm->notify(); })`. The capture is copied (weak
/// add-ref) before the callable is allocated.
#[export_name = "_ZN5realm5_impl17WeakRealmNotifier6notifyEv"]
pub unsafe extern "C-unwind" fn weak_realm_notifier_notify(this: *mut u8) {
    let s = (*(this.add(M_SCHEDULER) as *const Words))[0];
    if s.is_null() {
        return;
    }
    let invoke: unsafe extern "C-unwind" fn(*mut u8, *mut *mut u8) = core::mem::transmute(vslot(s, SCHED_INVOKE));
    let r = *words(this.add(M_REALM));
    if !r[1].is_null() {
        sp_weak_add_ref(r[1]);
    }
    let capture = WeakRef(r[1]);
    let imp = operator_new(IMPL_SIZE);
    core::mem::forget(capture);
    *(imp as *mut *const u8) = (&raw const realm_rs_wrn_impl_vtable as *const *const u8).add(2) as *const u8;
    *words(imp.add(IMPL_WEAK)) = r;
    let mut f = LocalFn(imp);
    invoke(s, &mut f.0);
    drop(f);
}

/// `~SpecificImpl()`: the captured `weak_ptr`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_wrn_impl_d1(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const realm_rs_wrn_impl_vtable as *const *const u8).add(2) as *const u8;
    let cb = (*words(this.add(IMPL_WEAK)))[1];
    if !cb.is_null() {
        sp_weak_release(cb);
    }
}
#[no_mangle]
pub unsafe extern "C" fn realm_rs_wrn_impl_d0(this: *mut u8) {
    realm_rs_wrn_impl_d1(this);
    operator_delete(this, IMPL_SIZE);
}
/// `SpecificImpl::call()`: lock the realm and notify it if it is alive.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_wrn_impl_call(this: *mut u8) {
    let w = *words(this.add(IMPL_WEAK));
    if w[1].is_null() || !sp_add_ref_lock(w[1]) {
        return;
    }
    let _locked = Locked(w[1]);
    if !w[0].is_null() {
        realm_notify(w[0]);
    }
}
