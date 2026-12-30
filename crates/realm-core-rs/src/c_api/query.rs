//! `object-store/c_api/query.cpp`: the `realm_query_*` and `realm_results_*` functions.
//!
//! The arguments of a query reach the parser through `QueryArgumentsAdapter`, a `query_parser::Arguments` for the
//! array of the user.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{LazyCell, RefCell};
use core::ffi::{c_char, CStr};
use core::mem::{offset_of, size_of, ManuallyDrop, MaybeUninit};
use core::ptr::null;

use super::collection::{put, throw_tsr_mismatch, CollectionHandle};
use super::conversion::{from_capi, to_capi, RealmValue, RLM_TYPE_LINK, RLM_TYPE_NULL};
use super::conversion::{
    RLM_TYPE_BINARY, RLM_TYPE_BOOL, RLM_TYPE_DECIMAL128, RLM_TYPE_DICTIONARY, RLM_TYPE_DOUBLE, RLM_TYPE_FLOAT,
    RLM_TYPE_INT, RLM_TYPE_LIST, RLM_TYPE_OBJECT_ID, RLM_TYPE_STRING, RLM_TYPE_TIMESTAMP, RLM_TYPE_UUID,
};
use super::handle::{AnyHandle, Content, Handle};
use super::handles::{QueryContent, QueryHandle, RealmHandle, ResultsHandle};
use super::object::ObjectHandle;
use super::wrap_err;
use crate::abi::decimal::Decimal128;
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;
use crate::collection_parent::M;
use crate::cxx::{operator_new, with_string};
use crate::db::p_uint;
use crate::error_codes::code;
use crate::obj::{get_backlink_view, ObjLink, NULL_KEY};
use crate::object_store::collection::{Accessor, Collection, Dictionary, List, Set};
use crate::object_store::object_schema::PropertyType;
use crate::object_store::results::{results_table_view_c1, ResultsBox};
use crate::object_store::shared_realm::{Realm, RealmRef, WeakRealmRef};
use crate::object_store::thread_safe_reference::ResultsReference;
use crate::parser::driver::{arguments_verify_ndx, table_query_args, table_query_vec};
use crate::parser::keypath_mapping::{kpm_add_mapping, kpm_add_table_mapping, kpm_destroy, kpm_init, KPM_SIZE};
use crate::query::q_build::{ObjectIdArg, UuidArg};
use crate::query::query_box::{QueryBox, SharedOrdering};
use crate::query_engine::CxxVec;
use crate::sort_descriptor::DescriptorOrdering;
use crate::table::Table;
use crate::table_ref::const_table_ref_arrow;
use crate::table_view::TableView;
use crate::throw::{throw, throw_foreign, throw_format, Class};
use crate::types::{Mixed, TableRef};

const QUERY_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/query.cpp\0");
/// `REALM_TERMINATE` in `type_for_argument` and `REALM_ASSERT_RELEASE` in
/// `realm_query_find_all`.
const LINE_TYPE_FOR_ARGUMENT: i64 = 146;
const LINE_FIND_ALL: i64 = 305;

/// `std::vector<Mixed>::max_size()`.
const MIXED_VEC_MAX: usize = isize::MAX as usize / size_of::<M>();

extern "C" {
    static realm_rs_capi_query_args_vt: [*const u8; 22];

    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}

/// The text of a C string. Throws for null, as `std::string` does.
///
/// # Safety
/// `string` must be null or a C string, which stays as it is for as long as the result is used.
unsafe fn bytes_of<'a>(string: *const c_char) -> &'a [u8] {
    if string.is_null() {
        throw_foreign(Class::StdLogicError, b"basic_string: construction from null is not valid")
    }
    // SAFETY: same contract.
    unsafe { CStr::from_ptr(string) }.to_bytes()
}

/// A `KeyPathMapping`, which stays where it is.
#[repr(C, align(8))]
struct Mapping([u8; KPM_SIZE]);

impl Mapping {
    fn new() -> Box<Self> {
        let mut mapping = Box::new(ManuallyDrop::new(Mapping([0; KPM_SIZE])));
        // SAFETY: this is memory for a mapping.
        unsafe { kpm_init(mapping.ptr()) };
        // SAFETY: the memory has a mapping now, which can be dropped.
        unsafe { Box::from_raw(Box::into_raw(mapping).cast()) }
    }

    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this has a mapping, which is not used again.
        unsafe { kpm_destroy(self.ptr()) }
    }
}

/// `REALM_TERMINATE(msg)` / `REALM_ASSERT_RELEASE` at `query.cpp:line`.
#[cold]
fn query_terminate(msg: &'static [u8], line: i64) -> ! {
    let mut none = [0usize; 2];
    // SAFETY: both strings are NUL-terminated; an empty value list.
    unsafe { crate::terminate::terminate(msg.as_ptr(), QUERY_CPP.as_ptr(), line, &mut none) }
}

// ---------------------------------------------------------------------------
// QueryArgumentsAdapter
// ---------------------------------------------------------------------------

/// `realm_query_arg_t`
#[repr(C)]
pub struct QueryArg {
    nb_args: usize,
    is_list: bool,
    arg: *const RealmValue,
}
const _: () = assert!(size_of::<QueryArg>() == 0x18 && offset_of!(QueryArg, arg) == 0x10);

/// `QueryArgumentsAdapter`: the `Arguments` base (vptr, `m_count`), then
/// the caller's argument array.
#[repr(C)]
struct Adapter {
    vptr: *const u8,
    count: usize,
    args: *const QueryArg,
}
const _: () = assert!(size_of::<Adapter>() == 0x18 && offset_of!(Adapter, count) == 8);

core::arch::global_asm!(
    r#"
    .section .rodata.realm_rs_capi_query_args_ts,"a"
    .p2align 4
realm_rs_capi_query_args_ts:
    .asciz "*N5realm5c_api12_GLOBAL__N_121QueryArgumentsAdapterE"
    .section .data.rel.ro.realm_rs_capi_query_args_ti,"aw"
    .p2align 3
realm_rs_capi_query_args_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_capi_query_args_ts
    .quad _ZTIN5realm12query_parser9ArgumentsE
    .section .data.rel.ro.realm_rs_capi_query_args_vt,"aw"
    .p2align 3
    .globl realm_rs_capi_query_args_vt
    .hidden realm_rs_capi_query_args_vt
realm_rs_capi_query_args_vt:
    .quad 0
    .quad realm_rs_capi_query_args_ti
    .quad {d1}
    .quad {d0}
    .quad {bool}
    .quad {long}
    .quad {float}
    .quad {double}
    .quad {string}
    .quad {binary}
    .quad {timestamp}
    .quad {object_index}
    .quad {objectid}
    .quad {decimal}
    .quad {uuid}
    .quad {objlink}
    .quad {geospatial}
    .quad {list}
    .quad {is_null}
    .quad {is_list}
    .quad {ty}
    .quad _ZN5realm12query_parser9Arguments18mixed_for_argumentEm
    .text
"#,
    d1 = sym qa_d1,
    d0 = sym qa_d0,
    bool = sym qa_bool,
    long = sym qa_long,
    float = sym qa_float,
    double = sym qa_double,
    string = sym qa_string,
    binary = sym qa_binary,
    timestamp = sym qa_timestamp,
    object_index = sym qa_object_index,
    objectid = sym qa_objectid,
    decimal = sym qa_decimal,
    uuid = sym qa_uuid,
    objlink = sym qa_objlink,
    geospatial = sym qa_geospatial,
    list = sym qa_list,
    is_null = sym qa_is_null,
    is_list = sym qa_is_list,
    ty = sym qa_type,
    options(att_syntax)
);

/// `m_args[i]` after `verify_ndx(i)`.
///
/// # Safety
/// `this` is a live adapter.
unsafe fn arg_at(this: *const Adapter, i: usize) -> *const QueryArg {
    // SAFETY: caller contract; `verify_ndx` throws unless `i < m_count`,
    // and the caller's array holds `m_count` arguments.
    unsafe {
        arguments_verify_ndx(this.cast(), i);
        (*this).args.add(i)
    }
}
/// The payload of `m_args[i].arg[0]`.
///
/// # Safety
/// `this` is a live adapter.
unsafe fn first_value(this: *const Adapter, i: usize) -> *const u8 {
    // SAFETY: caller contract; every argument has at least one value.
    unsafe { (*arg_at(this, i)).arg.cast() }
}
/// The `u64` at byte `off` of the first value's payload.
///
/// # Safety
/// `this` is a live adapter.
unsafe fn word(this: *const Adapter, i: usize, off: usize) -> u64 {
    // SAFETY: caller contract; the payload is 16 bytes.
    unsafe { first_value(this, i).add(off).cast::<u64>().read_unaligned() }
}

/// `~QueryArgumentsAdapter()`: nothing to destroy.
extern "C" fn qa_d1(_this: *mut Adapter) {}
/// The deleting destructor (never used: the adapter lives on the stack).
///
/// # Safety
/// `this` is a heap adapter.
unsafe extern "C" fn qa_d0(this: *mut Adapter) {
    // SAFETY: caller contract.
    unsafe { crate::cxx::operator_delete(this.cast(), size_of::<Adapter>()) }
}
/// # Safety
/// `this` is a live adapter (every slot below has the same contract).
unsafe extern "C-unwind" fn qa_bool(this: *mut Adapter, i: usize) -> bool {
    // SAFETY: caller contract.
    unsafe { *first_value(this, i) != 0 }
}
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_long(this: *mut Adapter, i: usize) -> i64 {
    // SAFETY: caller contract.
    unsafe { word(this, i, 0) as i64 }
}
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_float(this: *mut Adapter, i: usize) -> f32 {
    // SAFETY: caller contract.
    unsafe { f32::from_bits(first_value(this, i).cast::<u32>().read_unaligned()) }
}
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_double(this: *mut Adapter, i: usize) -> f64 {
    // SAFETY: caller contract.
    unsafe { f64::from_bits(word(this, i, 0)) }
}
/// `from_capi(realm_string_t)`: `StringData(data, size)`.
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_string(this: *mut Adapter, i: usize) -> StringData {
    // SAFETY: caller contract.
    let (data, size) = unsafe { (word(this, i, 0), word(this, i, 8)) };
    StringData { data: data as *const u8, size: size as usize }
}
/// `from_capi(realm_binary_t)`: `BinaryData(data, size)`.
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_binary(this: *mut Adapter, i: usize) -> StringData {
    // SAFETY: caller contract.
    unsafe { qa_string(this, i) }
}
/// `from_capi(realm_timestamp_t)`: `Timestamp(seconds, nanoseconds)`.
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_timestamp(this: *mut Adapter, i: usize) -> Timestamp {
    // SAFETY: caller contract; `nanoseconds` is the 4 bytes at 8 (the 4
    // padding bytes after it may be uninitialised, so they are not read).
    let (seconds, nanos) =
        unsafe { (word(this, i, 0) as i64, first_value(this, i).add(8).cast::<i32>().read_unaligned()) };
    Timestamp { seconds, nanoseconds: nanos, is_null: false }
}
/// `from_capi(realm_link_t).get_obj_key()`
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_object_index(this: *mut Adapter, i: usize) -> i64 {
    // SAFETY: caller contract.
    unsafe { word(this, i, 8) as i64 }
}
/// `ObjectId(const ObjectIdBytes&)`: the 12 bytes.
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_objectid(this: *mut Adapter, i: usize) -> ObjectIdArg {
    // SAFETY: caller contract; `ObjectIdArg` is the 12 bytes.
    unsafe { first_value(this, i).cast::<ObjectIdArg>().read_unaligned() }
}
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_decimal(this: *mut Adapter, i: usize) -> Decimal128 {
    // SAFETY: caller contract.
    unsafe { Decimal128 { w: [word(this, i, 0), word(this, i, 8)] } }
}
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_uuid(this: *mut Adapter, i: usize) -> UuidArg {
    // SAFETY: caller contract; `UuidArg` is the 16 bytes.
    unsafe { first_value(this, i).cast::<UuidArg>().read_unaligned() }
}
/// `from_capi(realm_link_t)`: `ObjLink{TableKey(target_table), ObjKey(target)}`.
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_objlink(this: *mut Adapter, i: usize) -> ObjLink {
    // SAFETY: caller contract; `target_table` is the 4 bytes at 0 (its
    // padding may be uninitialised, so it is not read).
    let (table, key) =
        unsafe { (first_value(this, i).cast::<u32>().read_unaligned(), word(this, i, 8) as i64) };
    ObjLink::new(key, table)
}
/// `throw LogicError{RuntimeError, util::format("geospatial in the C-API is
/// not yet implemented (for argument %1)", i)}`: the exception is allocated
/// before the message is formatted.
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_geospatial(_ret: *mut u8, this: *mut Adapter, i: usize) -> *mut u8 {
    // SAFETY: caller contract.
    unsafe { arguments_verify_ndx(this.cast(), i) };
    let fmt = c"geospatial in the C-API is not yet implemented (for argument %1)";
    throw_format(Class::LogicError, code::RuntimeError, fmt, &[p_uint(i as u64)])
}
/// `list_for_argument(ndx)`: a vector reserved to `nb_args`, then each value
/// converted and pushed.
///
/// # Safety
/// See `qa_bool`; `ret` is unconstructed vector storage.
unsafe extern "C-unwind" fn qa_list(ret: *mut CxxVec<24>, this: *mut Adapter, ndx: usize) -> *mut CxxVec<24> {
    // SAFETY: caller contract.
    let a = unsafe { &*arg_at(this, ndx) };
    // SAFETY: `ret` is writable.
    unsafe { ret.write(CxxVec::new()) };
    // SAFETY: `ret` was just initialized and is not aliased.
    let v = unsafe { &mut *ret };
    let n = a.nb_args;
    if n > MIXED_VEC_MAX {
        // SAFETY: the message is NUL-terminated.
        crate::throw::throw_length_error(b"vector::reserve")
    }
    if n != 0 {
        // SAFETY: a fresh block of `n` elements.
        let p = unsafe { operator_new(n * size_of::<M>()) };
        v.begin = p;
        v.end = p;
        v.cap = p.wrapping_add(n * size_of::<M>());
    }
    for i in 0..n {
        // SAFETY: the caller's list holds `nb_args` values.
        let m = unsafe { from_capi(a.arg.add(i).read()) };
        // SAFETY: `M` is the 24-byte Mixed; the reserve above means no
        // reallocation.
        unsafe { v.push(&core::mem::transmute::<M, [u8; 24]>(m)) };
    }
    ret
}
/// `!m_args[i].is_list && m_args[i].arg[0].type == RLM_TYPE_NULL`
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_is_null(this: *mut Adapter, i: usize) -> bool {
    // SAFETY: caller contract.
    let a = unsafe { &*arg_at(this, i) };
    // SAFETY: a non-list argument has one value.
    !a.is_list && unsafe { (*a.arg).ty } == RLM_TYPE_NULL
}
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_is_list(this: *mut Adapter, i: usize) -> bool {
    // SAFETY: caller contract.
    unsafe { (*arg_at(this, i)).is_list }
}
/// `type_for_argument(i)`: the `DataType` of the first value.
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_type(this: *mut Adapter, i: usize) -> i32 {
    // SAFETY: caller contract.
    let ty = unsafe { (*(*arg_at(this, i)).arg).ty };
    match ty {
        RLM_TYPE_NULL => query_terminate(b"Query parser did not call is_argument_null()\0", LINE_TYPE_FOR_ARGUMENT),
        RLM_TYPE_INT => 0,
        RLM_TYPE_STRING => 2,
        RLM_TYPE_BOOL => 1,
        RLM_TYPE_FLOAT => 9,
        RLM_TYPE_DOUBLE => 10,
        RLM_TYPE_BINARY => 4,
        RLM_TYPE_TIMESTAMP => 8,
        RLM_TYPE_LINK => 12,
        RLM_TYPE_OBJECT_ID => 15,
        RLM_TYPE_DECIMAL128 => 11,
        RLM_TYPE_UUID => 17,
        RLM_TYPE_LIST => 19,
        RLM_TYPE_DICTIONARY => 21,
        _ => crate::obj::throw_logic_error(crate::error_codes::code::TypeMismatch, b"Unsupported type"),
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// `populate_keypath_mapping(mapping, realm)` (keypath_helpers.hpp): table
/// aliases, public property names and the `@links` names of linking-object
/// properties. Each class's table is looked up once, on first use.
///
/// # Safety
/// `mapping` must be a live `KeyPathMapping`.
unsafe fn populate_keypath_mapping(mapping: *mut u8, realm: &Realm) {
    for class in realm.schema().iter() {
        let table = LazyCell::new(|| realm.transaction().group().table_ref(class.table_key)); // Throws
        let add = |name: &[u8], native: &[u8]| {
            // SAFETY: same contract. The strings are alive during the call.
            with_string(name, |name| with_string(native, |native| unsafe {
                kpm_add_mapping(mapping, table.table, table.version, (&raw const *name).cast(), (&raw const *native).cast())
            }))
        };
        if !class.alias.is_empty() {
            // SAFETY: as above.
            with_string(&class.alias, |alias| unsafe {
                kpm_add_table_mapping(mapping, table.table, table.version, (&raw const *alias).cast())
            });
        }
        for property in &class.persisted_properties {
            if !property.public_name.is_empty() && property.public_name != property.name {
                add(&property.public_name, &property.name);
            }
        }
        for property in &class.computed_properties {
            if property.property_type.is(PropertyType::LINKING_OBJECTS) {
                let native = [&b"@links"[..], &property.object_type[..], &property.link_origin_property_name].join(&b'.');
                add(&property.name, &native);
            }
        }
    }
}

/// `parse_and_apply_query(realm, table, query_string, num_args, args)`
///
/// # Safety
/// `query_string` must be null or a C string, and `args` must have `num_args` arguments.
unsafe fn parse_and_apply_query(
    realm: &Realm,
    table: TableRef,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> QueryBox {
    let mut mapping = Mapping::new();
    // SAFETY: the mapping is alive.
    unsafe { populate_keypath_mapping(mapping.ptr(), realm) }; // Throws
    let mut adapter = Adapter {
        // SAFETY: only the vtable's address is taken.
        vptr: unsafe { (&raw const realm_rs_capi_query_args_vt).cast::<u8>().add(16) },
        count: num_args,
        args,
    };
    // SAFETY: `table` is a TableRef; it throws if stale.
    let table = unsafe { const_table_ref_arrow(&table) };
    // SAFETY: same contract.
    let text = unsafe { bytes_of(query_string) }; // Throws
    with_string(text, |text| {
        let (text, adapter) = ((&raw mut *text).cast(), (&raw mut adapter).cast());
        // SAFETY: the table, the string, the adapter and the mapping live until the call returns.
        unsafe { QueryBox::construct(|query| _ = table_query_args(query, table, text, adapter, mapping.ptr())) } // Throws
    })
}

/// `realm_query_parse_for_list/set/results`: what the string says, for the elements of a collection that `existing`
/// finds. Only the ordering in the string is kept.
///
/// # Safety
/// As for [`parse_and_apply_query`].
unsafe fn parse_for(
    existing: QueryBox,
    realm: &RealmRef,
    table: TableRef,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    // SAFETY: same contract.
    let mut query = unsafe { parse_and_apply_query(realm, table, query_string, num_args, args) }; // Throws
    let combined = existing.and(&query); // Throws
    let ordering = SharedOrdering::new(DescriptorOrdering::new());
    append_parsed_ordering(&mut query, &ordering);
    Some(new_query_handle(combined, Some(ordering), realm.downgrade()))
}

fn new_query_handle(query: QueryBox, ordering: Option<SharedOrdering>, realm: WeakRealmRef) -> Box<QueryHandle> {
    Handle::new(QueryContent { query, realm, ordering, description: RefCell::default() })
}

fn append_parsed_ordering(query: &mut QueryBox, ordering: &DescriptorOrdering) {
    if let Some(parsed) = query.take_ordering() {
        ordering.append_copy(&parsed);
    }
}

// ---------------------------------------------------------------------------
// realm_query_*
// ---------------------------------------------------------------------------

impl QueryContent {
    /// Calls `function` with the ordering, or with an empty one.
    fn with_ordering<R>(&self, function: impl FnOnce(&DescriptorOrdering) -> R) -> R {
        match &self.ordering {
            Some(ordering) => function(ordering),
            None => function(&DescriptorOrdering::new()),
        }
    }
}

/// `realm_query_t* realm_query_parse(const realm_t*, realm_class_key_t, const char*, size_t, const realm_query_arg_t*)`
///
/// # Safety
/// `query_string` must be null or a C string, and `args` must have `num_args` arguments.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_parse(
    realm: &RealmHandle,
    target_table_key: u32,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        let realm = realm.realm();
        let table = realm.transaction().group().table_ref(target_table_key); // Throws
        // SAFETY: same contract.
        let mut query = unsafe { parse_and_apply_query(realm, table, query_string, num_args, args) }; // Throws
        let ordering = query.take_ordering();
        Some(new_query_handle(query, ordering, realm.downgrade()))
    })
}

/// `const char* realm_query_get_description(realm_query_t*)`: the result is valid until the next call for this query.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_query_get_description(query: &QueryHandle) -> *const c_char {
    let description = wrap_err(|| {
        let mut text = query.query.description(); // Throws
        if let Some(ordering) = &query.ordering {
            // SAFETY: the table is that of the query; it throws if stale.
            let table = unsafe { Table::from_ptr(const_table_ref_arrow(&query.query.table_ref())) };
            text.push(b' ');
            text.extend(ordering.description(table)); // Throws
        }
        text.push(0);
        Some(text)
    });
    let Some(description) = description else { return null() };
    query.description.replace(description);
    query.description.borrow().as_ptr().cast()
}

/// `realm_query_t* realm_query_append_query(const realm_query_t*, const char*, size_t, const realm_query_arg_t*)`
///
/// # Safety
/// As for [`realm_query_parse`].
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_append_query(
    existing_query: &QueryHandle,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        // C++ does not check this, and stops the process.
        let realm = existing_query.realm.upgrade().expect("the realm of the query is open");
        let table = existing_query.query.table_ref();
        // SAFETY: same contract.
        let mut query = unsafe { parse_and_apply_query(&realm, table, query_string, num_args, args) }; // Throws
        let combined = existing_query.query.clone().and(&query); // Throws
        let ordering = SharedOrdering::new(existing_query.with_ordering(DescriptorOrdering::clone));
        append_parsed_ordering(&mut query, &ordering);
        Some(new_query_handle(combined, Some(ordering), realm.downgrade()))
    })
}

/// `realm_query_t* realm_query_parse_for_list(const realm_list_t*, ...)`
///
/// # Safety
/// As for [`realm_query_parse`].
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_parse_for_list(
    list: &CollectionHandle<List>,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        // SAFETY: same contract. The function constructs the query.
        unsafe {
            let query = QueryBox::construct(|query| list.value.query(query)); // Throws
            parse_for(query, list.realm(), list.table(), query_string, num_args, args) // Throws
        }
    })
}

/// `realm_query_t* realm_query_parse_for_set(const realm_set_t*, ...)`
///
/// # Safety
/// As for [`realm_query_parse`].
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_parse_for_set(
    set: &CollectionHandle<Set>,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        // SAFETY: same contract. The function constructs the query.
        unsafe {
            let query = QueryBox::construct(|query| set.value.query(query)); // Throws
            parse_for(query, set.realm(), set.table(), query_string, num_args, args) // Throws
        }
    })
}

/// `realm_query_t* realm_query_parse_for_results(const realm_results_t*, ...)`
///
/// # Safety
/// As for [`realm_query_parse`].
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_query_parse_for_results(
    results: &ResultsHandle,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        let query = results.query(); // Throws
        // SAFETY: same contract.
        unsafe { parse_for(query, realm_of(results), results.table(), query_string, num_args, args) } // Throws
    })
}

/// The realm of results from the user.
fn realm_of(results: &ResultsBox) -> &RealmRef {
    results.realm().unwrap_or_else(|| throw(Class::LogicError, code::InvalidatedObject, b"The Results have no Realm"))
}

/// `bool realm_query_count(const realm_query_t*, size_t* out_count)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_query_count(query: &QueryHandle, out_count: &mut MaybeUninit<usize>) -> bool {
    wrap_err(|| {
        // The copy finds the elements of its collection again.
        let copy = query.query.clone(); // Throws
        out_count.write(query.with_ordering(|ordering| copy.count(ordering))); // Throws
        true
    })
}

/// `bool realm_query_find_first(realm_query_t*, realm_value_t* out_value, bool* out_found)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_query_find_first(
    query: &QueryHandle,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        if let Some(ordering) = query.ordering.as_ref().filter(|ordering| !ordering.is_empty()) {
            query.query.set_ordering(SharedOrdering::new(DescriptorOrdering::clone(ordering)));
        }
        let key = query.query.find(); // Throws
        let found = key != NULL_KEY;
        put(out_found, found);
        if let Some(out_value) = out_value.filter(|_| found) {
            // SAFETY: the table is that of the query; it throws if stale.
            let table = unsafe { Table::from_ptr(const_table_ref_arrow(&query.query.table_ref())) };
            out_value.write(to_capi(&Mixed::from_link(ObjLink::new(key, table.key()))));
        }
        true
    })
}

/// `realm_results_t* realm_query_find_all(realm_query_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_query_find_all(query: &QueryHandle) -> Option<Box<ResultsHandle>> {
    wrap_err(|| {
        let realm = query.realm.upgrade();
        let realm = realm.unwrap_or_else(|| query_terminate(b"Assertion failed: shared_realm\0", LINE_FIND_ALL));
        let results = query.with_ordering(|ordering| ResultsBox::of_query(&realm, query.query.clone(), ordering)); // Throws
        Some(Handle::new(results))
    })
}

/// `new realm_results_t{collection->as_results()}`
fn collection_to_results(collection: &Collection) -> Option<Box<ResultsHandle>> {
    wrap_err(|| {
        // SAFETY: the function constructs the results.
        let results = unsafe { ResultsBox::construct(|results| collection.as_results(results)) }; // Throws
        Some(Handle::new(results))
    })
}

/// `realm_results_t* realm_list_to_results(realm_list_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_to_results(list: &CollectionHandle<List>) -> Option<Box<ResultsHandle>> {
    collection_to_results(&list.value)
}

/// `realm_results_t* realm_set_to_results(realm_set_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_to_results(set: &CollectionHandle<Set>) -> Option<Box<ResultsHandle>> {
    collection_to_results(&set.value)
}

/// `realm_results_t* realm_dictionary_to_results(realm_dictionary_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_to_results(
    dictionary: &CollectionHandle<Dictionary>,
) -> Option<Box<ResultsHandle>> {
    collection_to_results(&dictionary.value)
}

/// `realm_results_t* realm_get_backlinks(realm_object_t*, realm_class_key_t, realm_property_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_backlinks(
    object: &ObjectHandle,
    source_table_key: u32,
    property_key: i64,
) -> Option<Box<ResultsHandle>> {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        let realm = object.value.realm();
        let table = realm.transaction().group().table_ref(source_table_key); // Throws
        let ordering = DescriptorOrdering::new();
        let mut realm = realm.shared().clone();
        let mut view = MaybeUninit::<TableView>::uninit();
        // SAFETY: the table is one of the realm. The view is constructed in its place, moved from, and destroyed.
        let results = unsafe {
            get_backlink_view(view.as_mut_ptr(), object.value.obj(), table.table, table.version, property_key); // Throws
            let view = ViewAt(view.as_mut_ptr());
            ResultsBox::construct(|results| {
                results_table_view_c1(results, (&raw mut realm).cast(), view.0.cast(), ordering.as_ptr()) // Throws
            })
        };
        Some(Handle::new(results))
    })
}

/// Destroys the view at this address.
struct ViewAt(*mut TableView);
impl Drop for ViewAt {
    fn drop(&mut self) {
        // SAFETY: this is made for a constructed view, which is not used after this.
        unsafe { TableView::destroy(self.0) }
    }
}

// ---------------------------------------------------------------------------
// realm_results_*
// ---------------------------------------------------------------------------

/// `bool realm_results_is_valid(const realm_results_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_is_valid(
    results: &ResultsHandle,
    is_valid: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        if let Some(is_valid) = is_valid {
            is_valid.write(results.is_valid()); // Throws
        }
        true
    })
}

/// `bool realm_results_count(realm_results_t*, size_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_count(
    results: &ResultsHandle,
    out_count: Option<&mut MaybeUninit<usize>>,
) -> bool {
    wrap_err(|| {
        put(out_count, results.len()); // Throws
        true
    })
}

/// `realm_results_t* realm_results_filter(realm_results_t*, realm_query_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_filter(
    results: &ResultsHandle,
    query: &QueryHandle,
) -> Option<Box<ResultsHandle>> {
    wrap_err(|| Some(Handle::new(results.filter(&query.query)))) // Throws
}

/// `realm_results_ordering(results, op, ordering)`: with what `TRUEPREDICATE op(ordering)` says.
///
/// # Safety
/// `ordering` must be null or a C string.
unsafe fn results_ordering(results: &ResultsHandle, op: &str, ordering: *const c_char) -> Option<Box<ResultsHandle>> {
    wrap_err(|| {
        // SAFETY: same contract.
        let ordering = unsafe { bytes_of(ordering) }; // Throws
        let text = [b"TRUEPREDICATE ", op.as_bytes(), b"(", ordering, b")"].concat();
        let table = results.table(); // Throws
        let no_args = CxxVec::<32>::new();
        // SAFETY: the table is that of the results; it throws if stale. The function constructs the query.
        let mut query = with_string(&text, |text| unsafe {
            let table = const_table_ref_arrow(&table);
            QueryBox::construct(|query| _ = table_query_vec(query, table, (&raw mut *text).cast(), &no_args)) // Throws
        });
        let ordering = query.take_ordering().expect("the string has an ordering");
        Some(Handle::new(results.apply_ordering(&ordering))) // Throws
    })
}

/// `realm_results_t* realm_results_sort(realm_results_t*, const char*)`
///
/// # Safety
/// `sort_string` must be null or a C string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_results_sort(
    results: &ResultsHandle,
    sort_string: *const c_char,
) -> Option<Box<ResultsHandle>> {
    // SAFETY: same contract.
    unsafe { results_ordering(results, "SORT", sort_string) }
}

/// `realm_results_t* realm_results_distinct(realm_results_t*, const char*)`
///
/// # Safety
/// `distinct_string` must be null or a C string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_results_distinct(
    results: &ResultsHandle,
    distinct_string: *const c_char,
) -> Option<Box<ResultsHandle>> {
    // SAFETY: same contract.
    unsafe { results_ordering(results, "DISTINCT", distinct_string) }
}

/// `realm_results_t* realm_results_limit(realm_results_t*, size_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_limit(results: &ResultsHandle, max_count: usize) -> Option<Box<ResultsHandle>> {
    wrap_err(|| Some(Handle::new(results.limit(max_count)))) // Throws
}

/// `bool realm_results_get(realm_results_t*, size_t, realm_value_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get(
    results: &ResultsHandle,
    index: usize,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
) -> bool {
    wrap_err(|| {
        put(out_value, to_capi(&results.get(index))); // Throws
        true
    })
}

/// `results->get_list(index)` or `get_dictionary(index)`: null if the nested collection is not valid.
fn nested_collection<T: Accessor + Content>(results: &ResultsHandle, index: usize) -> Option<Box<CollectionHandle<T>>> {
    wrap_err(|| {
        let nested: T = results.nested(index); // Throws
        nested.is_valid().then(|| CollectionHandle::new(nested)) // Throws
    })
}

/// `realm_list_t* realm_results_get_list(realm_results_t*, size_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get_list(
    results: &ResultsHandle,
    index: usize,
) -> Option<Box<CollectionHandle<List>>> {
    nested_collection(results, index)
}

/// `realm_dictionary_t* realm_results_get_dictionary(realm_results_t*, size_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get_dictionary(
    results: &ResultsHandle,
    index: usize,
) -> Option<Box<CollectionHandle<Dictionary>>> {
    nested_collection(results, index)
}

/// What `realm_results_find()` and `realm_results_find_object()` have in common. The output arguments are set before
/// `index_of`, which can throw.
fn find_with(out_index: Option<&mut MaybeUninit<usize>>, mut out_found: Option<&mut MaybeUninit<bool>>, index_of: impl FnOnce() -> usize) -> bool {
    if let Some(found) = &mut out_found {
        found.write(false);
    }
    let Some(out_index) = out_index else { return true };
    out_index.write(usize::MAX);
    wrap_err(|| {
        let index = index_of(); // Throws
        out_index.write(index);
        put(out_found, index != usize::MAX);
        true
    })
}

/// `bool realm_results_find(realm_results_t*, realm_value_t*, size_t*, bool*)`
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_results_find(
    results: &ResultsHandle,
    value: *const RealmValue,
    out_index: Option<&mut MaybeUninit<usize>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    // SAFETY: same contract.
    find_with(out_index, out_found, || results.index_of(&unsafe { from_capi(value.read()) })) // Throws
}

/// `realm_object_t* realm_results_get_object(realm_results_t*, size_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get_object(results: &ResultsHandle, index: usize) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        let realm = realm_of(results).clone();
        let object = results.object(index); // Throws
        // SAFETY: the object is one of the realm of the results.
        Some(unsafe { ObjectHandle::for_object(&realm, object) }) // Throws
    })
}

/// `realm_query_t* realm_results_get_query(realm_results_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_get_query(results: &ResultsHandle) -> Option<Box<QueryHandle>> {
    wrap_err(|| {
        let mut query = results.query(); // Throws
        let ordering = query.take_ordering();
        Some(new_query_handle(query, ordering, realm_of(results).downgrade()))
    })
}

/// `bool realm_results_find_object(realm_results_t*, realm_object_t*, size_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_find_object(
    results: &ResultsHandle,
    value: &ObjectHandle,
    out_index: Option<&mut MaybeUninit<usize>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    find_with(out_index, out_found, || results.index_of_object(value.value.obj())) // Throws
}

/// `bool realm_results_delete_all(realm_results_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_delete_all(results: &ResultsHandle) -> bool {
    wrap_err(|| {
        results.clear(); // Throws
        true
    })
}

/// `realm_results_t* realm_results_snapshot(const realm_results_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_snapshot(results: &ResultsHandle) -> Option<Box<ResultsHandle>> {
    wrap_err(|| Some(Handle::new(results.snapshot()))) // Throws
}

/// The result of an aggregate function, or the null value.
fn put_aggregate(out_value: Option<&mut MaybeUninit<RealmValue>>, value: Option<Mixed>) {
    put(out_value, to_capi(&value.unwrap_or(Mixed::NULL)));
}

/// `bool realm_results_min(realm_results_t*, realm_property_key_t, realm_value_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_min(
    results: &ResultsHandle,
    column: i64,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        let value = results.min(column); // Throws
        put(out_found, value.is_some());
        put_aggregate(out_value, value);
        true
    })
}

/// `bool realm_results_max(realm_results_t*, realm_property_key_t, realm_value_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_max(
    results: &ResultsHandle,
    column: i64,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        let value = results.max(column); // Throws
        put(out_found, value.is_some());
        put_aggregate(out_value, value);
        true
    })
}

/// `bool realm_results_sum(realm_results_t*, realm_property_key_t, realm_value_t*, bool*)`: `out_found` says whether
/// there are elements.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_sum(
    results: &ResultsHandle,
    column: i64,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        if let Some(out_found) = out_found {
            out_found.write(results.len() != 0); // Throws
        }
        put_aggregate(out_value, results.sum(column)); // Throws
        true
    })
}

/// `bool realm_results_average(realm_results_t*, realm_property_key_t, realm_value_t*, bool*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_average(
    results: &ResultsHandle,
    column: i64,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        let value = results.average(column); // Throws
        put(out_found, value.is_some());
        put_aggregate(out_value, value);
        true
    })
}

/// `realm_results_t* realm_results_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_from_thread_safe_reference(
    realm: &RealmHandle,
    reference: Option<AnyHandle>,
) -> Option<Box<ResultsHandle>> {
    wrap_err(|| {
        let reference: &ResultsReference = reference.and_then(AnyHandle::get).unwrap_or_else(|| throw_tsr_mismatch());
        Some(Handle::new(reference.resolve(realm.realm()))) // Throws
    })
}

/// `realm_results_t* realm_results_resolve_in(realm_results_t*, const realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_results_resolve_in(
    from_results: &ResultsHandle,
    target_realm: &RealmHandle,
) -> Option<Box<ResultsHandle>> {
    wrap_err(|| Some(Handle::new(from_results.freeze(target_realm.realm())))) // Throws
}
