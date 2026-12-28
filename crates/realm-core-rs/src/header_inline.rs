//! Small inline members of storage classes whose last C++ definer was
//! thread_safe_reference.cpp.o: leaf arrays, buffers and streams, `std::shared_ptr`'s release, and
//! two helpers. Each body is the one in the header.
//!
//! The leaf arrays are reached through their layout: `ArrayInteger` is an `Array` and then an
//! `ArrayPayload` (at 112), and `ArrayKeyBase<0>` and `ArrayDecimal128` are an `ArrayPayload` and
//! then an `Array` (at 8). The thunks get these bases.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::sync::atomic::{AtomicI32, AtomicU64, Ordering};

use crate::abi::array::ArrayPtr;
use crate::abi::layout as L;
use crate::bpt::export;
use crate::char_buffer::Buffer;
use crate::collection::base::CollectionBase;
use crate::collection_parent::elem::Elem;
use crate::collection_parent::M;
use crate::cxx::{operator_delete, PendingException};
use crate::error_codes::code;
use crate::lst::KeyE;
use crate::throw::{throw_format_in, Class};
use crate::to_string::string_printable;

// The control blocks of `clone_collection()` of a `LnkLst`, a `LnkSet` and a `Set<ObjKey>`:
// their vtables, typeinfo and the names of their deleters, generated slot for slot from the oracle's
// thread_safe_reference.cpp.o by migration/tools/gen_rtti.py.
core::arch::global_asm!(include_str!("header_inline_rtti.s"), options(att_syntax));

extern "C" {
    #[link_name = "_ZNSt9exceptionD2Ev"]
    fn exception_d2(this: *mut u8);
    #[link_name = "__libc_single_threaded"]
    static LIBC_SINGLE_THREADED: u8;
}

/// Where `ArrayInteger` has its `ArrayPayload`, and the others their `Array`.
const INTEGER_PAYLOAD: usize = L::Array_SIZE;
const PAYLOAD_ARRAY: usize = 8;
const _: () = {
    assert!(INTEGER_PAYLOAD == 112 && L::ArrayInteger_SIZE == INTEGER_PAYLOAD + 8);
    assert!(L::ArrayDecimal128_ARRAY_BASE == PAYLOAD_ARRAY && L::ArrayBlob_SIZE == L::Array_SIZE);
    assert!(L::Array_ARRAYPARENT_BASE == 56 && L::Array_header_size == 8);
};

// --- set_parent: the parent of the root array ---------------------------------------------------

/// `Array::set_parent(parent, ndx)` on the array at `$array`. Use in an `unsafe` block, for a
/// valid array and a parent that outlives its use.
macro_rules! set_parent {
    ($array:expr, $parent:expr, $ndx:expr) => {
        ArrayPtr($array).set_parent($parent, $ndx)
    };
}

export!("_ZN5realm11ArrayBinary10set_parentEPNS_11ArrayParentEm",
    unsafe noexcept fn(this: *mut u8, parent: *mut u8, ndx: usize) {
        // SAFETY: C++ passes a constructed leaf, whose `m_arr` is its root array, and such a parent.
        unsafe { set_parent!(this.add(L::ArrayBinary_m_arr).cast::<*mut u8>().read(), parent, ndx) }
    }
);
export!("_ZN5realm11ArrayString10set_parentEPNS_11ArrayParentEm",
    unsafe noexcept fn(this: *mut u8, parent: *mut u8, ndx: usize) {
        // SAFETY: as for `ArrayBinary`.
        unsafe { set_parent!(this.add(L::ArrayString_m_arr).cast::<*mut u8>().read(), parent, ndx) }
    }
);
export!("_ZN5realm12ArrayInteger10set_parentEPNS_11ArrayParentEm",
    unsafe noexcept fn(this: *mut u8, parent: *mut u8, ndx: usize) {
        // SAFETY: C++ passes a leaf, which is an array, and such a parent.
        unsafe { set_parent!(this, parent, ndx) }
    }
);
export!("_ZThn112_N5realm12ArrayInteger10set_parentEPNS_11ArrayParentEm",
    unsafe noexcept fn(this: *mut u8, parent: *mut u8, ndx: usize) {
        // SAFETY: C++ passes the `ArrayPayload` of a leaf, and such a parent.
        unsafe { set_parent!(this.sub(INTEGER_PAYLOAD), parent, ndx) }
    }
);
export!("_ZN5realm12ArrayKeyBaseILi0EE10set_parentEPNS_11ArrayParentEm",
    unsafe noexcept fn(this: *mut u8, parent: *mut u8, ndx: usize) {
        // SAFETY: C++ passes a leaf, with its array after the payload, and such a parent.
        unsafe { set_parent!(this.add(PAYLOAD_ARRAY), parent, ndx) }
    }
);
export!("_ZN5realm15ArrayDecimal12810set_parentEPNS_11ArrayParentEm",
    unsafe noexcept fn(this: *mut u8, parent: *mut u8, ndx: usize) {
        // SAFETY: as for `ArrayKeyBase<0>`.
        unsafe { set_parent!(this.add(PAYLOAD_ARRAY), parent, ndx) }
    }
);

// --- Other members of the leaves -------------------------------------------------------------------

export!("_ZNK5realm11ArrayString9need_specEv", noexcept fn(_this: *const u8) -> bool { true });
export!("_ZNK5realm11ArrayString8set_specEPNS_4SpecEm",
    unsafe noexcept fn(this: *mut u8, spec: *mut u8, col_ndx: usize) {
        // SAFETY: C++ passes a leaf. The two fields are `mutable`.
        unsafe {
            this.add(L::ArrayString_m_spec).cast::<*mut u8>().write(spec);
            this.add(L::ArrayString_m_col_ndx).cast::<usize>().write(col_ndx);
        }
    }
);
export!("_ZNK5realm12ArrayKeyBaseILi0EE7get_anyEm", unsafe fn(this: *const u8, ndx: usize) -> M {
    // SAFETY: C++ passes an attached leaf and an index in it. The keys are stored as they are.
    KeyE::to_mixed(unsafe { ArrayPtr(this.add(PAYLOAD_ARRAY).cast_mut()).get(ndx) })
});
export!("_ZNK5realm15ArrayDecimal12813calc_byte_lenEmm",
    noexcept fn(_this: *const u8, num_items: usize, _width: usize) -> usize {
        num_items * 16 + L::Array_header_size
    }
);
export!("_ZThn8_NK5realm15ArrayDecimal12813calc_byte_lenEmm",
    noexcept fn(_this: *const u8, num_items: usize, _width: usize) -> usize {
        num_items * 16 + L::Array_header_size
    }
);
export!("_ZN5realm9ArrayBlobD1Ev", noexcept fn(_this: *mut u8) {});
export!("_ZN5realm9ArrayBlobD0Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ deletes the leaf once, and allocated it with this size.
    unsafe { operator_delete(this, L::ArrayBlob_SIZE) }
});
export!("_ZThn56_N5realm9ArrayBlobD1Ev", noexcept fn(_this: *mut u8) {});
export!("_ZThn56_N5realm9ArrayBlobD0Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ deletes the leaf of this `ArrayParent` once, and allocated it with this size.
    unsafe { operator_delete(this.sub(L::Array_ARRAYPARENT_BASE), L::ArrayBlob_SIZE) }
});
export!("_ZNK5realm9ArrayBlob13calc_byte_lenEmm", fn(_this: *const u8, for_size: usize, _width: usize) -> usize {
    L::Array_header_size + for_size
});
export!("_ZNK5realm9ArrayBlob15calc_item_countEmm",
    noexcept fn(_this: *const u8, bytes: usize, _width: usize) -> usize {
        bytes - L::Array_header_size
    }
);

// --- Buffers and streams ---------------------------------------------------------------------------

export!("_ZN5realm4util18BufferSizeOverflowD1Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ destroys the exception once.
    unsafe { exception_d2(this) }
});
export!("_ZN5realm4util18BufferSizeOverflowD0Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ deletes the exception once, and allocated it with this size: it is one vptr.
    unsafe {
        exception_d2(this);
        operator_delete(this, 8);
    }
});
export!("_ZNK5realm4util18BufferSizeOverflow4whatEv", noexcept fn(_this: *const u8) -> *const u8 {
    c"Buffer size overflow".as_ptr().cast()
});

export!("_ZN5realm5_impl12OutputStreamD1Ev", noexcept fn(_this: *mut u8) {});
export!("_ZN5realm5_impl12OutputStreamD0Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ deletes the stream once, and allocated it with this size.
    unsafe { operator_delete(this, L::OutputStream_SIZE) }
});

/// A `TransactLogBufferStream`: a vptr and a buffer.
#[repr(C)]
struct LogBufferStream {
    vptr: *const u8,
    buffer: Buffer,
}
const _: () = {
    assert!(size_of::<LogBufferStream>() == L::TransactLogBufferStream_SIZE);
    assert!(core::mem::offset_of!(LogBufferStream, buffer) == L::TransactLogBufferStream_m_buffer);
};

impl LogBufferStream {
    /// `m_buffer.data()`: null for an empty buffer that never had an array.
    fn data(&self) -> *mut u8 {
        // SAFETY: the buffer starts with its `unique_ptr<char[]>`, which is one pointer.
        unsafe { core::ptr::from_ref(&self.buffer).cast::<*mut u8>().read() }
    }

    /// `transact_log_reserve(size, begin, end)`: room for `size` more bytes after `*begin`, which is
    /// in the buffer. Both pointers are then in the new buffer.
    fn reserve(&mut self, size: usize, begin: &mut *mut u8, end: &mut *mut u8) {
        let used = (*begin as usize).wrapping_sub(self.data() as usize);
        let Some(min_capacity) = used.checked_add(size) else {
            crate::load_file::throw_buffer_size_overflow()
        };
        self.buffer.reserve(used, min_capacity); // Throws
        let data = self.data();
        *begin = data.wrapping_add(used);
        *end = data.wrapping_add(self.buffer.as_slice().len());
    }
}
const _: () = assert!(L::UtilBufferChar_m_data == 0);

export!("_ZN5realm5_impl23TransactLogBufferStream20transact_log_reserveEmPPcS3_",
    fn(this: &mut LogBufferStream, size: usize, begin: &mut *mut u8, end: &mut *mut u8) {
        this.reserve(size, begin, end) // Throws
    }
);
export!("_ZN5realm5_impl23TransactLogBufferStream19transact_log_appendEPKcmPPcS5_",
    unsafe fn(this: &mut LogBufferStream, data: *const u8, size: usize, begin: &mut *mut u8, end: &mut *mut u8) {
        this.reserve(size, begin, end); // Throws
        // SAFETY: C++ passes `size` readable bytes, and the buffer now has room for them.
        unsafe {
            core::ptr::copy(data, *begin, size);
            *begin = begin.add(size);
        }
    }
);
export!("_ZN5realm5_impl23TransactLogBufferStreamD1Ev", unsafe noexcept fn(this: *mut LogBufferStream) {
    // SAFETY: C++ destroys the stream once.
    unsafe { core::ptr::drop_in_place(&raw mut (*this).buffer) }
});
export!("_ZN5realm5_impl23TransactLogBufferStreamD0Ev", unsafe noexcept fn(this: *mut LogBufferStream) {
    // SAFETY: C++ deletes the stream once, and allocated it with this size.
    unsafe {
        core::ptr::drop_in_place(&raw mut (*this).buffer);
        operator_delete(this.cast(), L::TransactLogBufferStream_SIZE);
    }
});

// --- Helpers -----------------------------------------------------------------------------------------

// `SetBase::throw_invalid_null()`
export!("_ZN5realm7SetBase18throw_invalid_nullEv", fn(this: &CollectionBase) {
    // The exception is allocated before the message is built.
    let pending = PendingException::new(L::Exception_SIZE);
    let name = string_printable(this.property_name()); // Throws
    throw_format_in(pending, Class::InvalidArgument, code::PropertyNotNullable, c"Set: %1", &[name]) // Throws
});

export!("_ZN5realm9Allocator19get_content_versionEv", unsafe noexcept fn(this: *const u8) -> u64 {
    // SAFETY: C++ passes an allocator, which has the atomic counter at this offset.
    unsafe { &*this.add(L::Allocator_m_content_versioning_counter).cast::<AtomicU64>() }.load(Ordering::Acquire)
});

/// `__exchange_and_add_dispatch(count, -1)`: the count before, which a single thread changes
/// without a lock.
fn decrement(count: &AtomicI32) -> i32 {
    // SAFETY: the flag is a byte that libc sets before `main`.
    if unsafe { (&raw const LIBC_SINGLE_THREADED).read() } != 0 {
        let old = count.load(Ordering::Relaxed);
        count.store(old - 1, Ordering::Relaxed);
        old
    } else {
        count.fetch_sub(1, Ordering::AcqRel)
    }
}

// `std::_Sp_counted_base<_S_atomic>::_M_release()`, as libstdc++ 12 and later has it: the last
// owner with no weak owners disposes and destroys at once. The cold path is
// `_M_release_last_use_cold()`, inlined.
export!("_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv", unsafe noexcept fn(this: *mut u8) {
    type Slot = unsafe extern "C" fn(*mut u8);
    const UNIQUE: u64 = 1 + (1 << 32);
    // SAFETY: C++ passes a control block that has an owner: the use and weak counts follow the
    // vptr. The slots 2 and 3 are `_M_dispose` and `_M_destroy`, which run once each.
    unsafe {
        let slot = |n: usize| -> Slot { *(*this.cast::<*const Slot>()).add(n) };
        if (*this.add(8).cast::<AtomicU64>()).load(Ordering::Acquire) == UNIQUE {
            this.add(8).cast::<u64>().write(0);
            slot(2)(this);
            slot(3)(this);
            return;
        }
        if decrement(&*this.add(8).cast::<AtomicI32>()) == 1 {
            slot(2)(this);
            if decrement(&*this.add(12).cast::<AtomicI32>()) == 1 {
                slot(3)(this);
            }
        }
    }
});
