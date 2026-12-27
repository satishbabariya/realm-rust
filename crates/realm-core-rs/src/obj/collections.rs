//! Collection accessors on an `Obj`, and the collection constructors whose
//! first archive definers are ported members (`Set<Mixed>(ColKey, size_t)`,
//! `DummyParent(TableRef, ref_type)`).

use super::*;
use crate::db::SharedPtr;
use crate::link_translator as lt;
use crate::dictionary::Dictionary;
use crate::lst::lnk_lst::{LnkLst, OBJ_LIST};
use crate::lst::mixed::LstMixed;

pub(crate) const SET_MIXED_SIZE: usize = 0xc0;
const LNKLST_SIZE: usize = L::LnkLst_SIZE;
const LNKSET_SIZE: usize = L::LnkSet_SIZE;
const _: () = assert!(LNKLST_SIZE == 0xe8 && LNKSET_SIZE == 0xf0);

// Set<T>
const SET_COL: usize = 0x90;
const _: () = assert!(L::LnkSet_m_set == 0x30);

/// CollectionBase vtable slots.
pub(crate) const VS_D0: usize = 0x08;
pub(crate) const VS_SIZE: usize = 0x10;
pub(crate) const VS_GET_ANY: usize = 0x18;
pub(crate) const VS_GET_COLLECTION_TYPE: usize = 0x28;
pub(crate) const VS_GET_DICTIONARY: usize = 0xe8;
pub(crate) const VS_GET_LIST: usize = 0xf0;
pub(crate) const VS_SET_OWNER: usize = 0xf8;

#[inline]
pub(crate) unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    *(*(obj as *const *const u8)).add(slot).cast::<*const u8>()
}

/// Runs `f` on drop unless disarmed (cleanup while unwinding).
pub(crate) struct Guard<F: FnMut()>(pub(crate) Option<F>);
impl<F: FnMut()> Guard<F> {
    pub(crate) fn disarm(mut self) {
        self.0 = None;
    }
}
impl<F: FnMut()> Drop for Guard<F> {
    fn drop(&mut self) {
        if let Some(mut f) = self.0.take() {
            f()
        }
    }
}

// ABI-identical redeclarations of symbols other modules declare with other
// pointee types.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm16CollectionParent16get_listbase_ptrENS_6ColKeyEh"]
    fn cp_get_listbase_ptr(ret: *mut *mut u8, col: i64, level: u8) -> *mut *mut u8;
    #[link_name = "_ZN5realm16CollectionParent15get_setbase_ptrENS_6ColKeyEh"]
    fn cp_get_setbase_ptr(ret: *mut *mut u8, col: i64, level: u8) -> *mut *mut u8;
    #[link_name = "_ZN5realm16CollectionParent18get_collection_ptrENS_6ColKeyEh"]
    fn cp_get_collection_ptr(ret: *mut [*mut u8; 2], col: i64, level: u8) -> *mut [*mut u8; 2];
}
extern "C" {
    #[link_name = "__dynamic_cast"]
    fn dynamic_cast(p: *const u8, src: *const u8, dst: *const u8, hint: isize) -> *mut u8;
    #[link_name = "_ZTIN5realm14CollectionBaseE"]
    static TI_COLLECTION_BASE: u8;
    #[link_name = "_ZTIN5realm10DictionaryE"]
    pub(crate) static TI_DICTIONARY: u8;
    #[link_name = "_ZTIN5realm10CollectionE"]
    static TI_COLLECTION: u8;
    #[link_name = "_ZTIN5realm3LstINS_5MixedEEE"]
    static TI_LST_MIXED: u8;
    #[link_name = "_ZTVN5realm11DummyParentE"]
    static DUMMY_PARENT_VTABLE: [*const u8; 0];
}

/// `dynamic_cast<Dictionary*>(CollectionBase*)`
pub(crate) unsafe fn as_dictionary(p: *const u8) -> *mut u8 {
    if p.is_null() {
        return core::ptr::null_mut();
    }
    dynamic_cast(p, &raw const TI_COLLECTION_BASE, &raw const TI_DICTIONARY, 0)
}
/// `dynamic_cast<Lst<Mixed>*>(CollectionBase*)`
unsafe fn as_lst_mixed(p: *const u8) -> *mut u8 {
    if p.is_null() {
        return core::ptr::null_mut();
    }
    dynamic_cast(p, &raw const TI_COLLECTION_BASE, &raw const TI_LST_MIXED, 0)
}

// ---------------------------------------------------------------------------
// Stack-built collections
// ---------------------------------------------------------------------------

/// A `Set<T>` on the stack (`~Set()`: own vptrs, `~CollectionBaseImpl<SetBase>`).
pub(crate) struct SetBuf {
    buf: [u64; SET_MIXED_SIZE / 8],
    vt: *const [*const u8; 0],
    pub(crate) armed: bool,
}
impl SetBuf {
    pub(crate) fn new(vt: *const [*const u8; 0]) -> Self {
        SetBuf { buf: [0; SET_MIXED_SIZE / 8], vt, armed: false }
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for SetBuf {
    fn drop(&mut self) {
        if self.armed {
            unsafe {
                let p = self.ptr();
                let vt = self.vt.cast::<u8>();
                *fld::<*const u8>(p, 0) = vt.add(0x10);
                *fld::<*const u8>(p, 0x10) = vt.add(0x168);
                lt::cbi_set_d2(p);
            }
        }
    }
}

/// `Set<Mixed>::Set(ColKey col_key, size_t)`
#[export_name = "_ZN5realm3SetINS_5MixedEEC1ENS_6ColKeyEm"]
pub unsafe extern "C-unwind" fn set_mixed_c1(this: *mut u8, col: i64, _level: usize) {
    core::ptr::write_bytes(this, 0, SET_MIXED_SIZE);
    lt::set_init_at(this, &raw const lt::SET_MIXED_VTABLE, col);
    let g = Guard(Some(|| lt::cbi_set_d2(this)));
    if !col_has(col, ATTR_SET) {
        lt::throw_property_not_a_set();
    }
    // check_column_type<Mixed>(col)
    if col != COL_NULL && col_type(col) != CT_MIXED {
        throw_invalid_column_key();
    }
    g.disarm();
}

/// `throw InvalidColumnKey()` ("Invalid column key").
pub(crate) unsafe fn throw_invalid_column_key() -> ! {
    let e = PendingException::new(L::InvalidArgument_SIZE);
    let msg = b"Invalid column key";
    lt::invalid_argument_c1(e.ptr(), crate::error_codes::code::InvalidProperty, msg.len(), msg.as_ptr());
    *fld::<*const u8>(e.ptr(), 0) = (&raw const lt::INVALID_COLUMN_KEY_VTABLE).cast::<u8>().add(0x10);
    e.throw(&raw const lt::TI_INVALID_COLUMN_KEY, lt::invalid_column_key_d1)
}

/// `DummyParent::DummyParent(TableRef t, ref_type ref)`: the vptr, the empty
/// `CollectionParent` members, `m_obj = Obj(t, MemRef(), ObjKey(), 0)` (its
/// storage version read through `t->`), `m_ref`.
#[export_name = "_ZN5realm11DummyParentC1ENS_8TableRefEm"]
pub unsafe extern "C-unwind" fn dummy_parent_c1(this: *mut u8, t_ptr: *mut u8, t_ver: u64, r: usize) {
    *fld::<*const u8>(this, 0) = (&raw const DUMMY_PARENT_VTABLE).cast::<u8>().add(0x10);
    *fld::<u64>(this, 8) = 0;
    *fld::<u64>(this, 16) = 0;
    *fld::<u8>(this, 24) = 0;
    let o = this.add(L::DummyParent_m_obj).cast::<Obj>();
    core::ptr::write(o, Obj::null());
    (*o).table = TableRef { table: t_ptr, version: t_ver };
    (*o).row = 0;
    (*o).valid = true;
    let g = Guard(Some(|| lt::collection_parent_d2(this)));
    let t = tref_arrow((&raw const (*o).table).cast());
    (*o).storage_version = storage_version(t);
    *fld::<usize>(this, L::DummyParent_m_ref) = r;
    g.disarm();
}

// ---------------------------------------------------------------------------
// Obj members
// ---------------------------------------------------------------------------

/// `LstBasePtr Obj::get_listbase_ptr(ColKey) const`
#[export_name = "_ZNK5realm3Obj16get_listbase_ptrENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_listbase_ptr(ret: *mut *mut u8, this: *const Obj, col: i64) -> *mut *mut u8 {
    cp_get_listbase_ptr(ret, col, 0);
    owned_set_owner(ret, this, col);
    ret
}

/// `SetBasePtr Obj::get_setbase_ptr(ColKey) const`
#[export_name = "_ZNK5realm3Obj15get_setbase_ptrENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_setbase_ptr(ret: *mut *mut u8, this: *const Obj, col: i64) -> *mut *mut u8 {
    cp_get_setbase_ptr(ret, col, 0);
    owned_set_owner(ret, this, col);
    ret
}

/// `(*ret)->set_owner(*this, col)`; the unique_ptr is destroyed if it throws.
unsafe fn owned_set_owner(ret: *mut *mut u8, this: *const Obj, col: i64) {
    let g = Guard(Some(|| {
        let p = *ret;
        if !p.is_null() {
            let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(p, VS_D0));
            d0(p);
        }
    }));
    let p = *ret;
    let f: unsafe extern "C-unwind" fn(*mut u8, *const Obj, i64) = core::mem::transmute(vfn(p, VS_SET_OWNER));
    f(p, this, col);
    g.disarm();
}

/// `Dictionary Obj::get_dictionary(ColKey) const`
#[export_name = "_ZNK5realm3Obj14get_dictionaryENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_dictionary(ret: *mut u8, this: *const Obj, col: i64) -> *mut u8 {
    checked_update_if_needed(this);
    let copy = *this;
    Dictionary::construct_with_owner(ret.cast(), &copy, col);
    ret
}

/// `DictionaryPtr Obj::get_dictionary_ptr(ColKey) const`:
/// `std::make_shared<Dictionary>(get_dictionary(col_key))`.
#[export_name = "_ZNK5realm3Obj18get_dictionary_ptrENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_dictionary_ptr(ret: *mut SharedPtr, this: *const Obj, col: i64) -> *mut SharedPtr {
    ret.write(Dictionary::with_updated_owner(this, col, Dictionary::copy_shared));
    ret
}

/// `DictionaryPtr Obj::get_dictionary_ptr(const Path&) const`:
/// `std::dynamic_pointer_cast<Dictionary>(get_collection_ptr(path))`.
#[export_name = "_ZNK5realm3Obj18get_dictionary_ptrERKSt6vectorINS_11PathElementESaIS2_EE"]
pub unsafe extern "C-unwind" fn get_dictionary_ptr_path(ret: *mut [*mut u8; 2], this: *const Obj, path: *const [*mut u8; 3]) -> *mut [*mut u8; 2] {
    let mut sp = SharedPtr::null();
    get_collection_ptr_path(&mut sp.0, this, path);
    let p = sp.get();
    let d = if p.is_null() { core::ptr::null_mut() } else { dynamic_cast(p, &raw const TI_COLLECTION, &raw const TI_DICTIONARY, 0) };
    if d.is_null() {
        *ret = [core::ptr::null_mut(); 2];
    } else {
        let cb = sp.0[1];
        if !cb.is_null() {
            crate::db::sp_add_ref(cb);
        }
        *ret = [d, cb];
    }
    drop(sp);
    ret
}

/// `Dictionary Obj::get_dictionary(StringData col_name) const`
#[export_name = "_ZNK5realm3Obj14get_dictionaryENS_10StringDataE"]
pub unsafe extern "C-unwind" fn get_dictionary_by_name(ret: *mut u8, this: *const Obj, name: StringData) -> *mut u8 {
    let col = get_column_key(this, name);
    get_dictionary(ret, this, col)
}

/// `CollectionBasePtr Obj::get_collection_ptr(ColKey) const`
#[export_name = "_ZNK5realm3Obj18get_collection_ptrENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_collection_ptr(ret: *mut [*mut u8; 2], this: *const Obj, col: i64) -> *mut [*mut u8; 2] {
    if col_has(col, ATTR_COLLECTION) {
        cp_get_collection_ptr(ret, col, 0);
        let p = (*ret)[0];
        let f: unsafe extern "C-unwind" fn(*mut u8, *const Obj, i64) = core::mem::transmute(vfn(p, VS_SET_OWNER));
        let g = Guard(Some(|| {
            let cb = (*ret)[1];
            if !cb.is_null() {
                crate::db::sp_release(cb);
            }
        }));
        f(p, this, col);
        g.disarm();
        return ret;
    }
    // get<Mixed>(col_key)
    table_check_column(get_table_arrow(this), col);
    let val = mixed_at(this, col_idx(col));
    let collection = if m_is(&val, MT_LIST) {
        LstMixed::new_shared(&*this, col)
    } else {
        Dictionary::new_shared(&*this, col)
    };
    ret.cast::<SharedPtr>().write(collection);
    ret
}

/// `PathElement::get_key()` as a string `Mixed`.
unsafe fn path_key_mixed(pe: *const u8) -> Mixed {
    let data = *fld::<*const u8>(pe, 0);
    let size = *fld::<usize>(pe, 8);
    mixed_string(StringData { data, size })
}

/// `CollectionPtr Obj::get_collection_ptr(const Path&) const`
#[export_name = "_ZNK5realm3Obj18get_collection_ptrERKSt6vectorINS_11PathElementESaIS2_EE"]
pub unsafe extern "C-unwind" fn get_collection_ptr_path(ret: *mut [*mut u8; 2], this: *const Obj, path: *const [*mut u8; 3]) -> *mut [*mut u8; 2] {
    let begin = (*path)[0];
    let col = if *fld::<i32>(begin, L::PathElement_m_type) == L::PathElement_Type_column {
        *fld::<i64>(begin, 0)
    } else {
        let s = path_key_mixed(begin);
        table_get_column_key(tarrow(this), StringData { data: s.w[0] as *const u8, size: s.w[1] as usize })
    };
    let mut collection = SharedPtr::null();
    get_collection_ptr(&mut collection.0, this, col);
    let mut level = 1usize;
    loop {
        let n = ((*path)[1] as usize - (*path)[0] as usize) / L::PathElement_SIZE;
        if level >= n {
            break;
        }
        let path_elem = (*path)[0].add(level * L::PathElement_SIZE);
        let c = collection.get();
        let ct: unsafe extern "C-unwind" fn(*const u8) -> i32 = core::mem::transmute(vfn(c, VS_GET_COLLECTION_TYPE));
        let mut r = mixed_null();
        if ct(c) == COLL_LIST {
            let ga: unsafe extern "C-unwind" fn(*mut Mixed, *const u8, usize) -> *mut Mixed = core::mem::transmute(vfn(c, VS_GET_ANY));
            ga(&mut r, c, *fld::<usize>(path_elem, 0));
        } else {
            let d = as_dictionary(c);
            r = Dictionary::from_ptr(d).get(&path_key_mixed(path_elem));
        }
        let mut next = SharedPtr::null();
        if m_is(&r, MT_LIST) {
            let f: unsafe extern "C-unwind" fn(*mut [*mut u8; 2], *const u8, *const u8) = core::mem::transmute(vfn(c, VS_GET_LIST));
            f(&mut next.0, c, path_elem);
        } else if m_is(&r, MT_DICTIONARY) {
            let f: unsafe extern "C-unwind" fn(*mut [*mut u8; 2], *const u8, *const u8) = core::mem::transmute(vfn(c, VS_GET_DICTIONARY));
            f(&mut next.0, c, path_elem);
        } else {
            throw_invalid_argument(crate::error_codes::code::InvalidArgument, b"Wrong path");
        }
        // collection = std::move(next)
        core::mem::swap(&mut collection, &mut next);
        drop(next);
        level += 1;
    }
    *ret = collection.0;
    core::mem::forget(collection);
    ret
}

/// `CollectionPtr Obj::get_collection_by_stable_path(const StablePath&) const`
#[export_name = "_ZNK5realm3Obj29get_collection_by_stable_pathERKNS_10StablePathE"]
pub unsafe extern "C-unwind" fn get_collection_by_stable_path(ret: *mut [*mut u8; 2], this: *const Obj, path: *const [*mut u64; 3]) -> *mut [*mut u8; 2] {
    // m_table->get_column_key(path[0]): the StableIndex's column index
    let first = *(*path)[0];
    let t = tarrow(this);
    let col = *(*fld::<*const i64>(t, L::Table_m_leaf_ndx2colkey)).add(si_index(first) as usize);
    let mut collection = SharedPtr::null();
    get_collection_ptr(&mut collection.0, this, col);
    let mut level = 1usize;
    loop {
        let n = ((*path)[1] as usize - (*path)[0] as usize) / 8;
        if level >= n {
            break;
        }
        let index = (*path)[0].add(level);
        let c = collection.get();
        let ct: unsafe extern "C-unwind" fn(*const u8) -> i32 = core::mem::transmute(vfn(c, VS_GET_COLLECTION_TYPE));
        let mut r = mixed_null();
        let mut pe = super::path::PathElementBuf::new();
        if ct(c) == COLL_LIST {
            let l = as_lst_mixed(c);
            let l = LstMixed::from_ptr(l);
            let ndx = l.find_index(*index);
            if ndx != usize::MAX {
                r = l.get(ndx);
                pe.set_index(ndx);
            }
        } else {
            let d = Dictionary::from_ptr(as_dictionary(c));
            let ndx = d.find_index(*index);
            if ndx != usize::MAX {
                r = d.get_any(ndx);
                let k = d.get_key(ndx);
                pe.set_key_via_pair(StringData { data: k.w[0] as *const u8, size: k.w[1] as usize });
            }
        }
        let mut next = SharedPtr::null();
        if m_is(&r, MT_LIST) {
            let f: unsafe extern "C-unwind" fn(*mut [*mut u8; 2], *const u8, *const u8) = core::mem::transmute(vfn(c, VS_GET_LIST));
            f(&mut next.0, c, pe.ptr());
        } else if m_is(&r, MT_DICTIONARY) {
            let f: unsafe extern "C-unwind" fn(*mut [*mut u8; 2], *const u8, *const u8) = core::mem::transmute(vfn(c, VS_GET_DICTIONARY));
            f(&mut next.0, c, pe.ptr());
        } else {
            pe.clear();
            *ret = [core::ptr::null_mut(); 2];
            return ret;
        }
        // `collection = ...` releases the old collection, then the
        // structured binding's `path_elem` dies at the end of the iteration.
        core::mem::swap(&mut collection, &mut next);
        drop(next);
        pe.clear();
        level += 1;
    }
    *ret = collection.0;
    core::mem::forget(collection);
    ret
}

/// `LinkCollectionPtr Obj::get_linkcollection_ptr(ColKey) const`
#[export_name = "_ZNK5realm3Obj22get_linkcollection_ptrENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_linkcollection_ptr(ret: *mut *mut u8, this: *const Obj, col: i64) -> *mut *mut u8 {
    if col_has(col, ATTR_LIST) {
        // std::make_unique<LnkLst>(*this, col_key)
        *ret = LnkLst::new_unique(&*this, col).cast::<u8>().add(OBJ_LIST);
    } else if col_has(col, ATTR_SET) {
        // std::make_unique<LnkSet>(*this, col_key)
        let p = crate::cxx::operator_new(LNKSET_SIZE);
        core::ptr::write_bytes(p, 0, LNKSET_SIZE);
        let vt = (&raw const lt::LNKSET_VTABLE).cast::<u8>();
        *fld::<*const u8>(p, 0) = vt.add(0x10);
        *fld::<*const u8>(p, 0x10) = vt.add(0x1b0);
        let s = p.add(L::LnkSet_m_set);
        lt::set_init_at(s, &raw const lt::SET_OBJKEY_VTABLE, col);
        let g = Guard(Some(|| {
            let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(p, VS_D0));
            d0(p);
        }));
        lt::check_column_type_objkey(col);
        lt::cbi_set_set_owner(s, this.cast(), col);
        g.disarm();
        *ret = p.add(0x10);
    } else if col_has(col, ATTR_DICTIONARY) {
        *ret = Dictionary::with_updated_owner(this, col, Dictionary::new_obj_list);
    } else {
        *ret = core::ptr::null_mut();
    }
    let _ = SET_COL;
    ret
}
