//! `std::shared_ptr<T>`, for callers that do not look at the control block.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, replace, MaybeUninit};
use core::ptr::{addr_of_mut, null_mut};
use core::sync::atomic::AtomicI32;
use core::sync::atomic::Ordering::{AcqRel, Relaxed};

use crate::abi::array::vtable_fn;
use crate::abi::vtable::{si_class_type_info, Slot};
use crate::cxx::operator_delete;
use crate::libstdcxx::CxxBox;

extern "C-unwind" {
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_counted_base_release(control: *mut u8);
}

extern "C" {
    #[link_name = "_ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_COUNTED_BASE_TYPE_INFO: u8;
    #[link_name = "_ZZNSt19_Sp_make_shared_tag5_S_tiEvE5__tag"]
    static MAKE_SHARED_TAG: [u8; 0];
    #[link_name = "_ZTSSt19_Sp_make_shared_tag"]
    static MAKE_SHARED_TAG_NAME: [u8; 0];
    fn strcmp(a: *const u8, b: *const u8) -> i32;
    #[link_name = "__libc_single_threaded"]
    static SINGLE_THREADED: u8;
}

// --- the control block ----------------------------------------------------------

/// The offset of the use count in a `_Sp_counted_base`.
pub(crate) const SP_USE: usize = 8;
/// The offset of the weak count. All of the shared pointers together count as one weak pointer.
const SP_WEAK: usize = 12;

/// The count at `offset` in a control block.
///
/// # Safety
/// `control` must be a control block that exists for `'a`, and `offset` that of a count.
pub(crate) unsafe fn sp_counts<'a>(control: *mut u8, offset: usize) -> &'a AtomicI32 {
    // SAFETY: same contract.
    unsafe { &*control.add(offset).cast() }
}

/// Adds `change` to a count and returns the old value. As in libstdc++ this is atomic only in a
/// process with more than one thread.
fn exchange_and_add(count: &AtomicI32, change: i32) -> i32 {
    // SAFETY: the C library only changes the byte when it starts or joins a thread.
    if unsafe { SINGLE_THREADED } != 0 {
        let old = count.load(Relaxed);
        count.store(old.wrapping_add(change), Relaxed);
        old
    } else {
        count.fetch_add(change, AcqRel)
    }
}

/// `_Sp_counted_base::_M_add_ref_copy()`
///
/// # Safety
/// `control` must be a control block that is not expired.
pub(crate) unsafe fn sp_add_ref(control: *mut u8) {
    // SAFETY: same contract.
    exchange_and_add(unsafe { sp_counts(control, SP_USE) }, 1);
}

/// `_Sp_counted_base::_M_add_ref_lock()`: false if there are no shared pointers left.
///
/// # Safety
/// `control` must be a control block.
pub(crate) unsafe fn sp_add_ref_lock(control: *mut u8) -> bool {
    // SAFETY: same contract.
    let count = unsafe { sp_counts(control, SP_USE) };
    let mut old = count.load(Relaxed);
    while old != 0 {
        match count.compare_exchange_weak(old, old + 1, AcqRel, Relaxed) {
            Ok(_) => return true,
            Err(current) => old = current,
        }
    }
    false
}

/// `_Sp_counted_base::_M_release()`
///
/// # Safety
/// `control` must be a control block, and the caller gives up a shared reference to it.
pub(crate) unsafe fn sp_release(control: *mut u8) {
    // SAFETY: same contract.
    unsafe { sp_counted_base_release(control) }
}

/// `_Sp_counted_base::_M_weak_add_ref()`
///
/// # Safety
/// `control` must be a control block.
pub(crate) unsafe fn sp_weak_add_ref(control: *mut u8) {
    // SAFETY: same contract.
    exchange_and_add(unsafe { sp_counts(control, SP_WEAK) }, 1);
}

/// `_Sp_counted_base::_M_weak_release()`
///
/// # Safety
/// `control` must be a control block, and the caller gives up a weak reference to it.
pub(crate) unsafe fn sp_weak_release(control: *mut u8) {
    type Destroy = unsafe extern "C" fn(*mut u8);
    // SAFETY: same contract. `_M_destroy` is in this slot. Without references nothing else uses
    // the block.
    unsafe {
        if exchange_and_add(sp_counts(control, SP_WEAK), -1) == 1 {
            vtable_fn::<Destroy>(control, 0x18)(control);
        }
    }
}

/// A `_Sp_counted_ptr_inplace<T, std::allocator<void>>`: the block that `std::make_shared` makes,
/// with the object in it.
#[repr(C)]
pub(crate) struct InPlaceBlock<T> {
    vptr: *const u8,
    use_count: i32,
    weak_count: i32,
    object: MaybeUninit<T>,
}
const _: () = assert!(offset_of!(InPlaceBlock<u64>, object) == 0x10);

impl<T> InPlaceBlock<T> {
    /// `std::make_shared<T>(...)`, with `init` as the constructor. The result has the only reference
    /// to the block.
    ///
    /// # Safety
    /// `vtable` must be that of this class for `T`. `init` must construct a `T` at its argument.
    pub(crate) unsafe fn make_shared(vtable: *const u8, init: impl FnOnce(*mut T)) -> SharedPtr {
        // SAFETY: same contract. The vtable has this address point.
        unsafe {
            let block = CxxBox::construct(|this: *mut Self| {
                addr_of_mut!((*this).vptr).write(vtable.add(0x10));
                addr_of_mut!((*this).use_count).write(1);
                addr_of_mut!((*this).weak_count).write(1);
                init(Self::object(this)); // Throws
            })
            .into_raw(); // Throws
            SharedPtr::from_raw([Self::object(block).cast(), block.cast()])
        }
    }

    /// # Safety
    /// `this` must point to memory for such a block.
    pub(crate) unsafe fn object(this: *mut Self) -> *mut T {
        // SAFETY: same contract.
        unsafe { addr_of_mut!((*this).object).cast() }
    }

    /// `operator delete(this, sizeof *this)`
    ///
    /// # Safety
    /// `this` must be a block from [`make_shared`](Self::make_shared) that is not used again.
    pub(crate) unsafe fn free(this: *mut Self) {
        // SAFETY: same contract.
        unsafe { operator_delete(this.cast(), size_of::<Self>()) }
    }

    /// `_M_get_deleter(type_info)`: the object if that is the type of the tag of `make_shared`, else
    /// null.
    ///
    /// # Safety
    /// `this` must be such a block, and `type_info` a `std::type_info`.
    pub(crate) unsafe fn get_deleter(this: *mut Self, type_info: *const u8) -> *mut T {
        // SAFETY: same contract. The name comes after the vptr. One that starts with `*` is only
        // compared by address.
        unsafe {
            let tag_name = (&raw const MAKE_SHARED_TAG_NAME).cast::<u8>();
            let is_tag = type_info == (&raw const MAKE_SHARED_TAG).cast() || {
                let name = *type_info.add(8).cast::<*const u8>();
                name == tag_name || (*name != b'*' && strcmp(name, tag_name) == 0)
            };
            if is_tag {
                Self::object(this)
            } else {
                null_mut()
            }
        }
    }
}

impl<T: 'static> InPlaceBlock<T> {
    /// The vtable for an object that is an ordinary Rust value. C++ code only uses the block through it.
    const VTABLE: &'static [Slot; 7] = &[
        Slot::new(core::ptr::null()),
        Slot::new((&raw const RUST_BLOCK_TYPE_INFO).cast()),
        Slot::new(Self::keep as *const u8),
        Slot::new(Self::destroy as *const u8),
        Slot::new(Self::dispose as *const u8),
        Slot::new(Self::destroy as *const u8),
        Slot::new(Self::no_deleter as *const u8),
    ];

    /// The destructor of the block, which has nothing to do.
    extern "C-unwind" fn keep(_this: *mut Self) {}

    /// `_M_dispose()`: there are no shared pointers any more.
    ///
    /// # Safety
    /// `this` must be a block with an object, which is not used again.
    unsafe extern "C-unwind" fn dispose(this: *mut Self) {
        // SAFETY: same contract.
        unsafe { Self::object(this).drop_in_place() }
    }

    /// `_M_destroy()`: there are no weak pointers any more either.
    ///
    /// # Safety
    /// As for [`free`](Self::free).
    unsafe extern "C-unwind" fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe { Self::free(this) }
    }

    /// `_M_get_deleter(type_info)`
    extern "C-unwind" fn no_deleter(_this: *mut Self, _type_info: *const u8) -> *mut u8 {
        null_mut()
    }
}

static RUST_BLOCK_TYPE_INFO: [Slot; 3] = si_class_type_info(b"*realm_rust_shared_block\0", &raw const SP_COUNTED_BASE_TYPE_INFO);

/// A `std::shared_ptr<T>`: the object, then the control block. It is released when dropped.
#[repr(transparent)]
pub(crate) struct SharedPtr(pub(crate) [*mut u8; 2]);

impl SharedPtr {
    pub(crate) const fn null() -> Self {
        SharedPtr([null_mut(); 2])
    }

    /// A new pointer that has `value`.
    pub(crate) fn new<T: 'static>(value: T) -> Self {
        // SAFETY: the vtable is for a block with this type.
        unsafe { InPlaceBlock::<T>::make_shared(InPlaceBlock::<T>::VTABLE.as_ptr().cast(), |this| this.write(value)) } // Throws
    }

    /// # Safety
    /// The second pointer must be null or a control block, and one reference to it is now
    /// that of the result.
    pub(crate) const unsafe fn from_raw(raw: [*mut u8; 2]) -> Self {
        SharedPtr(raw)
    }

    pub(crate) fn get(&self) -> *mut u8 {
        self.0[0]
    }

    /// The control block, or null.
    pub(crate) fn control(&self) -> *mut u8 {
        self.0[1]
    }

    /// The same reference as a pointer to `object`, which the block must keep alive.
    pub(crate) fn with_object(self, object: *mut u8) -> Self {
        SharedPtr([object, core::mem::ManuallyDrop::new(self).control()])
    }

    pub(crate) fn reset(&mut self) {
        let [_, control] = replace(&mut self.0, [null_mut(); 2]);
        if !control.is_null() {
            // SAFETY: the reference to the block is that of `self`, which is null now.
            unsafe { sp_release(control) }
        }
    }
}

impl Clone for SharedPtr {
    fn clone(&self) -> Self {
        let [object, control] = self.0;
        if !control.is_null() {
            // SAFETY: `self` has a reference to the block, so it is alive.
            unsafe { sp_add_ref(control) }
        }
        SharedPtr([object, control])
    }
}

impl Drop for SharedPtr {
    fn drop(&mut self) {
        self.reset();
    }
}

/// A `std::weak_ptr<T>`: the object, then the control block. It is released when dropped.
#[repr(transparent)]
pub(crate) struct WeakPtr([*mut u8; 2]);

impl WeakPtr {
    pub(crate) const fn null() -> Self {
        WeakPtr([null_mut(); 2])
    }

    /// The object, which may not exist any more.
    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.0[0]
    }

    /// `expired()`: true if the object does not exist any more, or there was none.
    pub(crate) fn is_expired(&self) -> bool {
        let [_, control] = self.0;
        // SAFETY: this has a weak reference to the block, so it is alive.
        control.is_null() || unsafe { sp_counts(control, SP_USE) }.load(Relaxed) == 0
    }

    pub(crate) fn new(shared: &SharedPtr) -> Self {
        let [_, control] = shared.0;
        if !control.is_null() {
            // SAFETY: `shared` has a reference to the block, so it is alive.
            unsafe { sp_weak_add_ref(control) }
        }
        WeakPtr(shared.0)
    }

    /// `lock()`, or `None` if the object does not exist any more.
    pub(crate) fn lock(&self) -> Option<SharedPtr> {
        let [object, control] = self.0;
        // SAFETY: this has a weak reference to the block, so it is alive. If the lock is
        // successful, there is a new shared reference to it.
        (!control.is_null() && unsafe { sp_add_ref_lock(control) }).then(|| SharedPtr([object, control]))
    }
}

impl Clone for WeakPtr {
    fn clone(&self) -> Self {
        let [_, control] = self.0;
        if !control.is_null() {
            // SAFETY: this has a weak reference to the block, so it is alive.
            unsafe { sp_weak_add_ref(control) }
        }
        WeakPtr(self.0)
    }
}

impl Drop for WeakPtr {
    fn drop(&mut self) {
        let [_, control] = self.0;
        if !control.is_null() {
            // SAFETY: the reference is that of this pointer, which is not used again.
            unsafe { sp_weak_release(control) }
        }
    }
}
