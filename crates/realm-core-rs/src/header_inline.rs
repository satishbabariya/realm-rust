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

use crate::abi::layout as L;
use crate::bpt::export;
use crate::collection::base::CollectionBase;
use crate::cxx::{operator_delete, PendingException};
use crate::error_codes::code;
use crate::throw::{throw_format_in, Class};
use crate::to_string::string_printable;

// The control blocks of `clone_collection()` of a `LnkLst`, a `LnkSet` and a `Set<ObjKey>`:
// their vtables, typeinfo and the names of their deleters, generated slot for slot from the oracle's
// thread_safe_reference.cpp.o by migration/tools/gen_rtti.py.
core::arch::global_asm!(include_str!("header_inline_rtti.s"), options(att_syntax));

extern "C" {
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

// --- Other members of the leaves -------------------------------------------------------------------

// --- Buffers and streams ---------------------------------------------------------------------------

export!("_ZN5realm5_impl12OutputStreamD1Ev", noexcept fn(_this: *mut u8) {});
export!("_ZN5realm5_impl12OutputStreamD0Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ deletes the stream once, and allocated it with this size.
    unsafe { operator_delete(this, L::OutputStream_SIZE) }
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
