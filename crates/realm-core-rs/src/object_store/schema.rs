//! Port of `object-store/schema.cpp`: `realm::Schema` (a sorted
//! `std::vector<ObjectSchema>`): construction, copy and move, `find`,
//! `validate`, `compare`, `copy_keys_from`, `operator==`, `operator<<`, and
//! the `ObjectSchema` copy constructor that schema.o is the only member to
//! emit.
//!
//! Every container here is the libstdc++ 13 one, laid out and grown as the
//! C++ is: other translation units read and destroy these vectors, and the
//! allocation sequence reaches the unwind probe.
//!
//! * `Property` (0x98 bytes): `name` 0, `public_name` 0x20, `type` 0x40
//!   (`uint16_t`), `object_type` 0x48, `link_origin_property_name` 0x68,
//!   `is_primary`/`is_indexed`/`is_fulltext_indexed` 0x88..0x8b,
//!   `column_key` 0x90. Its copy constructor (object_store.o) is called out
//!   of line; its destructor is mirrored in object_schema.rs.
//! * `ObjectSchema` (0x98 bytes): `name` 0, `persisted_properties` 0x20,
//!   `computed_properties` 0x38, `primary_key` 0x50, `table_key` 0x70,
//!   `table_type` 0x74, `alias` 0x78.
//! * `SchemaChange` (32 bytes): `m_kind` 0, the union's three words at 8.
//! * `ObjectSchemaValidationException` is one `std::string`.
//!
//! Moves of a `std::string` into a moved-from object never exchange heap
//! buffers (the destination's string is always local), so the sort and the
//! vector relocations below move elements as bytes and repoint the local
//! strings.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new, PendingException};
use crate::db::{format_into, p_bytes, p_string, Printable};
use crate::object_store::hashtable as ht;
use crate::serializer::{s_append, s_bytes, s_copy_assign, s_len, s_move_construct, string_reserve};
use crate::to_string::{ostream_insert, Ostream};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ptr::null_mut;
use crate::object_store::object_schema::{
    object_schema_d1, object_schema_eq, object_schema_validate_export as os_validate,
    property_for_name as os_property_for_name,
    property_for_name_const as os_property_for_name_const,
    property_is_computed as os_property_is_computed,
};
use crate::object_store::object_store::property_c1 as property_copy_construct;

pub(super) const STR: usize = 32;
const _: () = assert!(L::StdString_SIZE == STR);

pub(crate) const P_NAME: usize = 0x00;
pub(crate) const P_PUBLIC_NAME: usize = 0x20;
pub(crate) const P_TYPE: usize = 0x40;
pub(crate) const P_OBJECT_TYPE: usize = 0x48;
pub(crate) const P_LINK_ORIGIN: usize = 0x68;
pub(crate) const P_IS_PRIMARY: usize = 0x88;
pub(crate) const P_IS_INDEXED: usize = 0x89;
pub(crate) const P_IS_FULLTEXT: usize = 0x8a;
pub(crate) const P_COLUMN_KEY: usize = 0x90;
pub(crate) const PROPERTY_SIZE: usize = 0x98;
pub(crate) const PROPERTY_STRINGS: [usize; 4] = [P_NAME, P_PUBLIC_NAME, P_OBJECT_TYPE, P_LINK_ORIGIN];

pub(crate) const OS_NAME: usize = 0x00;
pub(crate) const OS_PERSISTED: usize = 0x20;
pub(crate) const OS_COMPUTED: usize = 0x38;
pub(crate) const OS_PRIMARY_KEY: usize = 0x50;
pub(crate) const OS_TABLE_KEY: usize = 0x70;
pub(crate) const OS_TABLE_TYPE: usize = 0x74;
pub(crate) const OS_ALIAS: usize = 0x78;
pub(crate) const OS_SIZE: usize = 0x98;
pub(crate) const OS_STRINGS: [usize; 3] = [OS_NAME, OS_PRIMARY_KEY, OS_ALIAS];

/// `ObjectSchema::ObjectType::Embedded`
pub(super) const EMBEDDED: u8 = 1;
/// `PropertyType::Object` (`==` on property types ignores the flags)
pub(super) const PT_OBJECT: u16 = 7;
pub(crate) const PT_NULLABLE: u16 = 64;
pub(crate) const PT_ARRAY: u16 = 128;
pub(crate) const PT_SET: u16 = 256;
pub(crate) const PT_DICTIONARY: u16 = 512;
pub(crate) const PT_FLAGS: u16 = PT_NULLABLE | PT_ARRAY | PT_SET | PT_DICTIONARY;

/// `SchemaMode::AdditiveDiscovered`
pub(super) const MODE_ADDITIVE_DISCOVERED: u8 = 5;
/// `SchemaValidationMode::RejectEmbeddedOrphans`
pub(super) const REJECT_EMBEDDED_ORPHANS: i32 = 2;
/// `IndexType::General`, `IndexType::Fulltext`
pub(super) const INDEX_GENERAL: u32 = 1;
pub(super) const INDEX_FULLTEXT: u32 = 2;

// `SchemaChange::Kind`
pub(super) const ADD_TABLE: u32 = 0;
pub(super) const REMOVE_TABLE: u32 = 1;
pub(super) const CHANGE_TABLE_TYPE: u32 = 2;
pub(super) const ADD_INITIAL_PROPERTIES: u32 = 3;
pub(super) const ADD_PROPERTY: u32 = 4;
pub(super) const REMOVE_PROPERTY: u32 = 5;
pub(super) const CHANGE_PROPERTY_TYPE: u32 = 6;
pub(super) const MAKE_PROPERTY_NULLABLE: u32 = 7;
pub(super) const MAKE_PROPERTY_REQUIRED: u32 = 8;
pub(super) const ADD_INDEX: u32 = 9;
pub(super) const REMOVE_INDEX: u32 = 10;
pub(super) const CHANGE_PRIMARY_KEY: u32 = 11;
pub(super) const SCHEMA_CHANGE_SIZE: usize = 32;

/// `sizeof(SchemaValidationException)` (a `LogicError`).
pub(super) const SVE_SIZE: usize = 0x10;

/// `std::hash<std::string>` seed.
pub(super) const STRING_HASH_SEED: usize = 0xc70f_6907;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm25SchemaValidationExceptionC1ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE"]
    fn schema_validation_exception_ctor(this: *mut u8, errors: *const u8);
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}
#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZN5realm25SchemaValidationExceptionD1Ev"]
    fn schema_validation_exception_d1(this: *mut u8);
    #[link_name = "_ZTIN5realm25SchemaValidationExceptionE"]
    static TI_SCHEMA_VALIDATION_EXCEPTION: u8;
    #[link_name = "_ZSt11_Hash_bytesPKvmm"]
    fn hash_bytes(p: *const u8, len: usize, seed: usize) -> usize;
}

/// # Safety
///
/// `p` points to a live object with a `T` at byte offset `off`.
#[inline]
pub(crate) unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (p.add(off) as *const T).read_unaligned()
    }
}
/// # Safety
///
/// `p` points to a live object with a writable `T` at byte offset `off`.
#[inline]
pub(crate) unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (p.add(off) as *mut T).write_unaligned(v)
    }
}

/// Runs its closure when dropped, which a guard is only on unwind (the
/// normal path forgets it).
pub(super) struct OnUnwind<F: FnMut()>(pub(super) F);
impl<F: FnMut()> Drop for OnUnwind<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

// ---------------------------------------------------------------------------
// std::string
// ---------------------------------------------------------------------------

/// `a == b` for two `std::string`s.
///
/// # Safety
///
/// `a` and `b` point to live `std::string`s.
pub(super) unsafe fn str_eq(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        s_bytes(a) == s_bytes(b)
    }
}

/// `a.compare(b)` (`traits::compare` of the common prefix, then the clamped
/// length difference): only its sign is used.
pub(super) fn str_cmp(a: &[u8], b: &[u8]) -> core::cmp::Ordering {
    a.cmp(b)
}

/// `std::string` copy constructor.
///
/// # Safety
///
/// `dst` is storage for a `std::string`; `src` points to a live one.
pub(super) unsafe fn str_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_from_bytes(dst, s_bytes(src));
    }
}

/// `std::string` copy assignment (`if (this != &str) _M_assign(str)`).
///
/// # Safety
///
/// `dst` and `src` point to live `std::string`s.
pub(super) unsafe fn str_copy_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if dst as *const u8 != src {
            s_copy_assign(dst, s_bytes(src));
        }
    }
}

/// Moves the object at `src` into the uninitialized `dst` as bytes,
/// repointing every local `std::string` (at the offsets `strings`) at its new
/// buffer. `src` is left as raw bytes (a moved-from object that frees
/// nothing).
///
/// # Safety
///
/// `dst` is `size` bytes of storage; `src` points to a constructed object of that size whose local `std::string`s are at the offsets `strings`. `src` is not dropped afterwards.
pub(crate) unsafe fn relocate(dst: *mut u8, src: *const u8, size: usize, strings: &[usize]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::copy_nonoverlapping(src, dst, size);
        for &off in strings {
            if rd::<*const u8>(src, off + L::StdString_ptr) == src.add(off + L::StdString_local_buf) {
                wr(dst, off + L::StdString_ptr, dst.add(off + L::StdString_local_buf));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// std::vector
// ---------------------------------------------------------------------------

pub(super) const V_BEGIN: usize = 0;
pub(super) const V_END: usize = 8;
pub(super) const V_CAP: usize = 16;
pub(super) const VECTOR_SIZE: usize = 24;

/// # Safety
///
/// `v` points to a valid `std::vector`.
#[inline]
pub(crate) unsafe fn vbegin(v: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(v, V_BEGIN)
    }
}
/// # Safety
///
/// `v` points to a valid `std::vector`.
#[inline]
pub(crate) unsafe fn vend(v: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(v, V_END)
    }
}
/// # Safety
///
/// `v` points to a valid `std::vector`.
#[inline]
pub(crate) unsafe fn vcap(v: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(v, V_CAP)
    }
}
/// # Safety
///
/// `v` points to a valid `std::vector`. Its elements are `elem` bytes.
#[inline]
pub(crate) unsafe fn vlen(v: *const u8, elem: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (vend(v) as usize - vbegin(v) as usize) / elem
    }
}
/// # Safety
///
/// `v` is storage for a `std::vector`; `b <= e <= c` is an `operator_new` buffer (or all null) that it takes over.
#[inline]
pub(crate) unsafe fn vset(v: *mut u8, b: *mut u8, e: *mut u8, c: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(v, V_BEGIN, b);
        wr(v, V_END, e);
        wr(v, V_CAP, c);
    }
}
/// # Safety
///
/// `v` is storage for a `std::vector`.
pub(crate) unsafe fn vinit(v: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vset(v, null_mut(), null_mut(), null_mut());
    }
}
/// `_M_deallocate(begin, capacity)`
///
/// # Safety
///
/// `v` points to a valid `std::vector`. Its elements are destroyed; the buffer is not used again.
pub(crate) unsafe fn vdeallocate(v: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b = vbegin(v);
        if !b.is_null() {
            operator_delete(b, vcap(v) as usize - b as usize);
        }
    }
}
/// `_M_allocate(n)`: no allocation for 0.
///
/// # Safety
///
/// None beyond `n * elem` not overflowing (`operator_new` may throw).
pub(crate) unsafe fn vallocate(n: usize, elem: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if n == 0 {
            null_mut()
        } else {
            operator_new(n * elem)
        }
    }
}

/// A vector element type: its size and its special members.
pub(crate) trait Elem {
    const SIZE: usize;
    /// Copy-constructs an element.
    ///
    /// # Safety
    /// `dst` is storage for an element; `src` points to a constructed one.
    unsafe fn copy_construct(dst: *mut u8, src: *const u8);
    /// Copy-assigns an element.
    ///
    /// # Safety
    /// `dst` and `src` point to constructed elements.
    unsafe fn copy_assign(dst: *mut u8, src: *const u8);
    /// Destroys an element.
    ///
    /// # Safety
    /// `p` points to a constructed element, not used again.
    unsafe fn destroy(p: *mut u8);
}

pub(crate) struct PropertyElem;
impl Elem for PropertyElem {
    const SIZE: usize = PROPERTY_SIZE;
    unsafe fn copy_construct(dst: *mut u8, src: *const u8) {
        // SAFETY: `Elem::copy_construct`'s contract.
        unsafe { property_copy_construct(dst, src) }
    }
    /// `Property& operator=(const Property&) = default`
    unsafe fn copy_assign(dst: *mut u8, src: *const u8) {
        // SAFETY: `Elem::copy_assign`'s contract.
        unsafe {
            str_copy_assign(dst.add(P_NAME), src.add(P_NAME));
            str_copy_assign(dst.add(P_PUBLIC_NAME), src.add(P_PUBLIC_NAME));
            wr::<u16>(dst, P_TYPE, rd(src, P_TYPE));
            str_copy_assign(dst.add(P_OBJECT_TYPE), src.add(P_OBJECT_TYPE));
            str_copy_assign(dst.add(P_LINK_ORIGIN), src.add(P_LINK_ORIGIN));
            wr::<u8>(dst, P_IS_PRIMARY, rd(src, P_IS_PRIMARY));
            wr::<u8>(dst, P_IS_INDEXED, rd(src, P_IS_INDEXED));
            wr::<u8>(dst, P_IS_FULLTEXT, rd(src, P_IS_FULLTEXT));
            wr::<i64>(dst, P_COLUMN_KEY, rd(src, P_COLUMN_KEY));
        }
    }
    unsafe fn destroy(p: *mut u8) {
        // SAFETY: `Elem::destroy`'s contract.
        unsafe { super::object_schema::property_destroy(p) }
    }
}

pub(crate) struct ObjectSchemaElem;
impl Elem for ObjectSchemaElem {
    const SIZE: usize = OS_SIZE;
    unsafe fn copy_construct(dst: *mut u8, src: *const u8) {
        // SAFETY: `Elem::copy_construct`'s contract.
        unsafe { object_schema_copy_construct(dst, src) }
    }
    unsafe fn copy_assign(dst: *mut u8, src: *const u8) {
        // SAFETY: `Elem::copy_assign`'s contract.
        unsafe { object_schema_copy_assign(dst, src) }
    }
    unsafe fn destroy(p: *mut u8) {
        // SAFETY: `Elem::destroy`'s contract.
        unsafe { object_schema_d1(p) }
    }
}

/// `std::_Destroy(first, last)`
///
/// # Safety
///
/// `first..last` is a range of constructed `E`s, not used again.
pub(super) unsafe fn destroy_range<E: Elem>(mut first: *mut u8, last: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        while first != last {
            E::destroy(first);
            first = first.add(E::SIZE);
        }
    }
}

/// `std::__uninitialized_copy_a(first, last, dst)`: on a throw the elements
/// already built are destroyed.
///
/// # Safety
///
/// `first..last` is a range of constructed `E`s; `dst` is storage for as many.
pub(super) unsafe fn uninitialized_copy<E: Elem>(first: *const u8, last: *const u8, dst: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let cur = core::cell::Cell::new(dst);
        let guard = OnUnwind(|| destroy_range::<E>(dst, cur.get()));
        let mut src = first;
        while src != last {
            E::copy_construct(cur.get(), src);
            cur.set(cur.get().add(E::SIZE));
            src = src.add(E::SIZE);
        }
        core::mem::forget(guard);
        cur.get()
    }
}

/// `_M_allocate_and_copy(n, first, last)`
///
/// # Safety
///
/// `first..last` is a range of at most `n` constructed `E`s.
pub(super) unsafe fn allocate_and_copy<E: Elem>(n: usize, first: *const u8, last: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = vallocate(n, E::SIZE);
        let guard = OnUnwind(|| {
            if !p.is_null() {
                operator_delete(p, n * E::SIZE)
            }
        });
        uninitialized_copy::<E>(first, last, p);
        core::mem::forget(guard);
        p
    }
}

/// `vector(const vector&)` into the uninitialized `dst`: exactly `size()`
/// elements are allocated.
///
/// # Safety
///
/// `dst` is storage for a `std::vector<E>`; `src` points to a valid one.
pub(super) unsafe fn vector_copy_construct<E: Elem>(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = vlen(src, E::SIZE);
        let p = allocate_and_copy::<E>(n, vbegin(src), vend(src));
        vset(dst, p, p.add(n * E::SIZE), p.add(n * E::SIZE));
    }
}

/// `~vector()`
///
/// # Safety
///
/// `v` points to a valid `std::vector<E>`, not used again.
pub(crate) unsafe fn vector_destroy<E: Elem>(v: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        destroy_range::<E>(vbegin(v), vend(v));
        vdeallocate(v);
    }
}

/// `vector& operator=(const vector&)`
///
/// # Safety
///
/// `v` and `x` point to valid `std::vector<E>`s.
pub(super) unsafe fn vector_copy_assign<E: Elem>(v: *mut u8, x: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if v as *const u8 == x {
            return;
        }
        let xlen = vlen(x, E::SIZE);
        let cap = (vcap(v) as usize - vbegin(v) as usize) / E::SIZE;
        if xlen > cap {
            let tmp = allocate_and_copy::<E>(xlen, vbegin(x), vend(x));
            destroy_range::<E>(vbegin(v), vend(v));
            vdeallocate(v);
            let e = tmp.add(xlen * E::SIZE);
            vset(v, tmp, e, e);
            return;
        }
        let len = vlen(v, E::SIZE);
        let b = vbegin(v);
        if len >= xlen {
            for i in 0..xlen {
                E::copy_assign(b.add(i * E::SIZE), vbegin(x).add(i * E::SIZE));
            }
            destroy_range::<E>(b.add(xlen * E::SIZE), vend(v));
        } else {
            for i in 0..len {
                E::copy_assign(b.add(i * E::SIZE), vbegin(x).add(i * E::SIZE));
            }
            uninitialized_copy::<E>(vbegin(x).add(len * E::SIZE), vend(x), vend(v));
        }
        wr(v, V_END, b.add(xlen * E::SIZE));
    }
}

/// `vector& operator=(vector&&)`: the old elements are destroyed after the
/// source is taken.
///
/// # Safety
///
/// `v` and `x` point to valid `std::vector`s of the same element type; `x` is left empty.
pub(super) unsafe fn vector_move_assign<E: Elem>(v: *mut u8, x: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (ob, oe, oc) = (vbegin(v), vend(v), vcap(v));
        vset(v, vbegin(x), vend(x), vcap(x));
        vinit(x);
        destroy_range::<E>(ob, oe);
        if !ob.is_null() {
            operator_delete(ob, oc as usize - ob as usize);
        }
    }
}

/// `_M_check_len(1, msg)`
pub(super) fn check_len(size: usize, max: usize, msg: &core::ffi::CStr) -> usize {
    if max - size < 1 {
        // SAFETY: `msg` is NUL-terminated.
        unsafe { throw_length_error(msg.as_ptr().cast()) };
    }
    let len = size + size.max(1);
    if len < size || len > max {
        max
    } else {
        len
    }
}

/// `push_back(x)` / `emplace_back(x)` of an element built by `build` (which
/// may throw), relocating the old elements as bytes when the storage grows:
/// the new element is built first, at its final place.
///
/// # Safety
///
/// `v` points to a valid `std::vector`. Its elements are `elem` bytes and relocatable; `build` constructs one in the slot it is given.
pub(crate) unsafe fn vector_push(v: *mut u8, elem: usize, strings: &[usize], max: usize, msg: &core::ffi::CStr, build: &mut dyn FnMut(*mut u8)) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let e = vend(v);
        if e != vcap(v) {
            build(e);
            wr(v, V_END, e.add(elem));
            return;
        }
        let size = vlen(v, elem);
        let len = check_len(size, max, msg);
        let nb = vallocate(len, elem);
        {
            let guard = OnUnwind(|| {
                if !nb.is_null() {
                    operator_delete(nb, len * elem)
                }
            });
            build(nb.add(size * elem));
            core::mem::forget(guard);
        }
        let ob = vbegin(v);
        for i in 0..size {
            relocate(nb.add(i * elem), ob.add(i * elem), elem, strings);
        }
        vdeallocate(v);
        vset(v, nb, nb.add((size + 1) * elem), nb.add(len * elem));
    }
}

/// `vector<SchemaChange>::emplace_back(change)`
///
/// # Safety
///
/// `v` points to a valid `std::vector<SchemaChange>`.
pub(super) unsafe fn push_change(v: *mut u8, kind: u32, a: usize, b: usize, c: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_push(
            v,
            SCHEMA_CHANGE_SIZE,
            &[],
            usize::MAX / 2 / SCHEMA_CHANGE_SIZE,
            c"vector::_M_realloc_insert",
            &mut |p| {
                wr(p, 0, kind);
                wr(p, 8, a);
                match kind {
                    ADD_TABLE | REMOVE_TABLE | ADD_INITIAL_PROPERTIES => {}
                    CHANGE_TABLE_TYPE | CHANGE_PROPERTY_TYPE => {
                        wr(p, 0x10, b);
                        wr(p, 0x18, c);
                    }
                    ADD_INDEX => {
                        wr(p, 0x10, b);
                        wr(p, 0x18, c as u32);
                    }
                    _ => wr(p, 0x10, b),
                }
            },
        );
    }
}

/// `vector<ObjectSchemaValidationException>::push_back(std::move(e))` of a
/// message built by `util::format` (moved in; the temporary is destroyed
/// after the push).
///
/// # Safety
///
/// `v` points to a valid `std::vector<ObjectSchemaValidationException>`; every pointer in `values` is readable.
pub(super) unsafe fn push_exception(v: *mut u8, fmt: &core::ffi::CStr, values: &[Printable]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut msg = [0u64; 4];
        let m = msg.as_mut_ptr() as *mut u8;
        format_into(m, fmt, values);
        let guard = OnUnwind(|| std_string_dispose(m));
        vector_push(v, STR, &[0], usize::MAX / 2 / STR, c"vector::_M_realloc_insert", &mut |p| s_move_construct(p, m));
        drop(guard);
    }
}

/// `vector<const ObjectSchema*>::push_back(p)`
///
/// # Safety
///
/// `v` points to a valid `std::vector` of pointers.
pub(super) unsafe fn push_ptr(v: *mut u8, p: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_push(v, 8, &[], usize::MAX / 2 / 8, c"vector::_M_realloc_insert", &mut |d| wr(d, 0, p));
    }
}

// ---------------------------------------------------------------------------
// ObjectSchema
// ---------------------------------------------------------------------------

/// `ObjectSchema(const ObjectSchema&) = default`: member by member; a throw
/// destroys the members already built.
///
/// # Safety
///
/// `dst` is storage for an `ObjectSchema`; `src` points to a live one.
pub(super) unsafe fn object_schema_copy_construct(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        str_copy(dst.add(OS_NAME), src.add(OS_NAME));
        let g1 = OnUnwind(|| std_string_dispose(dst.add(OS_NAME)));
        vector_copy_construct::<PropertyElem>(dst.add(OS_PERSISTED), src.add(OS_PERSISTED));
        let g2 = OnUnwind(|| vector_destroy::<PropertyElem>(dst.add(OS_PERSISTED)));
        vector_copy_construct::<PropertyElem>(dst.add(OS_COMPUTED), src.add(OS_COMPUTED));
        let g3 = OnUnwind(|| vector_destroy::<PropertyElem>(dst.add(OS_COMPUTED)));
        str_copy(dst.add(OS_PRIMARY_KEY), src.add(OS_PRIMARY_KEY));
        let g4 = OnUnwind(|| std_string_dispose(dst.add(OS_PRIMARY_KEY)));
        wr::<u32>(dst, OS_TABLE_KEY, rd(src, OS_TABLE_KEY));
        wr::<u8>(dst, OS_TABLE_TYPE, rd(src, OS_TABLE_TYPE));
        str_copy(dst.add(OS_ALIAS), src.add(OS_ALIAS));
        core::mem::forget(g4);
        core::mem::forget(g3);
        core::mem::forget(g2);
        core::mem::forget(g1);
    }
}

/// `ObjectSchema& operator=(const ObjectSchema&) = default`
///
/// # Safety
///
/// `dst` and `src` point to live `ObjectSchema`s.
pub(super) unsafe fn object_schema_copy_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        str_copy_assign(dst.add(OS_NAME), src.add(OS_NAME));
        vector_copy_assign::<PropertyElem>(dst.add(OS_PERSISTED), src.add(OS_PERSISTED));
        vector_copy_assign::<PropertyElem>(dst.add(OS_COMPUTED), src.add(OS_COMPUTED));
        str_copy_assign(dst.add(OS_PRIMARY_KEY), src.add(OS_PRIMARY_KEY));
        wr::<u32>(dst, OS_TABLE_KEY, rd(src, OS_TABLE_KEY));
        wr::<u8>(dst, OS_TABLE_TYPE, rd(src, OS_TABLE_TYPE));
        str_copy_assign(dst.add(OS_ALIAS), src.add(OS_ALIAS));
    }
}

/// # Safety
///
/// `dst` is storage for an `ObjectSchema`; `src` points to a live one.
#[export_name = "_ZN5realm12ObjectSchemaC2ERKS0_"]
pub unsafe extern "C-unwind" fn object_schema_c2(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_copy_construct(dst, src)
    }
}
/// # Safety
///
/// `dst` is storage for an `ObjectSchema`; `src` points to a live one.
#[export_name = "_ZN5realm12ObjectSchemaC1ERKS0_"]
pub unsafe extern "C-unwind" fn object_schema_c1(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_copy_construct(dst, src)
    }
}

/// # Safety
///
/// `os` points to a live `ObjectSchema`.
#[inline]
pub(super) unsafe fn os_name<'a>(os: *const u8) -> &'a [u8] {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        s_bytes(os.add(OS_NAME))
    }
}
/// # Safety
///
/// `os` points to a live `ObjectSchema`.
#[inline]
pub(super) unsafe fn os_table_type(os: *const u8) -> u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(os, OS_TABLE_TYPE)
    }
}
/// # Safety
///
/// `p` points to a live `Property`.
#[inline]
pub(super) unsafe fn prop_type(p: *const u8) -> u16 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(p, P_TYPE)
    }
}

// ---------------------------------------------------------------------------
// Schema: construction, copy, move
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` is storage for a `Schema`.
#[export_name = "_ZN5realm6SchemaC2Ev"]
pub unsafe extern "C-unwind" fn schema_c2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vinit(this)
    }
}
/// # Safety
///
/// `this` is storage for a `Schema`.
#[export_name = "_ZN5realm6SchemaC1Ev"]
pub unsafe extern "C-unwind" fn schema_c1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vinit(this)
    }
}

/// # Safety
///
/// `this` points to a live `Schema`. It is not used again.
#[export_name = "_ZN5realm6SchemaD2Ev"]
pub unsafe extern "C-unwind" fn schema_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_destroy::<ObjectSchemaElem>(this)
    }
}
/// # Safety
///
/// `this` points to a live `Schema`. It is not used again.
#[export_name = "_ZN5realm6SchemaD1Ev"]
pub unsafe extern "C-unwind" fn schema_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_destroy::<ObjectSchemaElem>(this)
    }
}

/// # Safety
///
/// `this` is storage for a `Schema`; `other` points to a live one.
#[export_name = "_ZN5realm6SchemaC2ERKS0_"]
pub unsafe extern "C-unwind" fn schema_copy_c2(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_copy_construct::<ObjectSchemaElem>(this, other)
    }
}
/// # Safety
///
/// `this` is storage for a `Schema`; `other` points to a live one.
#[export_name = "_ZN5realm6SchemaC1ERKS0_"]
pub unsafe extern "C-unwind" fn schema_copy_c1(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_copy_construct::<ObjectSchemaElem>(this, other)
    }
}

/// # Safety
///
/// `this` is storage for a `Schema`; `other` points to a live one, left empty.
pub(super) unsafe fn schema_move_construct(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vset(this, vbegin(other), vend(other), vcap(other));
        vinit(other);
    }
}
/// # Safety
///
/// `this` is storage for a `Schema`; `other` points to a live one, left empty.
#[export_name = "_ZN5realm6SchemaC2EOS0_"]
pub unsafe extern "C-unwind" fn schema_move_c2(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_move_construct(this, other)
    }
}
/// # Safety
///
/// `this` is storage for a `Schema`; `other` points to a live one, left empty.
#[export_name = "_ZN5realm6SchemaC1EOS0_"]
pub unsafe extern "C-unwind" fn schema_move_c1(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_move_construct(this, other)
    }
}

/// # Safety
///
/// `this` and `other` point to live `Schema`s.
#[export_name = "_ZN5realm6SchemaaSERKS0_"]
pub unsafe extern "C-unwind" fn schema_copy_assign(this: *mut u8, other: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_copy_assign::<ObjectSchemaElem>(this, other);
        this
    }
}
/// # Safety
///
/// `this` and `other` point to live `Schema`s; `other` is left empty.
#[export_name = "_ZN5realm6SchemaaSEOS0_"]
pub unsafe extern "C-unwind" fn schema_move_assign(this: *mut u8, other: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_move_assign::<ObjectSchemaElem>(this, other);
        this
    }
}

/// `Schema(base types) noexcept : base(std::move(types)) { sort_schema(); }`
/// (`types` is the caller's by-value argument).
///
/// # Safety
///
/// `this` is storage for a `Schema`; `types` points to a valid `std::vector<ObjectSchema>`.
pub(crate) unsafe fn schema_from_vector(this: *mut u8, types: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_move_construct(this, types);
        sort_schema(this);
    }
}
/// # Safety
///
/// `this` is storage for a `Schema`; `types` points to a valid `std::vector<ObjectSchema>`.
#[export_name = "_ZN5realm6SchemaC2ESt6vectorINS_12ObjectSchemaESaIS2_EE"]
pub unsafe extern "C-unwind" fn schema_vector_c2(this: *mut u8, types: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_from_vector(this, types)
    }
}
/// # Safety
///
/// `this` is storage for a `Schema`; `types` points to a valid `std::vector<ObjectSchema>`.
#[export_name = "_ZN5realm6SchemaC1ESt6vectorINS_12ObjectSchemaESaIS2_EE"]
pub unsafe extern "C-unwind" fn schema_vector_c1(this: *mut u8, types: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_from_vector(this, types)
    }
}

/// `Schema(std::initializer_list<ObjectSchema> types) : Schema(base(types))`:
/// the temporary vector copies every element, is moved from, and is
/// destroyed empty.
///
/// # Safety
///
/// `this` is storage for a `Schema`; `first` points to `n` constructed `ObjectSchema`s.
pub(super) unsafe fn schema_from_list(this: *mut u8, first: *const u8, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = allocate_and_copy::<ObjectSchemaElem>(n, first, first.add(n * OS_SIZE));
        let mut tmp = [0u64; 3];
        let t = tmp.as_mut_ptr() as *mut u8;
        vset(t, p, p.add(n * OS_SIZE), p.add(n * OS_SIZE));
        schema_from_vector(this, t);
        vector_destroy::<ObjectSchemaElem>(t);
    }
}
/// # Safety
///
/// `this` is storage for a `Schema`; `first` points to `n` constructed `ObjectSchema`s.
#[export_name = "_ZN5realm6SchemaC2ESt16initializer_listINS_12ObjectSchemaEE"]
pub unsafe extern "C-unwind" fn schema_list_c2(this: *mut u8, first: *const u8, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_from_list(this, first, n)
    }
}
/// # Safety
///
/// `this` is storage for a `Schema`; `first` points to `n` constructed `ObjectSchema`s.
#[export_name = "_ZN5realm6SchemaC1ESt16initializer_listINS_12ObjectSchemaEE"]
pub unsafe extern "C-unwind" fn schema_list_c1(this: *mut u8, first: *const u8, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_from_list(this, first, n)
    }
}

/// `sort_schema()`: `std::sort` by name. Each element moves as its bytes; a
/// local string is marked with a null pointer for the duration (its bytes
/// travel with the element) and repointed afterwards.
///
/// # Safety
///
/// `this` points to a live `Schema`.
#[export_name = "_ZN5realm6Schema11sort_schemaEv"]
pub unsafe extern "C-unwind" fn sort_schema(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        type Raw = [u64; OS_SIZE / 8];
        let first = vbegin(this) as *mut Raw;
        let last = vend(this) as *mut Raw;
        let n = vlen(this, OS_SIZE);
        for i in 0..n {
            let e = first.add(i) as *mut u8;
            for &off in &OS_STRINGS {
                if rd::<*const u8>(e, off + L::StdString_ptr) == e.add(off + L::StdString_local_buf) {
                    wr(e, off + L::StdString_ptr, null_mut::<u8>());
                }
            }
        }
        /// The name of a constructed `ObjectSchema` held as raw bytes.
        ///
        /// # Safety
        /// `e` is a constructed `ObjectSchema` whose name is readable for the borrow.
        unsafe fn name_of(e: &Raw) -> &[u8] {
            let p = e as *const Raw as *const u8;
            // SAFETY: the caller guarantees the `ObjectSchema` and its name.
            unsafe {
                let mut data: *const u8 = rd(p, OS_NAME + L::StdString_ptr);
                if data.is_null() {
                    data = p.add(OS_NAME + L::StdString_local_buf);
                }
                core::slice::from_raw_parts(data, rd::<usize>(p, OS_NAME + L::StdString_len))
            }
        }
        crate::set::cxx_sort(first, last, &mut |a: &Raw, b: &Raw| name_of(a) < name_of(b));
        for i in 0..n {
            let e = first.add(i) as *mut u8;
            for &off in &OS_STRINGS {
                if rd::<*const u8>(e, off + L::StdString_ptr).is_null() {
                    wr(e, off + L::StdString_ptr, e.add(off + L::StdString_local_buf));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// find
// ---------------------------------------------------------------------------

/// `StringData(std::string) < name` (a null `name` sorts first).
///
/// # Safety
///
/// `os` points to a live `ObjectSchema`; `data` points to `size` readable bytes.
pub(super) unsafe fn name_less(os: *const u8, data: *const u8, size: usize) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if data.is_null() {
            return false;
        }
        os_name(os) < core::slice::from_raw_parts(data, size)
    }
}

/// `Schema::find(StringData name)`: `lower_bound`, then an exact check.
///
/// # Safety
///
/// `this` points to a live `Schema`. `data` is null with `size` 0, or `size` readable bytes.
pub(super) unsafe fn find_name(this: *const u8, data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let end = vend(this);
        let mut first = vbegin(this);
        let mut len = vlen(this, OS_SIZE);
        while len > 0 {
            let half = len >> 1;
            let mid = first.add(half * OS_SIZE);
            if name_less(mid, data, size) {
                first = mid.add(OS_SIZE);
                len = len - half - 1;
            } else {
                len = half;
            }
        }
        if first != end {
            // `it->name != name` (StringData: size, nullness, bytes)
            let n = os_name(first);
            let equal = !data.is_null() && n.len() == size && n == core::slice::from_raw_parts(data, size);
            if !equal {
                first = end;
            }
        }
        first
    }
}

/// # Safety
///
/// `this` points to a live `Schema`. `data` is null with `size` 0, or `size` readable bytes.
#[export_name = "_ZN5realm6Schema4findENS_10StringDataE"]
pub unsafe extern "C-unwind" fn schema_find_name(this: *mut u8, data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        find_name(this, data, size)
    }
}
/// # Safety
///
/// `this` points to a live `Schema`. `data` is null with `size` 0, or `size` readable bytes.
#[export_name = "_ZNK5realm6Schema4findENS_10StringDataE"]
pub unsafe extern "C-unwind" fn schema_find_name_const(this: *const u8, data: *const u8, size: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        find_name(this, data, size)
    }
}
/// # Safety
///
/// `this` points to a live `Schema`. `os` points to a live `ObjectSchema`.
#[export_name = "_ZN5realm6Schema4findERKNS_12ObjectSchemaE"]
pub unsafe extern "C-unwind" fn schema_find_object(this: *mut u8, os: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = os_name(os);
        find_name(this, n.as_ptr(), n.len())
    }
}
/// # Safety
///
/// `this` points to a live `Schema`. `os` points to a live `ObjectSchema`.
#[export_name = "_ZNK5realm6Schema4findERKNS_12ObjectSchemaE"]
pub unsafe extern "C-unwind" fn schema_find_object_const(this: *const u8, os: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = os_name(os);
        find_name(this, n.as_ptr(), n.len())
    }
}

/// `TableKey::null_value`
pub(super) const NULL_TABLE_KEY: u32 = 0x7fff_ffff;

/// `Schema::find(TableKey)`: a linear search; a null key finds nothing.
///
/// # Safety
///
/// `this` points to a live `Schema`.
pub(super) unsafe fn find_key(this: *const u8, key: u32) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let end = vend(this);
        if key == NULL_TABLE_KEY {
            return end;
        }
        let mut p = vbegin(this);
        while p != end {
            if rd::<u32>(p, OS_TABLE_KEY) == key {
                return p;
            }
            p = p.add(OS_SIZE);
        }
        end
    }
}
/// # Safety
///
/// `this` points to a live `Schema`.
#[export_name = "_ZN5realm6Schema4findENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn schema_find_key(this: *mut u8, key: u32) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        find_key(this, key)
    }
}
/// # Safety
///
/// `this` points to a live `Schema`.
#[export_name = "_ZNK5realm6Schema4findENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn schema_find_key_const(this: *const u8, key: u32) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        find_key(this, key)
    }
}

// ---------------------------------------------------------------------------
// operator== / operator<<
// ---------------------------------------------------------------------------

/// # Safety
///
/// `a` and `b` point to live `Schema`s.
#[export_name = "_ZN5realmeqERKNS_6SchemaES2_"]
pub unsafe extern "C-unwind" fn schema_eq(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = vlen(a, OS_SIZE);
        if n != vlen(b, OS_SIZE) {
            return false;
        }
        for i in 0..n {
            if !object_schema_eq(vbegin(a).add(i * OS_SIZE), vbegin(b).add(i * OS_SIZE)) {
                return false;
            }
        }
        true
    }
}

/// # Safety
///
/// `a` and `b` point to live `SchemaChange`s.
#[export_name = "_ZN5realmeqERKNS_12SchemaChangeES2_"]
pub unsafe extern "C-unwind" fn schema_change_eq(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let kind: u32 = rd(a, 0);
        if kind != rd::<u32>(b, 0) {
            return false;
        }
        let w = |off: usize| rd::<u64>(a, off) == rd::<u64>(b, off);
        match kind {
            ADD_TABLE | REMOVE_TABLE | ADD_INITIAL_PROPERTIES => w(8),
            CHANGE_TABLE_TYPE | CHANGE_PROPERTY_TYPE => w(8) && w(0x10) && w(0x18),
            ADD_INDEX => w(8) && w(0x10) && rd::<u32>(a, 0x18) == rd::<u32>(b, 0x18),
            _ => w(8) && w(0x10),
        }
    }
}

/// `PropertyType == PropertyType` (property.hpp): the flags are ignored.
pub(super) fn pt_eq(a: u16, b: u16) -> bool {
    a & !PT_FLAGS == b & !PT_FLAGS
}

/// `string_for_property_type(type)` (property.hpp).
pub(super) fn string_for_property_type(t: u16) -> &'static [u8] {
    if t & PT_ARRAY != 0 {
        return if t & !PT_FLAGS == 8 { b"linking objects" } else { b"array" };
    }
    if t & PT_SET != 0 {
        return b"set";
    }
    if t & PT_DICTIONARY != 0 {
        return b"dictionary";
    }
    match t & !PT_FLAGS {
        2 => b"string",
        0 => b"int",
        1 => b"bool",
        4 => b"date",
        3 => b"data",
        6 => b"double",
        5 => b"float",
        7 => b"object",
        9 => b"mixed",
        12 => b"uuid",
        8 => b"linking objects",
        10 => b"object id",
        11 => b"decimal",
        _ => b"",
    }
}

/// # Safety
///
/// `os` points to a live `std::ostream`; `schema` to a live `Schema`.
#[export_name = "_ZN5realmlsERSoRKNS_6SchemaE"]
pub unsafe extern "C-unwind" fn schema_print(os: *mut Ostream, schema: *const u8) -> *mut Ostream {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut o = vbegin(schema);
        while o != vend(schema) {
            let name = os_name(o);
            ostream_insert(os, name.as_ptr(), name.len() as isize);
            ostream_insert(os, b":\n".as_ptr(), 2);
            let props = o.add(OS_PERSISTED);
            let mut p = vbegin(props);
            while p != vend(props) {
                let mut line = [0u64; 4];
                let l = line.as_mut_ptr() as *mut u8;
                format_into(l, c"\t%1<%2>\n", &[p_string(p.add(P_NAME)), p_bytes(string_for_property_type(prop_type(p)))]);
                let guard = OnUnwind(|| std_string_dispose(l));
                ostream_insert(os, crate::serializer::s_ptr(l), s_len(l) as isize);
                drop(guard);
                p = p.add(PROPERTY_SIZE);
            }
            o = o.add(OS_SIZE);
        }
        os
    }
}

// ---------------------------------------------------------------------------
// std::deque (as std::queue)
// ---------------------------------------------------------------------------

pub(super) const DQ_MAP: usize = 0;
pub(super) const DQ_MAP_SIZE: usize = 8;
pub(super) const DQ_START: usize = 16;
pub(super) const DQ_FINISH: usize = 48;
pub(super) const IT_CUR: usize = 0;
pub(super) const IT_FIRST: usize = 8;
pub(super) const IT_LAST: usize = 16;
pub(super) const IT_NODE: usize = 24;
pub(super) const DEQUE_SIZE: usize = 80;

/// One deque instantiation: element size (`__deque_buf_size` gives the
/// elements per node) and the element destructor.
pub(super) struct Dq {
    elem: usize,
    destroy: unsafe fn(*mut u8),
}
impl Dq {
    fn per_node(&self) -> usize {
        if self.elem < 512 {
            512 / self.elem
        } else {
            1
        }
    }
    fn node_bytes(&self) -> usize {
        self.per_node() * self.elem
    }
    /// # Safety
    ///
    /// `it` points to a deque iterator; `node` to an entry of the deque's map whose node is allocated.
    unsafe fn set_node(&self, it: *mut u8, node: *mut *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            wr(it, IT_NODE, node);
            let first = *node;
            wr(it, IT_FIRST, first);
            wr(it, IT_LAST, first.add(self.node_bytes()));
        }
    }
    /// `_M_initialize_map(0)`: an 8-slot map, then one node at slot 3.
    ///
    /// # Safety
    ///
    /// `d` is storage for a deque of this instantiation.
    pub(super) unsafe fn init(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let map = operator_new(8 * 8) as *mut *mut u8;
            wr(d, DQ_MAP, map);
            wr(d, DQ_MAP_SIZE, 8usize);
            let nstart = map.add(3);
            let guard = OnUnwind(|| operator_delete(map as *mut u8, 64));
            *nstart = operator_new(self.node_bytes());
            core::mem::forget(guard);
            self.set_node(d.add(DQ_START), nstart);
            self.set_node(d.add(DQ_FINISH), nstart);
            wr(d, DQ_START + IT_CUR, *nstart);
            wr(d, DQ_FINISH + IT_CUR, *nstart);
        }
    }
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation.
    pub(super) unsafe fn empty(&self, d: *const u8) -> bool {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd::<*mut u8>(d, DQ_START + IT_CUR) == rd::<*mut u8>(d, DQ_FINISH + IT_CUR)
        }
    }
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. It is not empty.
    pub(super) unsafe fn front(&self, d: *const u8) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd(d, DQ_START + IT_CUR)
        }
    }
    /// `_M_reallocate_map(1, false)`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation.
    unsafe fn reallocate_map(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let map: *mut *mut u8 = rd(d, DQ_MAP);
            let map_size: usize = rd(d, DQ_MAP_SIZE);
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let old_num = fnode.offset_from(snode) as usize + 1;
            let new_num = old_num + 1;
            let nstart;
            if map_size > 2 * new_num {
                nstart = map.add((map_size - new_num) / 2);
                core::ptr::copy(snode, nstart, old_num);
            } else {
                let new_size = map_size + map_size.max(1) + 2;
                let new_map = operator_new(new_size * 8) as *mut *mut u8;
                nstart = new_map.add((new_size - new_num) / 2);
                core::ptr::copy_nonoverlapping(snode, nstart, old_num);
                operator_delete(map as *mut u8, map_size * 8);
                wr(d, DQ_MAP, new_map);
                wr(d, DQ_MAP_SIZE, new_size);
            }
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let fcur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            self.set_node(d.add(DQ_START), nstart);
            self.set_node(d.add(DQ_FINISH), nstart.add(old_num - 1));
            wr(d, DQ_START + IT_CUR, scur);
            wr(d, DQ_FINISH + IT_CUR, fcur);
        }
    }
    /// `push_back(x)` of an element built in place by `build`.
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. `build` constructs one element in the slot it is given.
    pub(super) unsafe fn push_back(&self, d: *mut u8, build: &mut dyn FnMut(*mut u8)) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let cur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            let last: *mut u8 = rd(d, DQ_FINISH + IT_LAST);
            if cur != last.sub(self.elem) {
                build(cur);
                wr(d, DQ_FINISH + IT_CUR, cur.add(self.elem));
                return;
            }
            // _M_push_back_aux
            let map: *mut *mut u8 = rd(d, DQ_MAP);
            let map_size: usize = rd(d, DQ_MAP_SIZE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            if 2 > map_size - fnode.offset_from(map) as usize {
                self.reallocate_map(d);
            }
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let node = operator_new(self.node_bytes());
            *fnode.add(1) = node;
            {
                let nb = self.node_bytes();
                let guard = OnUnwind(|| operator_delete(node, nb));
                build(rd(d, DQ_FINISH + IT_CUR));
                core::mem::forget(guard);
            }
            self.set_node(d.add(DQ_FINISH), fnode.add(1));
            wr(d, DQ_FINISH + IT_CUR, node);
        }
    }
    /// `pop_front()`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. It is not empty.
    pub(super) unsafe fn pop_front(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let cur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let last: *mut u8 = rd(d, DQ_START + IT_LAST);
            (self.destroy)(cur);
            if cur != last.sub(self.elem) {
                wr(d, DQ_START + IT_CUR, cur.add(self.elem));
                return;
            }
            let first: *mut u8 = rd(d, DQ_START + IT_FIRST);
            operator_delete(first, self.node_bytes());
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            self.set_node(d.add(DQ_START), snode.add(1));
            wr(d, DQ_START + IT_CUR, *snode.add(1));
        }
    }
    /// `~deque()`: the elements (full middle nodes first), then every node,
    /// then the map.
    ///
    /// # Safety
    /// `d` points to a valid deque of this instantiation, not used again.
    pub(super) unsafe fn destroy(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the deque.
        unsafe {
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let slast: *mut u8 = rd(d, DQ_START + IT_LAST);
            let ffirst: *mut u8 = rd(d, DQ_FINISH + IT_FIRST);
            let fcur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            let destroy_span = |mut a: *mut u8, b: *mut u8| {
                while a != b {
                    (self.destroy)(a);
                    a = a.add(self.elem);
                }
            };
            let mut n = snode.add(1);
            while n < fnode {
                destroy_span(*n, (*n).add(self.node_bytes()));
                n = n.add(1);
            }
            if snode != fnode {
                destroy_span(scur, slast);
                destroy_span(ffirst, fcur);
            } else {
                destroy_span(scur, fcur);
            }
            let mut n = snode;
            while n <= fnode {
                operator_delete(*n, self.node_bytes());
                n = n.add(1);
            }
            operator_delete(rd(d, DQ_MAP), rd::<usize>(d, DQ_MAP_SIZE) * 8);
        }
    }
    pub(super) const fn new(elem: usize, destroy: unsafe fn(*mut u8)) -> Self {
        Dq { elem, destroy }
    }
    /// `size()`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation.
    pub(super) unsafe fn size(&self, d: *const u8) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let slast: *mut u8 = rd(d, DQ_START + IT_LAST);
            let ffirst: *mut u8 = rd(d, DQ_FINISH + IT_FIRST);
            let fcur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            // libstdc++ `operator-`: buffer_size * (nodes - 1) + (cur - first) + (last - cur).
            // With both ends in one node the `- 1` takes a whole node back off.
            let nodes = fnode.offset_from(snode);
            (self.per_node() as isize * (nodes - 1)
                + (fcur as isize - ffirst as isize) / self.elem as isize
                + (slast as isize - scur as isize) / self.elem as isize) as usize
        }
    }
    /// `begin()[i]`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. `i < size`.
    pub(super) unsafe fn at(&self, d: *const u8, i: usize) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let sfirst: *mut u8 = rd(d, DQ_START + IT_FIRST);
            let off = i + (scur as usize - sfirst as usize) / self.elem;
            let per = self.per_node();
            (*snode.add(off / per)).add((off % per) * self.elem)
        }
    }
    /// `pop_back()`
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. It is not empty.
    pub(super) unsafe fn pop_back(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let cur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            let first: *mut u8 = rd(d, DQ_FINISH + IT_FIRST);
            if cur != first {
                let p = cur.sub(self.elem);
                wr(d, DQ_FINISH + IT_CUR, p);
                (self.destroy)(p);
                return;
            }
            // _M_pop_back_aux
            operator_delete(first, self.node_bytes());
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            self.set_node(d.add(DQ_FINISH), fnode.sub(1));
            let p = rd::<*mut u8>(d, DQ_FINISH + IT_LAST).sub(self.elem);
            wr(d, DQ_FINISH + IT_CUR, p);
            (self.destroy)(p);
        }
    }
    /// `_M_erase(begin() + index)`: shift the shorter side over the erased
    /// element with `move_assign(dst, src)`, then pop that end.
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation. `index < size`; `move_assign` move-assigns one element.
    pub(super) unsafe fn erase(&self, d: *mut u8, index: usize, move_assign: unsafe fn(*mut u8, *mut u8)) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let n = self.size(d);
            if index < (n >> 1) {
                let mut i = index;
                while i > 0 {
                    move_assign(self.at(d, i), self.at(d, i - 1));
                    i -= 1;
                }
                self.pop_front(d);
            } else {
                let mut i = index;
                while i + 1 < n {
                    move_assign(self.at(d, i), self.at(d, i + 1));
                    i += 1;
                }
                self.pop_back(d);
            }
        }
    }
    /// `clear()` (`_M_erase_at_end(begin())`): the elements (full middle
    /// nodes first), then every node but the first; `finish = start`.
    ///
    /// # Safety
    ///
    /// `d` points to a valid deque of this instantiation.
    pub(super) unsafe fn clear(&self, d: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let snode: *mut *mut u8 = rd(d, DQ_START + IT_NODE);
            let fnode: *mut *mut u8 = rd(d, DQ_FINISH + IT_NODE);
            let scur: *mut u8 = rd(d, DQ_START + IT_CUR);
            let slast: *mut u8 = rd(d, DQ_START + IT_LAST);
            let ffirst: *mut u8 = rd(d, DQ_FINISH + IT_FIRST);
            let fcur: *mut u8 = rd(d, DQ_FINISH + IT_CUR);
            let destroy_span = |mut a: *mut u8, b: *mut u8| {
                while a != b {
                    (self.destroy)(a);
                    a = a.add(self.elem);
                }
            };
            let mut n = snode.add(1);
            while n < fnode {
                destroy_span(*n, (*n).add(self.node_bytes()));
                n = n.add(1);
            }
            if snode != fnode {
                destroy_span(scur, slast);
                destroy_span(ffirst, fcur);
            } else {
                destroy_span(scur, fcur);
            }
            let mut n = snode.add(1);
            while n <= fnode {
                operator_delete(*n, self.node_bytes());
                n = n.add(1);
            }
            core::ptr::copy_nonoverlapping(d.add(DQ_START), d.add(DQ_FINISH), DQ_FINISH - DQ_START);
        }
    }
}

/// `CheckObjectPath { const ObjectSchema& object; std::string path; }`
pub(super) const CP_OBJECT: usize = 0;
pub(super) const CP_PATH: usize = 8;
pub(super) const CHECK_PATH_SIZE: usize = 40;
/// # Safety
///
/// `p` points to a constructed `CheckPath`, not used again.
pub(super) unsafe fn check_path_destroy(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_dispose(p.add(CP_PATH))
    }
}
pub(super) fn trivial_destroy(_p: *mut u8) {}
pub(super) const PATH_QUEUE: Dq = Dq { elem: CHECK_PATH_SIZE, destroy: check_path_destroy };
pub(super) const PTR_QUEUE: Dq = Dq { elem: 8, destroy: trivial_destroy };

// ---------------------------------------------------------------------------
// std::unordered_set<std::string> / std::unordered_set<const ObjectSchema*>
// ---------------------------------------------------------------------------

/// `std::unordered_set<std::string>`: 48-byte nodes (next, the string, the
/// cached hash code); the small-size threshold is 20.
pub(super) struct StrSet;
impl ht::Kind for StrSet {
    const NODE_SIZE: usize = 48;
    /// # Safety
    ///
    /// `n` is a node of this set with a constructed value (`ht::Kind`'s contract).
    unsafe fn destroy_value(n: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            std_string_dispose(n.add(8))
        }
    }
}
pub(super) const STR_SET_THRESHOLD: usize = 20;

/// `std::unordered_set<const ObjectSchema*>`: 16-byte nodes, no cached hash.
pub(super) struct PtrSet;
impl ht::Kind for PtrSet {
    const NODE_SIZE: usize = 16;
    const CACHED: bool = false;
}

pub(super) fn str_hash(k: &[u8]) -> u64 {
    // SAFETY: `k` is a readable slice.
    unsafe { hash_bytes(k.as_ptr(), k.len(), STRING_HASH_SEED) as u64 }
}

/// `find(k)` / `count(k)`: up to the threshold a scan of every node by key,
/// else the bucket of the hash code, matching code and key.
///
/// # Safety
///
/// `h` points to a valid `unordered_set<std::string>`.
pub(super) unsafe fn str_set_contains(h: *const u8, k: &[u8]) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if ht::len(h) <= STR_SET_THRESHOLD {
            let mut n = ht::begin(h);
            while !n.is_null() {
                if s_bytes(n.add(8)) == k {
                    return true;
                }
                n = ht::next(n);
            }
            return false;
        }
        let code = str_hash(k);
        !str_set_find_in_bucket(h, k, code).is_null()
    }
}

/// # Safety
///
/// `h` points to a valid hash table.
pub(super) unsafe fn bucket_count(h: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(h, 8)
    }
}

/// # Safety
///
/// `h` points to a valid `unordered_set<std::string>`.
pub(super) unsafe fn str_set_find_in_bucket(h: *const u8, k: &[u8], code: u64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n_bkt = bucket_count(h);
        let bkt = code as usize % n_bkt;
        let mut prev: *mut u8 = *rd::<*mut *mut u8>(h, 0).add(bkt);
        if prev.is_null() {
            return null_mut();
        }
        let mut p = ht::next(prev);
        loop {
            if rd::<u64>(p, 40) == code && s_bytes(p.add(8)) == k {
                return p;
            }
            let nx = ht::next(p);
            if nx.is_null() || rd::<u64>(nx, 40) as usize % n_bkt != bkt {
                return null_mut();
            }
            prev = p;
            let _ = prev;
            p = nx;
        }
    }
}

/// `insert(k)` (a copy of `k`): the lookup comes first; the node is built
/// only for a new key.
///
/// # Safety
///
/// `h` points to a valid `unordered_set<std::string>`; `k` points to a live `std::string`.
pub(super) unsafe fn str_set_insert(h: *mut u8, k: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let key = s_bytes(k);
        let small = ht::len(h) <= STR_SET_THRESHOLD;
        if small && str_set_contains(h, key) {
            return;
        }
        let code = str_hash(key);
        if !small && !str_set_find_in_bucket(h, key, code).is_null() {
            return;
        }
        let n = operator_new(48);
        let guard = OnUnwind(|| operator_delete(n, 48));
        wr(n, 0, null_mut::<u8>());
        str_copy(n.add(8), k);
        core::mem::forget(guard);
        let guard = OnUnwind(|| {
            std_string_dispose(n.add(8));
            operator_delete(n, 48)
        });
        ht::insert_unique_node::<StrSet>(h, code as usize % bucket_count(h), code, n, 1);
        core::mem::forget(guard);
    }
}

/// `reachable.insert(p).second`
///
/// # Safety
///
/// `h` points to a valid `unordered_set<const ObjectSchema*>`.
pub(super) unsafe fn ptr_set_insert(h: *mut u8, p: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !ht::find::<PtrSet>(h, p as u64).is_null() {
            return false;
        }
        ht::set_insert_k::<PtrSet>(h, p as u64);
        true
    }
}

// ---------------------------------------------------------------------------
// validation helpers (anonymous namespace)
// ---------------------------------------------------------------------------

/// `std::string do_check(schema, obj)`: the path of the first embedded
/// object cycle through `obj`, built in `ret` (empty if none).
///
/// # Safety
///
/// `ret` is storage for a `std::string`. `schema` points to a live `Schema`; `obj` to one of its `ObjectSchema`s.
pub(super) unsafe fn do_check(ret: *mut u8, schema: *const u8, obj: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut dq = [0u64; DEQUE_SIZE / 8];
        let to_visit = dq.as_mut_ptr() as *mut u8;
        PATH_QUEUE.init(to_visit);
        let g_queue = OnUnwind(|| PATH_QUEUE.destroy(to_visit));
        {
            // to_visit.push(CheckObjectPath{obj, obj.name})
            let mut tmp = [0u64; CHECK_PATH_SIZE / 8];
            let t = tmp.as_mut_ptr() as *mut u8;
            wr(t, CP_OBJECT, obj);
            str_copy(t.add(CP_PATH), obj.add(OS_NAME));
            let g = OnUnwind(|| std_string_dispose(t.add(CP_PATH)));
            PATH_QUEUE.push_back(to_visit, &mut |d| {
                wr(d, CP_OBJECT, obj);
                s_move_construct(d.add(CP_PATH), t.add(CP_PATH));
            });
            drop(g);
        }
        let mut seen_buf = [0u64; ht::TABLE_SIZE / 8];
        let seen = seen_buf.as_mut_ptr() as *mut u8;
        ht::init(seen);
        let g_seen = OnUnwind(|| ht::destroy::<StrSet>(seen));

        while !PATH_QUEUE.empty(to_visit) {
            // auto current = to_visit.front();
            let front = PATH_QUEUE.front(to_visit);
            let mut cur = [0u64; CHECK_PATH_SIZE / 8];
            let c = cur.as_mut_ptr() as *mut u8;
            let object: *const u8 = rd(front, CP_OBJECT);
            wr(c, CP_OBJECT, object);
            str_copy(c.add(CP_PATH), front.add(CP_PATH));
            let g_cur = OnUnwind(|| std_string_dispose(c.add(CP_PATH)));

            let props = object.add(OS_PERSISTED);
            let mut prop = vbegin(props);
            while prop != vend(props) {
                let p = prop;
                prop = prop.add(PROPERTY_SIZE);
                if !pt_eq(prop_type(p), PT_OBJECT) {
                    continue;
                }
                let ot = s_bytes(p.add(P_OBJECT_TYPE));
                let it = find_name(schema, ot.as_ptr(), ot.len());
                if os_table_type(it) != EMBEDDED {
                    continue;
                }
                if str_set_contains(seen, ot) {
                    continue;
                }
                // auto next_path = current.path + "." + prop.name;
                let mut np = [0u64; 4];
                let next_path = np.as_mut_ptr() as *mut u8;
                // `operator+(const string&, const char*)` is `__str_concat`: reserve
                // the total, then append both parts.
                std_string_from_bytes(next_path, b"");
                let g_np = OnUnwind(|| std_string_dispose(next_path));
                let path = s_bytes(c.add(CP_PATH));
                string_reserve(next_path, path.len() + 1);
                s_append(next_path, path);
                s_append(next_path, b".");
                s_append(next_path, s_bytes(p.add(P_NAME)));
                if ot == os_name(obj) {
                    // return next_path; (moved), then the locals in reverse
                    s_move_construct(ret, next_path);
                    drop(g_np);
                    drop(g_cur);
                    drop(g_seen);
                    drop(g_queue);
                    return;
                }
                {
                    let mut tmp = [0u64; CHECK_PATH_SIZE / 8];
                    let t = tmp.as_mut_ptr() as *mut u8;
                    wr(t, CP_OBJECT, it);
                    str_copy(t.add(CP_PATH), next_path);
                    let g = OnUnwind(|| std_string_dispose(t.add(CP_PATH)));
                    PATH_QUEUE.push_back(to_visit, &mut |d| {
                        wr(d, CP_OBJECT, it);
                        s_move_construct(d.add(CP_PATH), t.add(CP_PATH));
                    });
                    drop(g);
                }
                str_set_insert(seen, p.add(P_OBJECT_TYPE));
                drop(g_np);
            }
            PATH_QUEUE.pop_front(to_visit);
            drop(g_cur);
        }
        std_string_from_bytes(ret, b"");
        drop(g_seen);
        drop(g_queue);
    }
}

/// `check_for_embedded_objects_loop(schema, exceptions)`
///
/// # Safety
///
/// `schema` points to a live `Schema`; `exceptions` to a valid `std::vector<ObjectSchemaValidationException>`.
pub(super) unsafe fn check_for_embedded_objects_loop(schema: *const u8, exceptions: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut o = vbegin(schema);
        while o != vend(schema) {
            if os_table_type(o) == EMBEDDED {
                let mut lp = [0u64; 4];
                let l = lp.as_mut_ptr() as *mut u8;
                do_check(l, schema, o);
                let g = OnUnwind(|| std_string_dispose(l));
                if s_len(l) != 0 {
                    push_exception(exceptions, c"Cycles containing embedded objects are not currently supported: '%1'", &[p_string(l)]);
                }
                drop(g);
            }
            o = o.add(OS_SIZE);
        }
    }
}

/// `std::unordered_set<std::string> get_embedded_object_orphans(schema)`,
/// built in the uninitialized table `ret`.
///
/// # Safety
///
/// `ret` is storage for a `std::unordered_set<std::string>`. `schema` points to a live `Schema`.
pub(super) unsafe fn get_embedded_object_orphans(ret: *mut u8, schema: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut dq = [0u64; DEQUE_SIZE / 8];
        let to_check = dq.as_mut_ptr() as *mut u8;
        PTR_QUEUE.init(to_check);
        let g_queue = OnUnwind(|| PTR_QUEUE.destroy(to_check));
        let mut o = vbegin(schema);
        while o != vend(schema) {
            if os_table_type(o) != EMBEDDED {
                let v = o;
                PTR_QUEUE.push_back(to_check, &mut |d| wr(d, 0, v));
            }
            o = o.add(OS_SIZE);
        }
        let mut rb = [0u64; ht::TABLE_SIZE / 8];
        let reachable = rb.as_mut_ptr() as *mut u8;
        ht::init(reachable);
        let g_reach = OnUnwind(|| ht::destroy::<PtrSet>(reachable));
        while !PTR_QUEUE.empty(to_check) {
            let object: *const u8 = rd(PTR_QUEUE.front(to_check), 0);
            ptr_set_insert(reachable, object);
            let props = object.add(OS_PERSISTED);
            let mut p = vbegin(props);
            while p != vend(props) {
                if pt_eq(prop_type(p), PT_OBJECT) {
                    let ot = s_bytes(p.add(P_OBJECT_TYPE));
                    let it = find_name(schema, ot.as_ptr(), ot.len());
                    if os_table_type(it) == EMBEDDED && ptr_set_insert(reachable, it) {
                        PTR_QUEUE.push_back(to_check, &mut |d| wr(d, 0, it));
                    }
                }
                p = p.add(PROPERTY_SIZE);
            }
            PTR_QUEUE.pop_front(to_check);
        }
        ht::init(ret);
        let g_ret = OnUnwind(|| ht::destroy::<StrSet>(ret));
        let mut o = vbegin(schema);
        while o != vend(schema) {
            if os_table_type(o) == EMBEDDED && ht::find::<PtrSet>(reachable, o as u64).is_null() {
                str_set_insert(ret, o.add(OS_NAME));
            }
            o = o.add(OS_SIZE);
        }
        core::mem::forget(g_ret);
        drop(g_reach);
        drop(g_queue);
    }
}

// ---------------------------------------------------------------------------
// validate
// ---------------------------------------------------------------------------

/// `std::adjacent_find(start, end, same name)`
///
/// # Safety
///
/// `first..last` is a range of constructed `ObjectSchema`s.
pub(super) unsafe fn find_next_duplicate(mut first: *const u8, last: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if first == last {
            return last;
        }
        let mut next = first;
        loop {
            next = next.add(OS_SIZE);
            if next == last {
                return last;
            }
            if str_eq(first.add(OS_NAME), next.add(OS_NAME)) {
                return first;
            }
            first = next;
        }
    }
}

/// # Safety
///
/// `this` points to a live `Schema`.
#[export_name = "_ZNK5realm6Schema8validateENS_20SchemaValidationModeE"]
pub unsafe extern "C-unwind" fn schema_validate(this: *const u8, mode: i32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut eb = [0u64; VECTOR_SIZE / 8];
        let exceptions = eb.as_mut_ptr() as *mut u8;
        vinit(exceptions);
        let g_exc = OnUnwind(|| vector_destroy_strings(exceptions));
        let (b, e) = (vbegin(this) as *const u8, vend(this) as *const u8);
        let mut it = find_next_duplicate(b, e);
        while it != e {
            push_exception(exceptions, c"Type '%1' appears more than once in the schema.", &[p_string(it.add(OS_NAME))]);
            it = find_next_duplicate(it.add(OS_SIZE), e);
        }
        let mut o = b;
        while o != e {
            os_validate(o, this, exceptions, mode);
            o = o.add(OS_SIZE);
        }
        if vlen(exceptions, STR) == 0 {
            check_for_embedded_objects_loop(this, exceptions);
            if mode & REJECT_EMBEDDED_ORPHANS != 0 {
                let mut ob = [0u64; ht::TABLE_SIZE / 8];
                let orphans = ob.as_mut_ptr() as *mut u8;
                get_embedded_object_orphans(orphans, this);
                let g = OnUnwind(|| ht::destroy::<StrSet>(orphans));
                let mut n = ht::begin(orphans);
                while !n.is_null() {
                    push_exception(
                        exceptions,
                        c"Embedded object '%1' is unreachable by any link path from top level objects.",
                        &[p_string(n.add(8))],
                    );
                    n = ht::next(n);
                }
                drop(g);
            }
        }
        if vlen(exceptions, STR) != 0 {
            let exc = PendingException::new(SVE_SIZE);
            schema_validation_exception_ctor(exc.ptr(), exceptions);
            exc.throw(&raw const TI_SCHEMA_VALIDATION_EXCEPTION, schema_validation_exception_d1);
        }
        drop(g_exc);
    }
}

/// `~vector<ObjectSchemaValidationException>()`
///
/// # Safety
///
/// `v` points to a valid `std::vector<std::string>`, not used again.
pub(crate) unsafe fn vector_destroy_strings(v: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = vbegin(v);
        while p != vend(v) {
            std_string_dispose(p);
            p = p.add(STR);
        }
        vdeallocate(v);
    }
}

// ---------------------------------------------------------------------------
// compare
// ---------------------------------------------------------------------------

#[inline]
pub(super) fn is_array(t: u16) -> bool {
    t & PT_ARRAY != 0
}
#[inline]
pub(super) fn is_set(t: u16) -> bool {
    t & PT_SET != 0
}
#[inline]
pub(super) fn is_dictionary(t: u16) -> bool {
    t & PT_DICTIONARY != 0
}
#[inline]
pub(super) fn is_nullable(t: u16) -> bool {
    t & PT_NULLABLE != 0
}
/// # Safety
///
/// `p` points to a live `Property`.
#[inline]
pub(super) unsafe fn requires_index(p: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u8>(p, P_IS_INDEXED) != 0 || rd::<u8>(p, P_IS_PRIMARY) != 0
    }
}
/// # Safety
///
/// `p` points to a live `Property`.
#[inline]
pub(super) unsafe fn requires_fulltext_index(p: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u8>(p, P_IS_FULLTEXT) != 0
    }
}

/// `static void compare(existing_schema, target_schema, changes)`
///
/// # Safety
///
/// `existing` and `target` point to live `ObjectSchema`s; `changes` to a valid `std::vector<SchemaChange>`.
pub(super) unsafe fn compare_objects(existing: *const u8, target: *const u8, changes: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (es, ts) = (existing as usize, target as usize);
        let props = existing.add(OS_PERSISTED);
        let mut cur = vbegin(props) as *const u8;
        while cur != vend(props) {
            let c = cur;
            cur = cur.add(PROPERTY_SIZE);
            let name = s_bytes(c.add(P_NAME));
            let tp = os_property_for_name_const(target, name.as_ptr(), name.len());
            if tp.is_null() {
                push_change(changes, REMOVE_PROPERTY, es, c as usize, 0);
                continue;
            }
            if os_property_is_computed(target, tp) {
                push_change(changes, REMOVE_PROPERTY, es, c as usize, 0);
                continue;
            }
            let (ct, tt) = (prop_type(c), prop_type(tp));
            if !pt_eq(ct, tt)
                || !str_eq(c.add(P_OBJECT_TYPE), tp.add(P_OBJECT_TYPE))
                || is_array(ct) != is_array(tt)
                || is_set(ct) != is_set(tt)
                || is_dictionary(ct) != is_dictionary(tt)
            {
                push_change(changes, CHANGE_PROPERTY_TYPE, es, c as usize, tp as u64);
                continue;
            }
            if is_nullable(ct) != is_nullable(tt) {
                if is_nullable(ct) {
                    push_change(changes, MAKE_PROPERTY_REQUIRED, es, c as usize, 0);
                } else {
                    push_change(changes, MAKE_PROPERTY_NULLABLE, es, c as usize, 0);
                }
            }
            if requires_index(tp) {
                if rd::<u8>(c, P_IS_INDEXED) == 0 {
                    push_change(changes, ADD_INDEX, es, c as usize, INDEX_GENERAL as u64);
                }
            } else if requires_index(c) {
                push_change(changes, REMOVE_INDEX, es, c as usize, 0);
            }
            if requires_fulltext_index(tp) {
                if rd::<u8>(c, P_IS_FULLTEXT) == 0 {
                    push_change(changes, ADD_INDEX, es, c as usize, INDEX_FULLTEXT as u64);
                }
            } else if requires_fulltext_index(c) {
                push_change(changes, REMOVE_INDEX, es, c as usize, 0);
            }
        }
        let tprops = target.add(OS_PERSISTED);
        let mut t = vbegin(tprops) as *const u8;
        while t != vend(tprops) {
            let name = s_bytes(t.add(P_NAME));
            if os_property_for_name_const(existing, name.as_ptr(), name.len()).is_null() {
                push_change(changes, ADD_PROPERTY, es, t as usize, 0);
            }
            t = t.add(PROPERTY_SIZE);
        }
        if !str_eq(existing.add(OS_PRIMARY_KEY), target.add(OS_PRIMARY_KEY)) {
            let pk = s_bytes(target.add(OS_PRIMARY_KEY));
            let p = os_property_for_name_const(target, pk.as_ptr(), pk.len());
            push_change(changes, CHANGE_PRIMARY_KEY, es, p as usize, 0);
        }
        let _ = ts;
    }
}

/// `Schema::zip_matching(a, b, func)` over two sorted schemas.
///
/// # Safety
///
/// `a` and `b` point to live `Schema`s, sorted by name.
pub(super) unsafe fn zip_matching(a: *const u8, b: *const u8, func: &mut dyn FnMut(*const u8, *const u8)) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (na, nb) = (vlen(a, OS_SIZE), vlen(b, OS_SIZE));
        let (mut i, mut j) = (0usize, 0usize);
        while i < na && j < nb {
            let os = vbegin(a).add(i * OS_SIZE) as *const u8;
            let ms = vbegin(b).add(j * OS_SIZE) as *const u8;
            match str_cmp(os_name(os), os_name(ms)) {
                core::cmp::Ordering::Equal => {
                    func(os, ms);
                    i += 1;
                    j += 1;
                }
                core::cmp::Ordering::Less => {
                    func(os, core::ptr::null());
                    i += 1;
                }
                core::cmp::Ordering::Greater => {
                    func(core::ptr::null(), ms);
                    j += 1;
                }
            }
        }
        while i < na {
            func(vbegin(a).add(i * OS_SIZE), core::ptr::null());
            i += 1;
        }
        while j < nb {
            func(core::ptr::null(), vbegin(b).add(j * OS_SIZE));
            j += 1;
        }
    }
}

/// # Safety
///
/// `ret` is storage for a `std::vector<SchemaChange>`. `this` points to a live `Schema`. `target_schema` points to a live `Schema`.
#[export_name = "_ZNK5realm6Schema7compareERKS0_NS_10SchemaModeEb"]
pub unsafe extern "C-unwind" fn schema_compare(ret: *mut u8, this: *const u8, target_schema: *const u8, mode: u32, include_table_removals: u32) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of uint8_t/bool argument registers
        // undefined; Rust would assume them zero-extended.
        let mode = mode as u8;
        let include_table_removals = include_table_removals as u8 != 0;
        let mut ob = [0u64; ht::TABLE_SIZE / 8];
        let orphans = ob.as_mut_ptr() as *mut u8;
        ht::init(orphans);
        let g_orphans = OnUnwind(|| ht::destroy::<StrSet>(orphans));
        if mode == MODE_ADDITIVE_DISCOVERED {
            let mut tb = [0u64; ht::TABLE_SIZE / 8];
            let tmp = tb.as_mut_ptr() as *mut u8;
            get_embedded_object_orphans(tmp, target_schema);
            ht::move_assign::<StrSet>(orphans, tmp);
            ht::destroy::<StrSet>(tmp);
        }
        let changes = ret;
        vinit(changes);
        let g_changes = OnUnwind(|| vdeallocate(changes));

        zip_matching(target_schema, this, &mut |target, existing| {
            if !target.is_null() && existing.is_null() && !str_set_contains(orphans, os_name(target)) {
                push_change(changes, ADD_TABLE, target as usize, 0, 0);
            } else if !existing.is_null() && target.is_null() {
                if include_table_removals {
                    push_change(changes, REMOVE_TABLE, existing as usize, 0, 0);
                }
            }
        });
        zip_matching(target_schema, this, &mut |target, existing| {
            if !target.is_null() && !existing.is_null() {
                compare_objects(existing, target, changes);
            } else if !target.is_null() && !str_set_contains(orphans, os_name(target)) {
                push_change(changes, ADD_INITIAL_PROPERTIES, target as usize, 0, 0);
            }
        });
        zip_matching(target_schema, this, &mut |target, existing| {
            if !existing.is_null() && !target.is_null() && os_table_type(existing) != os_table_type(target) {
                push_change(
                    changes,
                    CHANGE_TABLE_TYPE,
                    target as usize,
                    existing.add(OS_TABLE_TYPE) as usize,
                    target.add(OS_TABLE_TYPE) as u64,
                );
            }
        });
        core::mem::forget(g_changes);
        drop(g_orphans);
        ret
    }
}

// ---------------------------------------------------------------------------
// copy_keys_from
// ---------------------------------------------------------------------------

/// `reserve(n)` of the schema vector: a larger buffer, the elements moved
/// over as bytes.
///
/// # Safety
///
/// `v` points to a valid `std::vector<ObjectSchema>`.
pub(super) unsafe fn schema_reserve(v: *mut u8, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if n > usize::MAX / 2 / OS_SIZE {
            throw_length_error(c"vector::reserve".as_ptr().cast());
        }
        let cap = (vcap(v) as usize - vbegin(v) as usize) / OS_SIZE;
        if cap >= n {
            return;
        }
        let size = vlen(v, OS_SIZE);
        let nb = vallocate(n, OS_SIZE);
        let ob = vbegin(v);
        for i in 0..size {
            relocate(nb.add(i * OS_SIZE), ob.add(i * OS_SIZE), OS_SIZE, &OS_STRINGS);
        }
        vdeallocate(v);
        vset(v, nb, nb.add(size * OS_SIZE), nb.add(n * OS_SIZE));
    }
}

/// # Safety
///
/// `this` points to a live `Schema`. `other` points to a live `Schema`.
#[export_name = "_ZN5realm6Schema14copy_keys_fromERKS0_NS_16SchemaSubsetModeE"]
pub unsafe extern "C-unwind" fn schema_copy_keys_from(this: *mut u8, other: *const u8, subset_mode: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let include_types = subset_mode & 1 != 0;
        let include_properties = subset_mode & 2 != 0;
        let mut cb = [0u64; VECTOR_SIZE / 8];
        let other_classes = cb.as_mut_ptr() as *mut u8;
        vinit(other_classes);
        let g = OnUnwind(|| vdeallocate(other_classes));
        zip_matching(this, other, &mut |existing, other| {
            if include_types && existing.is_null() && !other.is_null() {
                push_ptr(other_classes, other);
            }
            if existing.is_null() || other.is_null() {
                return;
            }
            let existing = existing as *mut u8;
            wr::<u32>(existing, OS_TABLE_KEY, rd(other, OS_TABLE_KEY));
            let props = other.add(OS_PERSISTED);
            let mut cur = vbegin(props) as *const u8;
            while cur != vend(props) {
                let name = s_bytes(cur.add(P_NAME));
                let tp = os_property_for_name(existing, name.as_ptr(), name.len());
                if !tp.is_null() {
                    wr::<i64>(tp, P_COLUMN_KEY, rd(cur, P_COLUMN_KEY));
                } else if include_properties {
                    let src = cur;
                    vector_push(
                        existing.add(OS_PERSISTED),
                        PROPERTY_SIZE,
                        &PROPERTY_STRINGS,
                        usize::MAX / 2 / PROPERTY_SIZE,
                        c"vector::_M_realloc_insert",
                        &mut |d| property_copy_construct(d, src),
                    );
                }
                cur = cur.add(PROPERTY_SIZE);
            }
        });
        let n = vlen(other_classes, 8);
        if n != 0 {
            schema_reserve(this, vlen(this, OS_SIZE) + n);
            for i in 0..n {
                let src: *const u8 = rd(vbegin(other_classes), i * 8);
                let e = vend(this);
                object_schema_copy_construct(e, src);
                wr(this, V_END, e.add(OS_SIZE));
            }
            sort_schema(this);
        }
        drop(g);
    }
}
