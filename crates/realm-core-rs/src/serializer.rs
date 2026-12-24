//! Port of `realm/util/serializer.cpp`: the text forms used by query
//! descriptions (`util::serializer::print_value<T>`, the
//! `SerialisationState` column/variable naming helpers) and
//! `Timestamp::to_string(std::array<char, 32>&)`.
//!
//! Nothing here reaches the file, but `Mixed::to_string` and the replication
//! log text are built from `print_value`, and the heap is shared with the
//! code that does (JOURNAL: oracle heap leak). So every `std::string` is
//! grown the way the inlined libstdc++ code grows it. Where the C++ inlines a
//! libstdc++ member (`reserve`, `append`, `insert`, `push_back`), the
//! out-of-line member of the same `basic_string<char>` instantiation is
//! called: both run `_M_create`'s capacity rule, so the allocation sizes and
//! their order match. Temporaries that the C++ only moves between are built
//! in place: a move never allocates or frees.

use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::{operator_new, CxxObj, StdStringObj};
use crate::table_ref::{const_table_ref_arrow, const_table_ref_bool, table_ref_arrow, TableRefRepr};
use crate::to_string::{
    destroy_ostringstream, destroy_stringstream, insert_char, insert_cstr, ostream_insert, ostream_insert_long,
    ostream_insert_ulong, ostringstream_ctor, ostringstream_str, release_ostringstream_buf,
    stringstream_ctor, stringstream_str, Ostream,
};
use crate::unicode::{std_string_dispose, std_string_from_bytes, std_string_init_resized};
use core::sync::atomic::{AtomicPtr, Ordering};

const _: () = assert!(L::SerialisationState_subquery_prefix_list == 0 && L::SerialisationState_group == 24);
const _: () = assert!(L::ConstTableRef_SIZE == 16 && L::Timestamp_SIZE == 16 && L::ObjectId_SIZE == 12);
const _: () = assert!(L::ObjLink_m_obj_key == 0 && L::ObjLink_m_table_key == 8);
const _: () = assert!(L::OptionalExpressionComparisonType_SIZE == 2);

const NPOS: usize = usize::MAX;
const NULL_COL_KEY: i64 = i64::MAX;
const STRINGSTREAM_WORDS: usize = L::StdStringstream_SIZE / 8;
const OSTRINGSTREAM_WORDS: usize = L::StdOstringstream_SIZE / 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct MemRef {
    addr: *mut u8,
    r#ref: usize,
}

/// `ClusterNode::State` (returned in memory).
#[repr(C)]
struct ClusterState {
    split_key: i64,
    mem: MemRef,
    index: usize,
}
const _: () = assert!(core::mem::size_of::<ClusterState>() == L::ClusterNodeState_SIZE);
const _: () = assert!(L::ClusterNodeState_mem == 8 && L::ClusterNodeState_index == 24);

extern "C-unwind" {
    #[link_name = "_ZNSolsEi"]
    fn ostream_insert_int(out: *mut Ostream, v: i32) -> *mut Ostream;
    #[link_name = "_ZN5realmlsERSoRKNS_5MixedE"]
    fn ostream_insert_mixed(out: *mut Ostream, m: *const Mixed) -> *mut Ostream;

    #[link_name = "_ZNK5realm10Geospatial9to_stringB5cxx11Ev"]
    fn geospatial_to_string(ret: *mut u8, geo: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm7LinkMap11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
    fn link_map_description(ret: *mut u8, link_map: *const u8, state: *mut u8) -> *mut u8;

    #[link_name = "_ZNK5realm5Group15key2ndx_checkedENS_8TableKeyE"]
    fn group_key2ndx_checked(g: *const u8, key: u32) -> usize;
    #[link_name = "_ZN5realm5Group12do_get_tableEm"]
    fn group_do_get_table(g: *mut u8, ndx: usize) -> *mut u8;
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    fn table_get_primary_key_column(t: *const u8) -> i64;
    #[link_name = "_ZNK5realm5Table8get_nameEv"]
    fn table_get_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table14get_class_nameEv"]
    fn table_get_class_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table20find_backlink_originENS_6ColKeyE"]
    fn table_find_backlink_origin(ret: *mut u8, t: *const u8, col_key: i64);
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    fn table_get_opposite_table(t: *const u8, col_key: i64) -> TableRefRepr;
    #[link_name = "_ZNK5realm5Table19get_opposite_columnENS_6ColKeyE"]
    fn table_get_opposite_column(t: *const u8, col_key: i64) -> i64;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ClusterTree7try_getENS_6ObjKeyE"]
    fn cluster_tree_try_get(tree: *const u8, key: i64) -> ClusterState;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    fn cluster_tree_get_table_ref(tree: *const u8) -> TableRefRepr;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_ctor(this: *mut u8, table: TableRefRepr, mem: MemRef, key: i64, index: usize);
    #[link_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
    pub(crate) fn obj_get_any(ret: *mut Mixed, obj: *const u8, col_key: i64);
}
extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    fn isalnum(c: i32) -> i32;
    fn atexit(f: extern "C" fn()) -> i32;
}

pub use crate::array_string_short::StringData;

#[inline]
unsafe fn fld<T>(p: *const u8, off: usize) -> *mut T {
    p.add(off) as *mut T
}

// --- std::string helpers -------------------------------------------------------

#[inline]
pub(crate) unsafe fn s_ptr(s: *const u8) -> *mut u8 {
    *fld::<*mut u8>(s, L::StdString_ptr)
}
#[inline]
pub(crate) unsafe fn s_len(s: *const u8) -> usize {
    *fld::<usize>(s, L::StdString_len)
}
#[inline]
pub(crate) unsafe fn s_bytes<'a>(s: *const u8) -> &'a [u8] {
    core::slice::from_raw_parts(s_ptr(s), s_len(s))
}
#[inline]
unsafe fn s_is_local(s: *const u8) -> bool {
    s_ptr(s) == s.add(L::StdString_local_buf) as *mut u8
}

/// `std::string s;` / `std::string s("")`: empty, local buffer.
pub(crate) unsafe fn s_init_empty(s: *mut u8) {
    std_string_from_bytes(s, b"");
}

/// `std::string(std::string&& src)` into the uninitialized `dst`; `src` is
/// left empty (local).
pub(crate) unsafe fn s_move_construct(dst: *mut u8, src: *mut u8) {
    let n = s_len(src);
    if s_is_local(src) {
        let local = dst.add(L::StdString_local_buf);
        core::ptr::copy_nonoverlapping(src.add(L::StdString_local_buf), local, n + 1);
        *fld::<*mut u8>(dst, L::StdString_ptr) = local;
    } else {
        *fld::<*mut u8>(dst, L::StdString_ptr) = s_ptr(src);
        *fld::<usize>(dst, L::StdString_heap_capacity) = *fld::<usize>(src, L::StdString_heap_capacity);
        *fld::<*mut u8>(src, L::StdString_ptr) = src.add(L::StdString_local_buf);
    }
    *fld::<usize>(dst, L::StdString_len) = n;
    *fld::<usize>(src, L::StdString_len) = 0;
    *src.add(L::StdString_local_buf) = 0;
}

/// libstdc++ `basic_string::operator=(basic_string&& src)`: a heap source
/// buffer is taken over and the destination's old heap buffer is handed to
/// `src` (freed when `src` is destroyed); a local source is copied. `src` is
/// cleared.
pub(crate) unsafe fn s_move_assign(dst: *mut u8, src: *mut u8) {
    let n = s_len(src);
    if s_is_local(src) {
        if n != 0 {
            core::ptr::copy_nonoverlapping(s_ptr(src), s_ptr(dst), n);
        }
        *fld::<usize>(dst, L::StdString_len) = n;
        *s_ptr(dst).add(n) = 0;
    } else {
        let old = if s_is_local(dst) {
            None
        } else {
            Some((s_ptr(dst), *fld::<usize>(dst, L::StdString_heap_capacity)))
        };
        *fld::<*mut u8>(dst, L::StdString_ptr) = s_ptr(src);
        *fld::<usize>(dst, L::StdString_len) = n;
        *fld::<usize>(dst, L::StdString_heap_capacity) = *fld::<usize>(src, L::StdString_heap_capacity);
        match old {
            Some((p, cap)) => {
                *fld::<*mut u8>(src, L::StdString_ptr) = p;
                *fld::<usize>(src, L::StdString_heap_capacity) = cap;
            }
            None => *fld::<*mut u8>(src, L::StdString_ptr) = src.add(L::StdString_local_buf),
        }
    }
    *fld::<usize>(src, L::StdString_len) = 0;
    *s_ptr(src) = 0;
}


// libstdc++ `basic_string<char>` growth, mirrored. The C++ inlines these
// members; calling libstdc++'s out-of-line copies is not an option because
// serializer.o itself emits weak copies of some of them and would be linked
// back in. `_M_create`: a request above the old capacity but below twice it
// gets twice it; the buffer is `operator new(cap + 1)`. `_M_mutate` builds the
// new buffer, copies, then frees the old one.

#[inline]
pub(crate) unsafe fn s_cap(s: *const u8) -> usize {
    if s_is_local(s) {
        L::StdString_local_capacity
    } else {
        *fld::<usize>(s, L::StdString_heap_capacity)
    }
}

unsafe fn s_create(req: usize, old_cap: usize) -> (*mut u8, usize) {
    let mut cap = req;
    if cap > old_cap && cap < 2 * old_cap {
        cap = 2 * old_cap;
    }
    (operator_new(cap + 1), cap)
}

unsafe fn s_set_heap(s: *mut u8, p: *mut u8, cap: usize) {
    std_string_dispose(s);
    *fld::<*mut u8>(s, L::StdString_ptr) = p;
    *fld::<usize>(s, L::StdString_heap_capacity) = cap;
}

/// `_M_mutate(pos, len1, src, len2)`
unsafe fn s_mutate(s: *mut u8, pos: usize, len1: usize, src: Option<&[u8]>, len2: usize) {
    let len = s_len(s);
    let how_much = len - pos - len1;
    let (r, cap) = s_create(len + len2 - len1, s_cap(s));
    let old = s_ptr(s);
    if pos != 0 {
        core::ptr::copy_nonoverlapping(old, r, pos);
    }
    if let Some(src) = src {
        if len2 != 0 {
            core::ptr::copy_nonoverlapping(src.as_ptr(), r.add(pos), len2);
        }
    }
    if how_much != 0 {
        core::ptr::copy_nonoverlapping(old.add(pos + len1), r.add(pos + len2), how_much);
    }
    s_set_heap(s, r, cap);
}

pub(crate) unsafe fn s_set_len(s: *mut u8, n: usize) {
    *fld::<usize>(s, L::StdString_len) = n;
    *s_ptr(s).add(n) = 0;
}

/// `reserve(n)`
pub(crate) unsafe fn string_reserve(s: *mut u8, n: usize) {
    let cap = s_cap(s);
    if n <= cap {
        return;
    }
    let (r, new_cap) = s_create(n, cap);
    core::ptr::copy_nonoverlapping(s_ptr(s), r, s_len(s) + 1);
    s_set_heap(s, r, new_cap);
}

/// `_M_append(p, n)`
pub(crate) unsafe fn s_append(s: *mut u8, bytes: &[u8]) {
    let len = s_len(s);
    let n = bytes.len();
    if len + n <= s_cap(s) {
        if n != 0 {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), s_ptr(s).add(len), n);
        }
    } else {
        s_mutate(s, len, 0, Some(bytes), n);
    }
    s_set_len(s, len + n);
}

/// `resize(n, c)`: growth through `append(n - size, c)` (`_M_replace_aux`,
/// which reallocates with `_M_mutate`), shrinking by `_M_set_length`.
pub(crate) unsafe fn string_resize(s: *mut u8, n: usize, c: u8) {
    let len = s_len(s);
    if len < n {
        let n2 = n - len;
        if n > s_cap(s) {
            s_mutate(s, len, 0, None, n2);
        }
        core::ptr::write_bytes(s_ptr(s).add(len), c, n2);
        s_set_len(s, n);
    } else if n < len {
        s_set_len(s, n);
    }
}

/// `push_back(c)`
pub(crate) unsafe fn string_push_back(s: *mut u8, c: u8) {
    let len = s_len(s);
    if len + 1 > s_cap(s) {
        s_mutate(s, len, 0, None, 1);
    }
    *s_ptr(s).add(len) = c;
    s_set_len(s, len + 1);
}

/// `insert(0, src)` (`_M_replace(0, 0, src, n)`); `src` does not alias `s`.
pub(crate) unsafe fn s_prepend(s: *mut u8, src: &[u8]) {
    let len = s_len(s);
    let n = src.len();
    if len + n <= s_cap(s) {
        let p = s_ptr(s);
        core::ptr::copy(p, p.add(n), len);
        core::ptr::copy_nonoverlapping(src.as_ptr(), p, n);
    } else {
        s_mutate(s, 0, 0, Some(src), n);
    }
    s_set_len(s, len + n);
}

/// `assign(src, n)` / `operator=(string_view)` (`_M_replace(0, size(), src,
/// n)`); `src` does not alias `s`. In place when it fits, else `_M_mutate`.
pub(crate) unsafe fn s_assign(s: *mut u8, src: &[u8]) {
    let len = s_len(s);
    let n = src.len();
    if n <= s_cap(s) {
        if n != 0 {
            core::ptr::copy(src.as_ptr(), s_ptr(s), n);
        }
    } else {
        s_mutate(s, 0, len, Some(src), n);
    }
    s_set_len(s, n);
}

/// Copy assignment `s = other` (`_M_assign`): a larger source gets a new
/// buffer from `_M_create(n, capacity())` before the old one is freed.
pub(crate) unsafe fn s_copy_assign(s: *mut u8, src: &[u8]) {
    let n = src.len();
    let cap = s_cap(s);
    if n > cap {
        let (r, new_cap) = s_create(n, cap);
        s_set_heap(s, r, new_cap);
    }
    if n != 0 {
        core::ptr::copy_nonoverlapping(src.as_ptr(), s_ptr(s), n);
    }
    s_set_len(s, n);
}

/// A guard holding a constructed `std::string`.
fn string_guard() -> StdStringObj {
    StdStringObj::new()
}
unsafe fn armed(g: &mut StdStringObj) -> *mut u8 {
    g.constructed(std_string_dispose);
    g.ptr()
}

// --- Timestamp::to_string ------------------------------------------------------

/// `julian_to_date` (Fliegel & Van Flandern), in its `uint64_t` arithmetic.
fn julian_to_date(jd: i32) -> (i32, i32, i32) {
    let mut l = (jd.wrapping_add(68569)) as i64 as u64;
    let n = l.wrapping_mul(4) / 146097;
    l = l.wrapping_sub(n.wrapping_mul(146097).wrapping_add(3) / 4);
    let i = l.wrapping_add(1).wrapping_mul(4000) / 1461001;
    l = l.wrapping_sub(i.wrapping_mul(1461) / 4).wrapping_add(31);
    let j = l.wrapping_mul(80) / 2447;
    let d = l.wrapping_sub(j.wrapping_mul(2447) / 80) as i32;
    l = j / 11;
    let m = j.wrapping_add(2).wrapping_sub(l.wrapping_mul(12)) as i32;
    let y = n.wrapping_sub(49).wrapping_mul(100).wrapping_add(i).wrapping_add(l) as i32;
    (y, m, d)
}

/// `out_dec`: `width` decimal digits of `val` (the low ones), with the
/// `(val * 6554) >> 16` division by ten.
unsafe fn out_dec(p: &mut *mut u8, mut val: u32, width: usize) {
    let mut w = width;
    while w > 0 {
        w -= 1;
        let div10 = val.wrapping_mul(6554) >> 16;
        *(*p).add(w) = (val.wrapping_sub(div10.wrapping_mul(10)) as u8).wrapping_add(b'0');
        val = div10;
    }
    *p = (*p).add(width);
}

/// `const char* Timestamp::to_string(std::array<char, 32>& buffer) const`
#[export_name = "_ZNK5realm9Timestamp9to_stringERSt5arrayIcLm32EE"]
pub unsafe extern "C" fn timestamp_to_string(this: *const u8, buffer: *mut [u8; 32]) -> *const u8 {
    if *this.add(L::Timestamp_m_is_null) != 0 {
        return c"null".as_ptr().cast();
    }
    const DAY: i64 = 24 * 60 * 60;
    const EPOCH_JULIAN_DAYS: i64 = 2440588;
    let mut seconds = *fld::<i64>(this, L::Timestamp_m_seconds);
    let mut nano = *fld::<i32>(this, L::Timestamp_m_nanoseconds);
    if nano < 0 {
        nano = nano.wrapping_add(1_000_000_000);
        seconds = seconds.wrapping_sub(1);
    }
    let days = seconds / DAY;
    let mut julian_days = days.wrapping_add(EPOCH_JULIAN_DAYS) as i32;
    let mut seconds_in_day = seconds.wrapping_sub(days.wrapping_mul(DAY)) as i32;
    if seconds_in_day < 0 {
        seconds_in_day += DAY as i32;
        julian_days = julian_days.wrapping_sub(1);
    }
    let hours = seconds_in_day / 3600;
    let remaining = seconds_in_day - hours * 3600;
    let minutes = remaining / 60;
    let secs = remaining - minutes * 60;
    let (mut year, month, day) = julian_to_date(julian_days);

    let base = (*buffer).as_mut_ptr();
    let mut p = base;
    if year < 0 {
        *p = b'-';
        p = p.add(1);
        year = year.wrapping_neg();
    }
    out_dec(&mut p, year as u32, 4);
    *p = b'-';
    p = p.add(1);
    out_dec(&mut p, month as u32, 2);
    *p = b'-';
    p = p.add(1);
    out_dec(&mut p, day as u32, 2);
    *p = b' ';
    p = p.add(1);
    out_dec(&mut p, hours as u32, 2);
    *p = b':';
    p = p.add(1);
    out_dec(&mut p, minutes as u32, 2);
    *p = b':';
    p = p.add(1);
    out_dec(&mut p, secs as u32, 2);
    *p = 0;
    if nano != 0 {
        // snprintf(p, 32 - (p - buffer), ".%09d", nano)
        let mut text = [0u8; 16];
        let mut n = 0usize;
        text[n] = b'.';
        n += 1;
        let neg = nano < 0;
        let mut v = (nano as i64).unsigned_abs();
        let mut digits = [0u8; 10];
        let mut nd = 0usize;
        loop {
            digits[nd] = b'0' + (v % 10) as u8;
            nd += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        let width = if neg { 8 } else { 9 };
        if neg {
            text[n] = b'-';
            n += 1;
        }
        for _ in nd..width {
            text[n] = b'0';
            n += 1;
        }
        while nd > 0 {
            nd -= 1;
            text[n] = digits[nd];
            n += 1;
        }
        let room = 32 - (p.offset_from(base) as usize);
        let k = n.min(room - 1);
        core::ptr::copy_nonoverlapping(text.as_ptr(), p, k);
        *p.add(k) = 0;
    }
    base
}

// --- print_value ---------------------------------------------------------------

/// `print_value<BinaryData>`
#[export_name = "_ZN5realm4util10serializer11print_valueINS_10BinaryDataEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_binary(ret: *mut u8, data: *const u8, size: usize) -> *mut u8 {
    if data.is_null() {
        std_string_from_bytes(ret, b"NULL");
        return ret;
    }
    let mut g = string_guard();
    print_value_string(g.ptr(), data, size);
    let tmp = armed(&mut g);
    let values = [p_std_string(tmp)];
    crate::to_string::format(ret, c"binary(%1)".as_ptr().cast(), values.as_ptr().cast(), values.len());
    g.destroy();
    ret
}

/// `print_value<bool>`
#[export_name = "_ZN5realm4util10serializer11print_valueIbEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C" fn print_value_bool(ret: *mut u8, b: i32) -> *mut u8 {
    std_string_from_bytes(ret, if b as u8 != 0 { b"true" } else { b"false" });
    ret
}

/// `print_with_nan_check<T>`: `"nan"` / `"-nan"`, else a `std::stringstream`
/// with `setprecision(max_digits10)` (9 for float, 17 for double).
unsafe fn print_with_nan_check(ret: *mut u8, val: f64, precision: isize) -> *mut u8 {
    if val.is_nan() {
        std_string_from_bytes(ret, if val.is_sign_negative() { b"-nan" } else { b"nan" });
        return ret;
    }
    let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
    stringstream_ctor(ss.ptr());
    ss.constructed(destroy_stringstream);
    let o = ss.ptr().add(L::StdStringstream_ostream);
    *fld::<isize>(ss.ptr().add(L::StdStringstream_ios), L::IosBase_M_precision) = precision;
    crate::to_string::ostream_insert_double(o, val);
    stringstream_str(ret, ss.ptr());
    ss.destroy();
    ret
}

/// `print_value<float>`
#[export_name = "_ZN5realm4util10serializer11print_valueIfEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_float(ret: *mut u8, val: f32) -> *mut u8 {
    // isnan/signbit of the float are those of its double promotion.
    print_with_nan_check(ret, val as f64, 9)
}

/// `print_value<double>`
#[export_name = "_ZN5realm4util10serializer11print_valueIdEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_double(ret: *mut u8, val: f64) -> *mut u8 {
    print_with_nan_check(ret, val, 17)
}

/// `print_value<realm::null>`
#[export_name = "_ZN5realm4util10serializer11print_valueINS_4nullEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C" fn print_value_null(ret: *mut u8) -> *mut u8 {
    std_string_from_bytes(ret, b"NULL");
    ret
}

/// The function-local `static const std::string whitelist` of
/// `contains_invalids`: constructed (`operator new(31)`) on the first call and
/// destroyed at exit, as the guarded C++ static is.
static WHITELIST: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static WHITELIST_INIT: std::sync::Once = std::sync::Once::new();
const WHITELIST_TEXT: &[u8] = b" {|}~:;<=>?@!#$%&()*+,-./[]^_`";

extern "C" fn whitelist_dtor() {
    let p = WHITELIST.swap(core::ptr::null_mut(), Ordering::AcqRel);
    if !p.is_null() {
        unsafe { operator_delete(p, WHITELIST_TEXT.len() + 1) };
    }
}

unsafe fn whitelist() -> &'static [u8] {
    WHITELIST_INIT.call_once(|| {
        let p = operator_new(WHITELIST_TEXT.len() + 1);
        core::ptr::copy_nonoverlapping(WHITELIST_TEXT.as_ptr(), p, WHITELIST_TEXT.len());
        *p.add(WHITELIST_TEXT.len()) = 0;
        WHITELIST.store(p, Ordering::Release);
        atexit(whitelist_dtor);
    });
    WHITELIST_TEXT
}

/// `static bool contains_invalids(StringData)`
unsafe fn contains_invalids(data: &[u8]) -> bool {
    let whitelist = whitelist();
    let mut i = 0usize;
    let end = data.len();
    while i < end {
        let c = data[i];
        let len = crate::unicode::sequence_length(c as i8 as i32);
        if len == 1 {
            if isalnum(c as i32) == 0 && !whitelist.contains(&c) {
                return true;
            }
        } else {
            for _ in 1..len {
                i += 1;
                if i == end || data[i] & 0x80 == 0 {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// `print_value<StringData>`: `"text"`, or `B64"..."` when the text holds
/// anything outside alphanumerics, the whitelist and well-formed UTF-8.
#[export_name = "_ZN5realm4util10serializer11print_valueINS_10StringDataEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_string(ret: *mut u8, data: *const u8, size: usize) -> *mut u8 {
    if data.is_null() {
        std_string_from_bytes(ret, b"NULL");
        return ret;
    }
    let bytes = core::slice::from_raw_parts(data, size);
    s_init_empty(ret);
    let mut out_guard = string_guard();
    // `out` is the return slot: on unwinding it is destroyed like the C++ local.
    out_guard.constructed(std_string_dispose);
    let _ = out_guard.ptr();
    if contains_invalids(bytes) {
        let mut eg = string_guard();
        let encoded_size = 4 * ((size + 2) / 3);
        std_string_init_resized(eg.ptr(), encoded_size);
        let e = armed(&mut eg);
        crate::base64::base64_encode(data, size, s_ptr(e), encoded_size);
        // out = "B64\"" + encode_buffer + "\"";
        let mut tg = string_guard();
        s_init_empty(tg.ptr());
        let t = armed(&mut tg);
        string_reserve(t, 4 + encoded_size);
        s_append(t, b"B64\"");
        s_append(t, s_bytes(e));
        s_append(t, b"\"");
        s_move_assign(ret, t);
        tg.destroy();
        eg.destroy();
    } else {
        string_reserve(ret, size + 2);
        string_push_back(ret, b'"');
        for &c in bytes {
            string_push_back(ret, c);
        }
        string_push_back(ret, b'"');
    }
    // Disarm: the string now belongs to the caller.
    core::mem::forget(out_guard);
    ret
}

/// `print_value<Timestamp>`: `"NULL"` or `T<seconds>:<nanoseconds>`.
#[export_name = "_ZN5realm4util10serializer11print_valueINS_9TimestampEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_timestamp(ret: *mut u8, w0: u64, w1: u64) -> *mut u8 {
    if (w1 >> 32) as u8 != 0 {
        std_string_from_bytes(ret, b"NULL");
        return ret;
    }
    let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
    stringstream_ctor(ss.ptr());
    ss.constructed(destroy_stringstream);
    let o = ss.ptr().add(L::StdStringstream_ostream);
    insert_cstr(o, c"T");
    ostream_insert_long(o, w0 as i64);
    insert_cstr(o, c":");
    ostream_insert_int(o, w1 as u32 as i32);
    stringstream_str(ret, ss.ptr());
    ss.destroy();
    ret
}

/// `prefix + s + suffix` on an rvalue `s` (in `ret`):
/// `s.insert(0, prefix)` then `append(suffix)`.
unsafe fn wrap_in_place(ret: *mut u8, prefix: &[u8], suffix: &[u8]) {
    s_prepend(ret, prefix);
    s_append(ret, suffix);
}

/// `print_value<ObjectId>`: `"oid(" + oid.to_string() + ")"`.
#[export_name = "_ZN5realm4util10serializer11print_valueINS_8ObjectIdEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_object_id(ret: *mut u8, w0: u64, w1: u64) -> *mut u8 {
    let mut raw = [0u8; 16];
    raw[..8].copy_from_slice(&w0.to_le_bytes());
    raw[8..].copy_from_slice(&w1.to_le_bytes());
    crate::object_id::to_string(ret, raw.as_ptr().cast());
    let mut g = string_guard();
    s_move_construct(g.ptr(), ret);
    let s = armed(&mut g);
    wrap_in_place(s, b"oid(", b")");
    s_move_construct(ret, s);
    g.destroy();
    ret
}

/// `print_value<ObjKey>`: `"NULL"` or `O<value>`, through a `std::stringstream`.
#[export_name = "_ZN5realm4util10serializer11print_valueINS_6ObjKeyEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_obj_key(ret: *mut u8, key: i64) -> *mut u8 {
    let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
    stringstream_ctor(ss.ptr());
    ss.constructed(destroy_stringstream);
    let o = ss.ptr().add(L::StdStringstream_ostream);
    if key == -1 {
        insert_cstr(o, c"NULL");
    } else {
        insert_cstr(o, c"O");
        ostream_insert_long(o, key);
    }
    stringstream_str(ret, ss.ptr());
    ss.destroy();
    ret
}

/// `print_value(ObjLink, Group*)`: `"NULL"`; `obj("<table>",<pk>)` when the
/// target table has a primary key and the object exists; else `L<table>:<key>`.
#[export_name = "_ZN5realm4util10serializer11print_valueB5cxx11ENS_7ObjLinkEPNS_5GroupE"]
pub unsafe extern "C-unwind" fn print_value_obj_link(ret: *mut u8, obj_key: i64, table_key: u64, g: *mut u8) -> *mut u8 {
    let table_key = table_key as u32;
    if !(table_key != L::TableKey_null_value && obj_key != L::ObjKey_null_value) {
        std_string_from_bytes(ret, b"NULL");
        return ret;
    }
    let target = if g.is_null() {
        crate::table_ref::const_table_ref_unsafe_create(core::ptr::null())
    } else {
        // Group::get_table(TableKey): check_attached(), then the table.
        if *g.add(L::Group_m_attached) == 0 {
            throw_stale_accessor();
        }
        let ndx = group_key2ndx_checked(g, table_key);
        let t = group_do_get_table(g, ndx);
        crate::table_ref::table_ref_unsafe_create(t)
    };
    let pk_col = if const_table_ref_bool(&target) {
        table_get_primary_key_column(table_ref_arrow(&target))
    } else {
        NULL_COL_KEY
    };
    if pk_col != NULL_COL_KEY {
        // Table::try_get_object(key) = ClusterTree::try_get_obj(key)
        let t = table_ref_arrow(&target);
        let clusters = t.add(L::Table_m_clusters);
        let state = cluster_tree_try_get(clusters, obj_key);
        let index = state.index;
        if index != NPOS {
            let mem = state.mem;
            let tr = cluster_tree_get_table_ref(clusters);
            let mut obj = [0u64; L::Obj_SIZE / 8];
            obj_ctor(obj.as_mut_ptr().cast(), tr, mem, obj_key, index);
            let mut pk_val = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
            obj_get_any(&mut pk_val, obj.as_ptr().cast(), pk_col);

            let mut os = CxxObj::<OSTRINGSTREAM_WORDS>::new();
            ostringstream_ctor(os.ptr());
            os.constructed(destroy_ostringstream);
            let o = os.ptr().add(L::StdOstringstream_ostream);
            insert_cstr(o, c"obj(");
            let name = table_get_name(table_ref_arrow(&target));
            let mut ng = string_guard();
            print_value_string(ng.ptr(), name.data, name.size);
            let n = armed(&mut ng);
            ostream_insert(o, s_ptr(n), s_len(n) as isize);
            insert_cstr(o, c",");
            ostream_insert_mixed(o, &pk_val);
            insert_char(o, b')');
            ng.destroy();
            ostringstream_str(ret, os.ptr());
            release_ostringstream_buf(os.ptr());
            os.destroy();
            return ret;
        }
    }
    let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
    stringstream_ctor(ss.ptr());
    ss.constructed(destroy_stringstream);
    let o = ss.ptr().add(L::StdStringstream_ostream);
    insert_cstr(o, c"L");
    ostream_insert_ulong(o, table_key as u64);
    insert_cstr(o, c":");
    ostream_insert_long(o, obj_key);
    stringstream_str(ret, ss.ptr());
    ss.destroy();
    ret
}

/// `throw StaleAccessor("Stale transaction")`
#[cold]
pub(crate) unsafe fn throw_stale_accessor() -> ! {
    use crate::exceptions::StaleAccessor;
    let pe = crate::cxx::PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    let msg = b"Stale transaction";
    crate::exceptions::logic_error_c1(e, crate::error_codes::code::StaleAccessor, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = (StaleAccessor::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(StaleAccessor::TI.as_ptr().cast(), stale_accessor_d1)
}
unsafe extern "C" fn stale_accessor_d1(this: *mut u8) {
    crate::exceptions::StaleAccessor::d1(this)
}

/// `print_value<UUID>`: `"uuid(" + uuid.to_string() + ")"`.
#[export_name = "_ZN5realm4util10serializer11print_valueINS_4UUIDEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_uuid(ret: *mut u8, w0: u64, w1: u64) -> *mut u8 {
    let raw = [w0, w1];
    crate::uuid::to_string(ret, raw.as_ptr().cast());
    let mut g = string_guard();
    s_move_construct(g.ptr(), ret);
    let s = armed(&mut g);
    wrap_in_place(s, b"uuid(", b")");
    s_move_construct(ret, s);
    g.destroy();
    ret
}

/// `print_value<TypeOfValue>`: `'"' + type.to_string() + '"'`.
#[export_name = "_ZN5realm4util10serializer11print_valueINS_11TypeOfValueEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_type_of_value(ret: *mut u8, attributes: i64) -> *mut u8 {
    crate::query_value::to_string(ret, (&attributes as *const i64).cast());
    let mut g = string_guard();
    s_move_construct(g.ptr(), ret);
    let s = armed(&mut g);
    // _M_replace_aux(0, 0, 1, '"'), then append(1, '"')
    s_prepend(s, b"\"");
    string_push_back(s, b'"');
    s_move_construct(ret, s);
    g.destroy();
    ret
}

/// `print_value<const Geospatial&>`: `geo.to_string()`.
#[export_name = "_ZN5realm4util10serializer11print_valueIRKNS_10GeospatialEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_geospatial(ret: *mut u8, geo: *const u8) -> *mut u8 {
    geospatial_to_string(ret, geo)
}

// --- SerialisationState ---------------------------------------------------------

/// The `std::vector<std::string> subquery_prefix_list` as (begin, end).
unsafe fn prefix_list(this: *const u8) -> (*const u8, *const u8) {
    let v = this.add(L::SerialisationState_subquery_prefix_list);
    (*fld::<*const u8>(v, L::StdVector_start), *fld::<*const u8>(v, L::StdVector_finish))
}

/// `Table::get_column_key(StringData name)` (inline): the spec's name index,
/// then `spec_ndx2colkey`.
unsafe fn table_get_column_key(t: *const u8, name: &[u8]) -> i64 {
    let sd = crate::array_string_short::StringData { data: name.as_ptr(), size: name.len() };
    let spec_ndx = crate::array_string_short::find_first(t.add(L::Table_m_spec + L::Spec_m_names), sd, 0, NPOS);
    if spec_ndx == NPOS {
        return NULL_COL_KEY;
    }
    let s2l = *fld::<*const u32>(t, L::Table_m_spec_ndx2leaf_ndx + L::StdVector_start);
    let l2c = *fld::<*const i64>(t, L::Table_m_leaf_ndx2colkey + L::StdVector_start);
    *l2c.add(*s2l.add(spec_ndx) as usize)
}

/// `Table::get_column_name(ColKey)` (inline).
unsafe fn table_get_column_name(t: *const u8, col_key: i64) -> StringData {
    let leaf_ndx = (col_key as u64 & 0xFFFF) as usize;
    let map = *fld::<*const usize>(t, L::Table_m_leaf_ndx2spec_ndx + L::StdVector_start);
    crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), *map.add(leaf_ndx))
}

/// `std::string SerialisationState::get_variable_name(ConstTableRef)`: the
/// first of `$x, $y, $z, $a, ..., $w, $xx, ...` that is neither a prefix in
/// use nor a column name.
#[export_name = "_ZN5realm4util10serializer18SerialisationState17get_variable_nameB5cxx11ENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn get_variable_name(ret: *mut u8, this: *mut u8, table: TableRefRepr) -> *mut u8 {
    let mut pg = string_guard();
    std_string_from_bytes(pg.ptr(), b"$");
    let guess_prefix = armed(&mut pg);
    const START: u8 = b'x';
    let mut add_char = START;
    loop {
        // std::string guess = guess_prefix + add_char;
        let mut gg = string_guard();
        std_string_from_bytes(gg.ptr(), s_bytes(guess_prefix));
        let guess = armed(&mut gg);
        string_push_back(guess, add_char);
        let (mut it, end) = prefix_list(this);
        let mut found_duplicate = false;
        while it != end {
            if s_bytes(it) == s_bytes(guess) {
                found_duplicate = true;
                break;
            }
            it = it.add(L::StdString_SIZE);
        }
        let taken = found_duplicate || {
            let t = const_table_ref_arrow(&table);
            table_get_column_key(t, s_bytes(guess)) != NULL_COL_KEY
        };
        if taken {
            // next_guess()
            add_char = ((add_char as i32 + 1 - b'a' as i32) % (b'z' as i32 - b'a' as i32 + 1) + b'a' as i32) as u8;
            if add_char == START {
                string_push_back(guess_prefix, add_char);
            }
            gg.destroy();
            continue;
        }
        s_move_construct(ret, guess);
        gg.destroy();
        pg.destroy();
        return ret;
    }
}

/// GCC evaluates `substr(pos)` (the right operand of the outer `+`) before
/// `substr(0, pos) + "\\"`; the allocation log shows it (`+tail +head +grow`).
const TAIL_FIRST: bool = true;

/// `std::string SerialisationState::get_column_name(ConstTableRef, ColKey)`:
/// a backlink column is `@links.<origin class>.<origin column>`; otherwise the
/// column name with a backslash before every whitespace character (tab, CR
/// and LF also become `t`, `r`, `n`).
#[export_name = "_ZN5realm4util10serializer18SerialisationState15get_column_nameB5cxx11ENS_13ConstTableRefENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_column_name(ret: *mut u8, this: *mut u8, table: TableRefRepr, col_key: i64) -> *mut u8 {
    let col_type = ((col_key as u64 >> 16) & 0x3F) as u32;
    if col_type == L::ColType_BackLink {
        let mut origin = [0u64; L::BacklinkOrigin_SIZE / 8];
        let o = origin.as_mut_ptr().cast::<u8>();
        table_find_backlink_origin(o, const_table_ref_arrow(&table), col_key);
        let first = *(o as *const TableRefRepr);
        let second = *fld::<i64>(o, L::BacklinkOrigin_second);
        let source_table_name = table_get_class_name(const_table_ref_arrow(&first));
        let mut sg = string_guard();
        get_column_name(sg.ptr(), this, first, second);
        let source_col_name = armed(&mut sg);
        let values = [p_sd(source_table_name), p_std_string(source_col_name)];
        crate::to_string::format(ret, c"@links.%1.%2".as_ptr().cast(), values.as_ptr().cast(), values.len());
        sg.destroy();
        return ret;
    }
    if col_key == NULL_COL_KEY {
        s_init_empty(ret);
        return ret;
    }
    let name = table_get_column_name(const_table_ref_arrow(&table), col_key);
    let mut cg = string_guard();
    std_string_from_bytes(cg.ptr(), core::slice::from_raw_parts(name.data, name.size));
    let col_name = armed(&mut cg);
    let mut pos = find_ws(s_bytes(col_name), 0);
    while pos != NPOS {
        let p = s_ptr(col_name).add(pos);
        match *p {
            b'\t' => *p = b't',
            b'\r' => *p = b'r',
            b'\n' => *p = b'n',
            _ => {}
        }
        // col_name = col_name.substr(0, pos) + "\\" + col_name.substr(pos);
        let mut ag = string_guard(); // substr(0, pos), then + "\\"
        let mut bg = string_guard(); // substr(pos)
        let whole = s_bytes(col_name);
        if TAIL_FIRST {
            std_string_from_bytes(bg.ptr(), &whole[pos..]);
            bg.constructed(std_string_dispose);
            std_string_from_bytes(ag.ptr(), &whole[..pos]);
            ag.constructed(std_string_dispose);
            s_append(ag.ptr(), b"\\");
        } else {
            std_string_from_bytes(ag.ptr(), &whole[..pos]);
            ag.constructed(std_string_dispose);
            s_append(ag.ptr(), b"\\");
            std_string_from_bytes(bg.ptr(), &whole[pos..]);
            bg.constructed(std_string_dispose);
        }
        let a = ag.ptr();
        let b = bg.ptr();
        // operator+(string&&, string&&): insert into the rhs when only it has room.
        let size = s_len(a) + s_len(b);
        let mut rg = string_guard();
        if size > s_cap(a) && size <= s_cap(b) {
            s_prepend(b, s_bytes(a));
            s_move_construct(rg.ptr(), b);
        } else {
            s_append(a, s_bytes(b));
            s_move_construct(rg.ptr(), a);
        }
        let r = armed(&mut rg);
        s_move_assign(col_name, r);
        // Temporaries die in reverse order of construction.
        rg.destroy();
        if TAIL_FIRST {
            ag.destroy();
            bg.destroy();
        } else {
            bg.destroy();
            ag.destroy();
        }
        pos = find_ws(s_bytes(col_name), pos + 2);
    }
    s_move_construct(ret, col_name);
    cg.destroy();
    ret
}

/// `find_first_of(" \t\r\n", from)`
fn find_ws(s: &[u8], from: usize) -> usize {
    if from >= s.len() {
        return NPOS;
    }
    s[from..].iter().position(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n')).map_or(NPOS, |i| i + from)
}

/// `std::string SerialisationState::describe_column(ConstTableRef, ColKey)`
#[export_name = "_ZN5realm4util10serializer18SerialisationState15describe_columnB5cxx11ENS_13ConstTableRefENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn describe_column(ret: *mut u8, this: *mut u8, table: TableRefRepr, col_key: i64) -> *mut u8 {
    if const_table_ref_bool(&table) && col_key != NULL_COL_KEY {
        let mut dg = string_guard();
        s_init_empty(dg.ptr());
        let desc = armed(&mut dg);
        let (begin, end) = prefix_list(this);
        if begin != end {
            // desc += subquery_prefix_list.back() + value_separator;
            // GCC 13 `__str_concat`: reserve(lhs + rhs), append both.
            let back = s_bytes(end.sub(L::StdString_SIZE));
            let mut tg = string_guard();
            s_init_empty(tg.ptr());
            let t = armed(&mut tg);
            string_reserve(t, back.len() + 1);
            s_append(t, back);
            s_append(t, b".");
            s_append(desc, s_bytes(t));
            tg.destroy();
        }
        let mut cg = string_guard();
        get_column_name(cg.ptr(), this, table, col_key);
        let c = armed(&mut cg);
        s_append(desc, s_bytes(c));
        cg.destroy();
        s_move_construct(ret, desc);
        dg.destroy();
        return ret;
    }
    s_init_empty(ret);
    ret
}

/// `std::string SerialisationState::get_backlink_column_name(ConstTableRef, ColKey)`
#[export_name = "_ZN5realm4util10serializer18SerialisationState24get_backlink_column_nameB5cxx11ENS_13ConstTableRefENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_backlink_column_name(ret: *mut u8, this: *mut u8, from: TableRefRepr, col_key: i64) -> *mut u8 {
    let target_table = table_get_opposite_table(const_table_ref_arrow(&from), col_key);
    let backlink_col = table_get_opposite_column(const_table_ref_arrow(&from), col_key);
    get_column_name(ret, this, target_table, backlink_col)
}

/// `std::string SerialisationState::describe_columns(const LinkMap&, ColKey)`
#[export_name = "_ZN5realm4util10serializer18SerialisationState16describe_columnsB5cxx11ERKNS_7LinkMapENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn describe_columns(ret: *mut u8, this: *mut u8, link_map: *const u8, target_col_key: i64) -> *mut u8 {
    let mut dg = string_guard();
    s_init_empty(dg.ptr());
    let desc = armed(&mut dg);
    let (begin, end) = prefix_list(this);
    if begin != end {
        s_append(desc, s_bytes(end.sub(L::StdString_SIZE)));
    }
    let keys = link_map.add(L::LinkMap_m_link_column_keys);
    if *fld::<*const u8>(keys, L::StdVector_start) != *fld::<*const u8>(keys, L::StdVector_finish) {
        if s_len(desc) != 0 {
            s_append(desc, b".");
        }
        let mut lg = string_guard();
        link_map_description(lg.ptr(), link_map, this);
        let l = armed(&mut lg);
        s_append(desc, s_bytes(l));
        lg.destroy();
    }
    let tables = link_map.add(L::LinkMap_m_tables);
    let last = (*fld::<*const u8>(tables, L::StdVector_finish)).sub(L::ConstTableRef_SIZE);
    let target = *(last as *const TableRefRepr);
    if const_table_ref_bool(&target) && target_col_key != NULL_COL_KEY {
        if s_len(desc) != 0 {
            s_append(desc, b".");
        }
        let mut cg = string_guard();
        get_column_name(cg.ptr(), this, target, target_col_key);
        let c = armed(&mut cg);
        s_append(desc, s_bytes(c));
        cg.destroy();
    }
    s_move_construct(ret, desc);
    dg.destroy();
    ret
}

/// `std::string SerialisationState::describe_expression_type(std::optional<ExpressionComparisonType>)`
#[export_name = "_ZN5realm4util10serializer18SerialisationState24describe_expression_typeB5cxx11ESt8optionalINS_24ExpressionComparisonTypeEE"]
pub unsafe extern "C" fn describe_expression_type(ret: *mut u8, _this: *mut u8, opt: u32) -> *mut u8 {
    let engaged = (opt >> 8) as u8 != 0;
    let text: &[u8] = if engaged {
        match opt as u8 {
            L::ExpressionComparisonType_Any => b"ANY ",
            L::ExpressionComparisonType_All => b"ALL ",
            L::ExpressionComparisonType_None => b"NONE ",
            _ => b"",
        }
    } else {
        b""
    };
    std_string_from_bytes(ret, text);
    ret
}

// --- Printable -------------------------------------------------------------------

#[repr(C)]
struct Printable {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
}
const _: () = assert!(core::mem::size_of::<Printable>() == L::Printable_SIZE);
const _: () = assert!(L::Printable_m_string_len == 8 && L::StringView_len_then_ptr);

/// `Printable(const std::string&)` (inline): a string view of it.
unsafe fn p_std_string(s: *const u8) -> Printable {
    Printable { kind: L::Printable_Type_String, _pad: 0, a: s_len(s) as u64, b: s_ptr(s) as u64 }
}
/// `Printable(StringData)` (out of line).
unsafe fn p_sd(s: StringData) -> Printable {
    let mut p = Printable { kind: 0, _pad: 0, a: 0, b: 0 };
    crate::to_string::printable_ctor_c1((&mut p as *mut Printable).cast(), s.data, s.size);
    p
}
