//! `Transaction::import_copy_of` for every accessor kind.
//!
//! `LnkLst()`, `LnkSet()`, `LnkLst(const Obj&, ColKey)` (inside the inline
//! `Obj::get_linklist_ptr`) and `LnkSet(const Obj&, ColKey)` (inside
//! `Obj::get_linkset_ptr`) have no out-of-line copy anywhere in the archive:
//! they are mirrored store by store from the oracle's object code. The
//! `ObjCollectionBase` vector and the `Lst`/`Set` members end up exactly as the
//! C++ constructors leave them; `Lst<ObjKey>(ColKey)` and
//! `check_column_type<ObjKey>` are out-of-line and called.
//!
//! If one of the called constructors throws, the C++ runs the member
//! destructors of the half-built object before freeing it; those members are
//! still empty at that point (no heap, no registrations), so here only the
//! storage is freed.

use super::{fld, group_get_table, TableRef};
use crate::abi::layout as L;
use crate::cxx::{operator_new, PendingException};
use core::ptr::null_mut;

const OBJ_WORDS: usize = L::Obj_SIZE / 8;
type Obj = [u64; OBJ_WORDS];
/// The bytes of `Obj` its copy constructor copies (the trailing padding after
/// the last `bool` is not).
const OBJ_COPY_BYTES: usize = 0x3d;

const LNKLST_SIZE: usize = L::LnkLst_SIZE;
const LNKSET_SIZE: usize = 0xf0;
const _: () = assert!(LNKLST_SIZE == 0xe8);

/// `LnkLst`: `ObjCollectionBase<LstBase>` vptrs at 0 / 8 (the `ObjList`
/// base), the unresolved-index vector at 0x10, `Lst<ObjKey> m_list` at 0x28.
const LL_LIST: usize = 0x28;
/// `Lst<ObjKey>` members: `m_obj_mem` 0x30, `m_index` 0x80, `m_col_key` 0x88,
/// the `ObjCollectionParent` subobject 0x10, `m_parent` 0xa8, `m_alloc` 0xb0.
const LST_OCP: usize = 0x10;
const LST_OBJ: usize = 0x30;
const LST_INDEX: usize = 0x80;
const LST_COL: usize = 0x88;
const LST_PARENT: usize = 0xa8;
const LST_ALLOC: usize = 0xb0;
/// `LnkSet`: vptrs at 0 / 0x10, `Set<ObjKey> m_set` at 0x30.
const LS_SET: usize = 0x30;
/// `Set<ObjKey>` members (relative to `m_set`).
const SET_OCP: usize = 0x18;
const SET_OBJ: usize = 0x38;
const SET_INDEX: usize = 0x88;
const SET_COL: usize = 0x90;
const SET_NULLABLE: usize = 0xac;
const SET_PARENT: usize = 0xb0;
const SET_ALLOC: usize = 0xb8;
const _: () = assert!(LS_SET + SET_ALLOC + 8 == LNKSET_SIZE && LL_LIST + LST_ALLOC + 16 == LNKLST_SIZE);

/// `ColKey` attribute bits: `col_attr_Set` (bit 29), `col_attr_Nullable`'s
/// position as `Set<T>` reads it (bit 26).
const COL_ATTR_SET: i64 = 0x2000_0000;
const COL_NULLABLE_SHIFT: u32 = 26;

extern "C" {
    #[link_name = "_ZTVN5realm6LnkLstE"]
    static LNKLST_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm6LnkSetE"]
    static LNKSET_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3LstINS_6ObjKeyEEE"]
    static LST_OBJKEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_6ObjKeyEEE"]
    static SET_OBJKEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19ObjCollectionParentE"]
    static OCP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static INVALID_ARGUMENT_TI: u8;
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, n: usize);
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_d1(this: *mut u8);
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm3Obj8is_validEv"]
    fn obj_is_valid(obj: *const u8) -> bool;
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRefptEv"]
    fn const_table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm11ClusterTree8is_validENS_6ObjKeyE"]
    fn cluster_tree_is_valid(tree: *const u8, key: i64) -> bool;
    #[link_name = "_ZNK5realm11ClusterTree3getENS_6ObjKeyE"]
    fn cluster_tree_get(ret: *mut Obj, tree: *const u8, key: i64) -> *mut Obj;
    #[link_name = "_ZN5realm3LstINS_6ObjKeyEEC1ENS_6ColKeyE"]
    fn lst_objkey_c1(this: *mut u8, col: i64);
    #[link_name = "_ZN5realm17check_column_typeINS_6ObjKeyEEEvNS_6ColKeyE"]
    fn check_column_type_objkey(col: i64);
    #[link_name = "_ZNK5realm3Obj11build_indexENS_6ColKeyE"]
    fn obj_build_index(obj: *const u8, col: i64) -> u64;
    #[link_name = "_ZNK5realm3Obj9get_allocEv"]
    fn obj_get_alloc(obj: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj16get_listbase_ptrENS_6ColKeyE"]
    fn obj_get_listbase_ptr(ret: *mut *mut u8, obj: *const u8, col: i64) -> *mut *mut u8;
    #[link_name = "_ZNK5realm3Obj15get_setbase_ptrENS_6ColKeyE"]
    fn obj_get_setbase_ptr(ret: *mut *mut u8, obj: *const u8, col: i64) -> *mut *mut u8;
    #[link_name = "_ZNK5realm3Obj22get_linkcollection_ptrENS_6ColKeyE"]
    fn obj_get_linkcollection_ptr(ret: *mut *mut u8, obj: *const u8, col: i64) -> *mut *mut u8;
    #[link_name = "_ZNK5realm3Obj18get_collection_ptrERKSt6vectorINS_11PathElementESaIS2_EE"]
    fn obj_get_collection_ptr(ret: *mut [*mut u8; 2], obj: *const u8, path: *const u8) -> *mut [*mut u8; 2];
    #[link_name = "_ZNSt6vectorIN5realm11PathElementESaIS1_EED1Ev"]
    fn path_vector_d1(v: *mut u8);
    #[link_name = "_ZN5realm5QueryC1EPKS0_PNS_11TransactionENS_13PayloadPolicyE"]
    fn query_c1_handover(this: *mut u8, src: *const u8, tr: *mut u8, policy: i32);
    #[link_name = "_ZN5realm9TableViewC1ERS0_PNS_11TransactionENS_13PayloadPolicyE"]
    fn table_view_c1_handover(this: *mut u8, src: *mut u8, tr: *mut u8, policy: i32);
    #[link_name = "_ZN5realm15InvalidArgumentC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn invalid_argument_c1(this: *mut u8, code: i32, len: usize, msg: *const u8);
}

/// `ObjCollectionBase` virtuals.
const CB_GET_OBJ: usize = L::CollectionBase_get_obj_VSLOT;
const CB_GET_COL_KEY: usize = L::CollectionBase_get_col_key_VSLOT;
const CB_GET_SHORT_PATH: usize = L::CollectionBase_get_short_path_VSLOT;
const OL_GET_OWNING_OBJ: usize = L::ObjList_get_owning_obj_VSLOT;
const OL_GET_OWNING_COL_KEY: usize = OL_GET_OWNING_OBJ + 8;
const _: () = assert!(CB_GET_OBJ == 0xa8 && CB_GET_COL_KEY == 0xb0 && CB_GET_SHORT_PATH == 0x48 && OL_GET_OWNING_OBJ == 0x58);

const QUERY_SIZE: usize = 0x88;
const TABLE_VIEW_SIZE: usize = 0x180;

#[inline]
unsafe fn vt(base: *const [*const u8; 0], off: usize) -> *const u8 {
    base.cast::<u8>().add(off)
}

#[inline]
unsafe fn vcall<R>(obj: *const u8, slot: usize) -> unsafe extern "C-unwind" fn(*const u8) -> R {
    core::mem::transmute(super::vfn(obj, slot))
}

/// `Obj::operator bool()` as inlined here: either word of the `TableRef`.
#[inline]
fn obj_truthy(o: &Obj) -> bool {
    o[0] != 0 || o[1] != 0
}

/// `Obj()`
fn null_obj() -> Obj {
    let mut o = [0u64; OBJ_WORDS];
    o[2] = u64::MAX; // m_key
    o[5] = u64::MAX; // m_row_ndx
    o[6] = u64::MAX; // m_storage_version
    o
}

/// Frees a `new`-ed object if its construction unwinds.
struct NewGuard(*mut u8, usize);
impl NewGuard {
    fn release(self) -> *mut u8 {
        let p = self.0;
        core::mem::forget(self);
        p
    }
}
impl Drop for NewGuard {
    fn drop(&mut self) {
        unsafe { operator_delete_sized(self.0, self.1) }
    }
}

/// `Obj Transaction::import_copy_of(const Obj& original)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn import_copy_of_obj(ret: *mut Obj, this: *mut u8, original: *const Obj) -> *mut Obj {
    if obj_truthy(&*original) && obj_is_valid(original.cast()) {
        let orig_table = TableRef { table: (*original)[0] as *mut u8, version: (*original)[1] };
        let tk = *fld::<u32>(table_ref_arrow(&orig_table), L::Table_m_key);
        let rk = (*original)[2] as i64;
        let table = group_get_table(this, tk);
        let t = table_ref_arrow(&table);
        // table->is_valid(rk)
        if rk != L::ObjKey_null_value && cluster_tree_is_valid(t.add(L::Table_m_clusters), rk) {
            let t = table_ref_arrow(&table);
            cluster_tree_get(ret, t.add(L::Table_m_clusters), rk);
            return ret;
        }
    }
    *ret = null_obj();
    ret
}

/// `TableRef Transaction::import_copy_of(ConstTableRef original)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn import_copy_of_table(this: *mut u8, table: *mut u8, version: u64) -> TableRef {
    let orig = TableRef { table, version };
    let tk = *fld::<u32>(const_table_ref_arrow(&orig), L::Table_m_key);
    group_get_table(this, tk)
}

/// The stores of the inline `LnkLst()` into zeroed storage at `p`.
unsafe fn lnklst_default_at(p: *mut u8) {
    core::ptr::write_bytes(p, 0, LNKLST_SIZE);
    *fld::<*const u8>(p, 0) = vt(&raw const LNKLST_VTABLE, 0x10);
    *fld::<*const u8>(p, 8) = vt(&raw const LNKLST_VTABLE, 0x1d8);
    *fld::<*const u8>(p, LL_LIST) = vt(&raw const LST_OBJKEY_VTABLE, 0x10);
    *fld::<*const u8>(p, LL_LIST + 8) = vt(&raw const LST_OBJKEY_VTABLE, 0x1a0);
    *fld::<*const u8>(p, LL_LIST + LST_OCP) = vt(&raw const OCP_VTABLE, 0x10);
    *fld::<i64>(p, LL_LIST + LST_OBJ + 16) = L::ObjKey_null_value;
    *fld::<u64>(p, LL_LIST + LST_OBJ + 40) = u64::MAX;
    *fld::<u64>(p, LL_LIST + LST_OBJ + 48) = u64::MAX;
    *fld::<i64>(p, LL_LIST + LST_COL) = i64::MAX;
}

/// The inline `LnkLst(const Obj& owner, ColKey col_key)` at `p`.
unsafe fn lnklst_construct_at(p: *mut u8, owner: &Obj, col: i64) {
    *fld::<*const u8>(p, 0) = vt(&raw const LNKLST_VTABLE, 0x10);
    *fld::<*const u8>(p, 8) = vt(&raw const LNKLST_VTABLE, 0x1d8);
    *fld::<[u64; 3]>(p, 0x10) = [0; 3];
    lst_objkey_c1(p.add(LL_LIST), col);
    *fld::<*mut u8>(p, LL_LIST + LST_PARENT) = p.add(LL_LIST + LST_OCP);
    core::ptr::copy_nonoverlapping(owner.as_ptr().cast::<u8>(), p.add(LL_LIST + LST_OBJ), OBJ_COPY_BYTES);
    *fld::<u64>(p, LL_LIST + LST_INDEX) = obj_build_index(owner.as_ptr().cast(), col);
    if obj_truthy(owner) {
        *fld::<*mut u8>(p, LL_LIST + LST_ALLOC) = obj_get_alloc(owner.as_ptr().cast());
    }
}

/// The stores of the inline `LnkSet()` into storage at `p`.
unsafe fn lnkset_default_at(p: *mut u8) {
    core::ptr::write_bytes(p, 0, LNKSET_SIZE);
    *fld::<i64>(p, LS_SET + SET_OBJ + 16) = L::ObjKey_null_value;
    *fld::<*const u8>(p, 0) = vt(&raw const LNKSET_VTABLE, 0x10);
    *fld::<*const u8>(p, 0x10) = vt(&raw const LNKSET_VTABLE, 0x1b0);
    *fld::<*const u8>(p, LS_SET + SET_OCP) = vt(&raw const OCP_VTABLE, 0x10);
    *fld::<i64>(p, LS_SET + SET_COL) = i64::MAX;
    *fld::<*const u8>(p, LS_SET) = vt(&raw const SET_OBJKEY_VTABLE, 0x10);
    *fld::<*const u8>(p, LS_SET + 0x10) = vt(&raw const SET_OBJKEY_VTABLE, 0x168);
    *fld::<u64>(p, LS_SET + SET_OBJ + 40) = u64::MAX;
    *fld::<u64>(p, LS_SET + SET_OBJ + 48) = u64::MAX;
}

#[cold]
unsafe fn throw_property_not_a_set() -> ! {
    unsafe extern "C" fn d1(p: *mut u8) {
        invalid_argument_d1(p)
    }
    let pe = PendingException::new(L::InvalidArgument_SIZE);
    let msg = b"Property not a set";
    invalid_argument_c1(pe.ptr(), crate::error_codes::code::TypeMismatch, msg.len(), msg.as_ptr());
    pe.throw(&raw const INVALID_ARGUMENT_TI, d1)
}

/// The inline `LnkSet(const Obj& owner, ColKey col_key)` at `p`.
unsafe fn lnkset_construct_at(p: *mut u8, owner: &Obj, col: i64) {
    let s = p.add(LS_SET);
    *fld::<u64>(p, 8) = 0;
    *fld::<u64>(p, 0x18) = 0;
    *fld::<u64>(p, 0x20) = 0;
    *fld::<u64>(p, 0x28) = 0;
    *fld::<*const u8>(p, 0) = vt(&raw const LNKSET_VTABLE, 0x10);
    *fld::<*const u8>(p, 0x10) = vt(&raw const LNKSET_VTABLE, 0x1b0);
    *fld::<*const u8>(s, SET_OCP) = vt(&raw const OCP_VTABLE, 0x10);
    // the Obj member, default-constructed
    *fld::<[u64; 2]>(s, SET_OBJ + 32) = [0, u64::MAX];
    *fld::<u8>(s, SET_NULLABLE) = ((col as u64 >> COL_NULLABLE_SHIFT) & 1) as u8;
    *fld::<u64>(s, 8) = 0;
    *fld::<u64>(s, SET_OBJ) = 0;
    *fld::<u64>(s, SET_OBJ + 8) = 0;
    *fld::<i64>(s, SET_OBJ + 16) = L::ObjKey_null_value;
    *fld::<u64>(s, SET_OBJ + 24) = 0;
    *fld::<u64>(s, SET_OBJ + 48) = u64::MAX;
    *fld::<u32>(s, SET_OBJ + 56) = 0;
    *fld::<u8>(s, SET_OBJ + 60) = 0;
    *fld::<u64>(s, 0x20) = 0;
    *fld::<u64>(s, 0x28) = 0;
    *fld::<u8>(s, 0x30) = 0;
    *fld::<u64>(s, SET_INDEX) = 0;
    *fld::<i64>(s, SET_COL) = col;
    *fld::<u32>(s, 0xa8) = 0;
    *fld::<*const u8>(s, 0) = vt(&raw const SET_OBJKEY_VTABLE, 0x10);
    *fld::<*const u8>(s, 0x10) = vt(&raw const SET_OBJKEY_VTABLE, 0x168);
    *fld::<[u64; 2]>(s, 0x78) = [0, 0];
    *fld::<[u64; 2]>(s, 0x98) = [0, 0];
    *fld::<[u64; 2]>(s, SET_PARENT) = [0, 0];
    if col & COL_ATTR_SET == 0 {
        throw_property_not_a_set();
    }
    check_column_type_objkey(col);
    *fld::<*mut u8>(s, SET_PARENT) = s.add(SET_OCP);
    core::ptr::copy_nonoverlapping(owner.as_ptr().cast::<u8>(), s.add(SET_OBJ), OBJ_COPY_BYTES);
    *fld::<u64>(s, SET_INDEX) = obj_build_index(owner.as_ptr().cast(), col);
    if obj_truthy(owner) {
        *fld::<*mut u8>(s, SET_ALLOC) = obj_get_alloc(owner.as_ptr().cast());
    }
}

/// `LnkLst Transaction::import_copy_of(const LnkLst& original)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_6LnkLstE"]
pub unsafe extern "C-unwind" fn import_copy_of_lnklst(ret: *mut u8, this: *mut u8, original: *const u8) -> *mut u8 {
    let mut obj = null_obj();
    import_copy_of_obj(&mut obj, this, original.add(LL_LIST + LST_OBJ).cast());
    if obj_truthy(&obj) {
        let ck = *fld::<i64>(original, LL_LIST + LST_COL);
        // obj.get_linklist(ck)
        lnklst_construct_at(ret, &obj, ck);
    } else {
        lnklst_default_at(ret);
    }
    ret
}

/// `LstBasePtr Transaction::import_copy_of(const LstBase& original)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_7LstBaseE"]
pub unsafe extern "C-unwind" fn import_copy_of_lstbase(ret: *mut *mut u8, this: *mut u8, original: *const u8) -> *mut *mut u8 {
    let mut obj = null_obj();
    let o: *const Obj = vcall::<*const Obj>(original, CB_GET_OBJ)(original);
    import_copy_of_obj(&mut obj, this, o);
    if obj_truthy(&obj) {
        let ck = vcall::<i64>(original, CB_GET_COL_KEY)(original);
        obj_get_listbase_ptr(ret, obj.as_ptr().cast(), ck);
    } else {
        *ret = null_mut();
    }
    ret
}

/// `SetBasePtr Transaction::import_copy_of(const SetBase& original)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_7SetBaseE"]
pub unsafe extern "C-unwind" fn import_copy_of_setbase(ret: *mut *mut u8, this: *mut u8, original: *const u8) -> *mut *mut u8 {
    let mut obj = null_obj();
    let o: *const Obj = vcall::<*const Obj>(original, CB_GET_OBJ)(original);
    import_copy_of_obj(&mut obj, this, o);
    if obj_truthy(&obj) {
        let ck = vcall::<i64>(original, CB_GET_COL_KEY)(original);
        obj_get_setbase_ptr(ret, obj.as_ptr().cast(), ck);
    } else {
        *ret = null_mut();
    }
    ret
}

/// `CollectionBasePtr Transaction::import_copy_of(const CollectionBase& original)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn import_copy_of_collection(
    ret: *mut [*mut u8; 2],
    this: *mut u8,
    original: *const u8,
) -> *mut [*mut u8; 2] {
    let mut obj = null_obj();
    let o: *const Obj = vcall::<*const Obj>(original, CB_GET_OBJ)(original);
    import_copy_of_obj(&mut obj, this, o);
    if obj_truthy(&obj) {
        // auto path = original.get_short_path();
        struct Path([u64; 3]);
        impl Drop for Path {
            fn drop(&mut self) {
                unsafe { path_vector_d1(self.0.as_mut_ptr().cast()) }
            }
        }
        // The callee constructs the vector in place (NRVO) and destroys it itself
        // if it unwinds, so the guard is armed only once the call has returned.
        let mut raw = core::mem::MaybeUninit::<[u64; 3]>::uninit();
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
            core::mem::transmute(super::vfn(original, CB_GET_SHORT_PATH));
        f(raw.as_mut_ptr().cast(), original);
        let path = Path(raw.assume_init());
        // static_pointer_cast<CollectionBase>: Collection is CollectionBase's primary base
        obj_get_collection_ptr(ret, obj.as_ptr().cast(), path.0.as_ptr().cast());
    } else {
        *ret = [null_mut(); 2];
    }
    ret
}

/// `LnkLstPtr Transaction::import_copy_of(const LnkLstPtr& original)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKSt10unique_ptrINS_6LnkLstESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn import_copy_of_lnklst_ptr(ret: *mut *mut u8, this: *mut u8, original: *const *mut u8) -> *mut *mut u8 {
    let orig = *original;
    if orig.is_null() {
        *ret = null_mut();
        return ret;
    }
    let mut obj = null_obj();
    import_copy_of_obj(&mut obj, this, orig.add(LL_LIST + LST_OBJ).cast());
    if obj_truthy(&obj) {
        let ck = *fld::<i64>(*original, LL_LIST + LST_COL);
        // obj.get_linklist_ptr(ck): std::make_unique<LnkLst>(obj, ck)
        let g = NewGuard(operator_new(LNKLST_SIZE), LNKLST_SIZE);
        lnklst_construct_at(g.0, &obj, ck);
        *ret = g.release();
    } else {
        let p = operator_new(LNKLST_SIZE);
        *ret = p;
        lnklst_default_at(p);
    }
    ret
}

/// `LnkSetPtr Transaction::import_copy_of(const LnkSetPtr& original)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKSt10unique_ptrINS_6LnkSetESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn import_copy_of_lnkset_ptr(ret: *mut *mut u8, this: *mut u8, original: *const *mut u8) -> *mut *mut u8 {
    let orig = *original;
    if orig.is_null() {
        *ret = null_mut();
        return ret;
    }
    let mut obj = null_obj();
    import_copy_of_obj(&mut obj, this, orig.add(LS_SET + SET_OBJ).cast());
    if obj_truthy(&obj) {
        let ck = *fld::<i64>(*original, LS_SET + SET_COL);
        // obj.get_linkset_ptr(ck): std::make_unique<LnkSet>(obj, ck)
        let g = NewGuard(operator_new(LNKSET_SIZE), LNKSET_SIZE);
        lnkset_construct_at(g.0, &obj, ck);
        *ret = g.release();
    } else {
        let p = operator_new(LNKSET_SIZE);
        *ret = p;
        lnkset_default_at(p);
    }
    ret
}

/// `LinkCollectionPtr Transaction::import_copy_of(const LinkCollectionPtr& original)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKSt10unique_ptrINS_7ObjListESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn import_copy_of_obj_list_ptr(
    ret: *mut *mut u8,
    this: *mut u8,
    original: *const *mut u8,
) -> *mut *mut u8 {
    let orig = *original;
    if orig.is_null() {
        *ret = null_mut();
        return ret;
    }
    let mut owning = null_obj();
    let f: unsafe extern "C-unwind" fn(*mut Obj, *const u8) -> *mut Obj =
        core::mem::transmute(super::vfn(orig, OL_GET_OWNING_OBJ));
    f(&mut owning, orig);
    let mut obj = null_obj();
    import_copy_of_obj(&mut obj, this, &owning);
    if obj_truthy(&obj) {
        let orig = *original;
        let ck = vcall::<i64>(orig, OL_GET_OWNING_COL_KEY)(orig);
        obj_get_linkcollection_ptr(ret, obj.as_ptr().cast(), ck);
    } else {
        // some empty collection where size() == 0: an LnkLst, as its ObjList base
        let p = operator_new(LNKLST_SIZE);
        lnklst_default_at(p);
        *ret = p.add(8);
    }
    ret
}

/// `std::unique_ptr<Query> Transaction::import_copy_of(Query& query, PayloadPolicy policy)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERNS_5QueryENS_13PayloadPolicyE"]
pub unsafe extern "C-unwind" fn import_copy_of_query(ret: *mut *mut u8, this: *mut u8, query: *mut u8, policy: i32) -> *mut *mut u8 {
    // query.clone_for_handover(this, policy): make_unique<Query>(&query, this, policy)
    let g = NewGuard(operator_new(QUERY_SIZE), QUERY_SIZE);
    query_c1_handover(g.0, query, this, policy);
    *ret = g.release();
    ret
}

/// `std::unique_ptr<TableView> Transaction::import_copy_of(TableView& tv, PayloadPolicy policy)`
#[export_name = "_ZN5realm11Transaction14import_copy_ofERNS_9TableViewENS_13PayloadPolicyE"]
pub unsafe extern "C-unwind" fn import_copy_of_table_view(ret: *mut *mut u8, this: *mut u8, tv: *mut u8, policy: i32) -> *mut *mut u8 {
    let g = NewGuard(operator_new(TABLE_VIEW_SIZE), TABLE_VIEW_SIZE);
    table_view_c1_handover(g.0, tv, this, policy);
    *ret = g.release();
    ret
}
