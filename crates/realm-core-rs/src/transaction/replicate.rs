//! `Transaction::replicate` / `Transaction::copy_to` and the anonymous helpers
//! behind them (`get_col_info`, `add_list_to_repl`, `add_dictionary_to_repl`,
//! `generate_properties_for_obj`).
//!
//! The heap sequence follows the oracle's object code, because objects created
//! here can be written before a compaction: the `ColInfo` vectors grow by
//! libstdc++'s `_M_realloc_insert` rule, the `update_embedded` lambda is one
//! `new(0x20)` made after `get_col_info(embedded_table)`, and a dictionary key
//! becomes a `PathElement` string by `std::string(const char*, size_t)`.
//!
//! The oracle inlines `Lst<Mixed>(obj, col)` and `Dictionary(obj, col)` here;
//! both are mirrored store by store around their out-of-line pieces
//! (`CollectionBaseImpl<LstBase>::set_owner`, `Dictionary(ColKey, uint8_t)`,
//! `Dictionary::get_key_type`). `Table::get_object` is inlined there as
//! `ClusterNode::get` + `ClusterTree::get_table_ref` + `Obj(...)`, and so it is
//! here. Where GCC speculatively devirtualised the `update_embedded` call, the
//! call goes through the vtable here; the body is the same function.

use super::{fld, for_each_table_key, group_get_table, vfn, TableRef};
use crate::abi::layout as L;
use crate::array_string_short::StringData;
use crate::cxx::{operator_new, PendingException};
use crate::table_view::ClusterState;
use core::ptr::null_mut;

// ---------------------------------------------------------------------------
// ABI pieces
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Mixed([u64; 3]);
const _: () = assert!(core::mem::size_of::<Mixed>() == L::Mixed_SIZE && L::Mixed_m_type == 0);
impl Mixed {
    const NULL: Mixed = Mixed([0; 3]);
    fn ty(&self) -> u32 {
        self.0[0] as u32
    }
    /// `Mixed{0, CollectionType::...}`: the type word and a zero payload.
    fn collection(ty: u32) -> Mixed {
        Mixed([ty as u64, 0, 0])
    }
}
/// `Mixed::m_type` values (`DataType + 1`).
const MIXED_LIST: u32 = 0x14;
const MIXED_DICTIONARY: u32 = 0x16;

const OBJ_WORDS: usize = L::Obj_SIZE / 8;
pub(crate) type Obj = [u64; OBJ_WORDS];
const OBJ_COPY_BYTES: usize = 0x3d;

/// `ColKey` attribute bits.
const COL_ATTR_LIST: i64 = 0x0800_0000;
const COL_ATTR_DICTIONARY: i64 = 0x1000_0000;
const COL_ATTR_SET: i64 = 0x2000_0000;
const COL_NULL: i64 = i64::MAX;
const COL_TYPE_MASK: i64 = 0x3f_0000;
const COL_TYPE_MIXED: i64 = 0x6_0000;

const TABLE_TYPE_EMBEDDED: u8 = 1;

/// `Replication` virtuals.
const R_ADD_CLASS: usize = L::Replication_add_class_VSLOT;
const R_ADD_CLASS_WITH_PK: usize = L::Replication_add_class_with_primary_key_VSLOT;
const R_INSERT_COLUMN: usize = 0x30;
const R_SET: usize = 0x50;
const R_LIST_INSERT: usize = 0x60;
const R_LIST_CLEAR: usize = 0x78;
const R_SET_INSERT: usize = L::Replication_set_insert_VSLOT;
const R_DICTIONARY_INSERT: usize = 0x98;
const R_CREATE_OBJECT_WITH_PK: usize = 0xc0;
const _: () = assert!(R_ADD_CLASS == 0x10 && R_ADD_CLASS_WITH_PK == 0x18 && R_SET_INSERT == 0x80);
/// `_impl::instr_Set`, `Replication::set`'s default `variant`.
const INSTR_SET: i32 = 0xd;

/// `CollectionBase` virtuals.
const CB_SIZE: usize = L::CollectionBase_size_VSLOT;
const CB_GET_ANY: usize = L::CollectionBase_get_any_VSLOT;
const CB_GET_DICTIONARY: usize = 0xe8;
const CB_GET_LIST: usize = 0xf0;
const _: () = assert!(CB_SIZE == 0x10 && CB_GET_ANY == 0x18);
const D0_VSLOT: usize = 8;

const PATH_ELEMENT_SIZE: usize = L::PathElement_SIZE;
const PE_TYPE: usize = L::PathElement_m_type;
const PE_TYPE_KEY: i32 = L::PathElement_Type_key;
const PE_TYPE_INDEX: i32 = 2;
const _: () = assert!(PATH_ELEMENT_SIZE == 40 && PE_TYPE == 32 && PE_TYPE_KEY == 1 && L::PathElement_int_val == 0);

pub(crate) const LST_MIXED_SIZE: usize = 0xe0;
pub(crate) const DICTIONARY_SIZE: usize = L::Dictionary_SIZE;
/// `CollectionBaseImpl` members shared by both inline constructors.
const CBI_OCP: usize = 0x10;
const CBI_OBJ: usize = 0x30;
const CBI_INDEX: usize = 0x80;
const CBI_COL: usize = 0x88;
const CBI_PARENT: usize = 0xa8;
const CBI_ALLOC: usize = 0xb0;

const ITER_SIZE: usize = L::ClusterTreeIterator_SIZE;
const ITER_LEAF: usize = L::ClusterTreeIterator_m_leaf;
const ITER_KEY: usize = L::ClusterTreeIterator_m_key;
const _: () = assert!(ITER_SIZE == 0x150 && ITER_LEAF == 0x10 && ITER_KEY == 0xf0);

/// The release build's `number_of_objects_to_create_before_committing`.
const OBJECTS_PER_COMMIT: i32 = 1000;

extern "C" {
    #[link_name = "_ZTVN5realm3LstINS_5MixedEEE"]
    static LST_MIXED_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19ObjCollectionParentE"]
    static OCP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm5_impl15CopyReplicationE"]
    static COPY_REPLICATION_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm5_impl23TransactLogBufferStreamE"]
    static TRANSACT_LOG_BUFFER_STREAM_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, n: usize);
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm13ConstTableRefptEv"]
    fn const_table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRefdeEv"]
    fn const_table_ref_deref(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRefcvbEv"]
    fn const_table_ref_bool(r: *const TableRef) -> bool;
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZN5realm9Allocator20get_instance_versionEv"]
    fn allocator_get_instance_version(this: *const u8) -> u64;
    #[link_name = "_ZNK5realm4Spec7get_keyEm"]
    fn spec_get_key(spec: *const u8, ndx: usize) -> i64;
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    fn table_get_opposite_table(t: *const u8, col: i64) -> TableRef;
    #[link_name = "_ZNK5realm5Table8get_nameEv"]
    fn table_get_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    fn table_get_primary_key_column(t: *const u8) -> i64;
    #[link_name = "_ZNK5realm5Table5beginEv"]
    fn table_begin(ret: *mut u8, t: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm5Table3endEv"]
    fn table_end(ret: *mut u8, t: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm11ClusterTree8IteratorptEv"]
    fn ct_iterator_arrow(it: *const u8) -> *const Obj;
    #[link_name = "_ZN5realm11ClusterTree8IteratorppEv"]
    fn ct_iterator_inc(it: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm7ClusterD1Ev"]
    fn cluster_d1(c: *mut u8);
    #[link_name = "_ZNK5realm11ClusterNode3getENS_6ObjKeyERNS0_5StateE"]
    fn cluster_node_get(node: *const u8, key: i64, st: *mut ClusterState);
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    fn cluster_tree_get_table_ref(tree: *const u8) -> TableRef;
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_c1(this: *mut Obj, t: *mut u8, ver: u64, addr: *mut u8, r: u64, key: i64, row: usize);
    #[link_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
    fn obj_get_any_raw(ret: *mut crate::array_mixed::Mixed, obj: *const u8, col: i64);
    #[link_name = "_ZNK5realm3Obj16get_listbase_ptrENS_6ColKeyE"]
    fn obj_get_listbase_ptr(ret: *mut *mut u8, obj: *const Obj, col: i64) -> *mut *mut u8;
    #[link_name = "_ZNK5realm3Obj15get_setbase_ptrENS_6ColKeyE"]
    fn obj_get_setbase_ptr(ret: *mut *mut u8, obj: *const Obj, col: i64) -> *mut *mut u8;
    #[link_name = "_ZNK5realm3Obj14get_dictionaryENS_6ColKeyE"]
    fn obj_get_dictionary(ret: *mut u8, obj: *const Obj, col: i64) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj11build_indexENS_6ColKeyE"]
    fn obj_build_index(obj: *const Obj, col: i64) -> u64;
    #[link_name = "_ZNK5realm3Obj9get_allocEv"]
    fn obj_get_alloc(obj: *const Obj) -> *mut u8;
    #[link_name = "_ZN5realm10DictionaryC1ENS_6ColKeyEh"]
    fn dictionary_c1(this: *mut u8, col: i64, level: u8);
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZN5realm10Dictionary12get_key_typeEv"]
    fn dictionary_get_key_type(this: *mut u8) -> i32;
    #[link_name = "_ZNK5realm10Dictionary4sizeEv"]
    fn dictionary_size(this: *const u8) -> usize;
    #[link_name = "_ZNK5realm10Dictionary8get_pairEm"]
    fn dictionary_get_pair(ret: *mut [Mixed; 2], this: *const u8, ndx: usize) -> *mut [Mixed; 2];
    #[link_name = "_ZNK5realm10Dictionary8get_listERKNS_11PathElementE"]
    fn dictionary_get_list(ret: *mut [*mut u8; 2], this: *const u8, pe: *const u8) -> *mut [*mut u8; 2];
    #[link_name = "_ZNK5realm10Dictionary14get_dictionaryERKNS_11PathElementE"]
    fn dictionary_get_dictionary(ret: *mut [*mut u8; 2], this: *const u8, pe: *const u8) -> *mut [*mut u8; 2];
    #[link_name = "_ZN5realm18CollectionBaseImplINS_7LstBaseEE9set_ownerERKNS_3ObjENS_6ColKeyE"]
    fn lstbase_impl_set_owner(this: *mut u8, obj: *const Obj, col: i64);
    #[link_name = "_ZN5realm3LstINS_5MixedEED1Ev"]
    fn lst_mixed_d1(this: *mut u8);
    #[link_name = "_ZN5realm17check_column_typeINS_5MixedEEEvNS_6ColKeyE"]
    fn check_column_type_mixed(col: i64);
    #[link_name = "_ZN5realm5Group24table_name_to_class_nameENS_10StringDataE"]
    fn group_table_name_to_class_name(data: *const u8, size: usize) -> StringData;
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(out: *mut u8, fmt: *const u8, list: *const u8, len: usize);
    #[link_name = "_ZN5realm5_impl15CopyReplicationD1Ev"]
    fn copy_replication_d1(this: *mut u8);
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(msg: *const u8) -> !;
}

#[inline]
unsafe fn vt(base: *const [*const u8; 0], off: usize) -> *const u8 {
    base.cast::<u8>().add(off)
}

const _: () = assert!(core::mem::size_of::<crate::array_mixed::Mixed>() == L::Mixed_SIZE);
/// `Obj::get_any(col)`
unsafe fn obj_get_any(ret: *mut Mixed, obj: *const Obj, col: i64) {
    obj_get_any_raw(ret.cast(), obj.cast(), col)
}

#[inline]
fn obj_truthy(o: &Obj) -> bool {
    o[0] != 0 || o[1] != 0
}

unsafe fn delete_virtual(p: *mut u8) {
    if !p.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(p, D0_VSLOT));
        f(p);
    }
}

// ---------------------------------------------------------------------------
// std::vector with libstdc++'s growth
// ---------------------------------------------------------------------------

#[repr(C)]
struct CxxVec<T: Copy> {
    begin: *mut T,
    end: *mut T,
    cap: *mut T,
}
const _: () = assert!(core::mem::size_of::<CxxVec<u32>>() == L::StdVector_SIZE);
impl<T: Copy> CxxVec<T> {
    const fn new() -> Self {
        CxxVec { begin: null_mut(), end: null_mut(), cap: null_mut() }
    }
    unsafe fn len(&self) -> usize {
        self.end.offset_from(self.begin) as usize
    }
    unsafe fn as_slice(&self) -> &[T] {
        if self.begin.is_null() {
            &[]
        } else {
            core::slice::from_raw_parts(self.begin, self.len())
        }
    }
    /// `push_back` / `emplace_back`: `_M_realloc_insert` when full.
    unsafe fn push(&mut self, v: T) {
        if self.end != self.cap {
            self.end.write(v);
            self.end = self.end.add(1);
            return;
        }
        let sz = core::mem::size_of::<T>();
        let max = isize::MAX as usize / sz;
        let len = self.len();
        if len == max {
            throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let mut new_len = len + len.max(1);
        if new_len < len || new_len > max {
            new_len = max;
        }
        let p = if new_len != 0 { operator_new(new_len * sz) as *mut T } else { null_mut() };
        p.add(len).write(v);
        if len != 0 {
            core::ptr::copy_nonoverlapping(self.begin, p, len);
        }
        if !self.begin.is_null() {
            operator_delete_sized(self.begin.cast(), self.cap.offset_from(self.begin) as usize * sz);
        }
        self.begin = p;
        self.end = p.add(len + 1);
        self.cap = p.add(new_len);
    }
}
impl<T: Copy> Drop for CxxVec<T> {
    fn drop(&mut self) {
        if !self.begin.is_null() {
            unsafe {
                operator_delete_sized(
                    self.begin.cast(),
                    self.cap.offset_from(self.begin) as usize * core::mem::size_of::<T>(),
                )
            }
        }
    }
}

/// `std::vector<std::pair<ColKey, Table*>>`
type ColInfo = CxxVec<(i64, *mut u8)>;
const _: () = assert!(core::mem::size_of::<(i64, *mut u8)>() == 16);

// ---------------------------------------------------------------------------
// get_col_info
// ---------------------------------------------------------------------------

/// `for (auto col : table->get_column_keys())`: `ColKeyIterator` over a
/// `ConstTableRef`, the end being `get_column_count()` read once.
unsafe fn for_each_column_key(table: *mut u8, mut f: impl FnMut(i64)) {
    let tr = TableRef { table, version: allocator_get_instance_version(table) };
    let n = *fld::<usize>(const_table_ref_arrow(&tr), L::Table_m_spec + L::Spec_m_num_public_columns);
    let mut pos = 0usize;
    while pos != n {
        let t = const_table_ref_arrow(&tr);
        let col = if pos < *fld::<usize>(t, L::Table_m_spec + L::Spec_m_num_public_columns) {
            let t = const_table_ref_arrow(&tr);
            spec_get_key(t.add(L::Table_m_spec), pos)
        } else {
            COL_NULL
        };
        f(col);
        pos += 1;
    }
}

/// `ColInfo get_col_info(const Table* table)`
unsafe fn get_col_info(table: *mut u8) -> ColInfo {
    let mut cols = ColInfo::new();
    if !table.is_null() {
        for_each_column_key(table, |col| {
            let mut embedded_table = null_mut();
            let target = table_get_opposite_table(table, col);
            if const_table_ref_bool(&target) && *fld::<u8>(table_ref_arrow(&target), L::Table_m_table_type) == TABLE_TYPE_EMBEDDED {
                embedded_table = target.table;
            }
            cols.push((col, embedded_table));
        });
    }
    cols
}

// ---------------------------------------------------------------------------
// UniqueFunction<void(Mixed)> and the update_embedded lambda
// ---------------------------------------------------------------------------

/// `UniqueFunction<void(Mixed)>`: the `Impl*` (null when empty), deleted on
/// scope exit.
struct UniqueFn(*mut u8);
impl UniqueFn {
    unsafe fn call(&self, val: &Mixed) {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const Mixed) = core::mem::transmute(vfn(self.0, 0x10));
        f(self.0, val);
    }
    fn take(&mut self) -> UniqueFn {
        UniqueFn(core::mem::replace(&mut self.0, null_mut()))
    }
}
impl Drop for UniqueFn {
    fn drop(&mut self) {
        unsafe { delete_virtual(self.0) }
    }
}

#[repr(C)]
pub(crate) struct TypeInfo([*const u8; 2]);
unsafe impl Sync for TypeInfo {}
#[repr(C)]
struct TypeInfoSi([*const u8; 3]);
unsafe impl Sync for TypeInfoSi {}
#[repr(C)]
struct VTable5([*const u8; 5]);
unsafe impl Sync for VTable5 {}

/// `typeinfo for UniqueFunction<void(Mixed)>::Impl` (only transaction.o
/// emitted it).
#[export_name = "_ZTSN5realm4util14UniqueFunctionIFvNS_5MixedEEE4ImplE"]
pub static UF_MIXED_IMPL_TS: [u8; 50] = *b"N5realm4util14UniqueFunctionIFvNS_5MixedEEE4ImplE\0";
#[export_name = "_ZTIN5realm4util14UniqueFunctionIFvNS_5MixedEEE4ImplE"]
pub static UF_MIXED_IMPL_TI: TypeInfo =
    TypeInfo([(&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16), UF_MIXED_IMPL_TS.as_ptr()]);

static UE_TS: [u8; 194] = *b"N5realm4util14UniqueFunctionIFvNS_5MixedEEE12SpecificImplIZN12_GLOBAL__N_127generate_properties_for_objERNS_11ReplicationERKNS_3ObjERKSt6vectorISt4pairINS_6ColKeyEPNS_5TableEESaISF_EEEUlS2_E_EE\0";
static UE_TI: TypeInfoSi = TypeInfoSi([
    (&raw const super::statics::SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16),
    UE_TS.as_ptr(),
    &UF_MIXED_IMPL_TI as *const TypeInfo as *const u8,
]);
static UE_VTABLE: VTable5 = VTable5([
    core::ptr::null(),
    &UE_TI as *const TypeInfoSi as *const u8,
    ue_d1 as *const u8,
    ue_d0 as *const u8,
    ue_call as *const u8,
]);

/// The lambda `[&](Mixed val)` capturing `embedded_table`, `repl` and
/// `cols_2` by reference: vptr, `&embedded_table`, `&repl`, `&cols_2`.
const UE_SIZE: usize = 0x20;
const UE_TABLE: usize = 8;
const UE_REPL: usize = 0x10;
const UE_COLS: usize = 0x18;

unsafe extern "C" fn ue_d1(_p: *mut u8) {}
unsafe extern "C" fn ue_d0(p: *mut u8) {
    operator_delete_sized(p, UE_SIZE);
}
unsafe extern "C-unwind" fn ue_call(p: *mut u8, val: *const Mixed) {
    if (*val).ty() == 0 {
        return;
    }
    let embedded_table = **fld::<*const *mut u8>(p, UE_TABLE);
    let key = (*val).0[1] as i64;
    let mut obj = [0u64; OBJ_WORDS];
    table_get_object(&mut obj, embedded_table, key);
    generate_properties_for_obj(*fld::<*mut u8>(p, UE_REPL), &obj, &**fld::<*const ColInfo>(p, UE_COLS));
}

/// `Table::get_object(key)` as the oracle inlines it.
unsafe fn table_get_object(ret: *mut Obj, t: *const u8, key: i64) {
    let mut st = ClusterState { split_key: 0, mem_addr: null_mut(), mem_ref: 0, index: usize::MAX };
    let tree = t.add(L::Table_m_clusters);
    cluster_node_get(*fld::<*const u8>(tree, L::ClusterTree_m_root), key, &mut st);
    let tr = cluster_tree_get_table_ref(tree);
    obj_c1(ret, tr.table, tr.version, st.mem_addr, st.mem_ref, key, st.index);
}

// ---------------------------------------------------------------------------
// add_list_to_repl / add_dictionary_to_repl
// ---------------------------------------------------------------------------

/// A `std::shared_ptr<T>` result, released on scope exit.
struct SharedRet([*mut u8; 2]);
impl Drop for SharedRet {
    fn drop(&mut self) {
        if !self.0[1].is_null() {
            unsafe { crate::db::sp_release(self.0[1]) }
        }
    }
}

/// A local `PathElement`, its string destroyed on scope exit.
struct PathElem([u64; PATH_ELEMENT_SIZE / 8]);
impl PathElem {
    fn index(n: usize) -> PathElem {
        let mut pe = PathElem([0; PATH_ELEMENT_SIZE / 8]);
        pe.0[0] = n as u64;
        pe.0[PE_TYPE / 8] = PE_TYPE_INDEX as u64;
        pe
    }
    fn empty() -> PathElem {
        PathElem([0; PATH_ELEMENT_SIZE / 8])
    }
    /// `PathElement{key.get_string()}`, built in place: the SSO string points
    /// into itself, so the local must not move afterwards (no `drop(pe)`).
    unsafe fn init_key(&mut self, key: &Mixed) {
        let pe = self;
        let (data, size) = if key.ty() == 0 { (core::ptr::null(), 0) } else { (key.0[1] as *const u8, key.0[2] as usize) };
        let bytes: &[u8] = if size == 0 { &[] } else { core::slice::from_raw_parts(data, size) };
        crate::unicode::std_string_from_bytes(pe.0.as_mut_ptr().cast(), bytes);
        pe.0[PE_TYPE / 8] = PE_TYPE_KEY as u64;
    }
    fn ptr(&self) -> *const u8 {
        self.0.as_ptr().cast()
    }
}
impl Drop for PathElem {
    fn drop(&mut self) {
        if self.0[PE_TYPE / 8] as i32 == PE_TYPE_KEY {
            unsafe { crate::unicode::std_string_dispose(self.0.as_mut_ptr().cast()) }
        }
    }
}

type ListInsertFn = unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, Mixed, usize);
type DictInsertFn = unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, Mixed, Mixed);
type CbGetPathFn = unsafe extern "C-unwind" fn(*mut [*mut u8; 2], *const u8, *const u8) -> *mut [*mut u8; 2];

/// `void add_list_to_repl(CollectionBase& list, Replication& repl, UniqueFunction<void(Mixed)>)`
unsafe fn add_list_to_repl(list: *mut u8, repl: *mut u8, update_embedded: UniqueFn) {
    let size: unsafe extern "C-unwind" fn(*const u8) -> usize = core::mem::transmute(vfn(list, CB_SIZE));
    let sz = size(list);
    for n in 0..sz {
        let mut val = Mixed::NULL;
        let get_any: unsafe extern "C-unwind" fn(*mut Mixed, *const u8, usize) -> *mut Mixed =
            core::mem::transmute(vfn(list, CB_GET_ANY));
        get_any(&mut val, list, n);
        let list_insert: ListInsertFn = core::mem::transmute(vfn(repl, R_LIST_INSERT));
        if val.ty() == MIXED_LIST {
            list_insert(repl, list, n, Mixed::collection(MIXED_LIST), n);
            let mut sp = SharedRet([null_mut(); 2]);
            {
                let pe = PathElem::index(n);
                let get_list: CbGetPathFn = core::mem::transmute(vfn(list, CB_GET_LIST));
                get_list(&mut sp.0, list, pe.ptr());
            }
            add_list_to_repl(sp.0[0], repl, UniqueFn(null_mut()));
        } else if val.ty() == MIXED_DICTIONARY {
            list_insert(repl, list, n, Mixed::collection(MIXED_DICTIONARY), n);
            let mut sp = SharedRet([null_mut(); 2]);
            {
                let pe = PathElem::index(n);
                let get_dictionary: CbGetPathFn = core::mem::transmute(vfn(list, CB_GET_DICTIONARY));
                get_dictionary(&mut sp.0, list, pe.ptr());
            }
            add_dictionary_to_repl(sp.0[0], repl, UniqueFn(null_mut()));
        } else {
            list_insert(repl, list, n, val, n);
            if !update_embedded.0.is_null() {
                update_embedded.call(&val);
            }
        }
    }
}

/// `void add_dictionary_to_repl(Dictionary& dict, Replication& repl, UniqueFunction<void(Mixed)>)`
unsafe fn add_dictionary_to_repl(dict: *mut u8, repl: *mut u8, update_embedded: UniqueFn) {
    let sz = dictionary_size(dict);
    for n in 0..sz {
        let mut pair = [Mixed::NULL; 2];
        dictionary_get_pair(&mut pair, dict, n);
        let [key, val] = pair;
        let dictionary_insert: DictInsertFn = core::mem::transmute(vfn(repl, R_DICTIONARY_INSERT));
        if val.ty() == MIXED_LIST {
            dictionary_insert(repl, dict, n, key, Mixed::collection(MIXED_LIST));
            let mut sp = SharedRet([null_mut(); 2]);
            {
                let mut pe = PathElem::empty();
                pe.init_key(&key);
                dictionary_get_list(&mut sp.0, dict, pe.ptr());
            }
            add_list_to_repl(sp.0[0], repl, UniqueFn(null_mut()));
        } else if val.ty() == MIXED_DICTIONARY {
            dictionary_insert(repl, dict, n, key, Mixed::collection(MIXED_DICTIONARY));
            let mut sp = SharedRet([null_mut(); 2]);
            {
                let mut pe = PathElem::empty();
                pe.init_key(&key);
                dictionary_get_dictionary(&mut sp.0, dict, pe.ptr());
            }
            add_dictionary_to_repl(sp.0[0], repl, UniqueFn(null_mut()));
        } else {
            dictionary_insert(repl, dict, n, key, val);
            if !update_embedded.0.is_null() {
                update_embedded.call(&val);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// generate_properties_for_obj
// ---------------------------------------------------------------------------

/// A C++ object built in a local buffer, destroyed by `dtor` on scope exit.
/// Built in place (never moved once `live`: the objects hold pointers into
/// themselves).
struct Local<const W: usize> {
    buf: [u64; W],
    dtor: unsafe extern "C-unwind" fn(*mut u8),
    live: bool,
}
impl<const W: usize> Local<W> {
    fn new(dtor: unsafe extern "C-unwind" fn(*mut u8)) -> Self {
        Local { buf: [0; W], dtor, live: false }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl<const W: usize> Drop for Local<W> {
    fn drop(&mut self) {
        if self.live {
            unsafe { (self.dtor)(self.buf.as_mut_ptr().cast()) }
        }
    }
}

/// The stores of the inline `Lst<Mixed>(ColKey)` part of `Lst<Mixed>(obj, col)`.
pub(crate) unsafe fn lst_mixed_init(p: *mut u8, col: i64) {
    core::ptr::write_bytes(p, 0, LST_MIXED_SIZE);
    *fld::<*const u8>(p, 0) = vt(&raw const LST_MIXED_VTABLE, 0x10);
    *fld::<*const u8>(p, 8) = vt(&raw const LST_MIXED_VTABLE, 0x1d8);
    *fld::<*const u8>(p, CBI_OCP) = vt(&raw const OCP_VTABLE, 0x10);
    // m_obj_mem = Obj()
    *fld::<i64>(p, CBI_OBJ + 16) = L::ObjKey_null_value;
    *fld::<u64>(p, CBI_OBJ + 40) = u64::MAX;
    *fld::<u64>(p, CBI_OBJ + 48) = u64::MAX;
    *fld::<i64>(p, CBI_COL) = col;
    *fld::<u8>(p, 0xa4) = ((col as u64 >> 26) & 1) as u8;
    *fld::<*const u8>(p, 0xb8) = vt(&raw const LST_MIXED_VTABLE, 0x208);
    *fld::<u8>(p, 0xd0) = 1;
}

/// The rest of the inline `Lst<Mixed>(obj, col)` after [`lst_mixed_init`]:
/// `check_column_type<Mixed>(col)` and `set_owner(obj, col)`.
pub(crate) unsafe fn lst_mixed_finish(p: *mut u8, obj: &Obj, col: i64) {
    if col != COL_NULL && col & COL_TYPE_MASK != COL_TYPE_MIXED {
        check_column_type_mixed(col);
    }
    lstbase_impl_set_owner(p, obj, col);
}

/// `Dictionary(obj, col)`: `Dictionary(col, 1)` (by the caller, through
/// [`dictionary_c1`]) then the inline `set_owner(obj, col)` and the
/// constructor's `get_key_type()`.
pub(crate) unsafe fn dictionary_finish(d: *mut u8, obj: &Obj, col: i64) {
    core::ptr::copy_nonoverlapping(obj.as_ptr().cast::<u8>(), d.add(CBI_OBJ), OBJ_COPY_BYTES);
    *fld::<*mut u8>(d, CBI_PARENT) = d.add(CBI_OCP);
    *fld::<u64>(d, CBI_INDEX) = obj_build_index(obj, col);
    if obj_truthy(obj) {
        *fld::<*mut u8>(d, CBI_ALLOC) = obj_get_alloc(obj);
    }
    dictionary_get_key_type(d);
}

/// `Dictionary(ColKey, uint8_t)`.
pub(crate) unsafe fn dictionary_ctor_col(d: *mut u8, col: i64, level: u8) {
    dictionary_c1(d, col, level)
}

/// `void generate_properties_for_obj(Replication&, const Obj&, const ColInfo&)`
unsafe fn generate_properties_for_obj(repl: *mut u8, obj: &Obj, cols: &ColInfo) {
    for &(col, table) in cols.as_slice() {
        let mut embedded_table = table;
        let cols_2 = get_col_info(embedded_table);
        let mut update_embedded = UniqueFn(null_mut());
        if !embedded_table.is_null() {
            let p = operator_new(UE_SIZE);
            *fld::<*const u8>(p, 0) = UE_VTABLE.0.as_ptr().add(2).cast();
            *fld::<*mut *mut u8>(p, UE_TABLE) = &mut embedded_table;
            *fld::<*mut u8>(p, UE_REPL) = repl;
            *fld::<*const ColInfo>(p, UE_COLS) = &cols_2;
            update_embedded = UniqueFn(p);
        }

        if col & COL_ATTR_LIST != 0 {
            let mut list: *mut u8 = null_mut();
            obj_get_listbase_ptr(&mut list, obj, col);
            struct Owned(*mut u8);
            impl Drop for Owned {
                fn drop(&mut self) {
                    unsafe { delete_virtual(self.0) }
                }
            }
            let list = Owned(list);
            let list_clear: unsafe extern "C-unwind" fn(*mut u8, *const u8) = core::mem::transmute(vfn(repl, R_LIST_CLEAR));
            list_clear(repl, list.0);
            add_list_to_repl(list.0, repl, update_embedded.take());
        } else if col & COL_ATTR_SET != 0 {
            let mut set: *mut u8 = null_mut();
            obj_get_setbase_ptr(&mut set, obj, col);
            struct Owned(*mut u8);
            impl Drop for Owned {
                fn drop(&mut self) {
                    unsafe { delete_virtual(self.0) }
                }
            }
            let set = Owned(set);
            let size: unsafe extern "C-unwind" fn(*const u8) -> usize = core::mem::transmute(vfn(set.0, CB_SIZE));
            let sz = size(set.0);
            for n in 0..sz {
                let set_insert: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, Mixed) =
                    core::mem::transmute(vfn(repl, R_SET_INSERT));
                let mut v = Mixed::NULL;
                let get_any: unsafe extern "C-unwind" fn(*mut Mixed, *const u8, usize) -> *mut Mixed =
                    core::mem::transmute(vfn(set.0, CB_GET_ANY));
                get_any(&mut v, set.0, n);
                set_insert(repl, set.0, n, v);
            }
        } else if col & COL_ATTR_DICTIONARY != 0 {
            unsafe extern "C-unwind" fn d1(p: *mut u8) {
                dictionary_d1(p)
            }
            let mut dict = Local::<{ DICTIONARY_SIZE / 8 }>::new(d1);
            obj_get_dictionary(dict.ptr(), obj, col);
            dict.live = true;
            add_dictionary_to_repl(dict.ptr(), repl, update_embedded.take());
        } else {
            let mut val = Mixed::NULL;
            obj_get_any(&mut val, obj, col);
            let set: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, i64, Mixed, i32) =
                core::mem::transmute(vfn(repl, R_SET));
            let table = obj[0] as *const u8;
            let key = obj[2] as i64;
            if val.ty() == MIXED_LIST {
                set(repl, table, col, key, Mixed::collection(MIXED_LIST), INSTR_SET);
                // Lst<Mixed> list(obj, col);
                unsafe extern "C-unwind" fn d1(p: *mut u8) {
                    lst_mixed_d1(p)
                }
                let mut list = Local::<{ LST_MIXED_SIZE / 8 }>::new(d1);
                lst_mixed_init(list.ptr(), col);
                list.live = true;
                lst_mixed_finish(list.ptr(), obj, col);
                add_list_to_repl(list.ptr(), repl, update_embedded.take());
            } else if val.ty() == MIXED_DICTIONARY {
                set(repl, table, col, key, Mixed::collection(MIXED_DICTIONARY), INSTR_SET);
                // Dictionary dict(obj, col);
                unsafe extern "C-unwind" fn d1(p: *mut u8) {
                    dictionary_d1(p)
                }
                let mut dict = Local::<{ DICTIONARY_SIZE / 8 }>::new(d1);
                dictionary_c1(dict.ptr(), col, 1);
                dict.live = true;
                let d = dict.ptr();
                dictionary_finish(d, obj, col);
                add_dictionary_to_repl(d, repl, update_embedded.take());
            } else {
                set(repl, table, col, key, val, INSTR_SET);
                if !update_embedded.0.is_null() {
                    update_embedded.call(&val);
                }
            }
        }
        drop(update_embedded);
        drop(cols_2);
    }
}

// ---------------------------------------------------------------------------
// replicate / copy_to
// ---------------------------------------------------------------------------

/// `throw RuntimeError(BrokenInvariant, util::format(fmt, args...))`: the
/// exception is allocated first, then `table_name_to_class_name` runs.
#[cold]
unsafe fn throw_broken_invariant(fmt: &core::ffi::CStr, table_name: StringData, second: Option<StringData>) -> ! {
    unsafe extern "C" fn d1(p: *mut u8) {
        crate::exceptions::RuntimeError::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let class_name = group_table_name_to_class_name(table_name.data, table_name.size);
    let mut printables = [[0u64; L::Printable_SIZE / 8]; 2];
    crate::to_string::printable_ctor_c1(printables[0].as_mut_ptr().cast(), class_name.data, class_name.size);
    let n = if let Some(s) = second {
        crate::to_string::printable_ctor_c1(printables[1].as_mut_ptr().cast(), s.data, s.size);
        2
    } else {
        1
    };
    let mut msg = crate::cxx::StdStringObj::new();
    util_format(msg.ptr(), fmt.as_ptr().cast(), printables.as_ptr().cast(), n);
    msg.constructed(crate::unicode::std_string_dispose);
    let m = crate::serializer::s_bytes(msg.ptr());
    crate::exceptions::runtime_error_c1(pe.ptr(), crate::error_codes::code::BrokenInvariant, m.len(), m.as_ptr());
    msg.destroy();
    pe.throw(crate::exceptions::RuntimeError::TI.as_ptr().cast(), d1)
}

/// `Table::get_column_name(col)` (inline)
unsafe fn table_get_column_name(t: *const u8, col: i64) -> StringData {
    let map = *fld::<*const usize>(t, L::Table_m_leaf_ndx2spec_ndx + L::StdVector_start);
    crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), *map.add((col as u64 & 0xffff) as usize))
}

/// The local `ClusterTree::Iterator`, its leaf destroyed on scope exit.
struct CtIter([u64; ITER_SIZE / 8]);
impl CtIter {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn key(&self) -> u64 {
        self.0[ITER_KEY / 8]
    }
}
impl Drop for CtIter {
    fn drop(&mut self) {
        unsafe { cluster_d1(self.ptr().add(ITER_LEAF)) }
    }
}

/// `void Transaction::replicate(Transaction* dest, Replication& repl) const`
#[export_name = "_ZNK5realm11Transaction9replicateEPS0_RNS_11ReplicationE"]
pub unsafe extern "C-unwind" fn replicate(this: *mut u8, dest: *mut u8, repl: *mut u8) {
    // We should only create entries for public tables
    let mut public_table_keys = CxxVec::<u32>::new();
    for_each_table_key(this, |tk| {
        let ndx = super::group_key2ndx_checked(this, tk);
        let name = crate::array_string_short::get(this.add(L::Group_m_table_names), ndx);
        if name.size > 5 && !name.data.is_null() && core::slice::from_raw_parts(name.data, 6) == b"class_" {
            public_table_keys.push(tk);
        }
    });
    let keys = public_table_keys.as_slice();

    // Create tables
    for &tk in keys {
        let table = group_get_table(this, tk);
        let table_name = table_get_name(const_table_ref_arrow(&table));
        if *fld::<u8>(const_table_ref_arrow(&table), L::Table_m_table_type) != TABLE_TYPE_EMBEDDED {
            let pk_col = table_get_primary_key_column(const_table_ref_arrow(&table));
            if pk_col == COL_NULL {
                throw_broken_invariant(c"Class '%1' must have a primary key", table_name, None);
            }
            let pk_name = table_get_column_name(const_table_ref_arrow(&table), pk_col);
            if !(pk_name.size == 3 && !pk_name.data.is_null() && core::slice::from_raw_parts(pk_name.data, 3) == b"_id") {
                throw_broken_invariant(
                    c"Primary key of class '%1' must be named '_id'. Current is '%2'",
                    table_name,
                    Some(pk_name),
                );
            }
            let f: unsafe extern "C-unwind" fn(*mut u8, u32, StringData, i32, StringData, bool, u8) =
                core::mem::transmute(vfn(repl, R_ADD_CLASS_WITH_PK));
            let table_type = *fld::<u8>(const_table_ref_arrow(&table), L::Table_m_table_type);
            f(
                repl,
                tk,
                table_name,
                ((pk_col >> 16) & 0x3f) as i32,
                pk_name,
                (pk_col >> 26) & 1 != 0,
                table_type,
            );
        } else {
            let f: unsafe extern "C-unwind" fn(*mut u8, u32, StringData, i32) = core::mem::transmute(vfn(repl, R_ADD_CLASS));
            f(repl, tk, table_name, TABLE_TYPE_EMBEDDED as i32);
        }
    }
    // Create columns
    for &tk in keys {
        let table = group_get_table(this, tk);
        let pk_col = table_get_primary_key_column(const_table_ref_arrow(&table));
        let t = const_table_ref_arrow(&table);
        for_each_column_key(t, |col| {
            if col == pk_col {
                return;
            }
            let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, i32, StringData, *const u8) =
                core::mem::transmute(vfn(repl, R_INSERT_COLUMN));
            let target = table_get_opposite_table(const_table_ref_arrow(&table), col);
            let name = table_get_column_name(const_table_ref_arrow(&table), col);
            f(repl, table.table, col, ((col >> 16) & 0x3f) as i32, name, target.table);
        });
    }
    super::commit_and_continue_writing(dest);
    // Now the schema should be in place - create the objects
    let mut n = OBJECTS_PER_COMMIT;
    for &tk in keys {
        let table = group_get_table(this, tk);
        if *fld::<u8>(const_table_ref_arrow(&table), L::Table_m_table_type) == TABLE_TYPE_EMBEDDED {
            continue;
        }
        let pk_col = table_get_primary_key_column(const_table_ref_arrow(&table));
        let cols = get_col_info(table.table);
        let t = const_table_ref_deref(&table);
        let mut it = CtIter([0; ITER_SIZE / 8]);
        table_begin(it.ptr(), t);
        let mut end = CtIter([0; ITER_SIZE / 8]);
        table_end(end.ptr(), t);
        while it.key() != end.key() {
            let o: Obj = *ct_iterator_arrow(it.ptr());
            let obj_key = o[2] as i64;
            let mut pk = Mixed::NULL;
            obj_get_any(&mut pk, &o, pk_col);
            let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, Mixed) =
                core::mem::transmute(vfn(repl, R_CREATE_OBJECT_WITH_PK));
            f(repl, table.table, obj_key, pk);
            generate_properties_for_obj(repl, &o, &cols);
            n -= 1;
            if n == 0 {
                super::commit_and_continue_writing(dest);
                n = OBJECTS_PER_COMMIT;
            }
            ct_iterator_inc(it.ptr());
        }
        // `end`, `it` (their leaves hold pointers into themselves: destroyed
        // in place) and then `cols` go out of scope here.
    }
}

/// `void Transaction::copy_to(TransactionRef dest) const`:
/// `_impl::CopyReplication repl(dest); replicate(dest.get(), repl);`
#[export_name = "_ZNK5realm11Transaction7copy_toESt10shared_ptrIS0_E"]
pub unsafe extern "C-unwind" fn copy_to(this: *mut u8, dest: *const [*mut u8; 2]) {
    const CR_WORDS: usize = L::CopyReplication_SIZE / 8;
    const M_TR: usize = L::CopyReplication_m_tr;
    const M_CUR: usize = M_TR + 16;
    const M_MAP: usize = L::CopyReplication_m_table_map;
    const _: () = assert!(L::CopyReplication_SIZE == 0x140 && M_TR == 0x98 && M_MAP == 0x110);
    unsafe extern "C-unwind" fn d1(p: *mut u8) {
        copy_replication_d1(p)
    }
    let mut repl = Local::<CR_WORDS>::new(d1);
    let r = repl.ptr();
    // Replication(): the transact-log stream, the encoder pointing at it, and
    // the selection caches unset.
    *fld::<*const u8>(r, 0) = vt(&raw const COPY_REPLICATION_VTABLE, 0x10);
    *fld::<*const u8>(r, 8) = vt(&raw const TRANSACT_LOG_BUFFER_STREAM_VTABLE, 0x10);
    *fld::<*mut u8>(r, 0x20) = r.add(8);
    *fld::<i64>(r, 0x48) = -1;
    *fld::<u32>(r, 0x58) = 0x7fff_ffff;
    *fld::<i64>(r, 0x60) = -1;
    // m_tr(dest)
    let [p, cb] = *dest;
    if !cb.is_null() {
        crate::db::sp_add_ref(cb);
    }
    *fld::<[*mut u8; 2]>(r, M_TR) = [p, cb];
    repl.live = true;
    // m_current: table null, key null, Obj()
    *fld::<i64>(r, M_CUR + 8) = -1;
    *fld::<i64>(r, M_CUR + 16 + 16) = L::ObjKey_null_value;
    *fld::<u64>(r, M_CUR + 16 + 40) = u64::MAX;
    *fld::<u64>(r, M_CUR + 16 + 48) = u64::MAX;
    // m_table_map: empty std::map (header self-linked)
    let header = r.add(M_MAP + 8);
    *fld::<*mut u8>(header, 16) = header;
    *fld::<*mut u8>(header, 24) = header;
    replicate(this, p, r);
    // `repl` is destroyed in place (it points into itself) on scope exit.
}
