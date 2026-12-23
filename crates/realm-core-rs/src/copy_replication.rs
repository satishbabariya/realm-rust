//! Port of `realm/impl/copy_replication.cpp`: `_impl::CopyReplication`, the
//! `Replication` that `Transaction::copy_to(dest)` hands to
//! `Transaction::replicate`. Instead of encoding a transaction log it replays
//! every schema and object callback into the destination transaction `m_tr`:
//! classes and columns are created (or checked against existing ones, which
//! throws `TypeMismatch` on a difference), objects are created by primary key,
//! and links are translated to the destination's object keys. Embedded
//! objects are created in place, depth first, with the parent's state pushed
//! on `m_states`.
//!
//! The class is header-only apart from these callbacks, so this object was the
//! only definer of its vtable, RTTI and destructors, of the header-inline
//! private helpers (`get_table_in_destination_realm`,
//! `get_colkey_in_destination_realm`, `sync(const CollectionBase&)`) and of
//! `Group::get_table(StringData)`; all are defined here.
//!
//! Containers follow libstdc++ exactly (the allocation log of the unwind probe
//! compares them): `m_table_map` (`std::map<const Table*, Table*>`) inserts
//! through `operator[]` (lower_bound, a 48-byte node, then
//! `_M_get_insert_hint_unique_pos` and `_Rb_tree_insert_and_rebalance`), and
//! `m_states` (`std::vector<State>`, 80-byte elements) grows by
//! `_M_realloc_insert` (capacity `max(2 * size, 1)`).
//!
//! The C++ inlines `Obj::get_linklist`, `LnkLst::get_object`, `~LnkLst`,
//! `Table::get_object` and `ClusterTree::get`; here they are calls of the
//! out-of-line copies other objects emit (`LnkLst(const Obj&, ColKey)`,
//! `LnkLst::get_object`, `LnkLst::~LnkLst`, `ClusterTree::get(ObjKey)`),
//! which run the same code. `Table::get_column_name` / `get_column_key` /
//! `get_dictionary_key_type` and the `Group` checks are inlined as in C++.

use crate::abi::layout as L;
use crate::array_string_short::StringData;
use crate::cxx::{operator_new, CxxObj, PendingException, StdStringObj};
use crate::unicode::std_string_dispose;
use core::ffi::CStr;
use core::sync::atomic::{AtomicU64, Ordering};

// --- layout ---------------------------------------------------------------------

const M_TR: usize = L::CopyReplication_m_tr;
const M_CUR: usize = M_TR + 16;
const ST_TABLE: usize = 0;
const ST_KEY: usize = 8;
const ST_OBJ: usize = 16;
const STATE_SIZE: usize = 16 + L::Obj_SIZE;
const M_STATES: usize = M_CUR + STATE_SIZE;
const M_MAP: usize = L::CopyReplication_m_table_map;
const _: () = assert!(M_TR == L::Replication_SIZE && M_MAP == M_STATES + L::StdVector_SIZE);
const _: () = assert!(M_MAP + L::StdMap_SIZE == L::CopyReplication_SIZE);
const _: () = assert!(M_TR == 0x98 && M_CUR == 0xa8 && M_STATES == 0xf8 && M_MAP == 0x110 && STATE_SIZE == 0x50);
const _: () = assert!(L::Obj_m_table == 0 && L::Obj_m_key == 16 && L::Transaction_GROUP_BASE == 0);

/// `std::vector<State>::max_size()`
const STATES_MAX: usize = (isize::MAX as usize) / STATE_SIZE;

/// `std::map` node: `_Rb_tree_node_base` then `pair<const Table* const, Table*>`.
const NODE_SIZE: usize = L::RbNode_value + 16;
const N_KEY: usize = L::RbNode_value;
const N_VAL: usize = L::RbNode_value + 8;

const NULL_COL_KEY: i64 = i64::MAX;
const NULL_OBJ_KEY: i64 = L::ObjKey_null_value;
const NPOS: usize = usize::MAX;

const OBJ_WORDS: usize = L::Obj_SIZE / 8;
const LNKLST_WORDS: usize = L::LnkLst_SIZE / 8;
const DICT_WORDS: usize = L::Dictionary_SIZE / 8;
const PATH_WORDS: usize = L::StdVector_SIZE / 8;
const FIELD_VALUES_WORDS: usize = L::FieldValues_SIZE / 8;
const INSERT_RESULT_WORDS: usize = L::DictionaryInsertResult_SIZE / 8;
const _: () = assert!(L::FieldValues_SIZE == L::StdVector_SIZE);

const ATTR_SHIFT: u32 = 22;
const ATTR_NULLABLE: u64 = (L::ColAttr_Nullable as u64) << ATTR_SHIFT;
const ATTR_LIST: u64 = (L::ColAttr_List as u64) << ATTR_SHIFT;
const ATTR_SET: u64 = (L::ColAttr_Set as u64) << ATTR_SHIFT;
const ATTR_DICTIONARY: u64 = (L::ColAttr_Dictionary as u64) << ATTR_SHIFT;
/// `ColKey::get_type()` and `get_attrs()` bits.
const TYPE_AND_ATTRS: u32 = 0x3fff_0000;

/// `std::optional<CollectionType>` passed in one register: value, engaged byte.
const OPT_ENGAGED: u64 = 1 << 32;
const OPT_NONE: u64 = 0;
const _: () = assert!(L::OptionalCollectionType_List_BITS == OPT_ENGAGED | L::CollectionType_List as u64);

/// Destructor slot (deleting) of a polymorphic class whose primary base is
/// `Collection` (Itanium: D1 at slot 0, D0 at slot 1).
const D0_VSLOT: usize = 8;

// --- C++ types passed by value ---------------------------------------------------

/// `{ Table*, instance_version }`, in RAX:RDX.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TableRef {
    table: *mut u8,
    version: u64,
}
const _: () = assert!(core::mem::size_of::<TableRef>() == L::TableRef_SIZE);

/// `realm::Mixed` by value (24 bytes: in memory).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Mixed {
    m_type: u32,
    _pad: u32,
    w: [u64; 2],
}
const _: () = assert!(core::mem::size_of::<Mixed>() == L::Mixed_SIZE);
const _: () = assert!(L::Mixed_m_type == 0 && L::Mixed_int_val == 8 && L::Mixed_string_val == 8);
const _: () = assert!(L::Mixed_link_val == 8 && L::ObjLink_m_obj_key == 0 && L::ObjLink_m_table_key == 8);

impl Mixed {
    const fn null() -> Mixed {
        Mixed { m_type: 0, _pad: 0, w: [0, 0] }
    }
    /// `is_type(type_Link, type_TypedLink)`
    fn is_link(&self) -> bool {
        self.m_type == L::Mixed_TYPE_LINK || self.m_type == L::Mixed_TYPE_TYPEDLINK
    }
    /// `get<ObjKey>()` (also the object key of a typed link)
    fn obj_key(&self) -> i64 {
        self.w[0] as i64
    }
    /// `get_string()`: a null Mixed gives a null `StringData`.
    fn get_string(&self) -> StringData {
        if self.m_type == 0 {
            StringData { data: core::ptr::null(), size: 0 }
        } else {
            StringData { data: self.w[0] as *const u8, size: self.w[1] as usize }
        }
    }
}

type Obj = [u64; OBJ_WORDS];

/// `util::FunctionRef<void(TableRef)>` callback.
type EmbeddedFn = unsafe extern "C-unwind" fn(*mut u8, TableRef);

// --- externs --------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32;
    fn __dynamic_cast(p: *const u8, src: *const u8, dst: *const u8, hint: isize) -> *mut u8;

    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm11ReplicationE"]
    static TI_REPLICATION: u8;
    #[link_name = "_ZTIN5realm10CollectionE"]
    static TI_COLLECTION: u8;
    #[link_name = "_ZTIN5realm7LstBaseE"]
    static TI_LST_BASE: u8;
    #[link_name = "_ZTIN5realm10DictionaryE"]
    static TI_DICTIONARY: u8;

    // Slots defined in history.rs.
    #[link_name = "_ZN5realm11Replication13rename_columnEPKNS_5TableENS_6ColKeyENS_10StringDataE"]
    fn r_rename_column();
    #[link_name = "_ZN5realm11Replication17typed_link_changeEPKNS_5TableENS_6ColKeyENS_8TableKeyE"]
    fn r_typed_link_change();
}

// Some of these are declared elsewhere with narrower types or the "C" ABI.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_release(ctrl: *mut u8);
    #[link_name = "_ZNSt6vectorIN5realm11PathElementESaIS1_EED1Ev"]
    fn path_dtor(v: *mut u8);
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE10_M_disposeEv"]
    fn string_m_dispose(s: *mut u8);
    #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
    fn rb_tree_decrement(n: *mut u8) -> *mut u8;
    #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
    fn rb_tree_increment(n: *mut u8) -> *mut u8;
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_tree_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;

    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(out: *mut u8, fmt: *const u8, list: *const u8, len: usize);
    #[link_name = "_ZN5realm4util9PrintableC1ENS_10StringDataE"]
    fn printable_from_string_data(p: *mut u8, s: StringData);

    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefdeEv"]
    fn table_ref_deref(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRefcvbEv"]
    fn const_table_ref_bool(r: *const TableRef) -> bool;

    #[link_name = "_ZNK5realm5Table8get_nameEv"]
    fn table_get_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    fn table_get_primary_key_column(t: *const u8) -> i64;
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    fn table_get_opposite_table(t: *const u8, col_key: i64) -> TableRef;
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(t: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5Table27get_objkey_from_primary_keyERKNS_5MixedE"]
    fn table_get_objkey_from_primary_key(t: *mut u8, pk: *const Mixed) -> i64;
    #[link_name = "_ZNK5realm5Table27get_object_with_primary_keyENS_5MixedE"]
    fn table_get_object_with_primary_key(ret: *mut Obj, t: *const u8, pk: Mixed) -> *mut Obj;
    #[link_name = "_ZN5realm5Table30create_object_with_primary_keyERKNS_5MixedEONS_11FieldValuesENS0_10UpdateModeEPb"]
    fn table_create_object_with_primary_key(
        ret: *mut Obj,
        t: *mut u8,
        pk: *const Mixed,
        values: *mut u8,
        mode: i32,
        did_create: *mut bool,
    ) -> *mut Obj;
    #[link_name = "_ZN5realm5Table10add_columnENS_8DataTypeENS_10StringDataEbSt8optionalINS_14CollectionTypeEES1_"]
    fn table_add_column(t: *mut u8, ty: i32, name: StringData, nullable: bool, coll: u64, key_type: i32) -> i64;
    #[link_name = "_ZN5realm5Table10add_columnERS0_NS_10StringDataESt8optionalINS_14CollectionTypeEENS_8DataTypeE"]
    fn table_add_link_column(t: *mut u8, target: *mut u8, name: StringData, coll: u64, key_type: i32) -> i64;
    #[link_name = "_ZNK5realm5Table17search_index_typeENS_6ColKeyE"]
    fn table_search_index_type(t: *const u8, col_key: i64) -> i32;
    #[link_name = "_ZN5realm5Table16add_search_indexENS_6ColKeyENS_9IndexTypeE"]
    fn table_add_search_index(t: *mut u8, col_key: i64, index_type: i32);
    #[link_name = "_ZN5realm11FieldValuesC1ESt16initializer_listINS_10FieldValueEE"]
    fn field_values_ctor(this: *mut u8, begin: *const u8, len: usize);
    #[link_name = "_ZNK5realm11ClusterTree3getENS_6ObjKeyE"]
    fn cluster_tree_get(ret: *mut Obj, tree: *const u8, key: i64) -> *mut Obj;

    #[link_name = "_ZN5realm5Group12do_get_tableENS_10StringDataE"]
    fn group_do_get_table_by_name(g: *mut u8, name: StringData) -> *mut u8;
    #[link_name = "_ZN5realm5Group12do_get_tableEm"]
    fn group_do_get_table(g: *mut u8, ndx: usize) -> *mut u8;
    #[link_name = "_ZNK5realm5Group15key2ndx_checkedENS_8TableKeyE"]
    fn group_key2ndx_checked(g: *const u8, key: u32) -> usize;
    #[link_name = "_ZN5realm5Group12do_add_tableENS_10StringDataENS_5Table4TypeEb"]
    fn group_do_add_table(g: *mut u8, name: StringData, ty: i32, do_repl: bool) -> *mut u8;
    #[link_name = "_ZN5realm5Group26add_table_with_primary_keyENS_10StringDataENS_8DataTypeES1_bNS_5Table4TypeE"]
    fn group_add_table_with_primary_key(
        g: *mut u8,
        name: StringData,
        ty: i32,
        pk_name: StringData,
        nullable: bool,
        table_type: i32,
    ) -> TableRef;

    #[link_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
    fn obj_get_any(ret: *mut Mixed, obj: *const u8, col_key: i64) -> *mut Mixed;
    #[link_name = "_ZNK5realm3Obj3getINS_6ObjKeyEEET_NS_6ColKeyE"]
    fn obj_get_obj_key(obj: *const u8, col_key: i64) -> i64;
    #[link_name = "_ZN5realm3Obj7set_anyENS_6ColKeyENS_5MixedEb"]
    fn obj_set_any(obj: *mut u8, col_key: i64, value: Mixed, is_default: bool) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj18_get_linked_objectENS_6ColKeyENS_5MixedE"]
    fn obj_get_linked_object_(ret: *mut Obj, obj: *const u8, col_key: i64, link: Mixed) -> *mut Obj;
    #[link_name = "_ZN5realm3Obj28create_and_set_linked_objectENS_6ColKeyEb"]
    fn obj_create_and_set_linked_object(ret: *mut Obj, obj: *mut u8, col_key: i64, is_default: bool) -> *mut Obj;
    #[link_name = "_ZNK5realm3Obj14get_dictionaryENS_6ColKeyE"]
    fn obj_get_dictionary(ret: *mut u8, obj: *const u8, col_key: i64) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj16get_listbase_ptrENS_6ColKeyE"]
    fn obj_get_listbase_ptr(ret: *mut u8, obj: *const u8, col_key: i64) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj15get_setbase_ptrENS_6ColKeyE"]
    fn obj_get_setbase_ptr(ret: *mut u8, obj: *const u8, col_key: i64) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj18get_collection_ptrERKSt6vectorINS_11PathElementESaIS2_EE"]
    fn obj_get_collection_ptr(ret: *mut u8, obj: *const u8, path: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj13traverse_pathENS_4util11FunctionRefIFvRKS0_NS_6ColKeyENS_5MixedEEEENS2_IFvmEEEm"]
    fn obj_traverse_path(
        obj: *const u8,
        visit_obj: *mut u8,
        visit_fn: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, Mixed),
        size_obj: *mut u8,
        size_fn: unsafe extern "C-unwind" fn(*mut u8, usize),
        level: usize,
    );

    #[link_name = "_ZN5realm6LnkLstC1ERKNS_3ObjENS_6ColKeyE"]
    fn lnklst_ctor(this: *mut u8, owner: *const u8, col_key: i64);
    #[link_name = "_ZN5realm6LnkLstD1Ev"]
    fn lnklst_d1(this: *mut u8);
    #[link_name = "_ZNK5realm6LnkLst10get_objectEm"]
    fn lnklst_get_object(ret: *mut Obj, this: *const u8, ndx: usize) -> *mut Obj;
    #[link_name = "_ZN5realm6LnkLst31create_and_insert_linked_objectEm"]
    fn lnklst_create_and_insert_linked_object(ret: *mut Obj, this: *mut u8, ndx: usize) -> *mut Obj;

    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZN5realm10Dictionary10get_objectENS_10StringDataE"]
    fn dictionary_get_object(ret: *mut Obj, this: *mut u8, key: StringData) -> *mut Obj;
    #[link_name = "_ZNK5realm10Dictionary12find_any_keyENS_5MixedE"]
    fn dictionary_find_any_key(this: *const u8, key: Mixed) -> usize;
    #[link_name = "_ZNK5realm10Dictionary7get_anyEm"]
    fn dictionary_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed;
    #[link_name = "_ZN5realm10Dictionary31create_and_insert_linked_objectENS_5MixedE"]
    fn dictionary_create_and_insert_linked_object(ret: *mut Obj, this: *mut u8, key: Mixed) -> *mut Obj;
    #[link_name = "_ZN5realm10Dictionary6insertENS_5MixedES1_"]
    fn dictionary_insert_kv(ret: *mut u8, this: *mut u8, key: Mixed, value: Mixed) -> *mut u8;
}

// --- small helpers --------------------------------------------------------------

#[inline]
unsafe fn fld<T>(base: *mut u8, off: usize) -> *mut T {
    base.add(off).cast()
}
#[inline]
unsafe fn cur_table(this: *mut u8) -> *const u8 {
    *fld::<*const u8>(this, M_CUR + ST_TABLE)
}
#[inline]
unsafe fn cur_obj(this: *mut u8) -> *mut u8 {
    this.add(M_CUR + ST_OBJ)
}
#[inline]
unsafe fn obj_assign(dst: *mut u8, src: *const Obj) {
    core::ptr::copy_nonoverlapping(src.cast::<u8>(), dst, L::Obj_SIZE);
}
#[inline]
unsafe fn obj_table(o: *const u8) -> *const u8 {
    *(o.add(L::Obj_m_table) as *const *const u8)
}
#[inline]
unsafe fn obj_key(o: *const u8) -> i64 {
    *(o.add(L::Obj_m_key) as *const i64)
}
/// `m_tr` as a `Group*` (Transaction derives from Group at offset 0).
#[inline]
unsafe fn tr_group(this: *mut u8) -> *mut u8 {
    (*fld::<*mut u8>(this, M_TR)).add(L::Transaction_GROUP_BASE)
}
/// `Allocator::get_instance_version()` of a table's allocator.
#[inline]
unsafe fn instance_version(t: *const u8) -> u64 {
    let counter = &*(t.add(L::Table_m_alloc + L::Allocator_m_instance_versioning_counter) as *const AtomicU64);
    counter.load(Ordering::Relaxed)
}
#[inline]
unsafe fn table_ref(t: *mut u8) -> TableRef {
    TableRef { table: t, version: if t.is_null() { 0 } else { instance_version(t) } }
}

/// `Table::get_column_name(ColKey)` (inline).
unsafe fn table_get_column_name(t: *const u8, col_key: i64) -> StringData {
    let leaf_ndx = (col_key as u64 & 0xFFFF) as usize;
    let map = *(t.add(L::Table_m_leaf_ndx2spec_ndx + L::StdVector_start) as *const *const usize);
    crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), *map.add(leaf_ndx))
}

/// `Table::get_column_key(StringData)` (inline): the spec's name index, then
/// `spec_ndx2colkey`.
unsafe fn table_get_column_key(t: *const u8, name: StringData) -> i64 {
    let spec_ndx = crate::array_string_short::find_first(t.add(L::Table_m_spec + L::Spec_m_names), name, 0, NPOS);
    if spec_ndx == NPOS {
        return NULL_COL_KEY;
    }
    let s2l = *(t.add(L::Table_m_spec_ndx2leaf_ndx + L::StdVector_start) as *const *const u32);
    let l2c = *(t.add(L::Table_m_leaf_ndx2colkey + L::StdVector_start) as *const *const i64);
    *l2c.add(*s2l.add(spec_ndx) as usize)
}

/// `Table::get_dictionary_key_type(ColKey)` (inline), for a dictionary column:
/// the high bits of the spec's type entry.
pub(crate) unsafe fn table_get_dictionary_key_type(t: *const u8, col_key: i64) -> i32 {
    if col_key as u64 & ATTR_DICTIONARY == 0 {
        return L::DataType_String;
    }
    let leaf_ndx = (col_key as u64 & 0xFFFF) as usize;
    let map = *(t.add(L::Table_m_leaf_ndx2spec_ndx + L::StdVector_start) as *const *const usize);
    let types = crate::abi::array::ArrayPtr(t.add(L::Table_m_spec + L::Spec_m_types) as *mut u8);
    (types.get(*map.add(leaf_ndx)) >> 16) as i32
}

/// `StringData == StringData`: sizes, nullness, then the bytes.
unsafe fn string_data_eq(a: StringData, b: StringData) -> bool {
    a.size == b.size
        && a.data.is_null() == b.data.is_null()
        && (a.size == 0 || memcmp(a.data, b.data, a.size) == 0)
}

/// `Group::check_attached()`
unsafe fn check_attached(g: *mut u8) {
    if *fld::<u8>(g, L::Group_m_attached) == 0 {
        crate::serializer::throw_stale_accessor();
    }
}

// --- exceptions -----------------------------------------------------------------

/// `throw LogicError(ErrorCodes::TypeMismatch, util::format(fmt, args...))`
#[cold]
unsafe fn throw_type_mismatch(fmt: &CStr, args: &[StringData]) -> ! {
    use crate::exceptions::LogicError;
    let pe = PendingException::new(L::Exception_SIZE);
    let mut printables = [[0u64; 3]; 2];
    for (p, a) in printables.iter_mut().zip(args) {
        printable_from_string_data(p.as_mut_ptr().cast(), StringData { data: a.data, size: a.size });
    }
    let mut msg = StdStringObj::new();
    util_format(msg.ptr(), fmt.as_ptr().cast(), printables.as_ptr().cast(), args.len());
    msg.constructed(std_string_dispose);
    let data = *(msg.ptr() as *const *const u8);
    let len = *(msg.ptr().add(L::StdString_len) as *const usize);
    crate::exceptions::logic_error_c1(pe.ptr(), crate::error_codes::code::TypeMismatch, len, data);
    msg.destroy();
    pe.throw(LogicError::TI.as_ptr().cast(), logic_error_d1)
}
unsafe extern "C" fn logic_error_d1(this: *mut u8) {
    crate::exceptions::LogicError::d1(this)
}

/// `throw TableNameInUse()`
#[cold]
unsafe fn throw_table_name_in_use() -> ! {
    use crate::exceptions::TableNameInUse;
    let pe = PendingException::new(L::Exception_SIZE);
    let msg = b"The specified table name is already in use";
    crate::exceptions::invalid_argument_c1(pe.ptr(), crate::error_codes::code::TableNameInUse, msg.len(), msg.as_ptr());
    *(pe.ptr() as *mut *const u8) = (TableNameInUse::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(TableNameInUse::TI.as_ptr().cast(), table_name_in_use_d1)
}
unsafe extern "C" fn table_name_in_use_d1(this: *mut u8) {
    crate::exceptions::TableNameInUse::d1(this)
}

// --- guards for C++ temporaries ---------------------------------------------------

unsafe fn destroy_lnklst(p: *mut u8) {
    lnklst_d1(p)
}
unsafe fn destroy_dictionary(p: *mut u8) {
    dictionary_d1(p)
}
unsafe fn destroy_path(p: *mut u8) {
    path_dtor(p)
}
/// `~shared_ptr()`
unsafe fn destroy_shared_ptr(p: *mut u8) {
    let ctrl = *(p.add(8) as *const *mut u8);
    if !ctrl.is_null() {
        sp_release(ctrl);
    }
}
/// `~unique_ptr()` of a polymorphic object: the virtual deleting destructor.
unsafe fn destroy_unique_ptr(p: *mut u8) {
    let obj = *(p as *const *mut u8);
    if !obj.is_null() {
        vcall0(obj, D0_VSLOT);
    }
}
/// `~FieldValues()`: the vector's storage (elements are trivial).
unsafe fn destroy_field_values(p: *mut u8) {
    let begin = *(p.add(L::StdVector_start) as *const *mut u8);
    if !begin.is_null() {
        let cap = *(p.add(L::StdVector_end_of_storage) as *const *mut u8);
        operator_delete(begin, cap as usize - begin as usize);
    }
}

#[inline]
unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    let vptr = *(obj as *const *const u8);
    *(vptr.add(slot) as *const *const u8)
}
unsafe fn vcall0(obj: *mut u8, slot: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(obj, slot));
    f(obj)
}
/// `CollectionBase::get_obj()` (virtual): the owning object.
unsafe fn coll_get_obj(coll: *const u8) -> *const u8 {
    let f: unsafe extern "C-unwind" fn(*const u8) -> *const u8 =
        core::mem::transmute(vfn(coll, L::CollectionBase_get_obj_VSLOT));
    f(coll)
}
/// `CollectionBase::get_col_key()` (virtual)
unsafe fn coll_get_col_key(coll: *const u8) -> i64 {
    let f: unsafe extern "C-unwind" fn(*const u8) -> i64 =
        core::mem::transmute(vfn(coll, L::CollectionBase_get_col_key_VSLOT));
    f(coll)
}
/// `CollectionBase::get_short_path()` (virtual, returns `Path` by sret)
unsafe fn coll_get_short_path(ret: *mut u8, coll: *const u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
        core::mem::transmute(vfn(coll, L::CollectionBase_get_short_path_VSLOT));
    f(ret, coll);
}

// --- m_table_map: std::map<const Table*, Table*> ------------------------------------

#[inline]
unsafe fn n_key(n: *mut u8) -> usize {
    *fld::<usize>(n, N_KEY)
}
#[inline]
unsafe fn n_left(n: *mut u8) -> *mut u8 {
    *fld::<*mut u8>(n, L::RbNode_left)
}
#[inline]
unsafe fn n_right(n: *mut u8) -> *mut u8 {
    *fld::<*mut u8>(n, L::RbNode_right)
}

/// `_Rb_tree::_M_get_insert_unique_pos(k)` -> (x, p); p null when k exists.
unsafe fn get_insert_unique_pos(map: *mut u8, k: usize) -> (*mut u8, *mut u8) {
    let header = map.add(L::RbTree_header);
    let mut x = *fld::<*mut u8>(header, L::RbNode_parent);
    let mut y = header;
    let mut comp = true;
    while !x.is_null() {
        y = x;
        comp = k < n_key(x);
        x = if comp { n_left(x) } else { n_right(x) };
    }
    let mut j = y;
    if comp {
        if j == n_left(header) {
            return (x, y);
        }
        j = rb_tree_decrement(j);
    }
    if n_key(j) < k {
        return (core::ptr::null_mut(), y);
    }
    (j, core::ptr::null_mut())
}

/// `_Rb_tree::_M_get_insert_hint_unique_pos(pos, k)`
unsafe fn get_insert_hint_unique_pos(map: *mut u8, pos: *mut u8, k: usize) -> (*mut u8, *mut u8) {
    let header = map.add(L::RbTree_header);
    let leftmost = n_left(header);
    let rightmost = n_right(header);
    let size = *fld::<usize>(map, L::RbTree_node_count);
    if pos == header {
        if size > 0 && n_key(rightmost) < k {
            return (core::ptr::null_mut(), rightmost);
        }
        return get_insert_unique_pos(map, k);
    }
    if k < n_key(pos) {
        if pos == leftmost {
            return (leftmost, leftmost);
        }
        let before = rb_tree_decrement(pos);
        if n_key(before) < k {
            if n_right(before).is_null() {
                return (core::ptr::null_mut(), before);
            }
            return (pos, pos);
        }
        return get_insert_unique_pos(map, k);
    }
    if n_key(pos) < k {
        if pos == rightmost {
            return (core::ptr::null_mut(), rightmost);
        }
        let after = rb_tree_increment(pos);
        if k < n_key(after) {
            if n_right(pos).is_null() {
                return (core::ptr::null_mut(), pos);
            }
            return (after, after);
        }
        return get_insert_unique_pos(map, k);
    }
    (pos, core::ptr::null_mut())
}

/// `m_table_map[k]`: the node holding `k`, inserted (value null) if absent.
unsafe fn map_index(map: *mut u8, k: usize) -> *mut u8 {
    let header = map.add(L::RbTree_header);
    // lower_bound
    let mut x = *fld::<*mut u8>(header, L::RbNode_parent);
    let mut y = header;
    while !x.is_null() {
        if !(n_key(x) < k) {
            y = x;
            x = n_left(x);
        } else {
            x = n_right(x);
        }
    }
    if y != header && !(k < n_key(y)) {
        return y;
    }
    // _M_emplace_hint_unique(y, piecewise_construct, {k}, {})
    let z = operator_new(NODE_SIZE);
    *fld::<usize>(z, N_KEY) = k;
    *fld::<usize>(z, N_VAL) = 0;
    let (px, pp) = get_insert_hint_unique_pos(map, y, k);
    if pp.is_null() {
        operator_delete(z, NODE_SIZE);
        return px;
    }
    let insert_left = !px.is_null() || pp == header || k < n_key(pp);
    rb_tree_insert_and_rebalance(insert_left, z, pp, header);
    *fld::<usize>(map, L::RbTree_node_count) += 1;
    z
}

/// `_Rb_tree::_M_erase(x)`
unsafe fn map_erase(mut x: *mut u8) {
    while !x.is_null() {
        map_erase(n_right(x));
        let y = n_left(x);
        operator_delete(x, NODE_SIZE);
        x = y;
    }
}

// --- m_states: std::vector<State> ---------------------------------------------------

/// `m_states.push_back(m_current)`
unsafe fn states_push_back(this: *mut u8) {
    let v = this.add(M_STATES);
    let start = *fld::<*mut u8>(v, L::StdVector_start);
    let finish = *fld::<*mut u8>(v, L::StdVector_finish);
    let eos = *fld::<*mut u8>(v, L::StdVector_end_of_storage);
    let cur = this.add(M_CUR);
    if finish != eos {
        core::ptr::copy_nonoverlapping(cur, finish, STATE_SIZE);
        *fld::<*mut u8>(v, L::StdVector_finish) = finish.add(STATE_SIZE);
        return;
    }
    // _M_realloc_insert(end(), m_current)
    let size = (finish as usize - start as usize) / STATE_SIZE;
    if size == STATES_MAX {
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let len = match size.checked_add(size.max(1)) {
        Some(n) if n <= STATES_MAX => n,
        _ => STATES_MAX,
    };
    let new_start = operator_new(len * STATE_SIZE);
    core::ptr::copy_nonoverlapping(cur, new_start.add(size * STATE_SIZE), STATE_SIZE);
    if size > 0 {
        core::ptr::copy_nonoverlapping(start, new_start, size * STATE_SIZE);
    }
    if !start.is_null() {
        operator_delete(start, eos as usize - start as usize);
    }
    *fld::<*mut u8>(v, L::StdVector_start) = new_start;
    *fld::<*mut u8>(v, L::StdVector_finish) = new_start.add((size + 1) * STATE_SIZE);
    *fld::<*mut u8>(v, L::StdVector_end_of_storage) = new_start.add(len * STATE_SIZE);
}

// --- Group::get_table(StringData) (header-inline, first emitted here) -------------

/// `TableRef Group::get_table(StringData name)`
#[export_name = "_ZN5realm5Group9get_tableENS_10StringDataE"]
pub unsafe extern "C-unwind" fn group_get_table(g: *mut u8, name: StringData) -> TableRef {
    check_attached(g);
    table_ref(group_do_get_table_by_name(g, name))
}

// --- header-inline private helpers ---------------------------------------------------

/// `Table* get_table_in_destination_realm()`
#[export_name = "_ZN5realm5_impl15CopyReplication30get_table_in_destination_realmEv"]
pub unsafe extern "C-unwind" fn get_table_in_destination_realm(this: *mut u8) -> *mut u8 {
    let src = cur_table(this);
    let node = map_index(this.add(M_MAP), src as usize);
    let dest = fld::<*mut u8>(node, N_VAL);
    if (*dest).is_null() {
        let name = table_get_name(src);
        *dest = group_get_table(tr_group(this), name).table;
    }
    *dest
}

/// `ColKey get_colkey_in_destination_realm(ColKey c)`
#[export_name = "_ZN5realm5_impl15CopyReplication31get_colkey_in_destination_realmENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_colkey_in_destination_realm(this: *mut u8, c: i64) -> i64 {
    let col_name = table_get_column_name(cur_table(this), c);
    table_get_column_key(get_table_in_destination_realm(this), col_name)
}

/// `void sync(const CollectionBase& coll)`
#[export_name = "_ZN5realm5_impl15CopyReplication4syncERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn sync_collection(this: *mut u8, coll: *const u8) {
    let t = obj_table(coll_get_obj(coll));
    let key = obj_key(coll_get_obj(coll));
    sync(this, t, key);
}

// --- sync ------------------------------------------------------------------------

/// Captures of the `traverse_path` visitor in `sync`.
struct SyncVisit {
    first: bool,
    this: *mut u8,
}

/// `void sync(const Table* t, ObjKey obj_key)`: make `m_current` match.
#[export_name = "_ZN5realm5_impl15CopyReplication4syncEPKNS_5TableENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn sync(this: *mut u8, t: *const u8, key: i64) {
    if t == cur_table(this) && key == *fld::<i64>(this, M_CUR + ST_KEY) {
        return;
    }
    // Embedded objects are processed depth first: a parent's state may be on
    // the stack.
    let v = this.add(M_STATES);
    loop {
        let start = *fld::<*mut u8>(v, L::StdVector_start);
        let finish = *fld::<*mut u8>(v, L::StdVector_finish);
        if start == finish {
            break;
        }
        let back = finish.sub(STATE_SIZE);
        core::ptr::copy_nonoverlapping(back, this.add(M_CUR), STATE_SIZE);
        *fld::<*mut u8>(v, L::StdVector_finish) = back;
        if t == cur_table(this) && key == *fld::<i64>(this, M_CUR + ST_KEY) {
            return;
        }
    }
    let mut obj: Obj = [0; OBJ_WORDS];
    cluster_tree_get(&mut obj, t.add(L::Table_m_clusters), key);
    let pk_col = table_get_primary_key_column(t);
    if pk_col != NULL_COL_KEY {
        // A primary object.
        let mut pk = Mixed::null();
        obj_get_any(&mut pk, obj.as_ptr().cast(), pk_col);
        *fld::<*const u8>(this, M_CUR + ST_TABLE) = t;
        *fld::<i64>(this, M_CUR + ST_KEY) = key;
        let dest = get_table_in_destination_realm(this);
        let mut found: Obj = [0; OBJ_WORDS];
        table_get_object_with_primary_key(&mut found, dest, pk);
        obj_assign(cur_obj(this), &found);
    } else {
        // An embedded object: walk down from its primary owner.
        let mut visit = SyncVisit { first: true, this };
        let mut sizer = 0u8;
        obj_traverse_path(
            obj.as_ptr().cast(),
            (&raw mut visit).cast(),
            sync_visit,
            &raw mut sizer,
            sync_size,
            0,
        );
    }
}

unsafe extern "C-unwind" fn sync_size(_data: *mut u8, _n: usize) {}

/// The `traverse_path` visitor: `o` is the parent, `ck` the column holding
/// the next object down, `index` its list index or dictionary key.
unsafe extern "C-unwind" fn sync_visit(data: *mut u8, o: *const u8, ck: i64, index: Mixed) {
    let visit = &mut *(data as *mut SyncVisit);
    let this = visit.this;
    if visit.first {
        sync(this, obj_table(o), obj_key(o));
        visit.first = false;
    }
    let dest_col_key = get_colkey_in_destination_realm(this, ck);
    let mut src_obj: Obj = [0; OBJ_WORDS];
    let mut tmp: Obj = [0; OBJ_WORDS];
    if dest_col_key as u64 & ATTR_LIST != 0 {
        let ndx = index.w[0] as usize;
        {
            let mut ll = CxxObj::<LNKLST_WORDS>::new();
            lnklst_ctor(ll.ptr(), o, ck);
            ll.constructed(destroy_lnklst);
            lnklst_get_object(&mut src_obj, ll.ptr(), ndx);
            ll.destroy();
        }
        let mut ll = CxxObj::<LNKLST_WORDS>::new();
        lnklst_ctor(ll.ptr(), cur_obj(this), dest_col_key);
        ll.constructed(destroy_lnklst);
        lnklst_get_object(&mut tmp, ll.ptr(), ndx);
        obj_assign(cur_obj(this), &tmp);
        ll.destroy();
    } else if dest_col_key as u64 & ATTR_DICTIONARY != 0 {
        {
            let mut d = CxxObj::<DICT_WORDS>::new();
            obj_get_dictionary(d.ptr(), o, ck);
            d.constructed(destroy_dictionary);
            dictionary_get_object(&mut src_obj, d.ptr(), index.get_string());
            d.destroy();
        }
        let mut d = CxxObj::<DICT_WORDS>::new();
        obj_get_dictionary(d.ptr(), cur_obj(this), dest_col_key);
        d.constructed(destroy_dictionary);
        dictionary_get_object(&mut tmp, d.ptr(), index.get_string());
        obj_assign(cur_obj(this), &tmp);
        d.destroy();
    } else {
        // Obj::get_linked_object(ck): _get_linked_object(ck, get_any(ck))
        let mut link = Mixed::null();
        obj_get_any(&mut link, o, ck);
        obj_get_linked_object_(&mut src_obj, o, ck, link);
        obj_get_any(&mut link, cur_obj(this), dest_col_key);
        obj_get_linked_object_(&mut tmp, cur_obj(this), dest_col_key, link);
        obj_assign(cur_obj(this), &tmp);
    }
    *fld::<*const u8>(this, M_CUR + ST_TABLE) = obj_table(src_obj.as_ptr().cast());
    *fld::<i64>(this, M_CUR + ST_KEY) = obj_key(src_obj.as_ptr().cast());
}

// --- handle_link ---------------------------------------------------------------------

/// `Mixed handle_link(ColKey col_key, Mixed val, FunctionRef<void(TableRef)>
/// create_embedded_func)`: the link translated to the destination (a typed
/// link), or null for an embedded object, whose creation is left to
/// `create_embedded_func` after the current state is pushed.
#[export_name = "_ZN5realm5_impl15CopyReplication11handle_linkENS_6ColKeyENS_5MixedENS_4util11FunctionRefIFvNS_8TableRefEEEE"]
pub unsafe extern "C-unwind" fn handle_link(
    ret: *mut Mixed,
    this: *mut u8,
    col_key: i64,
    func_obj: *mut u8,
    func: EmbeddedFn,
    val: Mixed,
) -> *mut Mixed {
    let dest_col_key = get_colkey_in_destination_realm(this, col_key);
    let target_table;
    let dest_target_table;
    let dest_table = get_table_in_destination_realm(this);
    if val.m_type == L::Mixed_TYPE_TYPEDLINK {
        let table_key = val.w[1] as u32;
        // m_current.table->get_parent_group()->get_table(link.get_table_key())
        let g = table_get_parent_group(cur_table(this));
        check_attached(g);
        let ndx = group_key2ndx_checked(g, table_key);
        target_table = table_ref(group_do_get_table(g, ndx));
        let name = table_get_name(table_ref_arrow(&target_table));
        dest_target_table = group_get_table(tr_group(this), name);
    } else {
        target_table = table_get_opposite_table(cur_table(this), col_key);
        dest_target_table = table_get_opposite_table(dest_table, dest_col_key);
    }
    let pk_col = table_get_primary_key_column(table_ref_arrow(&target_table));
    if pk_col != NULL_COL_KEY {
        let tt = table_ref_arrow(&target_table);
        let mut target_obj: Obj = [0; OBJ_WORDS];
        cluster_tree_get(&mut target_obj, tt.add(L::Table_m_clusters), val.obj_key());
        let mut pk = Mixed::null();
        obj_get_any(&mut pk, target_obj.as_ptr().cast(), pk_col);
        let obj_key = table_get_objkey_from_primary_key(table_ref_arrow(&dest_target_table), &pk);
        let table_key = *fld::<u32>(table_ref_arrow(&dest_target_table), L::Table_m_key);
        // Mixed(ObjLink(table_key, obj_key)): null unless both are set.
        let m_type = if table_key == L::TableKey_null_value || obj_key == NULL_OBJ_KEY {
            0
        } else {
            L::Mixed_TYPE_TYPEDLINK
        };
        *ret = Mixed { m_type, _pad: 0, w: [obj_key as u64, table_key as u64] };
        return ret;
    }
    // Push the state and switch to the child, which is processed next.
    states_push_back(this);
    *fld::<i64>(this, M_CUR + ST_KEY) = val.obj_key();
    *fld::<*const u8>(this, M_CUR + ST_TABLE) = target_table.table;
    func(func_obj, dest_target_table);
    (*ret).m_type = 0;
    ret
}

// --- the Replication overrides ----------------------------------------------------------

/// `void add_class(TableKey, StringData name, Table::Type table_type)`
#[export_name = "_ZN5realm5_impl15CopyReplication9add_classENS_8TableKeyENS_10StringDataENS_5Table4TypeE"]
pub unsafe extern "C-unwind" fn add_class(this: *mut u8, _tk: u32, name: StringData, table_type: i32) {
    let table_type = table_type as u8;
    let g = tr_group(this);
    check_attached(g);
    let existing = table_ref(group_do_get_table_by_name(g, name));
    if const_table_ref_bool(&existing) {
        if *fld::<u8>(table_ref_arrow(&existing), L::Table_m_table_type) != table_type {
            throw_type_mismatch(c"Incompatible class: %1", &[name]);
        }
        return;
    }
    // m_tr->add_table(name, table_type)
    let g = tr_group(this);
    check_attached(g);
    if crate::array_string_short::find_first(g.add(L::Group_m_table_names), StringData { data: name.data, size: name.size }, 0, NPOS)
        != NPOS
    {
        throw_table_name_in_use();
    }
    let t = group_do_add_table(g, name, table_type as i32, true);
    instance_version(t);
}

/// `void add_class_with_primary_key(TableKey, StringData name, DataType type,
/// StringData pk_name, bool nullable, Table::Type table_type)`
#[export_name = "_ZN5realm5_impl15CopyReplication26add_class_with_primary_keyENS_8TableKeyENS_10StringDataENS_8DataTypeES3_bNS_5Table4TypeE"]
pub unsafe extern "C-unwind" fn add_class_with_primary_key(
    this: *mut u8,
    _tk: u32,
    name: StringData,
    ty: i32,
    pk_name: StringData,
    nullable: i32,
    table_type: i32,
) {
    let g = tr_group(this);
    check_attached(g);
    let existing = table_ref(group_do_get_table_by_name(g, name));
    if const_table_ref_bool(&existing) {
        let pk_col = table_get_primary_key_column(table_ref_arrow(&existing));
        let pk_type = ((pk_col as u64 >> 16) & 0x3F) as i32;
        if pk_type != ty
            || !string_data_eq(
                table_get_column_name(table_ref_arrow(&existing), pk_col),
                StringData { data: pk_name.data, size: pk_name.size },
            )
        {
            throw_type_mismatch(c"Incompatible class: %1", &[name]);
        }
        return;
    }
    group_add_table_with_primary_key(g, name, ty, pk_name, nullable as u8 != 0, table_type as u8 as i32);
}

/// `void insert_column(const Table* t, ColKey col_key, DataType type,
/// StringData name, Table* dest)`
#[export_name = "_ZN5realm5_impl15CopyReplication13insert_columnEPKNS_5TableENS_6ColKeyENS_8DataTypeENS_10StringDataEPS2_"]
pub unsafe extern "C-unwind" fn insert_column(
    this: *mut u8,
    t: *const u8,
    col_key: i64,
    ty: i32,
    name: StringData,
    dest: *mut u8,
) {
    *fld::<*const u8>(this, M_CUR + ST_TABLE) = t;
    let table = get_table_in_destination_realm(this);
    let existing = table_get_column_key(table, StringData { data: name.data, size: name.size });
    if existing != NULL_COL_KEY {
        if (existing ^ col_key) as u32 & TYPE_AND_ATTRS != 0 {
            let table_name = table_get_name(t);
            throw_type_mismatch(c"Incompatible property: %1::%2", &[table_name, name]);
        }
        return;
    }
    let ck = col_key as u64;
    let coll_bits = |ct: u32| OPT_ENGAGED | ct as u64;
    if !dest.is_null() {
        let target_name = table_get_name(dest);
        let target = group_get_table(tr_group(this), target_name);
        let coll = if ck & ATTR_LIST != 0 {
            coll_bits(L::CollectionType_List)
        } else if ck & ATTR_SET != 0 {
            coll_bits(L::CollectionType_Set)
        } else if ck & ATTR_DICTIONARY != 0 {
            coll_bits(L::CollectionType_Dictionary)
        } else {
            OPT_NONE
        };
        table_add_link_column(table, table_ref_deref(&target), name, coll, L::DataType_String);
        return;
    }
    let nullable = ck & ATTR_NULLABLE != 0;
    if ck & ATTR_LIST != 0 {
        table_add_column(table, ty, name, nullable, coll_bits(L::CollectionType_List), L::DataType_String);
    } else if ck & ATTR_SET != 0 {
        table_add_column(table, ty, name, nullable, coll_bits(L::CollectionType_Set), L::DataType_String);
    } else if ck & ATTR_DICTIONARY != 0 {
        let key_type = table_get_dictionary_key_type(t, col_key);
        table_add_column(table, ty, name, nullable, coll_bits(L::CollectionType_Dictionary), key_type);
    } else {
        let new_col_key = table_add_column(table, ty, name, nullable, OPT_NONE, L::DataType_String);
        let index_type = table_search_index_type(t, col_key);
        if index_type != L::IndexType_None {
            table_add_search_index(table, new_col_key, index_type);
        }
    }
}

/// `void create_object_with_primary_key(const Table* t, ObjKey key, Mixed pk)`
#[export_name = "_ZN5realm5_impl15CopyReplication30create_object_with_primary_keyEPKNS_5TableENS_6ObjKeyENS_5MixedE"]
pub unsafe extern "C-unwind" fn create_object_with_primary_key(this: *mut u8, t: *const u8, key: i64, pk: Mixed) {
    *fld::<*const u8>(this, M_CUR + ST_TABLE) = t;
    *fld::<i64>(this, M_CUR + ST_KEY) = key;
    let dest = get_table_in_destination_realm(this);
    let mut values = CxxObj::<FIELD_VALUES_WORDS>::new();
    field_values_ctor(values.ptr(), core::ptr::null(), 0);
    values.constructed(destroy_field_values);
    let mut obj: Obj = [0; OBJ_WORDS];
    table_create_object_with_primary_key(&mut obj, dest, &pk, values.ptr(), L::Table_UpdateMode_all, core::ptr::null_mut());
    values.destroy();
    obj_assign(cur_obj(this), &obj);
}

/// Captures of the `set` lambda.
struct SetCapture {
    this: *mut u8,
    dest_col_key: *const i64,
}

/// `void set(const Table* t, ColKey col_key, ObjKey key, Mixed value, Instruction)`
#[export_name = "_ZN5realm5_impl15CopyReplication3setEPKNS_5TableENS_6ColKeyENS_6ObjKeyENS_5MixedENS0_11InstructionE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, t: *const u8, col_key: i64, key: i64, value: Mixed, _instr: i32) {
    sync(this, t, key);
    let dest_col_key = get_colkey_in_destination_realm(this, col_key);
    let mut value = value;
    if value.is_link() {
        let mut cap = SetCapture { this, dest_col_key: &dest_col_key };
        let mut r = Mixed::null();
        handle_link(&mut r, this, col_key, (&raw mut cap).cast(), set_embedded, value);
        value = r;
        if value.m_type == 0 {
            return;
        }
    }
    obj_set_any(cur_obj(this), dest_col_key, value, false);
}

/// The `set` lambda: reuse the destination's embedded object, or create it.
unsafe extern "C-unwind" fn set_embedded(data: *mut u8, dest_target_table: TableRef) {
    let cap = &*(data as *const SetCapture);
    let this = cap.this;
    let dest_col_key = *cap.dest_col_key;
    let mut embedded: Obj = [0; OBJ_WORDS];
    let key = obj_get_obj_key(cur_obj(this), dest_col_key);
    if key != NULL_OBJ_KEY {
        cluster_tree_get(&mut embedded, table_ref_arrow(&dest_target_table).add(L::Table_m_clusters), key);
    } else {
        obj_create_and_set_linked_object(&mut embedded, cur_obj(this), dest_col_key, false);
    }
    obj_assign(cur_obj(this), &embedded);
}

/// `void list_clear(const CollectionBase& coll)`
#[export_name = "_ZN5realm5_impl15CopyReplication10list_clearERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn list_clear(this: *mut u8, coll: *const u8) {
    sync_collection(this, coll);
    let dest_col_key = get_colkey_in_destination_realm(this, coll_get_col_key(coll));
    let mut list = CxxObj::<1>::new();
    obj_get_listbase_ptr(list.ptr(), cur_obj(this), dest_col_key);
    list.constructed(destroy_unique_ptr);
    vcall0(*(list.ptr() as *const *mut u8), L::LstBase_clear_VSLOT);
    list.destroy();
}

/// `path[0] = dest_col_key` on a `Path` from `get_short_path()`.
unsafe fn set_first_path_element(path: *mut u8, col_key: i64) {
    let first = *(path.add(L::StdVector_start) as *const *mut u8);
    let ty = fld::<i32>(first, L::PathElement_m_type);
    if *ty == L::PathElement_Type_key {
        string_m_dispose(first);
    }
    *fld::<i64>(first, L::PathElement_int_val) = col_key;
    *ty = L::PathElement_Type_column;
}

/// Captures of the `list_insert` lambda.
struct ListCapture {
    this: *mut u8,
    dest_col_key: *const i64,
    idx: *const usize,
}

/// `void list_insert(const CollectionBase& coll, size_t idx, Mixed value, size_t)`
#[export_name = "_ZN5realm5_impl15CopyReplication11list_insertERKNS_14CollectionBaseEmNS_5MixedEm"]
pub unsafe extern "C-unwind" fn list_insert(this: *mut u8, coll: *const u8, idx: usize, value: Mixed, _prior_size: usize) {
    let col_key = coll_get_col_key(coll);
    sync_collection(this, coll);
    let dest_col_key = get_colkey_in_destination_realm(this, col_key);
    let mut path = CxxObj::<PATH_WORDS>::new();
    coll_get_short_path(path.ptr(), coll);
    path.constructed(destroy_path);
    set_first_path_element(path.ptr(), dest_col_key);
    let mut coll_ptr = CxxObj::<2>::new();
    obj_get_collection_ptr(coll_ptr.ptr(), cur_obj(this), path.ptr());
    coll_ptr.constructed(destroy_shared_ptr);
    let raw = *(coll_ptr.ptr() as *const *mut u8);
    let list = if raw.is_null() {
        core::ptr::null_mut()
    } else {
        __dynamic_cast(raw, &raw const TI_COLLECTION, &raw const TI_LST_BASE, 0)
    };
    let mut value = value;
    if value.is_link() {
        let mut cap = ListCapture { this, dest_col_key: &dest_col_key, idx: &idx };
        let mut r = Mixed::null();
        handle_link(&mut r, this, col_key, (&raw mut cap).cast(), list_embedded, value);
        value = r;
        if value.m_type == 0 {
            coll_ptr.destroy();
            path.destroy();
            return;
        }
    }
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, Mixed) =
        core::mem::transmute(vfn(list, L::LstBase_insert_any_VSLOT));
    f(list, idx, value);
    coll_ptr.destroy();
    path.destroy();
}

/// The `list_insert` lambda: create the embedded object in the (cleared)
/// destination list.
unsafe extern "C-unwind" fn list_embedded(data: *mut u8, _dest_target_table: TableRef) {
    let cap = &*(data as *const ListCapture);
    let this = cap.this;
    let mut ll = CxxObj::<LNKLST_WORDS>::new();
    lnklst_ctor(ll.ptr(), cur_obj(this), *cap.dest_col_key);
    ll.constructed(destroy_lnklst);
    let mut obj: Obj = [0; OBJ_WORDS];
    lnklst_create_and_insert_linked_object(&mut obj, ll.ptr(), *cap.idx);
    obj_assign(cur_obj(this), &obj);
    ll.destroy();
}

/// `void set_insert(const CollectionBase& coll, size_t, Mixed value)`
#[export_name = "_ZN5realm5_impl15CopyReplication10set_insertERKNS_14CollectionBaseEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn set_insert(this: *mut u8, coll: *const u8, _ndx: usize, value: Mixed) {
    let col_key = coll_get_col_key(coll);
    sync_collection(this, coll);
    let dest_col_key = get_colkey_in_destination_realm(this, col_key);
    let mut set = CxxObj::<1>::new();
    obj_get_setbase_ptr(set.ptr(), cur_obj(this), dest_col_key);
    set.constructed(destroy_unique_ptr);
    let mut value = value;
    if value.is_link() {
        let mut nothing = 0u8;
        let mut r = Mixed::null();
        handle_link(&mut r, this, col_key, &raw mut nothing, set_embedded_none, value);
        value = r;
    }
    let s = *(set.ptr() as *const *mut u8);
    let f: unsafe extern "C-unwind" fn(*mut u8, Mixed) -> [u64; 2] =
        core::mem::transmute(vfn(s, L::SetBase_insert_any_VSLOT));
    f(s, value);
    set.destroy();
}

/// The `set_insert` lambda: sets cannot hold embedded objects.
unsafe extern "C-unwind" fn set_embedded_none(_data: *mut u8, _dest_target_table: TableRef) {}

/// Captures of the `dictionary_insert` lambda.
struct DictCapture {
    dict: *const *mut u8,
    key: *const Mixed,
    this: *mut u8,
}

/// `void dictionary_insert(const CollectionBase& coll, size_t, Mixed key, Mixed value)`
#[export_name = "_ZN5realm5_impl15CopyReplication17dictionary_insertERKNS_14CollectionBaseEmNS_5MixedES5_"]
pub unsafe extern "C-unwind" fn dictionary_insert(this: *mut u8, coll: *const u8, _ndx: usize, key: Mixed, value: Mixed) {
    let col_key = coll_get_col_key(coll);
    sync_collection(this, coll);
    let dest_col_key = get_colkey_in_destination_realm(this, col_key);
    let mut path = CxxObj::<PATH_WORDS>::new();
    coll_get_short_path(path.ptr(), coll);
    path.constructed(destroy_path);
    set_first_path_element(path.ptr(), dest_col_key);
    let mut coll_ptr = CxxObj::<2>::new();
    obj_get_collection_ptr(coll_ptr.ptr(), cur_obj(this), path.ptr());
    coll_ptr.constructed(destroy_shared_ptr);
    let raw = *(coll_ptr.ptr() as *const *mut u8);
    let dict = if raw.is_null() {
        core::ptr::null_mut()
    } else {
        __dynamic_cast(raw, &raw const TI_COLLECTION, &raw const TI_DICTIONARY, 0)
    };
    let mut value = value;
    if value.is_link() {
        let mut cap = DictCapture { dict: &dict, key: &key, this };
        let mut r = Mixed::null();
        handle_link(&mut r, this, col_key, (&raw mut cap).cast(), dictionary_embedded, value);
        value = r;
        if value.m_type == 0 {
            coll_ptr.destroy();
            path.destroy();
            return;
        }
    }
    let mut result = [0u64; INSERT_RESULT_WORDS];
    dictionary_insert_kv(result.as_mut_ptr().cast(), dict, key, value);
    coll_ptr.destroy();
    path.destroy();
}

/// The `dictionary_insert` lambda: reuse the embedded object already under
/// `key`, or create it.
unsafe extern "C-unwind" fn dictionary_embedded(data: *mut u8, dest_target_table: TableRef) {
    let cap = &*(data as *const DictCapture);
    let this = cap.this;
    let dict = *cap.dict;
    let ndx = dictionary_find_any_key(dict, *cap.key);
    let mut obj: Obj = [0; OBJ_WORDS];
    if ndx != NPOS {
        let mut val = Mixed::null();
        dictionary_get_any(&mut val, dict, ndx);
        if val.m_type == L::Mixed_TYPE_LINK {
            cluster_tree_get(&mut obj, table_ref_arrow(&dest_target_table).add(L::Table_m_clusters), val.obj_key());
            obj_assign(cur_obj(this), &obj);
            return;
        }
    }
    dictionary_create_and_insert_linked_object(&mut obj, dict, *cap.key);
    obj_assign(cur_obj(this), &obj);
}

// --- destructors, vtable, RTTI ----------------------------------------------------------

/// `~CopyReplication()` (D1/D2): the map, the state stack, `m_tr`, then the
/// `Replication` base.
#[export_name = "_ZN5realm5_impl15CopyReplicationD2Ev"]
pub unsafe extern "C" fn copy_replication_d2(this: *mut u8) {
    *fld::<*const u8>(this, 0) = (&raw const COPY_REPLICATION_VTABLE).cast::<u8>().wrapping_add(16);
    let header = this.add(M_MAP + L::RbTree_header);
    map_erase(*fld::<*mut u8>(header, L::RbNode_parent));
    let v = this.add(M_STATES);
    let start = *fld::<*mut u8>(v, L::StdVector_start);
    if !start.is_null() {
        let eos = *fld::<*mut u8>(v, L::StdVector_end_of_storage);
        operator_delete(start, eos as usize - start as usize);
    }
    let ctrl = *fld::<*mut u8>(this, M_TR + 8);
    if !ctrl.is_null() {
        sp_release(ctrl);
    }
    crate::replication::replication_d2(this);
}
#[export_name = "_ZN5realm5_impl15CopyReplicationD1Ev"]
pub unsafe extern "C" fn copy_replication_d1(this: *mut u8) {
    copy_replication_d2(this)
}
#[export_name = "_ZN5realm5_impl15CopyReplicationD0Ev"]
pub unsafe extern "C" fn copy_replication_d0(this: *mut u8) {
    copy_replication_d2(this);
    operator_delete(this, L::CopyReplication_SIZE);
}

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

#[export_name = "_ZTSN5realm5_impl15CopyReplicationE"]
pub static COPY_REPLICATION_TYPEINFO_NAME: [u8; 32] = *b"N5realm5_impl15CopyReplicationE\0";

#[export_name = "_ZTIN5realm5_impl15CopyReplicationE"]
pub static COPY_REPLICATION_TYPEINFO: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(COPY_REPLICATION_TYPEINFO_NAME.as_ptr()),
    Slot(&raw const TI_REPLICATION),
];

/// `vtable for _impl::CopyReplication` (order from `objdump -r` of the oracle
/// object): the overrides, and `Replication`'s own entries elsewhere.
#[export_name = "_ZTVN5realm5_impl15CopyReplicationE"]
pub static COPY_REPLICATION_VTABLE: [Slot; 41] = {
    use crate::replication as r;
    [
        Slot(core::ptr::null()),
        Slot(COPY_REPLICATION_TYPEINFO.as_ptr().cast()),
        Slot(copy_replication_d1 as *const u8),
        Slot(copy_replication_d0 as *const u8),
        Slot(add_class as *const u8),
        Slot(add_class_with_primary_key as *const u8),
        Slot(r::erase_class as *const u8),
        Slot(r::rename_class as *const u8),
        Slot(insert_column as *const u8),
        Slot(r::erase_column as *const u8),
        Slot(r_rename_column as *const u8),
        Slot(r::add_int as *const u8),
        Slot(set as *const u8),
        Slot(r::list_set as *const u8),
        Slot(list_insert as *const u8),
        Slot(r::list_move as *const u8),
        Slot(r::list_erase as *const u8),
        Slot(list_clear as *const u8),
        Slot(set_insert as *const u8),
        Slot(r::set_erase as *const u8),
        Slot(r::set_clear as *const u8),
        Slot(dictionary_insert as *const u8),
        Slot(r::dictionary_set as *const u8),
        Slot(r::dictionary_erase as *const u8),
        Slot(r::dictionary_clear as *const u8),
        Slot(r::create_object as *const u8),
        Slot(create_object_with_primary_key as *const u8),
        Slot(r::remove_object as *const u8),
        Slot(r_typed_link_change as *const u8),
        Slot(r::nullify_link as *const u8),
        Slot(r::link_list_nullify as *const u8),
        Slot(r::initialize as *const u8),
        Slot(r::get_history_type as *const u8),
        Slot(r::get_history_schema_version as *const u8),
        Slot(r::is_upgradable_history_schema as *const u8),
        Slot(r::upgrade_history_schema as *const u8),
        Slot(r::get_history_write as *const u8),
        Slot(r::create_history_read as *const u8),
        Slot(r::do_initiate_transact as *const u8),
        Slot(r::prepare_changeset as *const u8),
        Slot(r::finalize_changeset as *const u8),
    ]
};
