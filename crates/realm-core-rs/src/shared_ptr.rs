//! `std::shared_ptr<T>`, for callers that do not look at the control block.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, replace, MaybeUninit};
use core::ptr::{addr_of_mut, null_mut};

use crate::cxx::operator_delete;
use crate::libstdcxx::CxxBox;

extern "C-unwind" {
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_counted_base_release(control: *mut u8);
}

extern "C" {
    #[link_name = "_ZZNSt19_Sp_make_shared_tag5_S_tiEvE5__tag"]
    static MAKE_SHARED_TAG: [u8; 0];
    #[link_name = "_ZTSSt19_Sp_make_shared_tag"]
    static MAKE_SHARED_TAG_NAME: [u8; 0];
    fn strcmp(a: *const u8, b: *const u8) -> i32;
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

/// A `std::shared_ptr<T>`: the object, then the control block. It is released when dropped.
#[repr(transparent)]
pub(crate) struct SharedPtr(pub(crate) [*mut u8; 2]);

impl SharedPtr {
    pub(crate) const fn null() -> Self {
        SharedPtr([null_mut(); 2])
    }

    /// # Safety
    /// The second pointer must be null or a control block, and one reference to it is now
    /// that of the result.
    pub(crate) const unsafe fn from_raw(raw: [*mut u8; 2]) -> Self {
        SharedPtr(raw)
    }

    /// Where a function that returns a `shared_ptr` in memory can put it. Drops the old one.
    pub(crate) fn out_ptr(&mut self) -> *mut [*mut u8; 2] {
        self.reset();
        &mut self.0
    }

    /// The result of a function that returns a `shared_ptr` in memory.
    ///
    /// # Safety
    /// `init` must construct a `shared_ptr` at its argument, or leave it null.
    pub(crate) unsafe fn returned_by(init: impl FnOnce(*mut [*mut u8; 2])) -> Self {
        let mut result = Self::null();
        init(&mut result.0); // Throws
        result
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
            unsafe { sp_counted_base_release(control) }
        }
    }
}

impl Clone for SharedPtr {
    fn clone(&self) -> Self {
        let [object, control] = self.0;
        if !control.is_null() {
            // SAFETY: `self` has a reference to the block, so it is alive.
            unsafe { crate::db::sp_add_ref(control) }
        }
        SharedPtr([object, control])
    }
}

impl Drop for SharedPtr {
    fn drop(&mut self) {
        self.reset();
    }
}
