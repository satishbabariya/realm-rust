//! Collection accessors on an `Obj`, and the collection constructors whose
//! first archive definers are ported members (`Lst<Mixed>(const Obj&, ColKey)`,
//! `Dictionary(const Obj&, ColKey)`, `Set<Mixed>(ColKey, size_t)`,
//! `DummyParent(TableRef, ref_type)`).

use super::*;
use crate::db::SharedPtr;
use crate::link_translator as lt;

pub(crate) const LST_MIXED_SIZE: usize = 0xe0;
pub(crate) const SET_MIXED_SIZE: usize = 0xc0;
pub(crate) const DICT_SIZE: usize = L::Dictionary_SIZE;
const LNKLST_SIZE: usize = L::LnkLst_SIZE;
const LNKSET_SIZE: usize = L::LnkSet_SIZE;
const DLV_SIZE: usize = L::DictionaryLinkValues_SIZE;
const _: () = assert!(LNKLST_SIZE == 0xe8 && LNKSET_SIZE == 0xf0 && DLV_SIZE == 0x120);

// CollectionBaseImpl<T> members shared by Lst<Mixed> and Dictionary.
const CB_OCP: usize = 0x10;
const CB_OBJ: usize = 0x30;
const CB_INDEX: usize = 0x80;
const CB_PARENT: usize = 0xa8;
const CB_ALLOC: usize = 0xb0;
/// `Obj` copy: 0x3d bytes (the trailing padding is not copied).
const OBJ_COPY: usize = 0x3d;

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
    #[link_name = "_ZN5realm20DictionaryLinkValuesC1ERKNS_10DictionaryE"]
    fn dlv_c1(this: *mut u8, dict: *const u8);
    #[link_name = "_ZNK5realm10Dictionary3getENS_5MixedE"]
    fn dictionary_get(ret: *mut Mixed, this: *const u8, key: Mixed) -> *mut Mixed;
    #[link_name = "_ZNK5realm3LstINS_5MixedEE10find_indexERKNS_11StableIndexE"]
    fn lst_mixed_find_index(this: *const u8, si: *const u64) -> usize;
    #[link_name = "_ZNK5realm10Dictionary10find_indexERKNS_11StableIndexE"]
    fn dictionary_find_index(this: *const u8, si: *const u64) -> usize;
    #[link_name = "_ZNK5realm10Dictionary7get_anyEm"]
    fn dictionary_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed;
    #[link_name = "_ZNK5realm10Dictionary7get_keyEm"]
    fn dictionary_get_key(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed;
    #[link_name = "_ZNK5realm3LstINS_5MixedEE6do_getEmPKc"]
    fn lst_mixed_do_get(ret: *mut Mixed, this: *const u8, ndx: usize, msg: *const u8) -> *mut Mixed;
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
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_LST_MIXED_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DICTIONARY_VTABLE: [*const u8; 0];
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

/// A `Lst<Mixed>` on the stack; destroyed with the scope once `armed`.
/// Never move it after construction (it points into itself).
pub(crate) struct LstMixedBuf {
    buf: [u64; LST_MIXED_SIZE / 8],
    pub(crate) armed: bool,
}
impl LstMixedBuf {
    pub(crate) fn new() -> Self {
        LstMixedBuf { buf: [0; LST_MIXED_SIZE / 8], armed: false }
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for LstMixedBuf {
    fn drop(&mut self) {
        if self.armed {
            unsafe { lt::lst_mixed_d1(self.ptr()) }
        }
    }
}

/// A `Dictionary` on the stack; destroyed with the scope once `armed`.
pub(crate) struct DictionaryBuf {
    buf: [u64; DICT_SIZE / 8],
    pub(crate) armed: bool,
}
impl DictionaryBuf {
    pub(crate) fn new() -> Self {
        DictionaryBuf { buf: [0; DICT_SIZE / 8], armed: false }
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for DictionaryBuf {
    fn drop(&mut self) {
        if self.armed {
            unsafe { lt::dictionary_d1(self.ptr()) }
        }
    }
}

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

/// `CollectionBaseImpl<T>::set_owner(obj, col)` as inlined for `Lst<Mixed>`
/// and `Dictionary`: the `Obj` copy, the parent pointer, `build_index`, then
/// the allocator if the owner is set.
pub(crate) unsafe fn set_owner_inline(p: *mut u8, obj: *const Obj, col: i64) {
    core::ptr::copy_nonoverlapping(obj.cast::<u8>(), p.add(CB_OBJ), OBJ_COPY);
    *fld::<*mut u8>(p, CB_PARENT) = p.add(CB_OCP);
    *fld::<u64>(p, CB_INDEX) = build_index(obj, col);
    if (*obj).truthy() {
        *fld::<*mut u8>(p, CB_ALLOC) = tref_arrow(&(*obj).table);
    }
}

/// `Lst<Mixed>::Lst(const Obj& owner, ColKey col_key)`
#[export_name = "_ZN5realm3LstINS_5MixedEEC1ERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn lst_mixed_c1(this: *mut u8, obj: *const Obj, col: i64) {
    core::ptr::write_bytes(this, 0, LST_MIXED_SIZE);
    lt::lst_mixed_init_colkey(this, col);
    let g = Guard(Some(|| lt::lst_mixed_d1(this)));
    set_owner_inline(this, obj, col);
    g.disarm();
}

/// `Dictionary::Dictionary(const Obj& obj, ColKey col_key)`: `Dictionary(col_key)`,
/// then `set_owner` (with `get_key_type()`).
#[export_name = "_ZN5realm10DictionaryC1ERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn dictionary_c1(this: *mut u8, obj: *const Obj, col: i64) {
    crate::dictionary::ctor_colkey(this, col, 1);
    let g = Guard(Some(|| lt::dictionary_d1(this)));
    set_owner_inline(this, obj, col);
    crate::dictionary::get_key_type(this);
    g.disarm();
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
    (*o).table = TRef { ptr: t_ptr, ver: t_ver };
    (*o).row = 0;
    (*o).valid = true;
    let g = Guard(Some(|| lt::collection_parent_d2(this)));
    let t = tref_arrow(&(*o).table);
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
    dictionary_c1(ret, &copy, col);
    ret
}

/// `enable_shared_from_this` hookup of a `make_shared` result: the weak
/// self-pointer of the `CollectionParent` at `cp`, unless it is still live.
unsafe fn hook_weak_this(cb: *mut u8, cp: *mut u8) {
    let weak_ptr = cp.add(8);
    let weak_cb = cp.add(16).cast::<*mut u8>();
    let old = *weak_cb;
    if !old.is_null() && *fld::<i32>(old, 8) != 0 {
        return;
    }
    *weak_ptr.cast::<*mut u8>() = cp;
    crate::db::sp_weak_add_ref(cb);
    if !old.is_null() {
        crate::db::sp_weak_release(old);
    }
    *weak_cb = cb;
}

/// `std::make_shared<T>(*this, col)` for `Lst<Mixed>` / `Dictionary`.
unsafe fn make_shared_collection(ret: *mut [*mut u8; 2], this: *const Obj, col: i64, dict: bool) {
    let size = 0x10 + if dict { DICT_SIZE } else { LST_MIXED_SIZE };
    let cb = crate::cxx::operator_new(size);
    *fld::<u64>(cb, 8) = 0x0000_0001_0000_0001; // use and weak counts 1
    *fld::<*const u8>(cb, 0) = if dict {
        (&raw const SP_DICTIONARY_VTABLE).cast::<u8>().add(0x10)
    } else {
        (&raw const SP_LST_MIXED_VTABLE).cast::<u8>().add(0x10)
    };
    let obj = cb.add(0x10);
    let g = Guard(Some(|| crate::cxx::operator_delete(cb, size)));
    if dict {
        dictionary_c1(obj, this, col);
    } else {
        lst_mixed_c1(obj, this, col);
    }
    g.disarm();
    hook_weak_this(cb, obj.add(0xb8));
    (*ret)[0] = obj;
    (*ret)[1] = cb;
}

/// `DictionaryPtr Obj::get_dictionary_ptr(ColKey) const`:
/// `std::make_shared<Dictionary>(get_dictionary(col_key))` (the copy
/// constructor, then `enable_shared_from_this`; the temporary goes last).
#[export_name = "_ZNK5realm3Obj18get_dictionary_ptrENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_dictionary_ptr(ret: *mut [*mut u8; 2], this: *const Obj, col: i64) -> *mut [*mut u8; 2] {
    let mut tmp = DictionaryBuf::new();
    get_dictionary(tmp.ptr(), this, col);
    tmp.armed = true;
    let size = 0x10 + DICT_SIZE;
    let cb = crate::cxx::operator_new(size);
    *fld::<u64>(cb, 8) = 0x0000_0001_0000_0001;
    *fld::<*const u8>(cb, 0) = (&raw const SP_DICTIONARY_VTABLE).cast::<u8>().add(0x10);
    let obj = cb.add(0x10);
    let g = Guard(Some(|| crate::cxx::operator_delete(cb, size)));
    crate::dictionary::copy_construct(obj, tmp.ptr());
    g.disarm();
    hook_weak_this(cb, obj.add(0xb8));
    (*ret)[0] = obj;
    (*ret)[1] = cb;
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
    make_shared_collection(ret, this, col, !m_is(&val, MT_LIST));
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
            dictionary_get(&mut r, d, path_key_mixed(path_elem));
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
            let ndx = lst_mixed_find_index(l, index);
            if ndx != usize::MAX {
                lst_mixed_do_get(&mut r, l, ndx, c"get()".as_ptr().cast());
                pe.set_index(ndx);
            }
        } else {
            let d = as_dictionary(c);
            let ndx = dictionary_find_index(d, index);
            if ndx != usize::MAX {
                dictionary_get_any(&mut r, d, ndx);
                let mut k = mixed_null();
                dictionary_get_key(&mut k, d, ndx);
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
        let p = crate::cxx::operator_new(LNKLST_SIZE);
        core::ptr::write_bytes(p, 0, LNKLST_SIZE);
        let vt = (&raw const lt::LNKLST_VTABLE).cast::<u8>();
        *fld::<*const u8>(p, 0) = vt.add(0x10);
        *fld::<*const u8>(p, 8) = vt.add(0x1d8);
        let g = Guard(Some(|| {
            lt::realm_rs_lt_ocb_lst_d2(p);
            crate::cxx::operator_delete(p, LNKLST_SIZE);
        }));
        lt::lst_objkey_c1(p.add(0x28), col);
        g.disarm();
        let g = Guard(Some(|| {
            let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(p, VS_D0));
            d0(p);
        }));
        lt::cbi_lst_set_owner(p.add(0x28), this.cast(), col);
        g.disarm();
        *ret = p.add(8);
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
        let mut d = DictionaryBuf::new();
        get_dictionary(d.ptr(), this, col);
        d.armed = true;
        let p = crate::cxx::operator_new(DLV_SIZE);
        let g = Guard(Some(|| crate::cxx::operator_delete(p, DLV_SIZE)));
        dlv_c1(p, d.ptr());
        g.disarm();
        *ret = p.add(L::DictionaryLinkValues_OBJLIST_BASE);
    } else {
        *ret = core::ptr::null_mut();
    }
    let _ = SET_COL;
    ret
}
