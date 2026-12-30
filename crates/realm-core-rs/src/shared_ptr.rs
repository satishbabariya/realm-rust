//! `std::shared_ptr<T>` for C++ code: what `_realm_get_native_ptr` gives to the user, and the control blocks of query nodes.
//! Rust code uses `Arc`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;
use core::ptr::null_mut;
use core::sync::atomic::AtomicI32;
use core::sync::atomic::Ordering::Relaxed;

use crate::abi::vtable::{address_point, si_class_type_info, Slot};

extern "C-unwind" {
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_counted_base_release(control: *mut u8);
}

extern "C" {
    #[link_name = "_ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_COUNTED_BASE_TYPE_INFO: u8;
}

/// A `_Sp_counted_base`, and the object if there is one in the block.
#[repr(C)]
struct Block<T> {
    vptr: *const u8,
    use_count: AtomicI32,
    /// All of the shared pointers together count as one weak pointer.
    weak_count: AtomicI32,
    object: T,
}
const _: () = assert!(offset_of!(Block<u64>, use_count) == 8 && offset_of!(Block<u64>, object) == 16);

/// `_Sp_counted_base::_M_add_ref_copy()`
///
/// # Safety
/// `control` must be a control block that is not expired.
pub(crate) unsafe fn sp_add_ref(control: *mut u8) {
    // SAFETY: same contract.
    unsafe { &*control.cast::<Block<()>>() }.use_count.fetch_add(1, Relaxed);
}

/// `_Sp_counted_base::_M_release()`
///
/// # Safety
/// `control` must be a control block, and the caller gives up a shared reference to it.
pub(crate) unsafe fn sp_release(control: *mut u8) {
    // SAFETY: same contract.
    unsafe { sp_counted_base_release(control) }
}

static BLOCK_TYPE_INFO: [Slot; 3] = si_class_type_info(b"*realm_rust_shared_block\0", &raw const SP_COUNTED_BASE_TYPE_INFO);

impl<T: 'static> Block<Option<T>> {
    /// C++ code only uses the block through this.
    const VTABLE: &'static [Slot; 7] = &[
        Slot::new(core::ptr::null()),
        Slot::new((&raw const BLOCK_TYPE_INFO).cast()),
        Slot::new(Self::keep as *const u8),
        Slot::new(Self::destroy as *const u8),
        Slot::new(Self::dispose as *const u8),
        Slot::new(Self::destroy as *const u8),
        Slot::new(Self::no_deleter as *const u8),
    ];

    /// The destructor of the block, which has nothing to do.
    extern "C-unwind" fn keep(&mut self) {}

    /// `_M_dispose()`: there are no shared pointers any more.
    extern "C-unwind" fn dispose(&mut self) {
        self.object = None;
    }

    /// `_M_destroy()`: there are no weak pointers any more either.
    extern "C-unwind" fn destroy(self: Box<Self>) {}

    /// `_M_get_deleter(type_info)`
    extern "C-unwind" fn no_deleter(&self, _type_info: *const u8) -> *mut u8 {
        null_mut()
    }
}

/// A `std::shared_ptr` that is not null. C++ owns it, and releases it.
#[repr(C)]
pub(crate) struct SharedPtr<T: 'static> {
    /// C++ can't use the object.
    object: *const Option<T>,
    control: *mut Block<Option<T>>,
}

impl<T: 'static> SharedPtr<T> {
    pub(crate) fn new(value: T) -> Self {
        let block = Box::into_raw(Box::new(Block {
            vptr: address_point(Block::<Option<T>>::VTABLE),
            use_count: AtomicI32::new(1),
            weak_count: AtomicI32::new(1),
            object: Some(value),
        }));
        // SAFETY: this is a block.
        SharedPtr { object: unsafe { &raw const (*block).object }, control: block }
    }

    pub(crate) fn get(&self) -> &T {
        // SAFETY: this has a reference to the block, which keeps the object.
        unsafe { &*self.object }.as_ref().expect("there is a shared pointer")
    }

    /// The assignment `*this = other`, for a `this` that C++ constructed. It can be null.
    pub(crate) fn assign_to(self, this: &mut [*mut u8; 2]) {
        let [_, old] = core::mem::replace(this, [self.object.cast_mut().cast(), self.control.cast()]);
        if !old.is_null() {
            // SAFETY: the reference to the block was that of the pointer.
            unsafe { sp_release(old) }
        }
    }
}
