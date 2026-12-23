//! `realm::converters` (object_converter.cpp): copying an object's values
//! into another object, in the same Realm or another one, with the fewest
//! writes. `Obj::handle_multiple_backlinks_during_schema_migration` drives it
//! through `EmbeddedObjectConverter::track` / `process_pending`; the client
//! reset code (sync, not built here) calls the rest.
//!
//! Every function mirrors the oracle's object code: the same out-of-line calls
//! in the same order, the same virtual slots, and the same heap traffic
//! (`std::vector<size_t>` growth, `PathElement` key strings, the converter
//! cache in `process_pending`). The oracle inlines a good deal of header code,
//! rebuilt here from its object code:
//!
//! * `Lst<Mixed>` is `final`, so `size()` and `get_any()` / `get()` are inlined:
//!   `update_if_needed()` (out of line), the tree's cached size, the bounds
//!   check (`out_of_bounds(.., "get()", ..)`), then the cached leaf or
//!   `get_uncached`, and unresolved links read as null.
//! * `LnkLst::remove(ndx)`: `Lst<ObjKey>::update_if_needed()` and the
//!   unresolved-list refresh, `virtual2real`, `Lst<ObjKey>::remove`,
//!   `update_unresolved`.
//! * `Table::get_column_name` / `get_column_key` / `get_column_keys()` in the
//!   `InterRealmObjectConverter` constructor, read off the spec arrays.
//! * `Group::get_table(TableKey)` / `get_table(StringData)`.
//! * `util::FlatMap<TableKey, InterRealmObjectConverter>` in
//!   `process_pending` (a sorted `std::vector` of pairs, moved bitwise).
//!
//! Release builds compile `REALM_ASSERT` out, so the asserts in the source
//! have no code here either.

use crate::abi::layout as L;
use crate::array_string_short::StringData;
use crate::cxx::{operator_new, CxxObj};
use crate::index_string::vec::{CVec, LocalVec};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::mem::{offset_of, size_of};
use core::ptr::{null, null_mut};

const OBJECT_CONVERTER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object_converter.cpp\0");

// ---------------------------------------------------------------------------
// Value types, as the C++ lays them out
// ---------------------------------------------------------------------------

/// `Mixed`: `int m_type` (data type + 1, 0 = null) and a 16-byte payload.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Mixed {
    ty: u32,
    pad: u32,
    a: u64,
    b: u64,
}
const _: () = assert!(size_of::<Mixed>() == L::Mixed_SIZE);

const MT_STRING: u32 = 3;
const MT_LINK: u32 = 13;
const MT_TYPED_LINK: u32 = 17;
const MT_LIST: u32 = 20;
const MT_DICTIONARY: u32 = 22;

impl Mixed {
    const NULL: Mixed = Mixed { ty: 0, pad: 0, a: 0, b: 0 };

    /// `is_type(type_Link, type_TypedLink)`
    #[inline]
    fn is_link(&self) -> bool {
        self.ty.wrapping_sub(MT_LINK) & !4 == 0
    }

    /// `Mixed(ObjKey)`: null for the null key.
    fn from_obj_key(key: i64) -> Mixed {
        if key != -1 {
            Mixed { ty: MT_LINK, pad: 0, a: key as u64, b: 0 }
        } else {
            Mixed::NULL
        }
    }

    /// `Mixed(ObjLink{table, key})`: null unless both halves are set.
    fn from_obj_link(table: u32, key: i64) -> Mixed {
        if key == -1 || table == NULL_TABLE_KEY {
            Mixed::NULL
        } else {
            Mixed { ty: MT_TYPED_LINK, pad: 0, a: key as u64, b: table as u64 }
        }
    }

    /// `Mixed(StringData)`: null for a null string.
    fn from_string(s: StringData) -> Mixed {
        if s.data.is_null() {
            Mixed::NULL
        } else {
            Mixed { ty: MT_STRING, pad: 0, a: s.data as u64, b: s.size as u64 }
        }
    }

    /// `get_string()` (null for a null value).
    fn get_string(&self) -> StringData {
        if self.ty == 0 {
            StringData { data: null(), size: 0 }
        } else {
            StringData { data: self.a as *const u8, size: self.b as usize }
        }
    }
}

/// `std::pair<Mixed, Mixed>` from `Dictionary::get_pair`.
#[repr(C)]
#[derive(Clone, Copy)]
struct MixedPair {
    first: Mixed,
    second: Mixed,
}

/// `TableRef` / `ConstTableRef`: the table and its instance version.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TableRef {
    table: *mut u8,
    version: u64,
}
const NULL_TABLE_REF: TableRef = TableRef { table: null_mut(), version: 0 };

/// `Obj` (64 bytes; the copy constructor copies 0x3d of them).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Obj([u64; 8]);
const _: () = assert!(size_of::<Obj>() == L::Obj_SIZE);
const OBJ_COPY_BYTES: usize = 0x3d;

impl Obj {
    /// `Obj()`: null table, null key, `m_row_ndx` / `m_storage_version` -1.
    const DEFAULT: Obj = Obj([0, 0, u64::MAX, 0, 0, u64::MAX, u64::MAX, 0]);

    #[inline]
    fn key(&self) -> i64 {
        self.0[L::Obj_m_key / 8] as i64
    }
}

unsafe fn copy_obj(dst: *mut Obj, src: *const Obj) {
    core::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, OBJ_COPY_BYTES);
}

/// `InterRealmValueConverter::ConversionResult`
#[repr(C)]
pub struct ConversionResult {
    converted_value: Mixed,
    requires_new_embedded_object: bool,
    src_embedded_to_check: Obj,
}
const _: () = assert!(size_of::<ConversionResult>() == L::ConversionResult_SIZE);
const _: () = assert!(offset_of!(ConversionResult, converted_value) == L::ConversionResult_converted_value);
const _: () =
    assert!(offset_of!(ConversionResult, requires_new_embedded_object) == L::ConversionResult_requires_new_embedded_object);
const _: () = assert!(offset_of!(ConversionResult, src_embedded_to_check) == L::ConversionResult_src_embedded_to_check);

impl ConversionResult {
    fn new() -> Self {
        ConversionResult { converted_value: Mixed::NULL, requires_new_embedded_object: false, src_embedded_to_check: Obj::DEFAULT }
    }
}

/// `InterRealmValueConverter`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Irvc {
    dst_link_table: TableRef,
    src_table: TableRef,
    dst_table: TableRef,
    src_col: i64,
    dst_col: i64,
    opposite_of_src: TableRef,
    opposite_of_dst: TableRef,
    embedded_converter: *mut Eoc,
    is_embedded_link: bool,
    primitive_types_only: bool,
}
const _: () = assert!(size_of::<Irvc>() == L::IRVC_SIZE);
const _: () = assert!(offset_of!(Irvc, dst_link_table) == L::IRVC_m_dst_link_table);
const _: () = assert!(offset_of!(Irvc, src_table) == L::IRVC_m_src_table);
const _: () = assert!(offset_of!(Irvc, dst_table) == L::IRVC_m_dst_table);
const _: () = assert!(offset_of!(Irvc, src_col) == L::IRVC_m_src_col);
const _: () = assert!(offset_of!(Irvc, dst_col) == L::IRVC_m_dst_col);
const _: () = assert!(offset_of!(Irvc, opposite_of_src) == L::IRVC_m_opposite_of_src);
const _: () = assert!(offset_of!(Irvc, opposite_of_dst) == L::IRVC_m_opposite_of_dst);
const _: () = assert!(offset_of!(Irvc, embedded_converter) == L::IRVC_m_embedded_converter);
const _: () = assert!(offset_of!(Irvc, is_embedded_link) == L::IRVC_m_is_embedded_link);
const _: () = assert!(offset_of!(Irvc, primitive_types_only) == L::IRVC_m_primitive_types_only);

/// `EmbeddedObjectConverter::EmbeddedToCheck`
#[repr(C)]
#[derive(Clone, Copy)]
struct EmbeddedToCheck {
    embedded_in_src: Obj,
    embedded_in_dst: Obj,
}
const _: () = assert!(size_of::<EmbeddedToCheck>() == L::EmbeddedToCheck_SIZE);
const _: () = assert!(offset_of!(EmbeddedToCheck, embedded_in_dst) == L::EmbeddedToCheck_embedded_in_dst);

/// `EmbeddedObjectConverter`: `std::vector<EmbeddedToCheck> embedded_pending`.
#[repr(C)]
pub struct Eoc {
    embedded_pending: CVec<EmbeddedToCheck>,
}
const _: () = assert!(size_of::<Eoc>() == L::EmbeddedObjectConverter_SIZE);

/// `InterRealmObjectConverter`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Iroc {
    embedded_tracker: *mut Eoc,
    columns_cache: CVecRaw<Irvc>,
}
const _: () = assert!(size_of::<Iroc>() == L::IROC_SIZE);
const _: () = assert!(offset_of!(Iroc, columns_cache) == L::IROC_m_columns_cache);

/// A `std::vector<T>`'s three pointers as a plain value, for structs that are
/// moved bitwise (the converter cache entries).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CVecRaw<T> {
    begin: *mut T,
    end: *mut T,
    cap: *mut T,
}

impl<T> CVecRaw<T> {
    const EMPTY: Self = CVecRaw { begin: null_mut(), end: null_mut(), cap: null_mut() };
}

/// `std::pair<TableKey, InterRealmObjectConverter>`
#[repr(C)]
#[derive(Clone, Copy)]
struct ConverterPair {
    key: u32,
    conv: Iroc,
}
const _: () = assert!(size_of::<ConverterPair>() == L::ConverterPair_SIZE);
const _: () = assert!(offset_of!(ConverterPair, conv) == L::ConverterPair_second);

/// `Dictionary::Iterator` (trivially copyable, passed by value).
#[repr(C)]
#[derive(Clone, Copy)]
struct DictIter([u64; L::DictIter_SIZE / 8]);

/// `std::pair<Dictionary::Iterator, bool>` from `Dictionary::insert`.
#[repr(C)]
struct DictInsertResult([u64; L::DictionaryInsertResult_SIZE / 8]);

/// `std::pair<size_t, bool>` from `SetBase::insert_any` / `erase_any`.
#[repr(C)]
struct SizeBool {
    ndx: usize,
    found: usize,
}

const NULL_COL_KEY: i64 = i64::MAX;
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;
const NPOS: usize = usize::MAX;

/// `ColKey` attribute bits (attributes start at bit 22).
const COL_ATTR_LIST: i64 = 1 << (22 + 5);
const COL_ATTR_DICTIONARY: i64 = 1 << (22 + 6);
const COL_ATTR_SET: i64 = 1 << (22 + 7);
/// `col_type_Mixed`, `col_type_Link`, `col_type_TypedLink`: the column types
/// that need link conversion.
const LINKISH_COL_TYPES: u64 = (1 << 6) | (1 << 12) | (1 << 16);
const DATA_TYPE_MIXED: i32 = 6;

/// `LnkLst::get_mutable_tree()`'s vtable slot, as the oracle reads it.
const LNKLST_GET_MUTABLE_TREE_VSLOT: usize = 0x180;
/// The deleting destructor's slot.
const D0_VSLOT: usize = 8;

const GET_MSG: &[u8] = b"get()\0";

// ---------------------------------------------------------------------------
// Out-of-line callees
// ---------------------------------------------------------------------------

#[allow(clashing_extern_declarations, improper_ctypes)]
extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, n: usize);
    #[link_name = "_ZTIN5realm7LstBaseE"]
    static TI_LSTBASE: u8;
    #[link_name = "_ZTIN5realm6LnkLstE"]
    static TI_LNKLST: u8;
    #[link_name = "_ZTIN5realm3LstINS_5MixedEEE"]
    static TI_LST_MIXED: u8;
    #[link_name = "__dynamic_cast"]
    fn dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
    #[link_name = "_ZNK5realm5Mixed7compareERKS0_"]
    fn mixed_compare_raw(this: *const crate::array_mixed::Mixed, other: *const crate::array_mixed::Mixed) -> i32;
    #[link_name = "_ZNK5realm16ArrayStringShort10find_firstENS_10StringDataEmm"]
    fn array_string_short_find_first(this: *const u8, value: StringData, begin: usize, end: usize) -> usize;
}

#[allow(clashing_extern_declarations, improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(msg: *const u8) -> !;
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(msg: *const u8) -> !;


    #[link_name = "_ZNK5realm13ConstTableRefcvbEv"]
    fn const_table_ref_bool(r: *const TableRef) -> bool;
    #[link_name = "_ZNK5realm13ConstTableRefptEv"]
    fn const_table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZN5realm9Allocator20get_instance_versionEv"]
    fn allocator_get_instance_version(alloc: *mut u8) -> u64;

    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(t: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm5Table8get_nameEv"]
    fn table_get_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    fn table_get_primary_key_column(t: *const u8) -> i64;
    #[link_name = "_ZNK5realm5Table15get_primary_keyENS_6ObjKeyE"]
    fn table_get_primary_key(t: *const u8, key: i64) -> Mixed;
    #[link_name = "_ZNK5realm5Table27get_object_with_primary_keyENS_5MixedE"]
    fn table_get_object_with_primary_key(t: *const u8, pk: Mixed) -> Obj;
    #[link_name = "_ZN5realm5Table13create_objectENS_6ObjKeyERKNS_11FieldValuesE"]
    fn table_create_object(t: *mut u8, key: i64, values: *const [u64; 3]) -> Obj;
    #[link_name = "_ZNSt6vectorIN5realm10FieldValueESaIS1_EED1Ev"]
    fn field_values_d1(v: *mut [u64; 3]);
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    fn table_get_opposite_table(t: *const u8, col: i64) -> TableRef;
    #[link_name = "_ZNK5realm11ClusterTree3getENS_6ObjKeyE"]
    fn cluster_tree_get(tree: *const u8, key: i64) -> Obj;
    #[link_name = "_ZNK5realm4Spec7get_keyEm"]
    fn spec_get_key(spec: *const u8, ndx: usize) -> i64;

    #[link_name = "_ZNK5realm5Group15key2ndx_checkedENS_8TableKeyE"]
    fn group_key2ndx_checked(g: *const u8, key: u32) -> usize;
    #[link_name = "_ZN5realm5Group12do_get_tableEm"]
    fn group_do_get_table(g: *mut u8, ndx: usize) -> *mut u8;
    #[link_name = "_ZN5realm5Group12do_get_tableENS_10StringDataE"]
    fn group_do_get_table_by_name(g: *mut u8, name: StringData) -> *mut u8;

    #[link_name = "_ZNK5realm3Obj16get_listbase_ptrENS_6ColKeyE"]
    fn obj_get_listbase_ptr(ret: *mut *mut u8, obj: *const Obj, col: i64) -> *mut *mut u8;
    #[link_name = "_ZNK5realm3Obj15get_setbase_ptrENS_6ColKeyE"]
    fn obj_get_setbase_ptr(ret: *mut *mut u8, obj: *const Obj, col: i64) -> *mut *mut u8;
    #[link_name = "_ZNK5realm3Obj14get_dictionaryENS_6ColKeyE"]
    fn obj_get_dictionary(ret: *mut u8, obj: *const Obj, col: i64) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
    fn obj_get_any(obj: *const Obj, col: i64) -> Mixed;
    #[link_name = "_ZN5realm3Obj14set_collectionENS_6ColKeyENS_14CollectionTypeE"]
    fn obj_set_collection(obj: *mut Obj, col: i64, ty: u32) -> *mut Obj;
    #[link_name = "_ZN5realm3Obj28create_and_set_linked_objectENS_6ColKeyEb"]
    fn obj_create_and_set_linked_object(obj: *mut Obj, col: i64, is_default: bool) -> Obj;
    #[link_name = "_ZN5realm3Obj7set_anyENS_6ColKeyENS_5MixedEb"]
    fn obj_set_any(obj: *mut Obj, col: i64, value: Mixed, is_default: bool) -> *mut Obj;

    #[link_name = "_ZN5realm3LstINS_5MixedEEC1ERKNS_3ObjENS_6ColKeyE"]
    fn lst_mixed_c1(this: *mut u8, obj: *const Obj, col: i64);
    #[link_name = "_ZN5realm3LstINS_5MixedEED1Ev"]
    fn lst_mixed_d1(this: *mut u8);
    #[link_name = "_ZNK5realm3LstINS_5MixedEE16update_if_neededEv"]
    fn lst_mixed_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZN5realm3LstINS_5MixedEE14set_collectionERKNS_11PathElementENS_14CollectionTypeE"]
    fn lst_mixed_set_collection(this: *mut u8, path: *const u8, ty: u32);
    #[link_name = "_ZN5realm3LstINS_5MixedEE17insert_collectionERKNS_11PathElementENS_14CollectionTypeE"]
    fn lst_mixed_insert_collection(this: *mut u8, path: *const u8, ty: u32);
    #[link_name = "_ZN5realm3LstINS_5MixedEE3setEmS1_"]
    fn lst_mixed_set(this: *mut u8, ndx: usize, value: Mixed) -> Mixed;
    #[link_name = "_ZN5realm3LstINS_5MixedEE6insertEmS1_"]
    fn lst_mixed_insert(this: *mut u8, ndx: usize, value: Mixed);
    #[link_name = "_ZN5realm3LstINS_5MixedEE6removeEm"]
    fn lst_mixed_remove(this: *mut u8, ndx: usize) -> Mixed;
    #[link_name = "_ZNK5realm3LstINS_5MixedEE8get_listERKNS_11PathElementE"]
    fn lst_mixed_get_list(ret: *mut [*mut u8; 2], this: *const u8, path: *const u8) -> *mut [*mut u8; 2];
    #[link_name = "_ZNK5realm3LstINS_5MixedEE14get_dictionaryERKNS_11PathElementE"]
    fn lst_mixed_get_dictionary(ret: *mut [*mut u8; 2], this: *const u8, path: *const u8) -> *mut [*mut u8; 2];
    #[link_name = "_ZNK5realm9BPlusTreeINS_5MixedEE12get_uncachedEm"]
    fn bptree_mixed_get_uncached(tree: *const u8, ndx: usize) -> Mixed;
    #[link_name = "_ZNK5realm10ArrayMixed3getEm"]
    fn array_mixed_get(arr: *const u8, ndx: usize) -> Mixed;

    #[link_name = "_ZN5realm6LnkLst28create_and_set_linked_objectEm"]
    fn lnklst_create_and_set_linked_object(this: *mut u8, ndx: usize) -> Obj;
    #[link_name = "_ZN5realm6LnkLst31create_and_insert_linked_objectEm"]
    fn lnklst_create_and_insert_linked_object(this: *mut u8, ndx: usize) -> Obj;
    #[link_name = "_ZNK5realm3LstINS_6ObjKeyEE16update_if_neededEv"]
    fn lst_objkey_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZN5realm3LstINS_6ObjKeyEE6removeEm"]
    fn lst_objkey_remove(this: *mut u8, ndx: usize) -> i64;
    #[link_name = "_ZN5realm5_impl12virtual2realERKSt6vectorImSaImEEm"]
    fn virtual2real(vec: *const u8, ndx: usize) -> usize;
    #[link_name = "_ZN5realm5_impl17update_unresolvedERSt6vectorImSaImEEPKNS_9BPlusTreeINS_6ObjKeyEEE"]
    fn update_unresolved(vec: *mut u8, tree: *const u8);

    #[link_name = "_ZN5realm10DictionaryC1ERKNS_3ObjENS_6ColKeyE"]
    fn dictionary_c1(this: *mut u8, obj: *const Obj, col: i64);
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZNK5realm10Dictionary19get_value_data_typeEv"]
    fn dictionary_get_value_data_type(this: *const u8) -> i32;
    #[link_name = "_ZNK5realm10Dictionary4sizeEv"]
    fn dictionary_size(this: *const u8) -> usize;
    #[link_name = "_ZNK5realm10Dictionary8get_pairEm"]
    fn dictionary_get_pair(this: *const u8, ndx: usize) -> MixedPair;
    #[link_name = "_ZNK5realm10Dictionary7get_keyEm"]
    fn dictionary_get_key(this: *const u8, ndx: usize) -> Mixed;
    #[link_name = "_ZNK5realm10Dictionary3getENS_5MixedE"]
    fn dictionary_get(this: *const u8, key: Mixed) -> Mixed;
    #[link_name = "_ZNK5realm10Dictionary5beginEv"]
    fn dictionary_begin(this: *const u8) -> DictIter;
    #[link_name = "_ZN5realm10Dictionary5eraseENS0_8IteratorE"]
    fn dictionary_erase(this: *mut u8, it: DictIter) -> DictIter;
    #[link_name = "_ZN5realm10Dictionary6insertENS_5MixedES1_"]
    fn dictionary_insert(this: *mut u8, key: Mixed, value: Mixed) -> DictInsertResult;
    #[link_name = "_ZN5realm10Dictionary31create_and_insert_linked_objectENS_5MixedE"]
    fn dictionary_create_and_insert_linked_object(this: *mut u8, key: Mixed) -> Obj;
    #[link_name = "_ZN5realm10Dictionary17insert_collectionERKNS_11PathElementENS_14CollectionTypeE"]
    fn dictionary_insert_collection(this: *mut u8, path: *const u8, ty: u32);
    #[link_name = "_ZNK5realm10Dictionary8get_listERKNS_11PathElementE"]
    fn dictionary_get_list(ret: *mut [*mut u8; 2], this: *const u8, path: *const u8) -> *mut [*mut u8; 2];
    #[link_name = "_ZNK5realm10Dictionary14get_dictionaryERKNS_11PathElementE"]
    fn dictionary_get_dictionary(ret: *mut [*mut u8; 2], this: *const u8, path: *const u8) -> *mut [*mut u8; 2];

    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_counted_base_release(ctrl: *mut u8);
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// `Mixed::compare`
unsafe fn mixed_compare(this: *const Mixed, other: *const Mixed) -> i32 {
    mixed_compare_raw(this.cast(), other.cast())
}

#[inline]
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    (p.add(off) as *const T).read()
}

#[inline]
unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    let vtable = *(obj as *const *const u8);
    *(vtable.add(slot) as *const *const u8)
}

unsafe fn vcall_size(c: *const u8) -> usize {
    let f: unsafe extern "C-unwind" fn(*const u8) -> usize = core::mem::transmute(vfn(c, L::LstBase_size_VSLOT));
    f(c)
}

unsafe fn vcall_get_any(c: *const u8, slot: usize, ndx: usize) -> Mixed {
    let f: unsafe extern "C-unwind" fn(*const u8, usize) -> Mixed = core::mem::transmute(vfn(c, slot));
    f(c, ndx)
}

/// `Group::check_attached()`: a detached group throws `StaleAccessor`.
unsafe fn check_attached(g: *const u8) {
    if rd::<u8>(g, L::Group_m_attached) == 0 {
        crate::serializer::throw_stale_accessor();
    }
}

/// `TableRef(t)`: the table and its allocator's instance version.
unsafe fn make_table_ref(t: *mut u8) -> TableRef {
    TableRef { table: t, version: if t.is_null() { 0 } else { allocator_get_instance_version(t) } }
}

/// `Obj::operator bool` (the `TableRef` test).
fn obj_is_set(o: &Obj) -> bool {
    o.0[0] != 0 || o.0[1] != 0
}

/// `Table::create_object()` with the default `FieldValues{}`, destroyed after.
unsafe fn create_object(t: *mut u8) -> Obj {
    let mut values = [0u64; 3];
    let obj = table_create_object(t, -1, &values);
    field_values_d1(&mut values);
    obj
}

/// `Table::get_object(key)`: `m_clusters.get(key)`.
unsafe fn table_get_object(t: *const u8, key: i64) -> Obj {
    cluster_tree_get(t.add(L::Table_m_clusters), key)
}

/// A `std::unique_ptr<CollectionBase>` local: virtual deleting destructor.
struct UniquePtr(*mut u8);

impl Drop for UniquePtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(self.0, D0_VSLOT));
                f(self.0)
            }
        }
    }
}

/// A `std::shared_ptr<T>` local (`get_list` / `get_dictionary`).
struct SharedPtr([*mut u8; 2]);

impl SharedPtr {
    fn new() -> Self {
        SharedPtr([null_mut(); 2])
    }
    fn get(&self) -> *mut u8 {
        self.0[0]
    }
}

impl Drop for SharedPtr {
    fn drop(&mut self) {
        if !self.0[1].is_null() {
            unsafe { sp_counted_base_release(self.0[1]) }
        }
    }
}

/// A `PathElement` temporary: an index, or a key holding a `std::string`.
struct PathElement {
    buf: [u64; L::PathElement_SIZE / 8],
}

impl PathElement {
    fn index(ndx: usize) -> Self {
        let mut p = PathElement { buf: [0; L::PathElement_SIZE / 8] };
        unsafe {
            (p.buf.as_mut_ptr() as *mut u8).add(L::PathElement_int_val).cast::<i64>().write(ndx as i64);
            p.set_type(L::PathElement_Type_index);
        }
        p
    }

    /// `PathElement(StringData)`. The guard must not move once the string is
    /// built (a short string points into itself), so it is built in place.
    unsafe fn init_key(&mut self, s: StringData) {
        if s.data.is_null() && s.size != 0 {
            throw_logic_error(b"basic_string: construction from null is not valid\0".as_ptr());
        }
        let bytes: &[u8] = if s.size == 0 { &[] } else { core::slice::from_raw_parts(s.data, s.size) };
        std_string_from_bytes(self.buf.as_mut_ptr().cast(), bytes);
        self.set_type(L::PathElement_Type_key);
    }

    fn key_slot() -> Self {
        let mut p = PathElement { buf: [0; L::PathElement_SIZE / 8] };
        unsafe { p.set_type(L::PathElement_Type_index) };
        p
    }

    unsafe fn set_type(&mut self, t: i32) {
        (self.buf.as_mut_ptr() as *mut u8).add(L::PathElement_m_type).cast::<i32>().write(t);
    }

    fn ptr(&self) -> *const u8 {
        self.buf.as_ptr().cast()
    }
}

impl Drop for PathElement {
    fn drop(&mut self) {
        unsafe {
            let p = self.buf.as_mut_ptr() as *mut u8;
            if *(p.add(L::PathElement_m_type) as *const i32) == L::PathElement_Type_key {
                std_string_dispose(p);
            }
        }
    }
}

type LstMixedObj = CxxObj<{ L::LstMixed_SIZE / 8 }>;
type DictionaryObj = CxxObj<{ L::Dictionary_SIZE / 8 }>;

unsafe fn destroy_lst_mixed(p: *mut u8) {
    lst_mixed_d1(p)
}
unsafe fn destroy_dictionary(p: *mut u8) {
    dictionary_d1(p)
}

// ---------------------------------------------------------------------------
// Inlined Lst<Mixed> / LnkLst members
// ---------------------------------------------------------------------------

unsafe fn lst_tree(l: *const u8) -> *const u8 {
    rd::<*const u8>(l, L::LstMixed_m_tree)
}

/// `Lst<Mixed>::size()`
unsafe fn lst_size(l: *const u8) -> usize {
    if lst_mixed_update_if_needed(l) != L::UpdateStatus_Detached {
        rd::<usize>(lst_tree(l), L::BPlusTreeBase_m_size)
    } else {
        0
    }
}

/// `Lst<Mixed>::get(ndx)` / `get_any(ndx)` (`do_get(ndx, "get()")`).
unsafe fn lst_get(l: *const u8, ndx: usize) -> Mixed {
    let sz = lst_size(l);
    if ndx >= sz {
        crate::collection::out_of_bounds(l, GET_MSG.as_ptr(), ndx, sz);
    }
    let tree = lst_tree(l);
    let begin: usize = rd(tree, L::BPlusTreeBase_m_cached_leaf_begin);
    let mut v = if ndx >= begin && ndx < rd::<usize>(tree, L::BPlusTreeBase_m_cached_leaf_end) {
        array_mixed_get(tree.add(L::BPlusTreeMixed_m_leaf_cache + L::BPlusTreeMixed_LeafNode_ARRAY_BASE), ndx - begin)
    } else {
        bptree_mixed_get_uncached(tree, ndx)
    };
    // An unresolved link reads as null.
    if (v.ty == MT_TYPED_LINK || v.ty == MT_LINK) && (v.a as i64) < -1 {
        v.ty = 0;
    }
    v
}

/// `LnkLst::remove(ndx)`
unsafe fn lnklst_remove(lnk: *mut u8, ndx: usize) {
    let list = lnk.add(L::LnkLst_m_list);
    let unresolved = lnk.add(L::LnkLst_m_unresolved);
    // ObjCollectionBase::update_if_needed()
    let status = lst_objkey_update_if_needed(list);
    if status == L::UpdateStatus_Detached {
        let v = unresolved as *mut [*mut u8; 3];
        (*v)[1] = (*v)[0];
    } else if status == L::UpdateStatus_Updated {
        let f: unsafe extern "C-unwind" fn(*const u8) -> *const u8 =
            core::mem::transmute(vfn(lnk, LNKLST_GET_MUTABLE_TREE_VSLOT));
        update_unresolved(unresolved, f(lnk));
    }
    let real = virtual2real(unresolved, ndx);
    lst_objkey_remove(list, real);
    update_unresolved(unresolved, rd::<*const u8>(list, L::LstObjKey_m_tree));
}

// ---------------------------------------------------------------------------
// std::vector<size_t>::push_back (first defined by object_converter.cpp.o)
// ---------------------------------------------------------------------------

#[export_name = "_ZNSt6vectorImSaImEE9push_backERKm"]
pub unsafe extern "C-unwind" fn vector_size_t_push_back(v: *mut u8, value: *const usize) {
    (*(v as *mut CVec<usize>)).push(*value)
}

// ---------------------------------------------------------------------------
// EmbeddedObjectConverter
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm10converters23EmbeddedObjectConverter5trackERKNS_3ObjES4_"]
pub unsafe extern "C-unwind" fn track(this: *mut Eoc, e_src: *const Obj, e_dst: *const Obj) {
    let mut entry = EmbeddedToCheck { embedded_in_src: Obj::DEFAULT, embedded_in_dst: Obj::DEFAULT };
    copy_obj(&mut entry.embedded_in_src, e_src);
    copy_obj(&mut entry.embedded_in_dst, e_dst);
    (*this).embedded_pending.push(entry);
}

/// The `FlatMap<TableKey, InterRealmObjectConverter>` local: its converters'
/// column caches, then its own storage, are freed when it goes out of scope.
struct ConverterMap(CVec<ConverterPair>);

impl ConverterMap {
    /// `lower_bound` on the key.
    unsafe fn lower_bound(&self, key: u32) -> usize {
        let base = self.0.begin;
        let mut first = 0usize;
        let mut len = self.0.len();
        while len > 0 {
            let half = len >> 1;
            if (*base.add(first + half)).key < key {
                first += half + 1;
                len -= half + 1;
            } else {
                len = half;
            }
        }
        first
    }

    /// `std::vector::insert(pos, std::move(value))`: shift up in place when
    /// there is room, otherwise reallocate as `_M_realloc_insert` does.
    unsafe fn insert_at(&mut self, pos: usize, value: ConverterPair) {
        let v = &mut self.0;
        let len = v.len();
        if v.end != v.cap {
            if pos != len {
                core::ptr::copy(v.begin.add(pos), v.begin.add(pos + 1), len - pos);
            }
            v.begin.add(pos).write(value);
            v.end = v.end.add(1);
            return;
        }
        let max = isize::MAX as usize / size_of::<ConverterPair>();
        if len == max {
            throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let mut new_len = len + len.max(1);
        if new_len < len || new_len > max {
            new_len = max;
        }
        let p = operator_new(new_len * size_of::<ConverterPair>()) as *mut ConverterPair;
        p.add(pos).write(value);
        if pos != 0 {
            core::ptr::copy_nonoverlapping(v.begin, p, pos);
        }
        if len != pos {
            core::ptr::copy_nonoverlapping(v.begin.add(pos), p.add(pos + 1), len - pos);
        }
        if !v.begin.is_null() {
            operator_delete_sized(v.begin.cast(), v.capacity() * size_of::<ConverterPair>());
        }
        v.begin = p;
        v.end = p.add(len + 1);
        v.cap = p.add(new_len);
    }
}

impl Drop for ConverterMap {
    fn drop(&mut self) {
        unsafe {
            let v = &mut self.0;
            let mut e = v.begin;
            while e != v.end {
                free_columns_cache(&mut (*e).conv.columns_cache);
                e = e.add(1);
            }
            if !v.begin.is_null() {
                operator_delete_sized(v.begin.cast(), v.capacity() * size_of::<ConverterPair>());
            }
        }
    }
}

unsafe fn free_columns_cache(c: &mut CVecRaw<Irvc>) {
    if !c.begin.is_null() {
        operator_delete_sized(c.begin.cast(), c.cap.offset_from(c.begin) as usize * size_of::<Irvc>());
    }
}

#[export_name = "_ZN5realm10converters23EmbeddedObjectConverter15process_pendingEv"]
pub unsafe extern "C-unwind" fn process_pending(this: *mut Eoc) {
    let mut converters = ConverterMap(CVec::new());
    let pending_vec = &mut (*this).embedded_pending;
    while !pending_vec.is_empty() {
        let pending: EmbeddedToCheck = *pending_vec.end.sub(1);
        pending_vec.end = pending_vec.end.sub(1);

        let dst_table = TableRef { table: pending.embedded_in_dst.0[0] as *mut u8, version: pending.embedded_in_dst.0[1] };
        let dst_table_key: u32 = rd(table_ref_arrow(&dst_table), L::Table_m_key);
        let mut pos = converters.lower_bound(dst_table_key);
        if pos == converters.0.len() || (*converters.0.begin.add(pos)).key != dst_table_key {
            let src_table =
                TableRef { table: pending.embedded_in_src.0[0] as *mut u8, version: pending.embedded_in_src.0[1] };
            let mut conv = core::mem::MaybeUninit::<Iroc>::uninit();
            iroc_ctor(conv.as_mut_ptr(), src_table, dst_table, this);
            let conv = conv.assume_init();
            // FlatMap::insert: a second lower_bound, then the vector insert.
            pos = converters.lower_bound(dst_table_key);
            if pos != converters.0.len() && (*converters.0.begin.add(pos)).key == dst_table_key {
                let mut c = conv;
                free_columns_cache(&mut c.columns_cache);
            } else {
                converters.insert_at(pos, ConverterPair { key: dst_table_key, conv });
            }
        }
        let converter = &mut (*converters.0.begin.add(pos)).conv;
        iroc_copy(converter, &pending.embedded_in_src, &pending.embedded_in_dst as *const Obj as *mut Obj, null_mut());
    }
}

// ---------------------------------------------------------------------------
// InterRealmValueConverter
// ---------------------------------------------------------------------------

unsafe fn irvc_ctor(this: *mut Irvc, src_table: TableRef, src_col: i64, dst_table: TableRef, dst_col: i64, ec: *mut Eoc) {
    let col_type = ((src_col as u64 as u32) >> 16) & 0x3f;
    let primitive = (LINKISH_COL_TYPES >> col_type) & 1 == 0;
    this.write(Irvc {
        dst_link_table: NULL_TABLE_REF,
        src_table,
        dst_table,
        src_col,
        dst_col,
        opposite_of_src: NULL_TABLE_REF,
        opposite_of_dst: NULL_TABLE_REF,
        embedded_converter: ec,
        is_embedded_link: false,
        primitive_types_only: primitive,
    });
    if !primitive {
        let me = &mut *this;
        me.opposite_of_src = table_get_opposite_table(const_table_ref_arrow(&src_table), src_col);
        me.opposite_of_dst = table_get_opposite_table(const_table_ref_arrow(&dst_table), dst_col);
        if const_table_ref_bool(&me.opposite_of_src) {
            me.is_embedded_link = rd::<u8>(table_ref_arrow(&me.opposite_of_src), L::Table_m_table_type) == L::Table_Type_Embedded;
        }
    }
}

#[export_name = "_ZN5realm10converters24InterRealmValueConverterC2ENS_13ConstTableRefENS_6ColKeyES2_S3_PNS0_23EmbeddedObjectConverterE"]
pub unsafe extern "C-unwind" fn irvc_c2(
    this: *mut Irvc,
    src_table: TableRef,
    src_col: i64,
    dst_table: TableRef,
    dst_col: i64,
    ec: *mut Eoc,
) {
    irvc_ctor(this, src_table, src_col, dst_table, dst_col, ec)
}

#[export_name = "_ZN5realm10converters24InterRealmValueConverterC1ENS_13ConstTableRefENS_6ColKeyES2_S3_PNS0_23EmbeddedObjectConverterE"]
pub unsafe extern "C-unwind" fn irvc_c1(
    this: *mut Irvc,
    src_table: TableRef,
    src_col: i64,
    dst_table: TableRef,
    dst_col: i64,
    ec: *mut Eoc,
) {
    irvc_ctor(this, src_table, src_col, dst_table, dst_col, ec)
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter18track_new_embeddedERKNS_3ObjES4_"]
pub unsafe extern "C-unwind" fn track_new_embedded(this: *const Irvc, src: *const Obj, dst: *const Obj) {
    track((*this).embedded_converter, src, dst)
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter13is_collectionENS_5MixedE"]
pub unsafe extern "C-unwind" fn is_collection(_this: *const Irvc, mixed: Mixed) -> bool {
    mixed.ty & !2 == MT_LIST
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter18to_collection_typeENS_5MixedE"]
pub unsafe extern "C-unwind" fn to_collection_type(_this: *const Irvc, mixed: Mixed) -> u32 {
    if mixed.ty == MT_LIST || mixed.ty == MT_DICTIONARY {
        // CollectionType::List / Dictionary are the data types.
        return mixed.ty - 1;
    }
    // REALM_UNREACHABLE()
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unreachable code\0".as_ptr(), OBJECT_CONVERTER_CPP.as_ptr(), 645, &mut empty)
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter14cmp_src_to_dstENS_5MixedES2_PNS1_16ConversionResultEPb"]
pub unsafe extern "C-unwind" fn cmp_src_to_dst(
    this: *const Irvc,
    src: Mixed,
    dst: Mixed,
    converted_src_out: *mut ConversionResult,
    did_update_out: *mut bool,
) -> i32 {
    let me = &*this;
    let cmp: i32;
    let mut converted_src = Mixed::NULL;
    if me.primitive_types_only || !src.is_link() {
        converted_src = src;
        cmp = mixed_compare(&src, &dst);
    } else if const_table_ref_bool(&me.opposite_of_src) {
        let src_link_key = src.a as i64;
        if me.is_embedded_link {
            let src_embedded = table_get_object(table_ref_arrow(&me.opposite_of_src), src_link_key);
            if dst.is_link() {
                // No need to set the link: there is an embedded object here.
                let dst_embedded = table_get_object(table_ref_arrow(&me.opposite_of_dst), dst.a as i64);
                converted_src = Mixed::from_obj_key(dst_embedded.key());
                track(me.embedded_converter, &src_embedded, &dst_embedded);
                if !converted_src_out.is_null() {
                    (*converted_src_out).converted_value = converted_src;
                }
                return 0;
            }
            cmp = mixed_compare(&src, &dst);
            if !converted_src_out.is_null() {
                (*converted_src_out).requires_new_embedded_object = true;
                copy_obj(&mut (*converted_src_out).src_embedded_to_check, &src_embedded);
            }
        } else {
            let dst_key = if me.opposite_of_dst == me.opposite_of_src {
                // The same Realm: the ObjKey carries over.
                table_get_object(table_ref_arrow(&me.opposite_of_dst), src_link_key).key()
            } else if table_get_primary_key_column(table_ref_arrow(&me.opposite_of_src)) != NULL_COL_KEY {
                let src_link_pk = table_get_primary_key(table_ref_arrow(&me.opposite_of_src), src_link_key);
                table_get_object_with_primary_key(table_ref_arrow(&me.opposite_of_dst), src_link_pk).key()
            } else {
                create_object(table_ref_arrow(&me.opposite_of_dst)).key()
            };
            converted_src = Mixed::from_obj_key(dst_key);
            if dst.ty == MT_TYPED_LINK {
                let dst_key = Mixed::from_obj_key(dst.a as i64);
                cmp = mixed_compare(&converted_src, &dst_key);
            } else {
                cmp = mixed_compare(&converted_src, &dst);
            }
        }
    } else {
        let src_key = src.a as i64;
        let src_table_key = src.b as u32;
        if src_key < -1 {
            // An unresolved link is not transferred.
            cmp = mixed_compare(&converted_src, &dst);
        } else {
            let g = table_get_parent_group(const_table_ref_arrow(&me.src_table));
            check_attached(g);
            let ndx = group_key2ndx_checked(g, src_table_key);
            let src_link_table = make_table_ref(group_do_get_table(g, ndx));
            let dst_group = table_get_parent_group(const_table_ref_arrow(&me.dst_table));
            let name = table_get_name(table_ref_arrow(&src_link_table));
            check_attached(dst_group);
            let dst_link_table = make_table_ref(group_do_get_table_by_name(dst_group, name));
            if table_get_primary_key_column(table_ref_arrow(&src_link_table)) != NULL_COL_KEY {
                let src_pk = table_get_primary_key(table_ref_arrow(&src_link_table), src_key);
                let dst_link = table_get_object_with_primary_key(table_ref_arrow(&dst_link_table), src_pk);
                if obj_is_set(&dst_link) {
                    let tk: u32 = rd(table_ref_arrow(&dst_link_table), L::Table_m_key);
                    converted_src = Mixed::from_obj_link(tk, dst_link.key());
                }
            } else if src_link_table == dst_link_table {
                let dst_link = table_get_object(table_ref_arrow(&dst_link_table), src_key);
                let tk: u32 = rd(table_ref_arrow(&dst_link_table), L::Table_m_key);
                converted_src = Mixed::from_obj_link(tk, dst_link.key());
            } else {
                let dst_link = create_object(table_ref_arrow(&dst_link_table));
                let tk: u32 = rd(table_ref_arrow(&dst_link_table), L::Table_m_key);
                converted_src = Mixed::from_obj_link(tk, dst_link.key());
            }
            cmp = mixed_compare(&converted_src, &dst);
        }
    }
    if !converted_src_out.is_null() {
        (*converted_src_out).converted_value = converted_src;
    }
    if !did_update_out.is_null() && cmp != 0 {
        *did_update_out = true;
    }
    cmp
}

/// `copy_list(src, dst, update_out)`: make `dst` equal `src`, rewriting only
/// the middle section between the common prefix and suffix.
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter9copy_listERKNS_7LstBaseERS2_Pb"]
pub unsafe extern "C-unwind" fn copy_list(this: *const Irvc, src: *const u8, dst: *mut u8, update_out: *mut bool) {
    let mut updated = false;
    let len_src = vcall_size(src);
    let len_dst_orig = vcall_size(dst);
    let mut len_min = len_src.min(len_dst_orig);

    let mut ndx = 0usize;
    let mut suffix_len = 0usize;

    while ndx < len_min && {
        // Arguments are evaluated right to left.
        let d = vcall_get_any(dst, L::LstBase_get_any_VSLOT, ndx);
        let s = vcall_get_any(src, L::LstBase_get_any_VSLOT, ndx);
        cmp_src_to_dst(this, s, d, null_mut(), update_out) == 0
    } {
        ndx += 1;
    }

    if ndx == len_src && len_src == len_dst_orig {
        // All equal: early out.
        if !update_out.is_null() {
            *update_out = false;
        }
        return;
    }

    let suffix_len_max = len_min - ndx;

    while suffix_len < suffix_len_max && {
        let d = vcall_get_any(dst, L::LstBase_get_any_VSLOT, len_dst_orig - 1 - suffix_len);
        let s = vcall_get_any(src, L::LstBase_get_any_VSLOT, len_src - 1 - suffix_len);
        cmp_src_to_dst(this, s, d, null_mut(), update_out) == 0
    } {
        suffix_len += 1;
    }

    len_min -= ndx + suffix_len;

    let dst_as_link_list = dynamic_cast(dst, &TI_LSTBASE, &TI_LNKLST, 0);
    let is_link_to_deleted_object = |v: &Mixed| !dst_as_link_list.is_null() && v.ty == 0;

    let mut dst_to_erase = LocalVec(CVec::<usize>::new());
    for _ in 0..len_min {
        let mut converted_src = ConversionResult::new();
        let src_value = vcall_get_any(src, L::LstBase_get_any_VSLOT, ndx);
        let dst_value = vcall_get_any(dst, L::LstBase_get_any_VSLOT, ndx);
        if cmp_src_to_dst(this, src_value, dst_value, &mut converted_src, update_out) != 0 {
            if converted_src.requires_new_embedded_object {
                let embedded = lnklst_create_and_set_linked_object(dst_as_link_list, ndx);
                track_new_embedded(this, &converted_src.src_embedded_to_check, &embedded);
            } else if is_link_to_deleted_object(&converted_src.converted_value) {
                // Lists cannot hold a null link: erase it afterwards.
                dst_to_erase.0.push(ndx);
            } else {
                let f: unsafe extern "C-unwind" fn(*mut u8, usize, Mixed) =
                    core::mem::transmute(vfn(dst, L::LstBase_set_any_VSLOT));
                f(dst, ndx, converted_src.converted_value);
            }
            updated = true;
        }
        ndx += 1;
    }

    // New elements are inserted in dst.
    while ndx < len_src - suffix_len {
        let mut converted_src = ConversionResult::new();
        let src_value = vcall_get_any(src, L::LstBase_get_any_VSLOT, ndx);
        cmp_src_to_dst(this, src_value, Mixed::NULL, &mut converted_src, update_out);
        let dst_ndx_to_insert = vcall_size(dst) - suffix_len;
        if converted_src.requires_new_embedded_object {
            let embedded = lnklst_create_and_insert_linked_object(dst_as_link_list, dst_ndx_to_insert);
            track_new_embedded(this, &converted_src.src_embedded_to_check, &embedded);
        } else if is_link_to_deleted_object(&converted_src.converted_value) {
            // A link to an object that no longer exists is not inserted.
        } else {
            let f: unsafe extern "C-unwind" fn(*mut u8, usize, Mixed) =
                core::mem::transmute(vfn(dst, L::LstBase_insert_any_VSLOT));
            f(dst, dst_ndx_to_insert, converted_src.converted_value);
        }
        ndx += 1;
        updated = true;
    }
    // Excess elements are removed from dst.
    if vcall_size(dst) > len_src {
        let f: unsafe extern "C-unwind" fn(*mut u8, usize, usize) =
            core::mem::transmute(vfn(dst, L::LstBase_remove_range_VSLOT));
        let to = vcall_size(dst) - suffix_len;
        f(dst, len_src - suffix_len, to);
        updated = true;
    }

    while !dst_to_erase.0.is_empty() {
        let ndx_to_remove = *dst_to_erase.0.end.sub(1);
        lnklst_remove(dst_as_link_list, ndx_to_remove);
        dst_to_erase.0.end = dst_to_erase.0.end.sub(1);
    }
    if updated && !update_out.is_null() {
        *update_out = updated;
    }
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter8copy_setERKNS_7SetBaseERS2_Pb"]
pub unsafe extern "C-unwind" fn copy_set(this: *const Irvc, src: *const u8, dst: *mut u8, update_out: *mut bool) {
    let mut sorted_src = LocalVec(CVec::<usize>::new());
    let mut sorted_dst = LocalVec(CVec::<usize>::new());
    let mut to_insert = LocalVec(CVec::<usize>::new());
    let mut to_delete = LocalVec(CVec::<usize>::new());
    let sort: unsafe extern "C-unwind" fn(*const u8, *mut CVec<usize>, bool) =
        core::mem::transmute(vfn(src, L::SetBase_sort_VSLOT));
    sort(src, &mut sorted_src.0, true);
    let sort: unsafe extern "C-unwind" fn(*const u8, *mut CVec<usize>, bool) =
        core::mem::transmute(vfn(dst, L::SetBase_sort_VSLOT));
    sort(dst, &mut sorted_dst.0, true);

    let mut dst_ndx = 0usize;
    let mut src_ndx = 0usize;
    while src_ndx < sorted_src.0.len() {
        if dst_ndx == sorted_dst.0.len() {
            // Past the end of dst: every remaining src item is added.
            while src_ndx < sorted_src.0.len() {
                to_insert.0.push(sorted_src.0.at(src_ndx));
                src_ndx += 1;
            }
            break;
        }
        let ndx_in_src = sorted_src.0.at(src_ndx);
        let src_val = vcall_get_any(src, L::SetBase_get_any_VSLOT, ndx_in_src);
        while dst_ndx < sorted_dst.0.len() {
            let ndx_in_dst = sorted_dst.0.at(dst_ndx);
            let d = vcall_get_any(dst, L::SetBase_get_any_VSLOT, ndx_in_dst);
            let cmp = cmp_src_to_dst(this, src_val, d, null_mut(), update_out);
            if cmp == 0 {
                dst_ndx += 1;
                src_ndx += 1;
                break;
            } else if cmp < 0 {
                to_insert.0.push(ndx_in_src);
                src_ndx += 1;
                break;
            } else {
                to_delete.0.push(ndx_in_dst);
                dst_ndx += 1;
            }
        }
    }
    while dst_ndx < sorted_dst.0.len() {
        to_delete.0.push(sorted_dst.0.at(dst_ndx));
        dst_ndx += 1;
    }

    // std::sort: the result is the same for any sort of distinct indices.
    to_delete.0.as_mut_slice().sort_unstable();
    let n = to_delete.0.len();
    for i in (0..n).rev() {
        let ndx = to_delete.0.at(i);
        let erase: unsafe extern "C-unwind" fn(*mut u8, Mixed) -> SizeBool =
            core::mem::transmute(vfn(dst, L::SetBase_erase_any_VSLOT));
        let v = vcall_get_any(dst, L::SetBase_get_any_VSLOT, ndx);
        erase(dst, v);
    }
    let n = to_insert.0.len();
    for i in 0..n {
        let ndx = to_insert.0.at(i);
        let mut converted_src = ConversionResult::new();
        let v = vcall_get_any(src, L::SetBase_get_any_VSLOT, ndx);
        cmp_src_to_dst(this, v, Mixed::NULL, &mut converted_src, update_out);
        let insert: unsafe extern "C-unwind" fn(*mut u8, Mixed) -> SizeBool =
            core::mem::transmute(vfn(dst, L::SetBase_insert_any_VSLOT));
        insert(dst, converted_src.converted_value);
    }

    if !update_out.is_null() && (!to_delete.0.is_empty() || !to_insert.0.is_empty()) {
        *update_out = true;
    }
}

/// `dst.erase(dst.begin() + ndx)`
unsafe fn dictionary_erase_at(dst: *mut u8, ndx: usize) {
    let mut it = dictionary_begin(dst);
    it.0[L::DictIter_m_ndx / 8] = it.0[L::DictIter_m_ndx / 8].wrapping_add(ndx as u64);
    dictionary_erase(dst, it);
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter15copy_dictionaryERKNS_10DictionaryERS2_Pb"]
pub unsafe extern "C-unwind" fn copy_dictionary(this: *const Irvc, src: *const u8, dst: *mut u8, update_out: *mut bool) {
    let mut to_insert = LocalVec(CVec::<usize>::new());
    let mut to_delete = LocalVec(CVec::<usize>::new());

    let mut dst_ndx = 0usize;
    let mut src_ndx = 0usize;
    while src_ndx < dictionary_size(src) {
        if dst_ndx == dictionary_size(dst) {
            // Past the end of dst: every remaining src item is added.
            while src_ndx < dictionary_size(src) {
                to_insert.0.push(src_ndx);
                src_ndx += 1;
            }
            break;
        }

        let src_val = dictionary_get_pair(src, src_ndx);
        while dst_ndx < dictionary_size(dst) {
            let dst_val = dictionary_get_pair(dst, dst_ndx);
            let cmp = mixed_compare(&src_val.first, &dst_val.first);
            if cmp == 0 {
                // Same key: do the values differ?
                if cmp_src_to_dst(this, src_val.second, dst_val.second, null_mut(), update_out) != 0 {
                    to_insert.0.push(src_ndx);
                }
                dst_ndx += 1;
                src_ndx += 1;
                break;
            } else if cmp < 0 {
                to_insert.0.push(src_ndx);
                src_ndx += 1;
                break;
            } else {
                to_delete.0.push(dst_ndx);
                dst_ndx += 1;
            }
        }
    }
    // The dst items left over are not in src.
    while dst_ndx < dictionary_size(dst) {
        to_delete.0.push(dst_ndx);
        dst_ndx += 1;
    }

    let n = to_delete.0.len();
    for i in (0..n).rev() {
        dictionary_erase_at(dst, to_delete.0.at(i));
    }
    let n = to_insert.0.len();
    for i in 0..n {
        let pair = dictionary_get_pair(src, to_insert.0.at(i));
        let mut converted_val = ConversionResult::new();
        cmp_src_to_dst(this, pair.second, Mixed::NULL, &mut converted_val, update_out);
        if converted_val.requires_new_embedded_object {
            let new_embedded = dictionary_create_and_insert_linked_object(dst, pair.first);
            track_new_embedded(this, &converted_val.src_embedded_to_check, &new_embedded);
        } else {
            dictionary_insert(dst, pair.first, converted_val.converted_value);
        }
    }
    if !update_out.is_null() && (!to_delete.0.is_empty() || !to_insert.0.is_empty()) {
        *update_out = true;
    }
}

#[export_name = "_ZN5realm10converters24InterRealmValueConverter10copy_valueERKNS_3ObjERS2_Pb"]
pub unsafe extern "C-unwind" fn copy_value(this: *mut Irvc, src_obj: *const Obj, dst_obj: *mut Obj, update_out: *mut bool) {
    let me = &*this;
    let src_col = me.src_col;
    if src_col & COL_ATTR_LIST != 0 {
        let mut src = UniquePtr(null_mut());
        obj_get_listbase_ptr(&mut src.0, src_obj, src_col);
        let mut dst = UniquePtr(null_mut());
        obj_get_listbase_ptr(&mut dst.0, dst_obj, me.dst_col);
        let get_data_type: unsafe extern "C-unwind" fn(*const u8) -> i32 =
            core::mem::transmute(vfn(src.0, L::LstBase_get_data_type_VSLOT));
        if get_data_type(src.0) == DATA_TYPE_MIXED {
            let mut src_list = LstMixedObj::new();
            lst_mixed_c1(src_list.ptr(), src_obj, src_col);
            src_list.constructed(destroy_lst_mixed);
            let mut dst_list = LstMixedObj::new();
            lst_mixed_c1(dst_list.ptr(), dst_obj, me.dst_col);
            dst_list.constructed(destroy_lst_mixed);
            handle_list_in_mixed(this, src_list.ptr(), dst_list.ptr());
            return;
        }
        copy_list(this, src.0, dst.0, update_out);
    } else if src_col & COL_ATTR_DICTIONARY != 0 {
        let mut src = DictionaryObj::new();
        obj_get_dictionary(src.ptr(), src_obj, src_col);
        src.constructed(destroy_dictionary);
        let mut dst = DictionaryObj::new();
        obj_get_dictionary(dst.ptr(), dst_obj, me.dst_col);
        dst.constructed(destroy_dictionary);
        if dictionary_get_value_data_type(src.ptr()) == DATA_TYPE_MIXED {
            handle_dictionary_in_mixed(this, src.ptr(), dst.ptr());
            return;
        }
        copy_dictionary(this, src.ptr(), dst.ptr(), update_out);
    } else if src_col & COL_ATTR_SET != 0 {
        let mut src = UniquePtr(null_mut());
        obj_get_setbase_ptr(&mut src.0, src_obj, src_col);
        let mut dst = UniquePtr(null_mut());
        obj_get_setbase_ptr(&mut dst.0, dst_obj, me.dst_col);
        copy_set(this, src.0, dst.0, update_out);
    } else {
        // Nested collections.
        let src_mixed = obj_get_any(src_obj, src_col);
        if src_mixed.ty == MT_LIST {
            obj_set_collection(dst_obj, me.dst_col, L::CollectionType_List);
            let mut src_list = LstMixedObj::new();
            lst_mixed_c1(src_list.ptr(), src_obj, src_col);
            src_list.constructed(destroy_lst_mixed);
            let mut dst_list = LstMixedObj::new();
            lst_mixed_c1(dst_list.ptr(), dst_obj, me.dst_col);
            dst_list.constructed(destroy_lst_mixed);
            handle_list_in_mixed(this, src_list.ptr(), dst_list.ptr());
        } else if src_mixed.ty == MT_DICTIONARY {
            obj_set_collection(dst_obj, me.dst_col, L::CollectionType_Dictionary);
            let mut src_dict = DictionaryObj::new();
            dictionary_c1(src_dict.ptr(), src_obj, src_col);
            src_dict.constructed(destroy_dictionary);
            let mut dst_dict = DictionaryObj::new();
            dictionary_c1(dst_dict.ptr(), dst_obj, me.dst_col);
            dst_dict.constructed(destroy_dictionary);
            handle_dictionary_in_mixed(this, src_dict.ptr(), dst_dict.ptr());
        } else {
            let mut converted_src = ConversionResult::new();
            let dst_mixed = obj_get_any(dst_obj, me.dst_col);
            if cmp_src_to_dst(this, src_mixed, dst_mixed, &mut converted_src, update_out) != 0 {
                if converted_src.requires_new_embedded_object {
                    let new_embedded = obj_create_and_set_linked_object(dst_obj, me.dst_col, false);
                    track_new_embedded(this, &converted_src.src_embedded_to_check, &new_embedded);
                } else {
                    obj_set_any(dst_obj, me.dst_col, converted_src.converted_value, false);
                }
            }
        }
    }
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter9copy_listERKNS_7LstBaseERS2_"]
pub unsafe extern "C-unwind" fn copy_list_any(this: *const Irvc, src_list: *const u8, dst_list: *mut u8) {
    let src_as_lst_mixed = dynamic_cast(src_list, &TI_LSTBASE, &TI_LST_MIXED, 0);
    let dst_as_lst_mixed = dynamic_cast(dst_list, &TI_LSTBASE, &TI_LST_MIXED, 0);
    if !src_as_lst_mixed.is_null() {
        return handle_list_in_mixed(this, src_as_lst_mixed, dst_as_lst_mixed);
    }
    copy_list(this, src_list, dst_list, null_mut())
}

// ---------------------------------------------------------------------------
// Collections in Mixed
// ---------------------------------------------------------------------------

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter20handle_list_in_mixedERKNS_3LstINS_5MixedEEERS4_"]
pub unsafe extern "C-unwind" fn handle_list_in_mixed(this: *const Irvc, src_list: *const u8, dst_list: *mut u8) {
    // std::min's arguments are evaluated right to left.
    let dst_size = lst_size(dst_list);
    let src_size = lst_size(src_list);
    let sz = src_size.min(dst_size) as i32;
    let mut left: i32 = 0;

    // The first mismatch from the start.
    while left < sz && check_if_list_elements_match(this, src_list, dst_list, left as usize, left as usize) {
        left += 1;
    }

    // The first mismatch from the end.
    let mut right_src = lst_size(src_list) as i32 - 1;
    let mut right_dst = lst_size(dst_list) as i32 - 1;
    while right_src >= left
        && right_dst >= left
        && check_if_list_elements_match(this, src_list, dst_list, right_src as usize, right_dst as usize)
    {
        right_src -= 1;
        right_dst -= 1;
    }

    let is_link_to_deleted_object = |src_value: &Mixed, converted: &Mixed| converted.ty == 0 && src_value.ty == MT_TYPED_LINK;

    // Replace the differing elements in [left, right].
    let mut left_src = left;
    let mut left_dst = left;
    let mut dst_to_erase = LocalVec(CVec::<usize>::new());
    while left_src <= right_src && left_dst <= right_dst {
        let src_any = lst_get(src_list, left_src as i64 as usize);
        let dst_any = lst_get(dst_list, left_dst as i64 as usize);

        if src_any.ty & !2 == MT_LIST {
            let coll_type = src_any.ty - 1;
            if dst_any.ty != src_any.ty {
                // Primitive vs collection, or different collection types.
                {
                    let path = PathElement::index(left_dst as i64 as usize);
                    lst_mixed_set_collection(dst_list, path.ptr(), coll_type);
                }
                copy_list_in_mixed(this, src_list, dst_list, left_src as i64 as usize, left_dst as i64 as usize, coll_type);
            } else if !check_if_list_elements_match(this, src_list, dst_list, left_src as i64 as usize, left_dst as i64 as usize) {
                // Same collection type, different contents.
                copy_list_in_mixed(this, src_list, dst_list, left_src as i64 as usize, left_dst as i64 as usize, coll_type);
            }
        } else if mixed_compare(&dst_any, &src_any) != 0 {
            // Mixed vs Mixed.
            let mut converted_src = ConversionResult::new();
            let mut update_out = false;
            cmp_src_to_dst(this, src_any, dst_any, &mut converted_src, &mut update_out);
            if is_link_to_deleted_object(&src_any, &converted_src.converted_value) {
                dst_to_erase.0.push(left_dst as i64 as usize);
            } else {
                lst_mixed_set(dst_list, left_dst as i64 as usize, converted_src.converted_value);
            }
        }
        left_src += 1;
        left_dst += 1;
    }

    // Remove the dst elements not in src.
    while right_dst > right_src {
        lst_mixed_remove(dst_list, right_dst as i64 as usize);
        right_dst -= 1;
    }

    // Append the remaining src elements to dst.
    let mut i = left_src;
    while i <= right_src {
        let ndx = i as i64 as usize;
        let src_any = lst_get(src_list, ndx);
        if src_any.ty & !2 == MT_LIST {
            let coll_type = src_any.ty - 1;
            {
                let path = PathElement::index(ndx);
                lst_mixed_insert_collection(dst_list, path.ptr(), coll_type);
            }
            copy_list_in_mixed(this, src_list, dst_list, ndx, ndx, coll_type);
        } else {
            let mut converted_src = ConversionResult::new();
            let mut update_out = false;
            cmp_src_to_dst(this, src_any, Mixed::NULL, &mut converted_src, &mut update_out);
            if is_link_to_deleted_object(&src_any, &converted_src.converted_value) {
                // A link to an object that no longer exists is not inserted.
            } else {
                lst_mixed_insert(dst_list, ndx, converted_src.converted_value);
            }
        }
        i += 1;
    }

    while !dst_to_erase.0.is_empty() {
        let ndx_to_remove = *dst_to_erase.0.end.sub(1);
        lst_mixed_remove(dst_list, ndx_to_remove);
        dst_to_erase.0.end = dst_to_erase.0.end.sub(1);
    }
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter26handle_dictionary_in_mixedERNS_10DictionaryES3_"]
pub unsafe extern "C-unwind" fn handle_dictionary_in_mixed(this: *const Irvc, src_dictionary: *mut u8, dst_dictionary: *mut u8) {
    let mut to_insert = LocalVec(CVec::<usize>::new());
    let mut to_delete = LocalVec(CVec::<usize>::new());
    let mut src_ndx = 0usize;
    let mut dst_ndx = 0usize;
    while src_ndx < dictionary_size(src_dictionary) && dst_ndx < dictionary_size(dst_dictionary) {
        let src_pair = dictionary_get_pair(src_dictionary, src_ndx);
        let dst_pair = dictionary_get_pair(dst_dictionary, dst_ndx);
        let (key_src, src_any) = (src_pair.first, src_pair.second);
        let (key_dst, dst_any) = (dst_pair.first, dst_pair.second);

        let cmp = mixed_compare(&key_src, &key_dst);
        if cmp == 0 {
            if mixed_compare(&src_any, &dst_any) != 0 {
                to_insert.0.push(src_ndx);
            } else if src_any.ty & !2 == MT_LIST
                && !check_if_dictionary_elements_match(this, src_dictionary, dst_dictionary, key_src.get_string())
            {
                to_insert.0.push(src_ndx);
            }
            src_ndx += 1;
            dst_ndx += 1;
        } else if cmp < 0 {
            to_insert.0.push(src_ndx);
            src_ndx += 1;
        } else {
            to_delete.0.push(dst_ndx);
            dst_ndx += 1;
        }
    }

    // Append the rest of src.
    while src_ndx < dictionary_size(src_dictionary) {
        to_insert.0.push(src_ndx);
        src_ndx += 1;
    }

    // Delete what is left past src's end.
    while dst_ndx < dictionary_size(dst_dictionary) {
        to_delete.0.push(dst_ndx);
        dst_ndx += 1;
    }

    // Delete the keys that did not match.
    while !to_delete.0.is_empty() {
        dictionary_erase_at(dst_dictionary, *to_delete.0.end.sub(1));
        to_delete.0.end = to_delete.0.end.sub(1);
    }

    // Insert into dst.
    let n = to_insert.0.len();
    for i in 0..n {
        let pair = dictionary_get_pair(src_dictionary, to_insert.0.at(i));
        let (key, any) = (pair.first, pair.second);
        if any.ty & !2 == MT_LIST {
            let coll_type = any.ty - 1;
            let key_str = key.get_string();
            {
                let mut path = PathElement::key_slot();
                path.init_key(key_str);
                dictionary_insert_collection(dst_dictionary, path.ptr(), coll_type);
            }
            copy_dictionary_in_mixed(this, src_dictionary, dst_dictionary, key_str, coll_type);
        } else {
            let mut converted_src = ConversionResult::new();
            let mut update_out = false;
            cmp_src_to_dst(this, any, Mixed::NULL, &mut converted_src, &mut update_out);
            if update_out {
                dictionary_insert(dst_dictionary, key, converted_src.converted_value);
            } else {
                dictionary_insert(dst_dictionary, key, any);
            }
        }
    }
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter28check_if_list_elements_matchERKNS_3LstINS_5MixedEEERS4_mm"]
pub unsafe extern "C-unwind" fn check_if_list_elements_match(
    this: *const Irvc,
    src_list: *const u8,
    dst_list: *mut u8,
    ndx_src: usize,
    ndx_dst: usize,
) -> bool {
    let src_any = lst_get(src_list, ndx_src);
    let dst_any = lst_get(dst_list, ndx_dst);
    if mixed_compare(&src_any, &dst_any) != 0 {
        return false;
    }
    if src_any.ty == MT_LIST {
        let mut src_element = SharedPtr::new();
        {
            let path = PathElement::index(ndx_src);
            lst_mixed_get_list(&mut src_element.0, src_list, path.ptr());
        }
        let mut dst_element = SharedPtr::new();
        {
            let path = PathElement::index(ndx_dst);
            lst_mixed_get_list(&mut dst_element.0, dst_list, path.ptr());
        }
        let src_element_size = lst_size(src_element.get());
        let dst_element_size = lst_size(dst_element.get());
        if src_element_size != dst_element_size {
            return false;
        }
        for i in 0..src_element_size {
            if !check_if_list_elements_match(this, src_element.get(), dst_element.get(), i, i) {
                return false;
            }
        }
    } else if src_any.ty == MT_DICTIONARY {
        let mut src_element = SharedPtr::new();
        {
            let path = PathElement::index(ndx_src);
            lst_mixed_get_dictionary(&mut src_element.0, src_list, path.ptr());
        }
        let mut dst_element = SharedPtr::new();
        {
            let path = PathElement::index(ndx_dst);
            lst_mixed_get_dictionary(&mut dst_element.0, dst_list, path.ptr());
        }
        let src_element_size = dictionary_size(src_element.get());
        let dst_element_size = dictionary_size(dst_element.get());
        if src_element_size != dst_element_size {
            return false;
        }
        for i in 0..src_element_size {
            let src_key = dictionary_get_key(src_element.get(), i);
            let dst_key = dictionary_get_key(dst_element.get(), i);
            if mixed_compare(&src_key, &dst_key) != 0 {
                return false;
            }
            if !check_if_dictionary_elements_match(this, src_element.get(), dst_element.get(), src_key.get_string()) {
                return false;
            }
        }
    }
    true
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter34check_if_dictionary_elements_matchERKNS_10DictionaryES4_NS_10StringDataE"]
pub unsafe extern "C-unwind" fn check_if_dictionary_elements_match(
    this: *const Irvc,
    src_dictionary: *const u8,
    dst_dictionary: *const u8,
    key: StringData,
) -> bool {
    let src_any = dictionary_get(src_dictionary, Mixed::from_string(StringData { data: key.data, size: key.size }));
    let dst_any = dictionary_get(dst_dictionary, Mixed::from_string(StringData { data: key.data, size: key.size }));
    if mixed_compare(&src_any, &dst_any) != 0 {
        return false;
    }
    if src_any.ty == MT_LIST {
        let mut src_element = SharedPtr::new();
        {
            let mut path = PathElement::key_slot();
            path.init_key(StringData { data: key.data, size: key.size });
            dictionary_get_list(&mut src_element.0, src_dictionary, path.ptr());
        }
        let mut dst_element = SharedPtr::new();
        {
            let mut path = PathElement::key_slot();
            path.init_key(StringData { data: key.data, size: key.size });
            dictionary_get_list(&mut dst_element.0, dst_dictionary, path.ptr());
        }
        let src_element_size = lst_size(src_element.get());
        let dst_element_size = lst_size(dst_element.get());
        if src_element_size != dst_element_size {
            return false;
        }
        for i in 0..src_element_size {
            if !check_if_list_elements_match(this, src_element.get(), dst_element.get(), i, i) {
                return false;
            }
        }
    } else if src_any.ty == MT_DICTIONARY {
        let mut src_element = SharedPtr::new();
        {
            let mut path = PathElement::key_slot();
            path.init_key(StringData { data: key.data, size: key.size });
            dictionary_get_dictionary(&mut src_element.0, src_dictionary, path.ptr());
        }
        let mut dst_element = SharedPtr::new();
        {
            let mut path = PathElement::key_slot();
            path.init_key(StringData { data: key.data, size: key.size });
            dictionary_get_dictionary(&mut dst_element.0, dst_dictionary, path.ptr());
        }
        let src_element_size = dictionary_size(src_element.get());
        let dst_element_size = dictionary_size(dst_element.get());
        if src_element_size != dst_element_size {
            return false;
        }
        for i in 0..src_element_size {
            let left_key = dictionary_get_key(src_element.get(), i);
            let right_key = dictionary_get_key(dst_element.get(), i);
            if mixed_compare(&left_key, &right_key) != 0 {
                return false;
            }
            if !check_if_dictionary_elements_match(this, src_element.get(), dst_element.get(), left_key.get_string()) {
                return false;
            }
        }
    }
    true
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter18copy_list_in_mixedERKNS_3LstINS_5MixedEEERS4_mmNS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn copy_list_in_mixed(
    this: *const Irvc,
    src_list: *const u8,
    dst_list: *mut u8,
    ndx_src: usize,
    ndx_dst: usize,
    ty: u32,
) {
    if ty == L::CollectionType_List {
        let mut n_src_list = SharedPtr::new();
        {
            let path = PathElement::index(ndx_src);
            lst_mixed_get_list(&mut n_src_list.0, src_list, path.ptr());
        }
        let mut n_dst_list = SharedPtr::new();
        {
            let path = PathElement::index(ndx_dst);
            lst_mixed_get_list(&mut n_dst_list.0, dst_list, path.ptr());
        }
        handle_list_in_mixed(this, n_src_list.get(), n_dst_list.get());
    } else if ty == L::CollectionType_Dictionary {
        let mut n_src_dict = SharedPtr::new();
        {
            let path = PathElement::index(ndx_src);
            lst_mixed_get_dictionary(&mut n_src_dict.0, src_list, path.ptr());
        }
        let mut n_dst_dict = SharedPtr::new();
        {
            let path = PathElement::index(ndx_dst);
            lst_mixed_get_dictionary(&mut n_dst_dict.0, dst_list, path.ptr());
        }
        handle_dictionary_in_mixed(this, n_src_dict.get(), n_dst_dict.get());
    }
}

#[export_name = "_ZNK5realm10converters24InterRealmValueConverter24copy_dictionary_in_mixedERKNS_10DictionaryERS2_NS_10StringDataENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn copy_dictionary_in_mixed(
    this: *const Irvc,
    src_dictionary: *const u8,
    dst_dictionary: *mut u8,
    key: StringData,
    ty: u32,
) {
    if ty == L::CollectionType_List {
        let mut n_src_list = SharedPtr::new();
        {
            let mut path = PathElement::key_slot();
            path.init_key(StringData { data: key.data, size: key.size });
            dictionary_get_list(&mut n_src_list.0, src_dictionary, path.ptr());
        }
        let mut n_dst_list = SharedPtr::new();
        {
            let mut path = PathElement::key_slot();
            path.init_key(StringData { data: key.data, size: key.size });
            dictionary_get_list(&mut n_dst_list.0, dst_dictionary, path.ptr());
        }
        handle_list_in_mixed(this, n_src_list.get(), n_dst_list.get());
    } else if ty == L::CollectionType_Dictionary {
        let mut n_src_dictionary = SharedPtr::new();
        {
            let mut path = PathElement::key_slot();
            path.init_key(StringData { data: key.data, size: key.size });
            dictionary_get_dictionary(&mut n_src_dictionary.0, src_dictionary, path.ptr());
        }
        let mut n_dst_dictionary = SharedPtr::new();
        {
            let mut path = PathElement::key_slot();
            path.init_key(StringData { data: key.data, size: key.size });
            dictionary_get_dictionary(&mut n_dst_dictionary.0, dst_dictionary, path.ptr());
        }
        handle_dictionary_in_mixed(this, n_src_dictionary.get(), n_dst_dictionary.get());
    }
}

// ---------------------------------------------------------------------------
// InterRealmObjectConverter
// ---------------------------------------------------------------------------

/// The column cache of an `InterRealmObjectConverter` under construction:
/// freed if the constructor throws.
struct CacheGuard<'a>(&'a mut CVecRaw<Irvc>, bool);

impl Drop for CacheGuard<'_> {
    fn drop(&mut self) {
        if self.1 {
            unsafe { free_columns_cache(self.0) }
        }
    }
}

/// `Table::get_column_count()`
unsafe fn column_count(t: *const u8) -> usize {
    rd(t, L::Table_m_spec + L::Spec_m_num_public_columns)
}

/// `Table::get_column_name(col)`: the spec's name array entry
/// (`ArrayStringShort::get`, inlined).
unsafe fn column_name(t: *const u8, col: i64) -> StringData {
    let leaf = (col as u64 & 0xffff) as usize;
    let spec_ndx = *(rd::<*const usize>(t, L::Table_m_leaf_ndx2spec_ndx)).add(leaf);
    let names = t.add(L::Table_m_spec + L::Spec_m_names);
    let width = rd::<u8>(names, L::Array_m_width) as usize;
    let nullable = rd::<u8>(names, L::ArrayStringShort_m_nullable) != 0;
    let empty = || if nullable { StringData { data: null(), size: 0 } } else { StringData { data: c"".as_ptr().cast(), size: 0 } };
    if width == 0 {
        return empty();
    }
    let p = rd::<*const u8>(names, L::Array_m_data).add(spec_ndx * width);
    let size = (width as i32 - 1) - (*p.add(width - 1) as i8 as i32);
    if size == -1 {
        return empty();
    }
    StringData { data: p, size: size as i64 as usize }
}

/// `Table::get_column_key(name)`
unsafe fn column_key(t: *const u8, name: StringData) -> i64 {
    let spec_ndx = array_string_short_find_first(t.add(L::Table_m_spec + L::Spec_m_names), name, 0, NPOS);
    if spec_ndx == NPOS {
        return NULL_COL_KEY;
    }
    let leaf = *(rd::<*const u32>(t, L::Table_m_spec_ndx2leaf_ndx)).add(spec_ndx) as usize;
    *(rd::<*const i64>(t, L::Table_m_leaf_ndx2colkey)).add(leaf)
}

unsafe fn iroc_ctor(this: *mut Iroc, table_src: TableRef, table_dst: TableRef, embedded_tracker: *mut Eoc) {
    this.write(Iroc { embedded_tracker, columns_cache: CVecRaw::EMPTY });
    let me = &mut *this;
    let tracker = me.embedded_tracker;
    let guard = CacheGuard(&mut me.columns_cache, true);
    let cache = &mut *(guard.0 as *mut CVecRaw<Irvc> as *mut CVec<Irvc>);

    // m_columns_cache.reserve(table_src->get_column_count())
    let n = column_count(const_table_ref_arrow(&table_src));
    cache.reserve(n);

    let pk_col = table_get_primary_key_column(const_table_ref_arrow(&table_src));
    // for (ColKey col_key_src : table_src->get_column_keys())
    let keys = make_table_ref(const_table_ref_arrow(&table_src));
    let it_table = keys;
    let end = column_count(const_table_ref_arrow(&keys));
    let mut pos = 0usize;
    while pos != end {
        let col_key_src = if pos < column_count(const_table_ref_arrow(&it_table)) {
            spec_get_key(const_table_ref_arrow(&it_table).add(L::Table_m_spec), pos)
        } else {
            NULL_COL_KEY
        };
        if col_key_src != pk_col {
            let col_name = column_name(const_table_ref_arrow(&table_src), col_key_src);
            let col_key_dst = column_key(table_ref_arrow(&table_dst), col_name);
            // m_columns_cache.emplace_back(table_src, col_key_src, table_dst, col_key_dst, m_embedded_tracker)
            emplace_converter(cache, |p| irvc_ctor(p, table_src, col_key_src, table_dst, col_key_dst, tracker));
        }
        pos += 1;
    }
    let mut guard = guard;
    guard.1 = false;
}

/// `std::vector<InterRealmValueConverter>::emplace_back`: constructed in place
/// at the end, or in new storage before the old elements are relocated.
unsafe fn emplace_converter(v: &mut CVec<Irvc>, ctor: impl FnOnce(*mut Irvc)) {
    if v.end != v.cap {
        ctor(v.end);
        v.end = v.end.add(1);
        return;
    }
    let len = v.len();
    let max = isize::MAX as usize / size_of::<Irvc>();
    if len == max {
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut new_len = len + len.max(1);
    if new_len < len || new_len > max {
        new_len = max;
    }
    let p = operator_new(new_len * size_of::<Irvc>()) as *mut Irvc;
    struct Free(*mut Irvc, usize, bool);
    impl Drop for Free {
        fn drop(&mut self) {
            if self.2 {
                unsafe { operator_delete_sized(self.0.cast(), self.1 * size_of::<Irvc>()) }
            }
        }
    }
    let mut free = Free(p, new_len, true);
    ctor(p.add(len));
    free.2 = false;
    if len != 0 {
        core::ptr::copy_nonoverlapping(v.begin, p, len);
    }
    if !v.begin.is_null() {
        operator_delete_sized(v.begin.cast(), v.capacity() * size_of::<Irvc>());
    }
    v.begin = p;
    v.end = p.add(len + 1);
    v.cap = p.add(new_len);
}

#[export_name = "_ZN5realm10converters25InterRealmObjectConverterC2ENS_13ConstTableRefENS_8TableRefEPNS0_23EmbeddedObjectConverterE"]
pub unsafe extern "C-unwind" fn iroc_c2(this: *mut Iroc, table_src: TableRef, table_dst: TableRef, tracker: *mut Eoc) {
    iroc_ctor(this, table_src, table_dst, tracker)
}

#[export_name = "_ZN5realm10converters25InterRealmObjectConverterC1ENS_13ConstTableRefENS_8TableRefEPNS0_23EmbeddedObjectConverterE"]
pub unsafe extern "C-unwind" fn iroc_c1(this: *mut Iroc, table_src: TableRef, table_dst: TableRef, tracker: *mut Eoc) {
    iroc_ctor(this, table_src, table_dst, tracker)
}

#[export_name = "_ZN5realm10converters25InterRealmObjectConverter4copyERKNS_3ObjERS2_Pb"]
pub unsafe extern "C-unwind" fn iroc_copy(this: *mut Iroc, src: *const Obj, dst: *mut Obj, update_out: *mut bool) {
    let mut column = (*this).columns_cache.begin;
    while column != (*this).columns_cache.end {
        copy_value(column, src, dst, update_out);
        column = column.add(1);
    }
}

const _: () = assert!(size_of::<CVecRaw<Irvc>>() == size_of::<CVec<Irvc>>());
