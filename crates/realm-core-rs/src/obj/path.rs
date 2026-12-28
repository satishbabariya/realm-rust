//! Object paths: `traverse_path` (`BacklinkTraverser`), `get_path`,
//! `get_id`, `add_index`, `to_string`, and the `PathElement` / `Path`
//! (`std::vector<PathElement>`) operations they need.

#![allow(unsafe_op_in_unsafe_fn)]
#![allow(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use super::backlinks::{get_all_backlinks, Translator};
use super::collections::Guard;
use super::*;
use crate::cxx::CxxObj;
use crate::dictionary::Dictionary;
use crate::lst::lnk_lst::LnkLst;
use crate::lst::{KeyE, Lst};
use crate::serializer::{s_bytes, s_move_construct};
use crate::to_string::{
    destroy_ostringstream, insert_char, insert_cstr, ostream_insert_long, ostringstream_ctor,
    ostringstream_str, release_ostringstream_buf, OSTRINGSTREAM_WORDS,
};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use crate::collection_parent::ostream_path;
use crate::mixed::ostream_mixed;
use crate::path_element::{FullPath, Path, PathElement};
use crate::to_json::obj_to_json;

const PE_SIZE: usize = L::PathElement_SIZE;
const PE_TYPE: usize = L::PathElement_m_type;
const PE_COLUMN: i32 = 0;
const PE_KEY: i32 = L::PathElement_Type_key;
const PE_INDEX: i32 = 2;
const PE_ALL: i32 = 3;
const _: () = assert!(PE_SIZE == 40 && PE_TYPE == 32 && PE_KEY == 1);
const FP_TOP_TABLE: usize = 0;
const FP_TOP_OBJKEY: usize = L::FullPath_top_objkey;
const FP_PATH: usize = L::FullPath_path_from_top;
const _: () = assert!(L::FullPath_SIZE == 40);

// ABI-identical redeclarations of symbols other modules declare with other
// pointee types.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
}

// ---------------------------------------------------------------------------
// PathElement / Path
// ---------------------------------------------------------------------------

/// A `PathElement` on the stack (default: `int_val = -1`, type `all`).
pub(crate) struct PathElementBuf([u64; PE_SIZE / 8]);
impl PathElementBuf {
    pub(crate) fn new() -> Self {
        let mut b = PathElementBuf([0; PE_SIZE / 8]);
        b.0[0] = u64::MAX;
        unsafe { *fld::<i32>(b.ptr(), PE_TYPE) = PE_ALL };
        b
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    /// `path_elem = ndx;` (`operator=(PathElement(size_t))`)
    pub(crate) unsafe fn set_index(&mut self, ndx: usize) {
        let p = self.ptr();
        if *fld::<i32>(p, PE_TYPE) == PE_KEY {
            std_string_dispose(p);
        }
        *fld::<u64>(p, 0) = ndx as u64;
        *fld::<i32>(p, PE_TYPE) = PE_INDEX;
    }
    /// `path_elem = dict->get_key(ndx).get_string();` in the `get_ref` lambda
    /// of `get_collection_by_stable_path`, then `return {ref, path_elem};`:
    /// the temporary `PathElement(StringData)`, the copy assignment, the
    /// temporary's destruction, then the copy into the returned pair and the
    /// local's destruction.
    pub(crate) unsafe fn set_key_via_pair(&mut self, s: StringData) {
        let p = self.ptr();
        let mut tmp = [0u64; PE_SIZE / 8];
        let t: *mut u8 = tmp.as_mut_ptr().cast();
        path_element_from_string(t, s);
        let g = Guard(Some(|| std_string_dispose(t)));
        pe_copy_assign(p, t);
        drop(g);
        // the pair's copy
        let mut pair = [0u64; PE_SIZE / 8];
        let q: *mut u8 = pair.as_mut_ptr().cast();
        pe_copy_construct(q, p);
        if *fld::<i32>(p, PE_TYPE) == PE_KEY {
            std_string_dispose(p);
        }
        pe_relocate(p, q);
    }
}
impl PathElementBuf {
    /// Destroy the element where it is. Never `drop(buf)`: that moves the
    /// buffer first, and a short (SSO) string's data pointer still points
    /// into the old slot, so the dtor would free a stack address.
    pub(crate) unsafe fn clear(&mut self) {
        let p = self.ptr();
        if *fld::<i32>(p, PE_TYPE) == PE_KEY {
            std_string_dispose(p);
        }
        *fld::<i32>(p, PE_TYPE) = PE_ALL;
    }
}
impl Drop for PathElementBuf {
    fn drop(&mut self) {
        unsafe {
            let p = self.ptr();
            if *fld::<i32>(p, PE_TYPE) == PE_KEY {
                std_string_dispose(p);
            }
        }
    }
}

/// `PathElement(StringData)`. A null string gives an empty key.
///
/// # Safety
/// `dst` must be writable, and the data of the string readable.
pub(crate) unsafe fn path_element_from_string(dst: *mut u8, s: StringData) {
    // SAFETY: same contract.
    unsafe { PathElement::construct_key(dst.cast(), s.as_bytes().unwrap_or(&[])) }
}

/// `~vector<PathElement>()`
///
/// # Safety
/// `path` must be a constructed `Path` that is not used again.
unsafe fn path_dispose(path: *mut u8) {
    // SAFETY: same contract.
    unsafe { path.cast::<Path>().drop_in_place() }
}

/// `PathElement(const PathElement&)` into the uninitialized `dst`.
unsafe fn pe_copy_construct(dst: *mut u8, src: *const u8) {
    let t = *fld::<i32>(src, PE_TYPE);
    if t == PE_KEY {
        std_string_from_bytes(dst, s_bytes(src));
    } else {
        *fld::<u64>(dst, 0) = *fld::<u64>(src, 0);
    }
    *fld::<i32>(dst, PE_TYPE) = t;
}

/// `PathElement& operator=(const PathElement&)`.
unsafe fn pe_copy_assign(dst: *mut u8, src: *const u8) {
    let dk = *fld::<i32>(dst, PE_TYPE) == PE_KEY;
    let sk = *fld::<i32>(src, PE_TYPE) == PE_KEY;
    if dk && !sk {
        std_string_dispose(dst);
    }
    if sk {
        if dk {
            crate::serializer::s_copy_assign(dst, s_bytes(src));
        } else {
            std_string_from_bytes(dst, s_bytes(src));
        }
    } else {
        *fld::<u64>(dst, 0) = *fld::<u64>(src, 0);
    }
    *fld::<i32>(dst, PE_TYPE) = *fld::<i32>(src, PE_TYPE);
}

/// `PathElement(PathElement&&)` into `dst`; `src` keeps a moved-from value.
unsafe fn pe_move_construct(dst: *mut u8, src: *mut u8) {
    let t = *fld::<i32>(src, PE_TYPE);
    if t == PE_KEY {
        s_move_construct(dst, src);
    } else {
        *fld::<u64>(dst, 0) = *fld::<u64>(src, 0);
    }
    *fld::<i32>(dst, PE_TYPE) = t;
}

/// Move `src` to `dst` and end `src`'s lifetime (the vector relocation).
unsafe fn pe_relocate(dst: *mut u8, src: *mut u8) {
    pe_move_construct(dst, src);
    if *fld::<i32>(src, PE_TYPE) == PE_KEY {
        std_string_dispose(src);
    }
}

/// `path.emplace_back(args...)`: `init` constructs the element at the
/// address it is given (in place, or in a new block that
/// `_M_realloc_append` then fills with the relocated old elements).
pub(crate) unsafe fn path_emplace_with(v: *mut u8, init: impl FnOnce(*mut u8)) {
    let begin = *fld::<*mut u8>(v, 0);
    let end = *fld::<*mut u8>(v, 8);
    let cap = *fld::<*mut u8>(v, 16);
    if end != cap {
        init(end);
        *fld::<*mut u8>(v, 8) = end.add(PE_SIZE);
        return;
    }
    let n = (end as usize - begin as usize) / PE_SIZE;
    const MAX: usize = isize::MAX as usize / PE_SIZE;
    if n == MAX {
        crate::table_view::throw_length_error(b"vector::_M_realloc_append\0");
    }
    let len = core::cmp::min(n + core::cmp::max(n, 1), MAX);
    let nb = crate::cxx::operator_new(len * PE_SIZE);
    let g = Guard(Some(|| crate::cxx::operator_delete(nb, len * PE_SIZE)));
    init(nb.add(n * PE_SIZE));
    g.disarm();
    for i in 0..n {
        pe_relocate(nb.add(i * PE_SIZE), begin.add(i * PE_SIZE));
    }
    if !begin.is_null() {
        crate::cxx::operator_delete(begin, cap as usize - begin as usize);
    }
    *fld::<*mut u8>(v, 0) = nb;
    *fld::<*mut u8>(v, 8) = nb.add((n + 1) * PE_SIZE);
    *fld::<*mut u8>(v, 16) = nb.add(len * PE_SIZE);
}

/// `path.push_back(PathElement(...))`: the temporary is built first, moved
/// into the vector, then destroyed.
unsafe fn path_push_back_temp(v: *mut u8, build: impl FnOnce(*mut u8)) {
    let mut tmp = [0u64; PE_SIZE / 8];
    let t: *mut u8 = tmp.as_mut_ptr().cast();
    build(t);
    let _g = Guard(Some(|| {
        if *fld::<i32>(t, PE_TYPE) == PE_KEY {
            std_string_dispose(t);
        }
    }));
    path_emplace_with(v, |dst| pe_move_construct(dst, t));
}

unsafe fn pe_set_int(p: *mut u8, v: i64, t: i32) {
    *fld::<i64>(p, 0) = v;
    *fld::<i32>(p, PE_TYPE) = t;
}

/// `result = std::move(tmp)` for a `FullPath` (the old path is destroyed,
/// then `tmp`'s now-empty one).
unsafe fn full_path_move_assign(dst: *mut u8, src: *mut u8) {
    *fld::<u32>(dst, FP_TOP_TABLE) = *fld::<u32>(src, FP_TOP_TABLE);
    *fld::<i64>(dst, FP_TOP_OBJKEY) = *fld::<i64>(src, FP_TOP_OBJKEY);
    let mut old = [0u64; 3];
    core::ptr::copy_nonoverlapping(dst.add(FP_PATH), old.as_mut_ptr().cast::<u8>(), 24);
    core::ptr::copy_nonoverlapping(src.add(FP_PATH), dst.add(FP_PATH), 24);
    core::ptr::write_bytes(src.add(FP_PATH), 0, 24);
    path_dispose(old.as_mut_ptr().cast());
    path_dispose(src.add(FP_PATH));
}

unsafe fn full_path_init(p: *mut u8) {
    core::ptr::write_bytes(p, 0, L::FullPath_SIZE);
    *fld::<u32>(p, FP_TOP_TABLE) = TABLE_KEY_NULL;
    *fld::<i64>(p, FP_TOP_OBJKEY) = NULL_KEY;
}

// ---------------------------------------------------------------------------
// traverse_path
// ---------------------------------------------------------------------------

/// `util::FunctionRef<Sig>`: the callable's address and its trampoline.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FnRef {
    obj: *mut u8,
    cb: *const u8,
}
const _: () = assert!(core::mem::size_of::<FnRef>() == 16);

/// `Mixed m_index; Obj m_dest_obj;`
#[repr(C)]
struct BtState {
    index: Mixed,
    dest: Obj,
}
const _: () = assert!(core::mem::offset_of!(BtState, dest) == 24);

pub(crate) unsafe extern "C-unwind" fn bt_on_list_of_links(this: *mut u8, ll: *mut u8) {
    let t = &mut *this.cast::<Translator<BtState>>();
    let i = LnkLst::from_ptr(ll).find_first(t.extra.dest.key);
    t.extra.index = mixed_int(i as i64);
}
pub(crate) unsafe extern "C-unwind" fn bt_on_dictionary(this: *mut u8, dict: *mut u8) {
    let t = &mut *this.cast::<Translator<BtState>>();
    let dictionary = Dictionary::from_ptr(dict);
    for ndx in 0..dictionary.len() {
        let (first, second) = dictionary.get_pair(ndx);
        if m_is(&second, MT_TYPEDLINK) {
            let l = m_link(&second);
            let d = t.extra.dest.link();
            if l == d {
                t.extra.index = first;
                break;
            }
        }
    }
}
pub(crate) unsafe extern "C-unwind" fn bt_on_list_of_mixed(_this: *mut u8, _l: *mut u8) {
    unreachable_code(965)
}
pub(crate) unsafe extern "C-unwind" fn bt_on_set_of_links(_this: *mut u8, _s: *mut u8) {
    unreachable_code(969)
}
pub(crate) unsafe extern "C-unwind" fn bt_on_set_of_mixed(_this: *mut u8, _s: *mut u8) {
    unreachable_code(973)
}
pub(crate) unsafe extern "C-unwind" fn bt_on_link_property(_this: *mut u8, _col: i64) {}
pub(crate) unsafe extern "C-unwind" fn bt_on_mixed_property(_this: *mut u8, _col: i64) {}

/// Free a `std::vector<ObjKey>` returned by `get_all_backlinks`.
unsafe fn free_keys(v: &[*mut i64; 3]) {
    if !v[0].is_null() {
        crate::cxx::operator_delete(v[0].cast(), v[2] as usize - v[0] as usize);
    }
}

/// `void Obj::traverse_path(Visitor v, PathSizer ps, size_t path_length) const`
#[export_name = "_ZNK5realm3Obj13traverse_pathENS_4util11FunctionRefIFvRKS0_NS_6ColKeyENS_5MixedEEEENS2_IFvmEEEm"]
pub unsafe extern "C-unwind" fn traverse_path(this: *const Obj, v: FnRef, ps: FnRef, path_length: usize) {
    if table_is_embedded(tarrow(this)) {
        for_each_backlink_column(tarrow(this), |col| {
            let mut backlinks = [core::ptr::null_mut::<i64>(); 3];
            get_all_backlinks(&mut backlinks, this, col);
            let bl = &raw const backlinks;
            let _free = Guard(Some(|| free_keys(&*bl)));
            if (backlinks[1] as usize - backlinks[0] as usize) / 8 != 1 {
                return false;
            }
            let tr = table_get_opposite_table(Table::from_ptr(tarrow(this)), col);
            let obj = table_get_object(tref_arrow((&raw const tr).cast()), *backlinks[0]);
            let next_col = table_get_opposite_column(Table::from_ptr(tarrow(this)), col);
            let mut traverser =
                Translator::new(&rtti::BACKLINK_TRAVERSER_VTABLE, obj.clone(), next_col, BtState { index: mixed_null(), dest: (*this).clone() });
            traverser.run();
            let index = traverser.extra.index;
            traverse_path(&obj, v, ps, path_length + 1);
            let f: unsafe extern "C-unwind" fn(*mut u8, *const Obj, i64, Mixed) = core::mem::transmute(v.cb);
            f(v.obj, &obj, next_col, index);
            true
        });
    } else {
        let f: unsafe extern "C-unwind" fn(*mut u8, usize) = core::mem::transmute(ps.cb);
        f(ps.obj, path_length);
    }
}

impl Obj {
    /// `traverse_path(visit, [](auto) {})`: for an embedded object, `visit` gets each object above it
    /// with the column and the index of the link, from the top object down.
    pub(crate) fn traverse_parents<F: FnMut(&Obj, i64, Mixed)>(&self, mut visit: F) {
        /// # Safety
        /// `visit` must be the argument below.
        unsafe extern "C-unwind" fn call<F: FnMut(&Obj, i64, Mixed)>(
            visit: *mut u8,
            parent: *const Obj,
            col: i64,
            index: Mixed,
        ) {
            // SAFETY: same contract. The traversal makes one call at a time.
            unsafe { (*visit.cast::<F>())(&*parent, col, index) } // Throws
        }
        unsafe extern "C-unwind" fn ignore_len(_: *mut u8, _len: usize) {}
        let visit = FnRef { obj: (&raw mut visit).cast(), cb: call::<F> as *const u8 };
        let path_len = FnRef { obj: core::ptr::null_mut(), cb: ignore_len as *const u8 };
        // SAFETY: this is an object of its table, which it checks. The functions take what they get.
        unsafe { traverse_path(self, visit, path_len, 0) } // Throws
    }
}

// ---------------------------------------------------------------------------
// get_path
// ---------------------------------------------------------------------------

/// `FullPath Obj::get_path() const`
#[export_name = "_ZNK5realm3Obj8get_pathEv"]
pub unsafe extern "C-unwind" fn get_path(ret: *mut u8, this: *const Obj) -> *mut u8 {
    full_path_init(ret);
    let g = Guard(Some(|| path_dispose(ret.add(FP_PATH))));
    if table_is_embedded(tarrow(this)) {
        for_each_backlink_column(tarrow(this), |col| get_path_step(ret, this, col));
    } else {
        *fld::<i64>(ret, FP_TOP_OBJKEY) = (*this).key;
        *fld::<u32>(ret, FP_TOP_TABLE) = table_key(get_table_arrow(this));
    }
    g.disarm();
    ret
}

/// The `get_path` lambda for one backlink column; true = stop.
unsafe fn get_path_step(ret: *mut u8, this: *const Obj, col: i64) -> bool {
    let mut backlinks = [core::ptr::null_mut::<i64>(); 3];
    get_all_backlinks(&mut backlinks, this, col);
    let bl = &raw const backlinks;
    let _free = Guard(Some(|| free_keys(&*bl)));
    if (backlinks[1] as usize - backlinks[0] as usize) / 8 != 1 {
        return false;
    }
    let origin_table = table_get_opposite_table(Table::from_ptr(tarrow(this)), col);
    let obj = table_get_object(tref_arrow((&raw const origin_table).cast()), *backlinks[0]);
    let next_col = table_get_opposite_column(Table::from_ptr(tarrow(this)), col);
    let mut tmp = [0u64; L::FullPath_SIZE / 8];
    let tp_: *mut u8 = tmp.as_mut_ptr().cast();
    if col_has(next_col, ATTR_LIST) {
        Lst::<KeyE>::with_owner(&obj, next_col, |list| {
            let i = list.find_first((*this).key);
            tp_.cast::<FullPath>().write(list.path());
            full_path_move_assign(ret, tp_);
            path_emplace_with(ret.add(FP_PATH), |e| pe_set_int(e, i as i64, PE_INDEX));
        });
    } else if col_has(next_col, ATTR_DICTIONARY) {
        Dictionary::with_owner(&obj, next_col, |dictionary| {
            let ndx = dictionary.find_first(mixed_link((*this).link()));
            tp_.cast::<FullPath>().write(dictionary.base().path());
            full_path_move_assign(ret, tp_);
            let k = dictionary.get_key(ndx.unwrap_or(usize::MAX));
            let s = StringData { data: k.w[0] as *const u8, size: k.w[1] as usize };
            path_push_back_temp(ret.add(FP_PATH), |t| path_element_from_string(t, s));
        });
    } else {
        get_path(tp_, &obj);
        full_path_move_assign(ret, tp_);
        let path = ret.add(FP_PATH);
        if *fld::<*mut u8>(path, 0) == *fld::<*mut u8>(path, 8) {
            path_push_back_temp(path, |t| pe_set_int(t, next_col, PE_COLUMN));
        } else {
            let name = table_column_name(get_table_arrow(&obj), next_col);
            path_push_back_temp(path, |t| path_element_from_string(t, name));
        }
    }
    true
}

// ---------------------------------------------------------------------------
// get_id, the empty paths, add_index, to_string
// ---------------------------------------------------------------------------

/// `out << StringData` (realm's inserter: `"<null>"` for a null string,
/// otherwise char by char).
unsafe fn insert_string_data(out: *mut u8, s: StringData) {
    if s.data.is_null() {
        insert_cstr(out, c"<null>");
        return;
    }
    for i in 0..s.size {
        insert_char(out, *s.data.add(i));
    }
}

/// Return the stream's `str()` into `ret` and destroy the stream the
/// inlined way.
unsafe fn finish_ostringstream(ret: *mut u8, ostr: &mut CxxObj<OSTRINGSTREAM_WORDS>) {
    ostringstream_str(ret, ostr.ptr());
    release_ostringstream_buf(ostr.ptr());
    ostr.destroy();
}

/// `std::string Obj::get_id() const`
#[export_name = "_ZNK5realm3Obj6get_idB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_id(ret: *mut u8, this: *const Obj) -> *mut u8 {
    let mut ostr = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    ostringstream_ctor(ostr.ptr());
    ostr.constructed(destroy_ostringstream);
    let o = ostr.ptr().add(L::StdOstringstream_ostream);
    let mut path = [0u64; L::FullPath_SIZE / 8];
    let pp: *mut u8 = path.as_mut_ptr().cast();
    get_path(pp, this);
    let pv = pp.add(FP_PATH);
    let pg = Guard(Some(|| path_dispose(pv)));
    let top_table = group_get_table(table_get_parent_group(Table::from_ptr(tarrow(this))), *fld::<u32>(pp, FP_TOP_TABLE));
    insert_string_data(o, table_get_class_name(Table::from_ptr(tref_arrow((&raw const top_table).cast()))));
    insert_char(o, b'[');
    let top_key = *fld::<i64>(pp, FP_TOP_OBJKEY);
    if table_get_primary_key_column(Table::from_ptr(tref_arrow((&raw const top_table).cast()))) != COL_NULL {
        let pk = table_get_primary_key(Table::from_ptr(tref_arrow((&raw const top_table).cast())), top_key);
        ostream_mixed(o, &pk);
    } else {
        insert_cstr(o, c"ObjKey(");
        ostream_insert_long(o, top_key);
        insert_cstr(o, c")");
    }
    insert_char(o, b']');
    let first = *fld::<*mut u8>(pv, 0);
    if first != *fld::<*mut u8>(pv, 8) {
        let prop_name = table_column_name(tref_arrow((&raw const top_table).cast()), *fld::<i64>(first, 0));
        let mut tmp = [0u64; PE_SIZE / 8];
        let t: *mut u8 = tmp.as_mut_ptr().cast();
        path_element_from_string(t, prop_name);
        let tg = Guard(Some(|| std_string_dispose(t)));
        pe_copy_assign(first, t);
        drop(tg);
        ostream_path(o, pv);
    }
    // `return ostr.str();` then the locals die in reverse order: `path`
    // (declared after `ostr`) is freed before the stream's buffer.
    ostringstream_str(ret, ostr.ptr());
    drop(pg);
    release_ostringstream_buf(ostr.ptr());
    ostr.destroy();
    ret
}

/// `Path Obj::get_short_path() const noexcept`
#[export_name = "_ZNK5realm3Obj14get_short_pathEv"]
pub unsafe extern "C" fn get_short_path(ret: *mut [u64; 3], _this: *const Obj) -> *mut [u64; 3] {
    *ret = [0; 3];
    ret
}

/// `ColKey Obj::get_col_key() const noexcept`
#[export_name = "_ZNK5realm3Obj11get_col_keyEv"]
pub unsafe extern "C" fn get_col_key(_this: *const Obj) -> i64 {
    COL_NULL
}

/// `StablePath Obj::get_stable_path() const noexcept`
#[export_name = "_ZNK5realm3Obj15get_stable_pathEv"]
pub unsafe extern "C" fn get_stable_path(ret: *mut [u64; 3], _this: *const Obj) -> *mut [u64; 3] {
    *ret = [0; 3];
    ret
}

/// `void Obj::add_index(Path& path, const Index& index) const`
#[export_name = "_ZNK5realm3Obj9add_indexERSt6vectorINS_11PathElementESaIS2_EERKNS_11StableIndexE"]
pub unsafe extern "C-unwind" fn add_index(this: *const Obj, path: *mut u8, index: *const u64) {
    let ndx = si_index(*index) as usize;
    if *fld::<*mut u8>(path, 0) == *fld::<*mut u8>(path, 8) {
        let t = get_table_arrow(this);
        let col = *(*fld::<*const i64>(t, L::Table_m_leaf_ndx2colkey)).add(ndx);
        path_emplace_with(path, |e| pe_set_int(e, col, PE_COLUMN));
    } else {
        let t = get_table_arrow(this);
        let spec_ndx = *(*fld::<*const usize>(t, L::Table_m_leaf_ndx2spec_ndx)).add(ndx);
        let name = crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), spec_ndx);
        path_emplace_with(path, |e| path_element_from_string(e, name));
    }
}

/// `std::string Obj::to_string() const`
#[export_name = "_ZNK5realm3Obj9to_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn to_string(ret: *mut u8, this: *const Obj) -> *mut u8 {
    let mut ostr = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    ostringstream_ctor(ostr.ptr());
    ostr.constructed(destroy_ostringstream);
    let o = ostr.ptr().add(L::StdOstringstream_ostream);
    obj_to_json(this.cast(), o, 0);
    finish_ostringstream(ret, &mut ostr);
    ret
}
