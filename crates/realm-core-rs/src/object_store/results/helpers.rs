//! C++ members of `Results`: pointers, vectors and views.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::db::{sp_add_ref, sp_release};
use crate::query::inline::table_view_d1;
use crate::query::q::{query_copy_c1 as query_copy, query_d1, query_move_assign, query_move_c1 as query_move};

const OPT_ENGAGED: usize = 0x18;
const Q_TABLE: usize = L::Query_m_table;
const QUERY_SIZE: usize = L::Query_SIZE;
const TV_SIZE: usize = L::TableView_SIZE;
const TV_TABLE: usize = L::TableView_m_table;
const TV_COLLECTION_SOURCE: usize = L::TableView_m_collection_source;
const TV_ORDERING: usize = L::TableView_m_descriptor_ordering;
const TV_DESCRIPTORS: usize = TV_ORDERING + L::DescriptorOrdering_m_descriptors;
const TV_DEPENDENCIES: usize = TV_DESCRIPTORS + 24;
const TV_QUERY: usize = L::TableView_m_query;
const TV_QUERY_ENGAGED: usize = TV_QUERY + QUERY_SIZE;
const TV_LIMIT: usize = L::TableView_m_limit;
const TV_LAST_SEEN: usize = L::TableView_m_last_seen_versions;
const TV_KEY_VALUES: usize = L::TableView_m_key_values;
const TV_KEY_VALUES_FLAG: usize = TV_KEY_VALUES + 24;
const TV_RACE: usize = L::TableView_m_race_detector;
const _: () = assert!(TV_SIZE == 0x180 && TV_KEY_VALUES_FLAG == 0x170 && TV_RACE == 0x178 && QUERY_SIZE == 0x88);

/// The virtual deleting destructor.
const VS_D0: usize = 0x8;
/// The most elements of a vector of words.
const VEC8_MAX: usize = 0x0fff_ffff_ffff_ffff;

extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZSt28__throw_bad_array_new_lengthv"]
    fn throw_bad_array_new_length() -> !;
}
extern "C" {
    #[link_name = "_ZTVN5realm9TableViewE"]
    static VT_TABLE_VIEW: [usize; 0];
    #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
    static VT_DESCRIPTOR_ORDERING: [usize; 0];
}

/// Frees the buffer of a `std::vector`, whose elements have no destructor.
///
/// # Safety
/// `v` must be a vector, which is not used again.
pub(crate) unsafe fn vec_free(v: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        let [begin, _, end_of_storage]: [*mut u8; 3] = rd(v, 0);
        if !begin.is_null() {
            operator_delete(begin, end_of_storage.addr() - begin.addr());
        }
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// # Safety
///
/// `p` plus `off` stays within one live object (the result is dereferenced by the caller).
#[inline]
pub(crate) unsafe fn f<T>(p: *mut u8, off: usize) -> *mut T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        p.add(off).cast()
    }
}
/// # Safety
///
/// `p` points to a live object with a `T` at byte offset `off`.
#[inline]
pub(crate) unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(p.add(off) as *const T)
    }
}

/// Deletes a polymorphic object through its virtual deleting destructor.
///
/// # Safety
///
/// `p` points to a live heap object with a virtual deleting destructor, not used again.
pub(crate) unsafe fn vdelete(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vtable_fn::<unsafe extern "C-unwind" fn(*mut u8)>(p, VS_D0)(p)
    }
}
/// `unique_ptr<polymorphic> = std::move(tmp)`: the new pointer is stored,
/// then the old object deleted.
///
/// # Safety
///
/// `slot` points to a `unique_ptr` to a polymorphic heap object (or null); `p` is null or such an object, now owned by the slot.
pub(crate) unsafe fn uptr_assign(slot: *mut u8, p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let old = *f::<*mut u8>(slot, 0);
        *f::<*mut u8>(slot, 0) = p;
        if !old.is_null() {
            vdelete(old);
        }
    }
}
/// `shared_ptr = std::move(tmp)`: the new value is stored, the old control
/// block released.
///
/// # Safety
///
/// `slot` points to a live `shared_ptr`; `v` is a `shared_ptr` value whose reference moves into it.
pub(crate) unsafe fn sp_move_assign(slot: *mut u8, v: [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let old = *f::<*mut u8>(slot, 8);
        *f::<[usize; 2]>(slot, 0) = v;
        if !old.is_null() {
            sp_release(old);
        }
    }
}
/// `shared_ptr` copy construction.
///
/// # Safety
///
/// `dst` is storage for a `shared_ptr`; `src` points to a live one.
pub(crate) unsafe fn sp_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v: [usize; 2] = rd(src, 0);
        *f::<[usize; 2]>(dst, 0) = v;
        if v[1] != 0 {
            sp_add_ref(v[1] as *mut u8);
        }
    }
}

// ---------------------------------------------------------------------------
// std::vector<8-byte> helpers
// ---------------------------------------------------------------------------

/// # Safety
///
/// `v` points to a valid `std::vector` of 8-byte elements.
#[inline]
unsafe fn v_begin(v: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(v, 0)
    }
}
/// # Safety
///
/// `v` points to a valid `std::vector` of 8-byte elements.
#[inline]
unsafe fn v_end(v: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(v, 8)
    }
}
/// # Safety
///
/// `v` points to a valid `std::vector` of 8-byte elements.
#[inline]
unsafe fn v_cap(v: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(v, 16)
    }
}
/// # Safety
///
/// `v` is storage for a `std::vector`; `b <= e <= c` is an `operator_new` buffer (or all null) that it takes over.
#[inline]
unsafe fn v_set(v: *mut u8, b: *mut u8, e: *mut u8, c: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<[*mut u8; 3]>(v, 0) = [b, e, c];
    }
}

/// `std::vector` move assignment: the source's buffer is taken over, the old
/// buffer freed.
///
/// # Safety
///
/// `dst` and `src` point to valid `std::vector`s of the same element type; `src` is left empty.
pub(crate) unsafe fn v_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let old: [*mut u8; 3] = rd(dst, 0);
        *f::<[*mut u8; 3]>(dst, 0) = rd(src, 0);
        *f::<[usize; 3]>(src, 0) = [0; 3];
        if !old[0].is_null() {
            operator_delete(old[0], old[2] as usize - old[0] as usize);
        }
    }
}

/// `std::vector<T>` copy assignment for trivially copyable `T`: a larger
/// source gets an exactly sized new buffer.
///
/// # Safety
///
/// `dst` and `src` point to valid `std::vector`s of the same trivially copyable element type.
pub(crate) unsafe fn v_copy_assign(dst: *mut u8, src: *const u8, max_bytes: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if dst as *const u8 == src {
            return;
        }
        let sb = v_begin(src);
        let n = v_end(src) as usize - sb as usize;
        let db = v_begin(dst);
        if n > v_cap(dst) as usize - db as usize {
            if n > max_bytes {
                throw_bad_array_new_length();
            }
            let p = operator_new(n);
            core::ptr::copy(sb, p, n);
            if !db.is_null() {
                operator_delete(db, v_cap(dst) as usize - db as usize);
            }
            v_set(dst, p, p.add(n), p.add(n));
        } else {
            if n != 0 {
                core::ptr::copy(sb, db, n);
            }
            *f::<*mut u8>(dst, 8) = db.add(n);
        }
    }
}

/// `vector<T>::_M_default_append(n)` for an 8-byte `T` whose default value
/// is all bytes `fill` (`size_t`: 0, `ObjKey`: 0xff).
///
/// # Safety
///
/// `v` points to a valid `std::vector` of 8-byte elements. `what` is the length-error message.
unsafe fn v_default_append(v: *mut u8, n: usize, fill: u8, what: &'static core::ffi::CStr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if n == 0 {
            return;
        }
        let (b, e, c) = (v_begin(v), v_end(v), v_cap(v));
        let size = (e as usize - b as usize) / 8;
        if (c as usize - e as usize) / 8 >= n {
            core::ptr::write_bytes(e, fill, n * 8);
            *f::<*mut u8>(v, 8) = e.add(n * 8);
            return;
        }
        if VEC8_MAX - size < n {
            throw_length_error(what.as_ptr().cast());
        }
        let mut len = size + size.max(n);
        if len < size || len > VEC8_MAX {
            len = VEC8_MAX;
        }
        let p = operator_new(len * 8);
        core::ptr::write_bytes(p.add(size * 8), fill, n * 8);
        if size != 0 {
            core::ptr::copy_nonoverlapping(b, p, size * 8);
        }
        if !b.is_null() {
            operator_delete(b, c as usize - b as usize);
        }
        v_set(v, p, p.add((size + n) * 8), p.add(len * 8));
    }
}

/// `std::vector<unsigned long>::_M_default_append(unsigned long)`
///
/// # Safety
///
/// `this` points to a valid `std::vector<unsigned long>`.
#[export_name = "_ZNSt6vectorImSaImEE17_M_default_appendEm"]
pub unsafe extern "C-unwind" fn vector_ulong_default_append(this: *mut u8, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        v_default_append(this, n, 0, c"vector::_M_default_append")
    }
}

// ---------------------------------------------------------------------------
// std::optional<std::vector<size_t>>
// ---------------------------------------------------------------------------

/// # Safety
///
/// `o` points to a live `std::optional<std::vector<size_t>>`.
#[inline]
pub(crate) unsafe fn opt_engaged(o: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u8>(o, OPT_ENGAGED) != 0
    }
}
/// `_M_reset()`: disengaged first, then the vector destroyed.
///
/// # Safety
///
/// `o` points to a live `std::optional<std::vector<size_t>>`.
pub(crate) unsafe fn opt_reset(o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if opt_engaged(o) {
            *f::<u8>(o, OPT_ENGAGED) = 0;
            vec_free(o);
        }
    }
}
/// `_Optional_payload_base<std::vector<unsigned long>>::_M_move_assign(&&)`
///
/// # Safety
///
/// `this` and `other` point to live `std::optional<std::vector<size_t>>`s.
#[export_name = "_ZNSt22_Optional_payload_baseISt6vectorImSaImEEE14_M_move_assignEOS3_"]
pub unsafe extern "C-unwind" fn optional_vec_move_assign(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if opt_engaged(this) && opt_engaged(other) {
            v_move_assign(this, other);
        } else if opt_engaged(other) {
            *f::<[usize; 3]>(this, 0) = rd(other, 0);
            *f::<[usize; 3]>(other, 0) = [0; 3];
            *f::<u8>(this, OPT_ENGAGED) = 1;
        } else {
            opt_reset(this);
        }
    }
}

// ---------------------------------------------------------------------------
// TableView (inline in table_view.hpp)
// ---------------------------------------------------------------------------

/// `TableView()`: a detached view with no query.
///
/// # Safety
///
/// `t` is storage for a `TableView`.
pub(crate) unsafe fn table_view_default(t: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*const u8>(t, 0) = (&raw const VT_TABLE_VIEW).cast::<u8>().wrapping_add(16);
        *f::<[u64; 2]>(t, TV_TABLE) = [0, 0];
        // m_source_column_key = ColKey(); m_linked_obj = Obj()
        *f::<i64>(t, 0x18) = i64::MAX;
        *f::<[u64; 2]>(t, 0x20) = [0, 0];
        *f::<i64>(t, 0x30) = -1;
        *f::<u64>(t, 0x38) = 0;
        *f::<[i64; 2]>(t, 0x40) = [0, -1];
        *f::<i64>(t, 0x50) = -1;
        *f::<u32>(t, 0x58) = 0;
        *f::<u8>(t, 0x5c) = 0;
        *f::<u64>(t, TV_COLLECTION_SOURCE) = 0;
        let o = t.add(TV_ORDERING);
        *f::<*const u8>(o, 0) = (&raw const VT_DESCRIPTOR_ORDERING).cast::<u8>().wrapping_add(16);
        core::ptr::write_bytes(o.add(8), 0, L::DescriptorOrdering_SIZE - 8);
        *f::<u8>(t, TV_QUERY_ENGAGED) = 0;
        *f::<i64>(t, TV_LIMIT) = -1;
        core::ptr::write_bytes(t.add(TV_LAST_SEEN), 0, 48);
        *f::<u8>(t, TV_KEY_VALUES_FLAG) = 0;
        *f::<u8>(t, TV_RACE) = 0;
        (*(t.add(TV_RACE) as *const AtomicBool)).store(false, Ordering::SeqCst);
    }
}

/// `TableView(const Query&, size_t limit)` (inline): the same as the one
/// `query.o` inlines.
///
/// # Safety
///
/// `t` is storage for a `TableView`; `q` points to a live `Query`.
pub(crate) unsafe fn table_view_from_query(t: *mut u8, q: *const u8, limit: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_view_default(t);
        core::ptr::copy_nonoverlapping(q.add(Q_TABLE), t.add(TV_TABLE), 16);
        struct Guard(*mut u8);
        impl Drop for Guard {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { table_view_d1(self.0) }
            }
        }
        let g = Guard(t);
        query_copy(t.add(TV_QUERY), q);
        core::mem::forget(g);
        *f::<u8>(t, TV_QUERY_ENGAGED) = 1;
        *f::<u64>(t, TV_LIMIT) = limit as u64;
        // m_key_values.create()
        *f::<u8>(t, TV_KEY_VALUES_FLAG) = 1;
    }
}

/// Stack storage for a `TableView` (never moved once constructed).
#[repr(C, align(8))]
pub(crate) struct TvBuf(pub(crate) [u8; TV_SIZE]);
impl TvBuf {
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}
/// Destroys the `TableView` at this address at scope exit.
pub(crate) struct TvAt(pub(crate) *mut u8);
impl Drop for TvAt {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { table_view_d1(self.0) }
    }
}

/// `TableView::operator=(TableView&&)` (table_view.hpp), member by member in
/// the order the oracle stores them.
///
/// # Safety
///
/// `d` and `s` point to constructed `TableView`s.
pub(crate) unsafe fn table_view_move_assign(d: *mut u8, s: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // `TableView::operator=(TableView&&)` is noexcept.
        crate::cxx::noexcept(|| {
            // m_table
            core::ptr::copy_nonoverlapping(s.add(TV_TABLE), d.add(TV_TABLE), 16);
            // m_key_values = std::move(tv.m_key_values)
            v_move_assign(d.add(TV_KEY_VALUES), s.add(TV_KEY_VALUES));
            *f::<u8>(d, TV_KEY_VALUES_FLAG) = rd(s, TV_KEY_VALUES_FLAG);
            // m_query = std::move(tv.m_query)
            let de = rd::<u8>(d, TV_QUERY_ENGAGED) != 0;
            let se = rd::<u8>(s, TV_QUERY_ENGAGED) != 0;
            if de && se {
                query_move_assign(d.add(TV_QUERY), s.add(TV_QUERY));
            } else if de {
                *f::<u8>(d, TV_QUERY_ENGAGED) = 0;
                query_d1(d.add(TV_QUERY));
            } else if se {
                query_move(d.add(TV_QUERY), s.add(TV_QUERY));
                *f::<u8>(d, TV_QUERY_ENGAGED) = 1;
            }
            // m_last_seen_versions = tv.m_last_seen_versions (a copy)
            v_copy_assign(d.add(TV_LAST_SEEN), s.add(TV_LAST_SEEN), 0x7fff_ffff_ffff_fff0);
            *f::<u64>(d, TV_LIMIT) = rd(s, TV_LIMIT);
            // m_source_column_key, m_linked_obj
            core::ptr::copy_nonoverlapping(s.add(0x18), d.add(0x18), 0x5d - 0x18);
            // m_collection_source = std::move(tv.m_collection_source)
            let cs: *mut u8 = rd(s, TV_COLLECTION_SOURCE);
            *f::<*mut u8>(s, TV_COLLECTION_SOURCE) = core::ptr::null_mut();
            uptr_assign(d.add(TV_COLLECTION_SOURCE), cs);
            // m_descriptor_ordering = std::move(tv.m_descriptor_ordering)
            let old: [*mut *mut u8; 3] = rd(d, TV_DESCRIPTORS);
            *f::<[usize; 3]>(d, TV_DESCRIPTORS) = rd(s, TV_DESCRIPTORS);
            *f::<[usize; 3]>(s, TV_DESCRIPTORS) = [0; 3];
            let mut p = old[0];
            while p != old[1] {
                if !(*p).is_null() {
                    vdelete(*p);
                }
                p = p.add(1);
            }
            if !old[0].is_null() {
                operator_delete(old[0].cast(), old[2] as usize - old[0] as usize);
            }
            v_move_assign(d.add(TV_DEPENDENCIES), s.add(TV_DEPENDENCIES));
        })
    }
}
