//! transaction.cpp's static state and its `UniqueFunction` lambda class.
//!
//! `std::map<DB::TransactStage, const char*> log_stage` is built by
//! `_GLOBAL__sub_I_transaction.cpp` from an initializer list (three 0x30-byte
//! nodes, inserted in list order: frozen, write, read) and destroyed at exit
//! through `__cxa_atexit`. `init_statics` does the same and is run at the
//! oracle's place in the `.init_array` pass by `group.rs`'s early-init hook.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ffi::{c_char, CStr};
use core::mem::{offset_of, MaybeUninit};
use core::ptr::null;

use crate::abi::vtable::{address_point, Slot};
use crate::cxx::{operator_delete, operator_new};
use crate::rb_tree::RbTree;
use super::Transaction;
use crate::unique_function::{Impl, UniqueFunction};

// --- log_stage -------------------------------------------------------------------

/// `std::pair<const DB::TransactStage, const char*>`
#[repr(C)]
#[derive(Clone, Copy)]
struct StageName {
    stage: i32,
    name: *const c_char,
}
const _: () = assert!(size_of::<StageName>() == 16 && offset_of!(StageName, name) == 8);

/// The map. As in the C++, no lock protects it: only a lookup of an unknown stage changes it.
/// `_ZN5realm9log_stageE` is a hidden symbol in the oracle; nothing outside
/// transaction.o names it.
struct LogStage(UnsafeCell<MaybeUninit<RbTree<StageName>>>);
// SAFETY: it is built before `main` and has every stage, so threads only read it.
unsafe impl Sync for LogStage {}
static LOG_STAGE: LogStage = LogStage(UnsafeCell::new(MaybeUninit::uninit()));

impl LogStage {
    fn get(&self) -> *mut RbTree<StageName> {
        self.0.get().cast()
    }

    /// `log_stage[stage]`, where a missing entry gets `name`.
    ///
    /// # Safety
    /// [`init_statics`] must have constructed the map.
    unsafe fn entry(&self, stage: i32, name: *const c_char) -> StageName {
        // SAFETY: same contract. The new value is found by its stage.
        unsafe {
            *RbTree::emplace(self.get(), |entry| entry.stage.cmp(&stage), |new| new.write(StageName { stage, name }))
        }
    }
}

extern "C" {
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), arg: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;
}

/// `~map()`.
///
/// # Safety
/// `map` must be the constructed map, which is not used again.
unsafe extern "C" fn log_stage_dtor(map: *mut u8) {
    // SAFETY: same contract. A value needs no destructor.
    unsafe { RbTree::destroy(map.cast::<RbTree<StageName>>(), |_| ()) }
}

/// `_GLOBAL__sub_I_transaction.cpp`
///
/// # Safety
/// Must run once, before anything that uses a transaction.
pub(crate) unsafe fn init_statics() {
    // SAFETY: nothing else uses the map yet, and it stays in place.
    unsafe {
        RbTree::construct(LOG_STAGE.get());
        LOG_STAGE.entry(3, c"frozen".as_ptr());
        LOG_STAGE.entry(2, c"write".as_ptr());
        LOG_STAGE.entry(1, c"read".as_ptr());
        __cxa_atexit(log_stage_dtor, LOG_STAGE.get().cast(), (&raw const __dso_handle).cast_mut());
    }
}

/// `log_stage[stage]`: a C string, or null for a stage that has no name.
///
/// # Safety
/// [`init_statics`] must have run.
pub(super) unsafe fn log_stage_lookup(stage: i32) -> Option<&'static CStr> {
    // SAFETY: same contract. The names are string literals.
    unsafe {
        let name = LOG_STAGE.entry(stage, null()).name;
        (!name.is_null()).then(|| CStr::from_ptr(name))
    }
}

// --- async_complete_writes ---------------------------------------------------------

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    pub(super) static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE"]
    static UF_VOID_IMPL_TI: [u8; 0];
}

/// The lambda `[this, cb = std::move(when_synchronized)]() noexcept` of
/// `async_complete_writes`, in a `UniqueFunction<void()>::SpecificImpl`.
#[repr(C)]
struct AsyncComplete {
    base: Impl,
    transaction: *const Transaction,
    when_synchronized: UniqueFunction,
}
const _: () = {
    assert!(size_of::<AsyncComplete>() == 0x18);
    assert!(offset_of!(AsyncComplete, transaction) == 8);
    assert!(offset_of!(AsyncComplete, when_synchronized) == 0x10);
};

static ACW_TS: [u8; 102] =
    *b"N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZNS_11Transaction21async_complete_writesES3_EUlvE_EE\0";
static ACW_TI: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(ACW_TS.as_ptr()),
    Slot((&raw const UF_VOID_IMPL_TI).cast()),
];
static ACW_VTABLE: [Slot; 5] = [
    Slot(null()),
    Slot(ACW_TI.as_ptr().cast()),
    Slot(acw_d1 as *const u8),
    Slot(acw_d0 as *const u8),
    Slot(acw_call as *const u8),
];

/// The complete object destructor.
///
/// # Safety
/// `this` must be a live object, which is not used again.
unsafe extern "C-unwind" fn acw_d1(this: *mut AsyncComplete) {
    // SAFETY: same contract. Only the function needs a destructor.
    unsafe { this.drop_in_place() }
}

/// The deleting destructor.
///
/// # Safety
/// As [`acw_d1`]; `this` must be from `operator new`.
unsafe extern "C-unwind" fn acw_d0(this: *mut AsyncComplete) {
    // SAFETY: same contract.
    unsafe {
        acw_d1(this);
        operator_delete(this.cast(), size_of::<AsyncComplete>());
    }
}

/// The call operator.
///
/// # Safety
/// `this` must be a live object whose transaction is alive.
unsafe extern "C-unwind" fn acw_call(this: *mut AsyncComplete) {
    crate::cxx::noexcept(|| {
        // SAFETY: same contract.
        unsafe { (*(*this).transaction).sync_commits(&(*this).when_synchronized) }
    })
}

/// `UniqueFunction<void()>(lambda)`: `new SpecificImpl{this, cb}`.
///
/// # Safety
/// `transaction` must live until the function is destroyed or called.
pub(super) unsafe fn new_async_complete_lambda(
    transaction: &Transaction,
    when_synchronized: UniqueFunction,
) -> UniqueFunction {
    // SAFETY: the storage has the size of the object, whose vtable is that of its class.
    unsafe {
        let new = operator_new(size_of::<AsyncComplete>()).cast::<AsyncComplete>(); // Throws
        new.write(AsyncComplete { base: Impl::new(address_point(&ACW_VTABLE)), transaction, when_synchronized });
        UniqueFunction::from_raw(new.cast())
    }
}
