//! `object-store/c_api/query.cpp`: parsing queries for the C API
//! (`realm_query_*`) and the `realm_results_*` entry points.
//!
//! The handle classes `realm_query` and `realm_results` (and `WrapC`'s own
//! vtable and destructors, which only this object emitted) live in
//! `handles.rs` with the other handles.
//!
//! Query arguments reach the parser through `QueryArgumentsAdapter`, a
//! local `query_parser::Arguments` subclass over the caller's
//! `realm_query_arg_t` array; its vtable, typeinfo and slot functions are
//! private to this module, as they are local to query.o in the oracle.
//!
//! Every entry point keeps the oracle's order of allocations: a
//! `new realm_query_t{...}` / `new realm_results{...}` allocates the handle
//! before its by-value arguments are built (except where the argument is a
//! named local built earlier), and by-value arguments are destroyed after
//! the handle is constructed, in reverse order of construction.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::conversion::{from_capi, to_capi, RealmValue, RLM_TYPE_LINK, RLM_TYPE_NULL};
use super::conversion::{
    RLM_TYPE_BINARY, RLM_TYPE_BOOL, RLM_TYPE_DECIMAL128, RLM_TYPE_DICTIONARY, RLM_TYPE_DOUBLE, RLM_TYPE_FLOAT,
    RLM_TYPE_INT, RLM_TYPE_LIST, RLM_TYPE_OBJECT_ID, RLM_TYPE_STRING, RLM_TYPE_TIMESTAMP, RLM_TYPE_UUID,
};
use super::handles::{
    query_handle_init, query_of, results_of, new_results_handle, NewHandle, QueryHandle, ResultsHandle, StackResults,
};
use super::list::{coll, construct_wrapper, NewGuard, StackColl, WRAPC_COOKIE};
use super::set::{throw_tsr_mismatch, Ptr};
use super::wrap_err;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;
use crate::collection_parent::M;
use crate::cxx::{operator_new, PendingException};
use crate::db::{p_bytes, p_uint, sp_add_ref, sp_add_ref_lock, sp_weak_add_ref, sp_weak_release, LocalString, SharedPtr};
use crate::obj::{Obj, ObjLink};
use crate::object_store::collection::{collection_as_results, collection_c1_copy, collection_is_valid};
use crate::object_store::list::{list_c1_copy, list_get_query, list_get_table};
use crate::object_store::object::{object_c1_move, object_c1_obj, object_d1, object_verify_attached};
use crate::object_store::results::{
    ordering_default, results_apply_ordering, results_average, results_clear, results_filter, results_freeze,
    results_get_any, results_get_dictionary, results_get_list, results_get_obj, results_get_query, results_get_table,
    results_index_of_mixed, results_index_of_obj, results_is_valid, results_limit, results_max, results_min,
    results_move_c1, results_query_c1, results_size, results_snapshot, results_sum, results_table_view_c1, OptMixed,
};
use crate::object_store::schema::{
    rd, vbegin, vend, OS_ALIAS, OS_COMPUTED, OS_PERSISTED, OS_SIZE, OS_TABLE_KEY, PROPERTY_SIZE, P_LINK_ORIGIN, P_NAME,
    P_OBJECT_TYPE, P_PUBLIC_NAME, P_TYPE,
};
use crate::object_store::set::{set_get_query, set_get_table};
use crate::object_store::shared_realm::{read_group, R_SCHEMA};
use crate::parser::driver::{arguments_verify_ndx, table_query_args, table_query_vec};
use crate::parser::keypath_mapping::{kpm_add_mapping, kpm_add_table_mapping, kpm_destroy, kpm_init, KPM_SIZE};
use crate::query::inline::{ordering_d1, table_view_d1};
use crate::query::q::{
    ordering_bind, ordering_unbind, query_and_query, query_copy_c1, query_d1, query_get_ordering, query_move_c1,
    query_set_ordering,
};
use crate::query::q_build::{ObjectIdArg, UuidArg};
use crate::query::q_exec::{count_ordering, find, get_description};
use crate::query_engine::{throw_length_error, CxxVec};
use crate::serializer::{s_append, s_bytes, s_cap, s_len, s_move_assign, s_move_construct, s_prepend, s_ptr};
use crate::sort_descriptor::{ordering_append_copy, ordering_assign, ordering_copy_c1, ordering_get_description};
use crate::table_ref::{const_table_ref_arrow, const_table_ref_bool, TableRefRepr};
use crate::transaction::group_get_table;
use crate::unicode::std_string_from_bytes;
use core::ffi::{c_char, CStr};
use core::mem::{offset_of, size_of};
use core::ptr::null_mut;

const QUERY_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/query.cpp\0");
/// `REALM_TERMINATE` in `type_for_argument` and `REALM_ASSERT_RELEASE` in
/// `realm_query_find_all`.
const LINE_TYPE_FOR_ARGUMENT: i64 = 146;
const LINE_FIND_ALL: i64 = 305;

/// `realm_t`: `WrapC`, then its `shared_ptr<Realm>`.
const REALM_SP: usize = 0x10;
/// `Collection::m_realm`.
const COLLECTION_REALM: usize = 0x08;
/// `Results::m_realm`.
const RESULTS_REALM: usize = 0x00;
/// `realm_object`: `WrapC`, the `Object`; `Object::m_obj`.
const OBJECT_HANDLE_OBJECT: usize = 0x10;
const OBJECT_OBJ: usize = 0x10;
/// `realm_results::thread_safe_reference`: `realm_thread_safe_reference`,
/// then its `ThreadSafeReference` base.
const TSR_BASE: usize = 0x10;
/// `DescriptorOrdering::m_descriptors` (a `std::vector<unique_ptr<...>>`).
const DO_DESCRIPTORS: usize = 0x10;
/// `std::vector<Mixed>::max_size()`.
const MIXED_VEC_MAX: usize = isize::MAX as usize / size_of::<M>();
/// `PropertyType::LinkingObjects` and the flag bits that `==` ignores.
const PT_LINKING_OBJECTS: u16 = 8;
const PT_COMPARE_MASK: u16 = !0x3c0;

const QUERY_WORDS: usize = L::Query_SIZE / 8;
const ORDERING_WORDS: usize = L::DescriptorOrdering_SIZE / 8;
const TABLE_VIEW_WORDS: usize = L::TableView_SIZE / 8;
const KPM_WORDS: usize = KPM_SIZE / 8;

extern "C" {
    #[link_name = "_ZTI27realm_thread_safe_reference"]
    static TI_TSR: u8;
    #[link_name = "_ZTIN13realm_results21thread_safe_referenceE"]
    static TI_RESULTS_TSR: u8;
    #[link_name = "_ZTV10realm_list"]
    static VT_REALM_LIST: u8;
    #[link_name = "_ZTV16realm_dictionary"]
    static VT_REALM_DICTIONARY: u8;
    #[link_name = "_ZTV12realm_object"]
    static VT_REALM_OBJECT: u8;
    #[link_name = "_ZTVN5realm12object_store10DictionaryE"]
    static VT_DICTIONARY: u8;
    static realm_rs_capi_query_args_vt: [*const u8; 22];
    static realm_rs_capi_null_ordering: [u64; ORDERING_WORDS];

    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}

extern "C-unwind" {
    #[link_name = "_ZN5realm19ThreadSafeReference7resolveINS_7ResultsEEET_RKSt10shared_ptrINS_5RealmEE"]
    fn tsr_resolve_results(ret: *mut u8, this: *mut u8, realm: *const u8) -> *mut u8;
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_std_logic_error(msg: *const u8) -> !;
}

// ---------------------------------------------------------------------------
// Stack objects
// ---------------------------------------------------------------------------

/// A C++ object in local storage, destroyed in place at scope exit (or by
/// `destroy`) once `built` has recorded its destructor. It is never moved
/// while live: Rust only moves it if it is passed or returned by value,
/// which this module never does.
#[repr(C, align(8))]
struct Local<const W: usize> {
    buf: [u64; W],
    dtor: Option<unsafe fn(*mut u8)>,
}
impl<const W: usize> Local<W> {
    fn new() -> Self {
        Local { buf: [0; W], dtor: None }
    }
    fn p(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    /// An object now lives in the storage; `d` destroys it.
    fn built(&mut self, d: unsafe fn(*mut u8)) {
        self.dtor = Some(d);
    }
    fn destroy(&mut self) {
        if let Some(d) = self.dtor.take() {
            // SAFETY: `built` recorded that `d`'s object lives in `buf`.
            unsafe { d(self.p()) }
        }
    }
}
impl<const W: usize> Drop for Local<W> {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// # Safety
/// `p` is a live `Query`.
unsafe fn d_query(p: *mut u8) {
    // SAFETY: caller contract.
    unsafe { query_d1(p) }
}
/// # Safety
/// `p` is a live `DescriptorOrdering`.
unsafe fn d_ordering(p: *mut u8) {
    // SAFETY: caller contract.
    unsafe { ordering_d1(p) }
}
/// # Safety
/// `p` is a live `TableView`.
unsafe fn d_table_view(p: *mut u8) {
    // SAFETY: caller contract.
    unsafe { table_view_d1(p) }
}
/// # Safety
/// `p` is a live `KeyPathMapping`.
unsafe fn d_kpm(p: *mut u8) {
    // SAFETY: caller contract.
    unsafe { kpm_destroy(p) }
}

type StackQuery = Local<QUERY_WORDS>;
type StackOrdering = Local<ORDERING_WORDS>;

/// `util::bind_ptr<DescriptorOrdering>`, released at scope exit.
struct Bind(*mut u8);
impl Drop for Bind {
    fn drop(&mut self) {
        // SAFETY: a non-null pointer is a reference this binding owns.
        unsafe { ordering_unbind(self.0) }
    }
}

/// `util::make_bind<DescriptorOrdering>()`: `new DescriptorOrdering()`,
/// bound once.
fn make_bind() -> Bind {
    // SAFETY: a fresh 0x40-byte block is default-constructed, then bound.
    unsafe {
        let p = operator_new(L::DescriptorOrdering_SIZE);
        ordering_default(p);
        ordering_bind(p);
        Bind(p)
    }
}

/// `std::weak_ptr<Realm>`, released at scope exit.
struct Weak([*mut u8; 2]);
impl Weak {
    /// `std::weak_ptr<Realm>(sp)`.
    fn from_shared(sp: [*mut u8; 2]) -> Self {
        if !sp[1].is_null() {
            // SAFETY: `sp` is a live shared_ptr, so its control block is.
            unsafe { sp_weak_add_ref(sp[1]) };
        }
        Weak(sp)
    }
}
impl Drop for Weak {
    fn drop(&mut self) {
        if !self.0[1].is_null() {
            // SAFETY: this weak reference was counted when it was made.
            unsafe { sp_weak_release(self.0[1]) }
        }
    }
}

/// `std::shared_ptr<T>(sp)`: a copy of the shared pointer at `p`.
///
/// # Safety
/// `p` points to a live `shared_ptr`.
unsafe fn sp_copy_of(p: *const u8) -> SharedPtr {
    // SAFETY: caller contract.
    let v = unsafe { p.cast::<[*mut u8; 2]>().read() };
    if !v[1].is_null() {
        // SAFETY: the control block is live while `p` owns a reference.
        unsafe { sp_add_ref(v[1]) };
    }
    SharedPtr(v)
}

/// `weak_ptr::lock()`: an empty pointer if the realm is gone.
///
/// # Safety
/// `w` is a live `weak_ptr`.
unsafe fn lock(w: [*mut u8; 2]) -> SharedPtr {
    // SAFETY: the weak reference keeps the control block alive.
    if !w[1].is_null() && unsafe { sp_add_ref_lock(w[1]) } {
        SharedPtr(w)
    } else {
        SharedPtr::null()
    }
}

/// `std::string(s)` into `p`: libstdc++ refuses a null pointer.
///
/// # Safety
/// `p` is unconstructed string storage; `s` is null or NUL-terminated.
unsafe fn string_from_cstr(p: *mut u8, s: *const c_char) {
    if s.is_null() {
        // SAFETY: the message is NUL-terminated.
        unsafe { throw_std_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast()) }
    }
    // SAFETY: caller contract.
    unsafe { std_string_from_bytes(p, CStr::from_ptr(s).to_bytes()) }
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
    .section .data.rel.ro.realm_rs_capi_null_ordering,"aw"
    .p2align 3
    .globl realm_rs_capi_null_ordering
    .hidden realm_rs_capi_null_ordering
realm_rs_capi_null_ordering:
    .quad _ZTVN5realm18DescriptorOrderingE+16
    .zero 56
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
const _: () = assert!(L::DescriptorOrdering_SIZE == 64);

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
    ObjLink { key, table: table as u64 }
}
/// `throw LogicError{RuntimeError, util::format("geospatial in the C-API is
/// not yet implemented (for argument %1)", i)}`: the exception is allocated
/// before the message is formatted.
///
/// # Safety
/// See `qa_bool`.
unsafe extern "C-unwind" fn qa_geospatial(_ret: *mut u8, this: *mut Adapter, i: usize) -> *mut u8 {
    use crate::exceptions::LogicError as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: the runtime destroys the thrown LogicError once.
        unsafe { T::d1(p) }
    }
    // SAFETY: caller contract.
    unsafe { arguments_verify_ndx(this.cast(), i) };
    // SAFETY: an exception object of the size LogicError needs.
    let pe = unsafe { PendingException::new(L::Exception_SIZE) };
    // SAFETY: the format string is NUL-terminated, one value for `%1`.
    let mut msg = unsafe {
        LocalString::format(c"geospatial in the C-API is not yet implemented (for argument %1)", &[p_uint(i as u64)])
    };
    // SAFETY: `pe` is unconstructed exception storage; the message is a
    // live string that the constructor copies.
    unsafe {
        let m = msg.bytes();
        crate::exceptions::logic_error_c1(pe.ptr(), crate::error_codes::code::RuntimeError, m.len(), m.as_ptr());
    }
    msg.destroy();
    // SAFETY: `pe` holds a constructed LogicError.
    unsafe { pe.throw(T::TI.as_ptr().cast(), d1) }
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
        unsafe { throw_length_error(c"vector::reserve".as_ptr().cast()) }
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
        // SAFETY: a plain throw.
        _ => unsafe { crate::obj::throw_logic_error(crate::error_codes::code::TypeMismatch, b"Unsupported type") },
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
/// `mapping` is a live `KeyPathMapping` and `realm` a live `Realm`.
unsafe fn populate_keypath_mapping(mapping: *mut u8, realm: *mut u8) {
    // SAFETY: caller contract; `Realm::m_schema` is a vector of ObjectSchema.
    let (begin, end) = unsafe { (vbegin(realm.add(R_SCHEMA)), vend(realm.add(R_SCHEMA))) };
    let mut os = begin;
    while os != end {
        let mut table = TableRefRepr { m_table: null_mut(), m_instance_version: 0 };
        let get_table = |table: &mut TableRefRepr| -> TableRefRepr {
            // SAFETY: `table` is a TableRef; `realm` and `os` are live.
            unsafe {
                if !const_table_ref_bool(table) {
                    let t = group_get_table(read_group(realm), rd::<u32>(os, OS_TABLE_KEY));
                    *table = TableRefRepr { m_table: t.table, m_instance_version: t.version };
                }
            }
            *table
        };
        let alias = os.wrapping_add(OS_ALIAS);
        // SAFETY: `alias` is the class's alias string.
        if unsafe { s_len(alias) } != 0 {
            let t = get_table(&mut table);
            // SAFETY: `mapping` is live, `alias` a live string.
            unsafe { kpm_add_table_mapping(mapping, t.m_table, t.m_instance_version, alias) };
        }
        // SAFETY: the persisted properties are a vector of Property.
        let (mut p, pend) = unsafe { (vbegin(os.add(OS_PERSISTED)), vend(os.add(OS_PERSISTED))) };
        while p != pend {
            let (public, name) = (p.wrapping_add(P_PUBLIC_NAME), p.wrapping_add(P_NAME));
            // SAFETY: both are live strings of the property.
            let differs = unsafe { s_len(public) != 0 && s_bytes(public) != s_bytes(name) };
            if differs {
                // The by-value `std::string` argument (the native name) is
                // built before the table is looked up.
                // SAFETY: `name` is a live string.
                let mut native = unsafe { LocalString::from_bytes(s_bytes(name)) };
                let t = get_table(&mut table);
                // SAFETY: `mapping` is live; `native` is the caller-owned
                // by-value argument.
                unsafe { kpm_add_mapping(mapping, t.m_table, t.m_instance_version, public, native.ptr()) };
                native.destroy();
            }
            p = p.wrapping_add(PROPERTY_SIZE);
        }
        // SAFETY: the computed properties are a vector of Property.
        let (mut p, pend) = unsafe { (vbegin(os.add(OS_COMPUTED)), vend(os.add(OS_COMPUTED))) };
        while p != pend {
            // SAFETY: `p` is a live Property.
            let ty: u16 = unsafe { rd(p, P_TYPE) };
            if ty & PT_COMPARE_MASK == PT_LINKING_OBJECTS {
                // SAFETY: both strings are live; two values for `%1.%2`.
                let mut native = unsafe {
                    LocalString::format(
                        c"@links.%1.%2",
                        &[p_bytes(s_bytes(p.add(P_OBJECT_TYPE))), p_bytes(s_bytes(p.add(P_LINK_ORIGIN)))],
                    )
                };
                // `std::move(native_name)` into the by-value argument.
                // SAFETY: `native` is live; the argument is unconstructed.
                let mut arg = unsafe { LocalString::with(|d| s_move_construct(d, native.ptr())) };
                let t = get_table(&mut table);
                // SAFETY: `mapping` is live; `arg` is the caller-owned
                // by-value argument.
                unsafe { kpm_add_mapping(mapping, t.m_table, t.m_instance_version, p.add(P_NAME), arg.ptr()) };
                arg.destroy();
                native.destroy();
            }
            p = p.wrapping_add(PROPERTY_SIZE);
        }
        os = os.wrapping_add(OS_SIZE);
    }
}

/// `parse_and_apply_query(realm, table, query_string, num_args, args)` into
/// the unconstructed `Query` at `ret`.
///
/// # Safety
/// `realm` is a live `Realm`, `table` a `TableRef`, `query_string` null or
/// NUL-terminated and `args` points to `num_args` arguments.
unsafe fn parse_and_apply_query(
    ret: *mut u8,
    realm: *mut u8,
    table: TableRefRepr,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) {
    let mut mapping = Local::<KPM_WORDS>::new();
    // SAFETY: `mapping` is unconstructed storage of the right size.
    unsafe { kpm_init(mapping.p()) };
    mapping.built(d_kpm);
    // SAFETY: `mapping` is live, `realm` per the caller.
    unsafe { populate_keypath_mapping(mapping.p(), realm) };
    let mut adapter = Adapter {
        // SAFETY: only the vtable's address is taken.
        vptr: unsafe { (&raw const realm_rs_capi_query_args_vt).cast::<u8>().add(16) },
        count: num_args,
        args,
    };
    // SAFETY: `table` is a TableRef; it throws if stale.
    let t = unsafe { const_table_ref_arrow(&table) };
    // SAFETY: caller contract on `query_string`.
    let mut s = unsafe { LocalString::with(|p| string_from_cstr(p, query_string)) };
    // SAFETY: `t` is a live table, `s` a live string, the adapter and the
    // mapping live until the call returns; `ret` is unconstructed.
    unsafe { table_query_args(ret, t, s.ptr(), (&raw mut adapter).cast(), mapping.p()) };
    s.destroy();
    mapping.destroy();
}

/// `realm_query::get_ordering()`: the query's ordering, or a static empty
/// one.
///
/// # Safety
/// `h` is a live `realm_query`.
unsafe fn handle_ordering(h: *const QueryHandle) -> *const u8 {
    // SAFETY: caller contract.
    let o = unsafe { (*h).ordering };
    if o.is_null() {
        (&raw const realm_rs_capi_null_ordering).cast()
    } else {
        o
    }
}

/// `new realm_query_t{std::move(query), std::move(ordering), realm}`: the
/// block, the by-value `Query` moved from `query`, the `weak_ptr` from
/// `realm`; the handle takes over `ordering`. The arguments are destroyed
/// afterwards (weak pointer, then the `Query`).
///
/// # Safety
/// `query` is a live `Query`, `ordering` a binding and `realm` a live
/// shared pointer (or empty).
unsafe fn new_query_handle(query: &mut StackQuery, ordering: &mut Bind, realm: [*mut u8; 2]) -> *mut u8 {
    let g = NewHandle::alloc(size_of::<QueryHandle>());
    let mut arg = StackQuery::new();
    // SAFETY: `query` is live; `arg` is unconstructed.
    unsafe { query_move_c1(arg.p(), query.p()) };
    arg.built(d_query);
    let weak = Weak::from_shared(realm);
    let h = g.release();
    // SAFETY: `h` is a fresh block; the arguments are live.
    unsafe { query_handle_init(h, arg.p(), &mut ordering.0, &weak.0) };
    drop(weak);
    arg.destroy();
    h
}

/// `realm_query_parse_for_list/set/results`: `existing` fills the
/// collection's query, then its realm and table are taken, the string
/// parsed and `and`ed onto the existing query; only the parsed query's own
/// ordering is kept.
///
/// # Safety
/// `realm_sp` points to the collection's live shared pointer; the closures
/// read the same live collection.
unsafe fn parse_for(
    existing: impl FnOnce(*mut u8),
    realm_sp: *const u8,
    table: impl FnOnce() -> TableRefRepr,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> *mut u8 {
    let mut existing_query = StackQuery::new();
    existing(existing_query.p());
    existing_query.built(d_query);
    // SAFETY: caller contract.
    let realm = unsafe { sp_copy_of(realm_sp) };
    let table = table();
    let mut query = StackQuery::new();
    // SAFETY: the realm is live; `query` is unconstructed.
    unsafe { parse_and_apply_query(query.p(), realm.get(), table, query_string, num_args, args) };
    query.built(d_query);
    let mut combined = StackQuery::new();
    // SAFETY: both queries are live; `combined` is unconstructed.
    unsafe { query_copy_c1(combined.p(), query_and_query(existing_query.p(), query.p())) };
    combined.built(d_query);
    let mut ordering_copy = make_bind();
    append_parsed_ordering(&mut query, &ordering_copy);
    // SAFETY: all live.
    let h = unsafe { new_query_handle(&mut combined, &mut ordering_copy, realm.0) };
    drop(ordering_copy);
    combined.destroy();
    query.destroy();
    drop(realm);
    existing_query.destroy();
    h
}

/// `if (auto ordering = query.get_ordering()) ordering_copy->append(*ordering);`
fn append_parsed_ordering(query: &mut StackQuery, ordering_copy: &Bind) {
    let mut o = Bind(null_mut());
    // SAFETY: `query` is live; the ordering is moved out into `o`.
    unsafe { query_get_ordering(&mut o.0, query.p()) };
    if !o.0.is_null() {
        // SAFETY: both orderings are live.
        unsafe { ordering_append_copy(ordering_copy.0, o.0) };
    }
}

// ---------------------------------------------------------------------------
// realm_query_*
// ---------------------------------------------------------------------------

/// `realm_query_t* realm_query_parse(const realm_t*, realm_class_key_t,
/// const char*, size_t, const realm_query_arg_t*)`
///
/// # Safety
/// `realm` is a live `realm_t`; `query_string` and `args` as for the parser.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_query_parse(
    realm: *const u8,
    target_table_key: u32,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `realm` is a realm_t.
        let sp = unsafe { realm.add(REALM_SP).cast::<[*mut u8; 2]>().read() };
        // SAFETY: the realm is live.
        let t = unsafe { group_get_table(read_group(sp[0]), target_table_key) };
        let table = TableRefRepr { m_table: t.table, m_instance_version: t.version };
        let mut query = StackQuery::new();
        // SAFETY: as above; `query` is unconstructed.
        unsafe { parse_and_apply_query(query.p(), sp[0], table, query_string, num_args, args) };
        query.built(d_query);
        let mut ordering = Bind(null_mut());
        // SAFETY: `query` is live.
        unsafe { query_get_ordering(&mut ordering.0, query.p()) };
        // SAFETY: all live.
        let h = unsafe { new_query_handle(&mut query, &mut ordering, sp) };
        drop(ordering);
        query.destroy();
        Ptr(h)
    })
    .0
}

/// `const char* realm_query_get_description(realm_query_t*)`
///
/// # Safety
/// `query` is a live `realm_query_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_query_get_description(query: *mut u8) -> *const c_char {
    wrap_err(|| {
        let h = query.cast::<QueryHandle>();
        // SAFETY: `query` is a realm_query; its description is a live string.
        let desc: *mut u8 = unsafe { (&raw mut (*h).description).cast() };
        // SAFETY: the handle's Query is live; the result is unconstructed.
        let mut d = unsafe { LocalString::with(|p| _ = get_description(p, query_of(query))) };
        // SAFETY: both strings are live.
        unsafe { s_move_assign(desc, d.ptr()) };
        d.destroy();
        // SAFETY: as above.
        let ordering = unsafe { (*h).ordering };
        if !ordering.is_null() {
            // SAFETY: the Query is live.
            let table: TableRefRepr = unsafe { rd(query_of(query), L::Query_m_table) };
            // SAFETY: the ordering is live; the result is unconstructed.
            let mut od = unsafe {
                LocalString::with(|p| _ = ordering_get_description(p, ordering, table.m_table, table.m_instance_version))
            };
            // `" " + od` is `od.insert(0, " ")`, moved into a temporary.
            // SAFETY: `od` is live; the temporary is unconstructed.
            let mut tmp = unsafe {
                s_prepend(od.ptr(), b" ");
                LocalString::with(|p| s_move_construct(p, od.ptr()))
            };
            // SAFETY: both strings are live and distinct.
            unsafe { s_append(desc, tmp.bytes()) };
            tmp.destroy();
            od.destroy();
        }
        // SAFETY: `desc` is live.
        Ptr(unsafe { s_ptr(desc) })
    })
    .0
    .cast()
}

/// `realm_query_t* realm_query_append_query(const realm_query_t*, const
/// char*, size_t, const realm_query_arg_t*)`
///
/// # Safety
/// `existing_query` is a live `realm_query_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_query_append_query(
    existing_query: *const u8,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> *mut u8 {
    wrap_err(|| {
        let ex = existing_query.cast::<QueryHandle>();
        // SAFETY: `existing_query` is a realm_query.
        let realm = unsafe { lock((*ex).weak_realm) };
        // SAFETY: as above; `query.get_table()`.
        let table: TableRefRepr = unsafe { rd(query_of(existing_query), L::Query_m_table) };
        let mut query = StackQuery::new();
        // SAFETY: the realm is live (an expired one is not checked, as in
        // the oracle); `query` is unconstructed.
        unsafe { parse_and_apply_query(query.p(), realm.get(), table, query_string, num_args, args) };
        query.built(d_query);
        // `Query(existing_query->query).and_query(query)`, copied.
        let mut tmp = StackQuery::new();
        // SAFETY: the existing Query is live; `tmp` is unconstructed.
        unsafe { query_copy_c1(tmp.p(), query_of(existing_query)) };
        tmp.built(d_query);
        let mut combined = StackQuery::new();
        // SAFETY: both queries are live; `combined` is unconstructed.
        unsafe { query_copy_c1(combined.p(), query_and_query(tmp.p(), query.p())) };
        combined.built(d_query);
        tmp.destroy();
        let mut ordering_copy = make_bind();
        // SAFETY: both orderings are live.
        unsafe { ordering_assign(ordering_copy.0, handle_ordering(ex)) };
        append_parsed_ordering(&mut query, &ordering_copy);
        // SAFETY: all live.
        let h = unsafe { new_query_handle(&mut combined, &mut ordering_copy, realm.0) };
        drop(ordering_copy);
        combined.destroy();
        query.destroy();
        drop(realm);
        Ptr(h)
    })
    .0
}

/// `realm_query_t* realm_query_parse_for_list(const realm_list_t*, ...)`
///
/// # Safety
/// `list` is a live `realm_list_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_query_parse_for_list(
    list: *const u8,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> *mut u8 {
    let c = coll(list);
    wrap_err(|| {
        // SAFETY: `c` is the list's List.
        unsafe {
            Ptr(parse_for(
                |q| _ = list_get_query(q, c),
                c.add(COLLECTION_REALM),
                || list_get_table(c),
                query_string,
                num_args,
                args,
            ))
        }
    })
    .0
}

/// `realm_query_t* realm_query_parse_for_set(const realm_set_t*, ...)`
///
/// # Safety
/// `set` is a live `realm_set_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_query_parse_for_set(
    set: *const u8,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> *mut u8 {
    let c = coll(set);
    wrap_err(|| {
        // SAFETY: `c` is the set's Set.
        unsafe {
            Ptr(parse_for(
                |q| _ = set_get_query(q, c),
                c.add(COLLECTION_REALM),
                || set_get_table(c),
                query_string,
                num_args,
                args,
            ))
        }
    })
    .0
}

/// `realm_query_t* realm_query_parse_for_results(const realm_results_t*, ...)`
///
/// # Safety
/// `results` is a live `realm_results_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_query_parse_for_results(
    results: *const u8,
    query_string: *const c_char,
    num_args: usize,
    args: *const QueryArg,
) -> *mut u8 {
    let r = results_of(results);
    wrap_err(|| {
        // SAFETY: `r` is the handle's Results.
        unsafe {
            Ptr(parse_for(
                |q| _ = results_get_query(q, r),
                r.add(RESULTS_REALM),
                || results_get_table(r),
                query_string,
                num_args,
                args,
            ))
        }
    })
    .0
}

/// `bool realm_query_count(const realm_query_t*, size_t* out_count)`:
/// `Query(query->query).count(query->get_ordering())`.
///
/// # Safety
/// `query` is a live `realm_query_t`; `out_count` is writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_query_count(query: *const u8, out_count: *mut usize) -> bool {
    wrap_err(|| {
        let mut copy = StackQuery::new();
        // SAFETY: the handle's Query is live; `copy` is unconstructed.
        unsafe { query_copy_c1(copy.p(), query_of(query)) };
        copy.built(d_query);
        // SAFETY: `copy` and the ordering are live; `out_count` is writable.
        unsafe {
            let n = count_ordering(copy.p(), handle_ordering(query.cast()));
            *out_count = n;
        }
        copy.destroy();
        true
    })
}

/// `bool realm_query_find_first(realm_query_t*, realm_value_t* out_value,
/// bool* out_found)`: a non-empty ordering is copied into a fresh binding
/// and set on the query first.
///
/// # Safety
/// `query` is a live `realm_query_t`; non-null out-parameters are writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_query_find_first(
    query: *mut u8,
    out_value: *mut RealmValue,
    out_found: *mut bool,
) -> bool {
    wrap_err(|| {
        let q = query_of(query);
        // SAFETY: `query` is a realm_query.
        let ord = unsafe { handle_ordering(query.cast()) };
        // SAFETY: `ord` is a live DescriptorOrdering.
        let size = unsafe { rd::<usize>(ord, DO_DESCRIPTORS + 8) - rd::<usize>(ord, DO_DESCRIPTORS) };
        if size > 0 {
            let ordering = make_bind();
            // SAFETY: both orderings are live.
            unsafe { ordering_append_copy(ordering.0, ord) };
            // The by-value `bind_ptr` argument: a second reference.
            let mut arg = Bind(ordering.0);
            // SAFETY: `arg` holds a live ordering; the query takes it over.
            unsafe {
                ordering_bind(arg.0);
                query_set_ordering(q, &mut arg.0);
            }
            drop(arg);
            drop(ordering);
        }
        // SAFETY: the Query is live.
        let key = unsafe { find(q) };
        if !out_found.is_null() {
            // SAFETY: non-null out-parameters are writable.
            unsafe { *out_found = key != -1 };
        }
        if key != -1 && !out_value.is_null() {
            // SAFETY: the Query is live; `get_table()->get_key()`.
            let table_key = unsafe {
                let table: TableRefRepr = rd(q, L::Query_m_table);
                crate::obj::table_key(const_table_ref_arrow(&table))
            };
            // SAFETY: `out_value` is writable.
            unsafe {
                (&raw mut (*out_value).ty).write(RLM_TYPE_LINK);
                let u = (&raw mut (*out_value).u).cast::<u8>();
                u.cast::<u32>().write(table_key);
                u.add(8).cast::<i64>().write(key);
            }
        }
        true
    })
}

/// `realm_results_t* realm_query_find_all(realm_query_t*)`:
/// `new realm_results{Results{shared_realm, query->query, query->get_ordering()}}`.
///
/// # Safety
/// `query` is a live `realm_query_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_query_find_all(query: *mut u8) -> *mut u8 {
    wrap_err(|| {
        let h = query.cast::<QueryHandle>();
        // SAFETY: `query` is a realm_query.
        let shared_realm = unsafe { lock((*h).weak_realm) };
        if shared_realm.get().is_null() {
            query_terminate(b"Assertion failed: shared_realm\0", LINE_FIND_ALL);
        }
        let g = NewHandle::alloc(size_of::<ResultsHandle>());
        // SAFETY: `shared_realm` is a live shared pointer.
        let mut realm_arg = unsafe { sp_copy_of(shared_realm.0.as_ptr().cast()) };
        let mut query_arg = StackQuery::new();
        // SAFETY: the handle's Query is live; the argument is unconstructed.
        unsafe { query_copy_c1(query_arg.p(), query_of(query)) };
        query_arg.built(d_query);
        let mut ordering_arg = StackOrdering::new();
        // SAFETY: the ordering is live; the argument is unconstructed.
        unsafe { ordering_copy_c1(ordering_arg.p(), handle_ordering(h)) };
        ordering_arg.built(d_ordering);
        let mut tmp = StackResults::new();
        // SAFETY: the arguments are live; `tmp` is unconstructed.
        unsafe {
            results_query_c1(tmp.ptr(), realm_arg.0.as_mut_ptr().cast(), query_arg.p(), ordering_arg.p())
        };
        tmp.built();
        // SAFETY: `tmp` is live.
        let p = unsafe { new_results_handle(g, &mut tmp) };
        tmp.destroy();
        ordering_arg.destroy();
        query_arg.destroy();
        drop(realm_arg);
        drop(shared_realm);
        Ptr(p)
    })
    .0
}

/// `new realm_results_t{collection->as_results()}`
///
/// # Safety
/// `handle` is a live `realm_list_t`, `realm_set_t` or `realm_dictionary_t`.
unsafe fn collection_to_results(handle: *const u8) -> *mut u8 {
    wrap_err(|| {
        let g = NewHandle::alloc(size_of::<ResultsHandle>());
        let mut tmp = StackResults::new();
        // SAFETY: the handle's collection is live; `tmp` is unconstructed.
        unsafe { collection_as_results(tmp.ptr(), coll(handle)) };
        tmp.built();
        // SAFETY: `tmp` is live.
        Ptr(unsafe { new_results_handle(g, &mut tmp) })
    })
    .0
}

/// `realm_results_t* realm_list_to_results(realm_list_t*)`
///
/// # Safety
/// `list` is a live `realm_list_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_to_results(list: *mut u8) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { collection_to_results(list) }
}

/// `realm_results_t* realm_set_to_results(realm_set_t*)`
///
/// # Safety
/// `set` is a live `realm_set_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_to_results(set: *mut u8) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { collection_to_results(set) }
}

/// `realm_results_t* realm_dictionary_to_results(realm_dictionary_t*)`
///
/// # Safety
/// `dictionary` is a live `realm_dictionary_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_to_results(dictionary: *mut u8) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { collection_to_results(dictionary) }
}

/// `realm_results_t* realm_get_backlinks(realm_object_t*, realm_class_key_t,
/// realm_property_key_t)`: `Results{realm, obj, TableKey, ColKey}` is the
/// inline delegation to `Results(realm, obj.get_backlink_view(...), {})`.
///
/// # Safety
/// `object` is a live `realm_object_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_backlinks(object: *mut u8, source_table_key: u32, property_key: i64) -> *mut u8 {
    wrap_err(|| {
        let o = object.wrapping_add(OBJECT_HANDLE_OBJECT);
        // SAFETY: `o` is the handle's Object.
        unsafe { object_verify_attached(o) };
        // SAFETY: `Object::m_realm` is a live shared pointer.
        let realm = unsafe { sp_copy_of(o) };
        let g = NewHandle::alloc(size_of::<ResultsHandle>());
        // SAFETY: as above.
        let mut r = unsafe { sp_copy_of(realm.0.as_ptr().cast()) };
        let mut ordering = StackOrdering::new();
        // SAFETY: `ordering` is unconstructed storage.
        unsafe { ordering_default(ordering.p()) };
        ordering.built(d_ordering);
        // SAFETY: the realm is live.
        let t = unsafe { group_get_table(read_group(r.get()), source_table_key) };
        let mut tv = Local::<TABLE_VIEW_WORDS>::new();
        // SAFETY: `Object::m_obj` is a live Obj; `tv` is unconstructed.
        unsafe {
            get_backlink_view(tv.p(), o.add(OBJECT_OBJ).cast(), t.table, t.version, property_key);
        }
        tv.built(d_table_view);
        // SAFETY: `r` is a live shared pointer.
        let mut realm_arg = unsafe { sp_copy_of(r.0.as_ptr().cast()) };
        let mut tmp = StackResults::new();
        // SAFETY: the arguments are live; `tmp` is unconstructed.
        unsafe { results_table_view_c1(tmp.ptr(), realm_arg.0.as_mut_ptr().cast(), tv.p(), ordering.p()) };
        tmp.built();
        drop(realm_arg);
        tv.destroy();
        ordering.destroy();
        // SAFETY: `tmp` is live.
        let p = unsafe { new_results_handle(g, &mut tmp) };
        tmp.destroy();
        // SAFETY: plain release of the copies.
        unsafe { r.reset() };
        drop(realm);
        Ptr(p)
    })
    .0
}

use crate::obj::backlinks::get_backlink_view;

// ---------------------------------------------------------------------------
// realm_results_*
// ---------------------------------------------------------------------------

/// `bool realm_results_is_valid(const realm_results_t*, bool*)`
///
/// # Safety
/// `results` is a live `realm_results_t`; `is_valid` null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_is_valid(results: *const u8, is_valid: *mut bool) -> bool {
    wrap_err(|| {
        if !is_valid.is_null() {
            // SAFETY: caller contract.
            unsafe { *is_valid = results_is_valid(results_of(results)) };
        }
        true
    })
}

/// `bool realm_results_count(realm_results_t*, size_t*)`
///
/// # Safety
/// `results` is a live `realm_results_t`; `out_count` null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_count(results: *mut u8, out_count: *mut usize) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        let count = unsafe { results_size(results_of(results)) };
        if !out_count.is_null() {
            // SAFETY: caller contract.
            unsafe { *out_count = count };
        }
        true
    })
}

/// `new realm_results{f(...)}`: the block first, then `f` fills the
/// by-value argument.
fn new_results_from(f: impl FnOnce(*mut u8)) -> *mut u8 {
    let g = NewHandle::alloc(size_of::<ResultsHandle>());
    let mut tmp = StackResults::new();
    f(tmp.ptr());
    tmp.built();
    // SAFETY: `tmp` is live.
    unsafe { new_results_handle(g, &mut tmp) }
}

/// `realm_results_t* realm_results_filter(realm_results_t*, realm_query_t*)`:
/// `results->filter(std::move(query->query))`.
///
/// # Safety
/// `results` is a live `realm_results_t`, `query` a live `realm_query_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_filter(results: *mut u8, query: *mut u8) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: both handles are live; `p` is unconstructed.
        Ptr(new_results_from(|p| unsafe { _ = results_filter(p, results_of(results), query_of(query)) }))
    })
    .0
}

/// `realm_results_ordering(results, op, ordering)`:
/// `"TRUEPREDICATE " + std::string(op) + "(" + std::string(ordering) + ")"`
/// parsed against the results' table, and the parsed ordering applied.
///
/// # Safety
/// `results` is a live `realm_results_t`; `op` is NUL-terminated and
/// `ordering` null or NUL-terminated.
unsafe fn results_ordering(results: *mut u8, op: &CStr, ordering: *const c_char) -> *mut u8 {
    wrap_err(|| {
        let r = results_of(results);
        // `std::string(ordering)` is built first, then `std::string(op)`.
        // SAFETY: caller contract.
        let mut s_ord = unsafe { LocalString::with(|p| string_from_cstr(p, ordering)) };
        // SAFETY: `op` is NUL-terminated.
        let mut s_op = unsafe { LocalString::with(|p| string_from_cstr(p, op.as_ptr())) };
        // SAFETY: each operand is a live string; each result is moved into
        // an unconstructed temporary, as `operator+` returns by value.
        let mut str = unsafe {
            s_prepend(s_op.ptr(), b"TRUEPREDICATE ");
            let mut r1 = LocalString::with(|p| s_move_construct(p, s_op.ptr()));
            s_append(r1.ptr(), b"(");
            let mut r2 = LocalString::with(|p| s_move_construct(p, r1.ptr()));
            // `string&& + string&&`: the right operand takes the left one in
            // front when only its capacity fits the result.
            let size = s_len(r2.ptr()) + s_len(s_ord.ptr());
            let mut r3 = if size > s_cap(r2.ptr()) && size <= s_cap(s_ord.ptr()) {
                s_prepend(s_ord.ptr(), s_bytes(r2.ptr()));
                LocalString::with(|p| s_move_construct(p, s_ord.ptr()))
            } else {
                s_append(r2.ptr(), s_bytes(s_ord.ptr()));
                LocalString::with(|p| s_move_construct(p, r2.ptr()))
            };
            s_append(r3.ptr(), b")");
            let str = LocalString::with(|p| s_move_construct(p, r3.ptr()));
            r3.destroy();
            r2.destroy();
            r1.destroy();
            str
        };
        s_op.destroy();
        s_ord.destroy();
        // SAFETY: `r` is live; `get_table()->query(str)`.
        let table = unsafe { results_get_table(r) };
        // SAFETY: as above; it throws if stale.
        let t = unsafe { const_table_ref_arrow(&table) };
        let mut q = StackQuery::new();
        let no_args = CxxVec::<32>::new();
        // SAFETY: `t` is a live table, `str` a live string; `q` is unconstructed.
        unsafe { table_query_vec(q.p(), t, str.ptr(), &no_args) };
        q.built(d_query);
        let mut o = Bind(null_mut());
        // SAFETY: `q` is live.
        unsafe { query_get_ordering(&mut o.0, q.p()) };
        // SAFETY: `r` and the ordering are live; it is moved from.
        let p = new_results_from(|p| unsafe { _ = results_apply_ordering(p, r, o.0) });
        drop(o);
        q.destroy();
        str.destroy();
        Ptr(p)
    })
    .0
}

/// `realm_results_t* realm_results_sort(realm_results_t*, const char*)`
///
/// # Safety
/// `results` is a live `realm_results_t`; `sort_string` null or NUL-terminated.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_sort(results: *mut u8, sort_string: *const c_char) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { results_ordering(results, c"SORT", sort_string) }
}

/// `realm_results_t* realm_results_distinct(realm_results_t*, const char*)`
///
/// # Safety
/// `results` is a live `realm_results_t`; `distinct_string` null or NUL-terminated.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_distinct(results: *mut u8, distinct_string: *const c_char) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { results_ordering(results, c"DISTINCT", distinct_string) }
}

/// `realm_results_t* realm_results_limit(realm_results_t*, size_t)`
///
/// # Safety
/// `results` is a live `realm_results_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_limit(results: *mut u8, max_count: usize) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: the Results is live; `p` is unconstructed.
        Ptr(new_results_from(|p| unsafe { _ = results_limit(p, results_of(results), max_count) }))
    })
    .0
}

/// `bool realm_results_get(realm_results_t*, size_t, realm_value_t*)`
///
/// # Safety
/// `results` is a live `realm_results_t`; `out_value` null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_get(results: *mut u8, index: usize, out_value: *mut RealmValue) -> bool {
    wrap_err(|| {
        let mut mixed = M::NULL;
        // SAFETY: the Results is live.
        unsafe { results_get_any(&mut mixed, results_of(results), index) };
        if !out_value.is_null() {
            // SAFETY: caller contract.
            unsafe { out_value.write(to_capi(&mixed)) };
        }
        true
    })
}

/// `results->get_list(index)` / `get_dictionary(index)` into a local; a
/// valid one is copied into the by-value argument of a new wrapper.
///
/// # Safety
/// `results` is a live `realm_results_t`.
unsafe fn nested_collection(results: *mut u8, index: usize, dict: bool) -> *mut u8 {
    wrap_err(|| {
        let r = results_of(results);
        let mut local = StackColl::new(dict);
        // SAFETY: the Results is live; `local` is unconstructed.
        unsafe {
            if dict {
                results_get_dictionary(local.ptr(), r, index);
            } else {
                results_get_list(local.ptr(), r, index);
            }
        }
        local.live = true;
        // SAFETY: `local` is a live collection.
        if !unsafe { collection_is_valid(local.ptr()) } {
            return Ptr(null_mut());
        }
        let g = NewGuard::alloc(0x60);
        let mut arg = StackColl::new(dict);
        // SAFETY: `local` is live; `arg` is unconstructed. The inline
        // Dictionary copy is the Collection copy plus its vptr.
        unsafe {
            if dict {
                collection_c1_copy(arg.ptr(), local.ptr());
                arg.ptr().cast::<*const u8>().write((&raw const VT_DICTIONARY).add(16));
            } else {
                list_c1_copy(arg.ptr(), local.ptr());
            }
        }
        arg.live = true;
        let p = g.release();
        let vt = if dict { &raw const VT_REALM_DICTIONARY } else { &raw const VT_REALM_LIST };
        // SAFETY: `p` is an unconstructed 0x60-byte block and `arg` live.
        unsafe { construct_wrapper(p, &mut arg, vt) };
        arg.destroy();
        local.destroy();
        Ptr(p)
    })
    .0
}

/// `realm_list_t* realm_results_get_list(realm_results_t*, size_t)`
///
/// # Safety
/// `results` is a live `realm_results_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_get_list(results: *mut u8, index: usize) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { nested_collection(results, index, false) }
}

/// `realm_dictionary_t* realm_results_get_dictionary(realm_results_t*, size_t)`
///
/// # Safety
/// `results` is a live `realm_results_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_get_dictionary(results: *mut u8, index: usize) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { nested_collection(results, index, true) }
}

/// The shared shape of `realm_results_find` / `find_object`: the
/// out-parameters are reset before the call, then `index_of` fills them.
///
/// # Safety
/// Non-null out-parameters are writable; `index_of` reads live data.
unsafe fn find_with(out_index: *mut usize, out_found: *mut bool, index_of: impl FnOnce() -> usize) -> bool {
    if !out_index.is_null() {
        // SAFETY: caller contract.
        unsafe { *out_index = usize::MAX };
    }
    if !out_found.is_null() {
        // SAFETY: caller contract.
        unsafe { *out_found = false };
    }
    wrap_err(|| {
        let index = index_of();
        if !out_index.is_null() {
            // SAFETY: caller contract.
            unsafe { *out_index = index };
            if !out_found.is_null() && index != usize::MAX {
                // SAFETY: caller contract.
                unsafe { *out_found = true };
            }
        }
        true
    })
}

/// `bool realm_results_find(realm_results_t*, realm_value_t*, size_t*, bool*)`:
/// the value is converted even when `out_index` is null.
///
/// # Safety
/// `results` is a live `realm_results_t`, `value` readable; non-null
/// out-parameters are writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_find(
    results: *mut u8,
    value: *const RealmValue,
    out_index: *mut usize,
    out_found: *mut bool,
) -> bool {
    // SAFETY: caller contract.
    unsafe {
        find_with(out_index, out_found, || {
            let val = from_capi(value.read());
            if out_index.is_null() {
                usize::MAX
            } else {
                results_index_of_mixed(results_of(results), &val)
            }
        })
    }
}

/// `realm_object_t* realm_results_get_object(realm_results_t*, size_t)`:
/// `new realm_object_t{Object{shared_realm, std::move(obj)}}`.
///
/// # Safety
/// `results` is a live `realm_results_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_get_object(results: *mut u8, index: usize) -> *mut u8 {
    wrap_err(|| {
        let r = results_of(results);
        // SAFETY: `Results::m_realm` is a live shared pointer.
        let shared_realm = unsafe { sp_copy_of(r.add(RESULTS_REALM)) };
        let mut obj = core::mem::MaybeUninit::<Obj>::uninit();
        // SAFETY: the Results is live; `obj` receives the returned value.
        unsafe { results_get_obj(obj.as_mut_ptr(), r, index) };
        let g = NewGuard::alloc(0x78);
        let mut arg = Local::<{ 0x68 / 8 }>::new();
        // SAFETY: the realm and `obj` are live; `arg` is unconstructed.
        unsafe { object_c1_obj(arg.p(), shared_realm.0.as_ptr().cast(), obj.as_ptr().cast()) };
        arg.built(d_object);
        let p = g.release();
        // SAFETY: `p` is an unconstructed 0x78-byte block, `arg` live; the
        // vtable address is only stored.
        unsafe {
            p.add(8).cast::<u64>().write(WRAPC_COOKIE);
            object_c1_move(p.add(OBJECT_HANDLE_OBJECT), arg.p());
            p.cast::<*const u8>().write((&raw const VT_REALM_OBJECT).add(16));
        }
        arg.destroy();
        drop(shared_realm);
        Ptr(p)
    })
    .0
}

/// # Safety
/// `p` is a live `Object`.
unsafe fn d_object(p: *mut u8) {
    // SAFETY: caller contract.
    unsafe { object_d1(p) }
}

/// `realm_query_t* realm_results_get_query(realm_results_t*)`
///
/// # Safety
/// `results` is a live `realm_results_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_get_query(results: *mut u8) -> *mut u8 {
    wrap_err(|| {
        let r = results_of(results);
        let mut query = StackQuery::new();
        // SAFETY: the Results is live; `query` is unconstructed.
        unsafe { results_get_query(query.p(), r) };
        query.built(d_query);
        // SAFETY: `Results::m_realm` is a live shared pointer.
        let shared_realm = unsafe { sp_copy_of(r.add(RESULTS_REALM)) };
        let mut ordering = Bind(null_mut());
        // SAFETY: `query` is live.
        unsafe { query_get_ordering(&mut ordering.0, query.p()) };
        // SAFETY: all live.
        let h = unsafe { new_query_handle(&mut query, &mut ordering, shared_realm.0) };
        drop(ordering);
        drop(shared_realm);
        query.destroy();
        Ptr(h)
    })
    .0
}

/// `bool realm_results_find_object(realm_results_t*, realm_object_t*, size_t*, bool*)`
///
/// # Safety
/// `results` is a live `realm_results_t`, `value` a live `realm_object_t`;
/// non-null out-parameters are writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_find_object(
    results: *mut u8,
    value: *mut u8,
    out_index: *mut usize,
    out_found: *mut bool,
) -> bool {
    // SAFETY: caller contract.
    unsafe {
        find_with(out_index, out_found, || {
            if out_index.is_null() {
                usize::MAX
            } else {
                let obj = value.add(OBJECT_HANDLE_OBJECT + OBJECT_OBJ).cast::<Obj>();
                results_index_of_obj(results_of(results), obj)
            }
        })
    }
}

/// `bool realm_results_delete_all(realm_results_t*)`: `results->clear()`.
///
/// # Safety
/// `results` is a live `realm_results_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_delete_all(results: *mut u8) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        unsafe { results_clear(results_of(results)) };
        true
    })
}

/// `realm_results_t* realm_results_snapshot(const realm_results_t*)`
///
/// # Safety
/// `results` is a live `realm_results_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_snapshot(results: *const u8) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: the Results is live; `p` is unconstructed.
        Ptr(new_results_from(|p| unsafe { _ = results_snapshot(p, results_of(results)) }))
    })
    .0
}

/// `min` / `max` / `average`: an engaged result is converted, otherwise
/// `out_found` is false and only the value's type is set to null.
///
/// # Safety
/// `results` is a live `realm_results_t`; non-null out-parameters are
/// writable.
unsafe fn aggregate(
    results: *mut u8,
    col: i64,
    out_value: *mut RealmValue,
    out_found: *mut bool,
    f: unsafe extern "C-unwind" fn(*mut OptMixed, *mut u8, i64) -> *mut OptMixed,
) -> bool {
    wrap_err(|| {
        let mut x = OptMixed::NONE;
        // SAFETY: caller contract.
        unsafe { f(&mut x, results_of(results), col) };
        // SAFETY: caller contract.
        unsafe { write_aggregate(x.get(), out_value, out_found) };
        true
    })
}

/// Writes an aggregate's result through the non-null out-parameters.
///
/// # Safety
/// Non-null out-parameters are writable.
unsafe fn write_aggregate(x: Option<M>, out_value: *mut RealmValue, out_found: *mut bool) {
    if !out_found.is_null() {
        // SAFETY: caller contract.
        unsafe { *out_found = x.is_some() };
    }
    if !out_value.is_null() {
        match x {
            // SAFETY: as above.
            Some(m) => unsafe { out_value.write(to_capi(&m)) },
            // SAFETY: as above; only the type is written.
            None => unsafe { (&raw mut (*out_value).ty).write(RLM_TYPE_NULL) },
        }
    }
}

/// `bool realm_results_min(realm_results_t*, realm_property_key_t,
/// realm_value_t*, bool*)`
///
/// # Safety
/// `results` is a live `realm_results_t`; non-null out-parameters are writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_min(
    results: *mut u8,
    col: i64,
    out_value: *mut RealmValue,
    out_found: *mut bool,
) -> bool {
    // SAFETY: forwarded caller contract.
    unsafe { aggregate(results, col, out_value, out_found, results_min) }
}

/// `bool realm_results_max(...)`
///
/// # Safety
/// `results` is a live `realm_results_t`; non-null out-parameters are writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_max(
    results: *mut u8,
    col: i64,
    out_value: *mut RealmValue,
    out_found: *mut bool,
) -> bool {
    // SAFETY: forwarded caller contract.
    unsafe { aggregate(results, col, out_value, out_found, results_max) }
}

/// `bool realm_results_sum(...)`: `out_found` says whether the results are
/// non-empty; a disengaged sum only sets the value's type to null.
///
/// # Safety
/// `results` is a live `realm_results_t`; non-null out-parameters are writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_sum(
    results: *mut u8,
    col: i64,
    out_value: *mut RealmValue,
    out_found: *mut bool,
) -> bool {
    wrap_err(|| {
        let r = results_of(results);
        if !out_found.is_null() {
            // SAFETY: caller contract.
            unsafe { *out_found = results_size(r) != 0 };
        }
        let mut x = OptMixed::NONE;
        // SAFETY: caller contract.
        unsafe { results_sum(&mut x, r, col) };
        // SAFETY: caller contract.
        unsafe { write_aggregate(x.get(), out_value, null_mut()) };
        true
    })
}

/// `bool realm_results_average(...)`
///
/// # Safety
/// `results` is a live `realm_results_t`; non-null out-parameters are writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_average(
    results: *mut u8,
    col: i64,
    out_value: *mut RealmValue,
    out_found: *mut bool,
) -> bool {
    // SAFETY: forwarded caller contract.
    unsafe { aggregate(results, col, out_value, out_found, results_average) }
}

/// `realm_results_t* realm_results_from_thread_safe_reference(const realm_t*,
/// realm_thread_safe_reference_t*)`
///
/// # Safety
/// `realm` is a live `realm_t`; `tsr` null or a live thread-safe reference.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_from_thread_safe_reference(realm: *const u8, tsr: *mut u8) -> *mut u8 {
    wrap_err(|| {
        let rtsr = if tsr.is_null() {
            null_mut()
        } else {
            // SAFETY: `tsr` is a polymorphic realm_thread_safe_reference;
            // the typeinfo objects are only passed by address.
            unsafe { __dynamic_cast(tsr, &raw const TI_TSR, &raw const TI_RESULTS_TSR, 0) }
        };
        if rtsr.is_null() {
            // SAFETY: a plain throw.
            unsafe { throw_tsr_mismatch() };
        }
        let mut local = StackResults::new();
        // SAFETY: `rtsr` is a realm_results::thread_safe_reference and
        // `realm` a realm_t; `local` receives the returned value.
        unsafe { tsr_resolve_results(local.ptr(), rtsr.add(TSR_BASE), realm.add(REALM_SP)) };
        local.built();
        // SAFETY: `local` is live; `p` is unconstructed.
        let p = new_results_from(|p| unsafe { results_move_c1(p, local.ptr()) });
        local.destroy();
        Ptr(p)
    })
    .0
}

/// `realm_results_t* realm_results_resolve_in(realm_results_t*, const realm_t*)`
///
/// # Safety
/// `from_results` is a live `realm_results_t`, `target_realm` a live `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_resolve_in(from_results: *mut u8, target_realm: *const u8) -> *mut u8 {
    wrap_err(|| {
        let mut local = StackResults::new();
        // SAFETY: both handles are live; `local` receives the returned value.
        unsafe { results_freeze(local.ptr(), results_of(from_results), target_realm.add(REALM_SP).cast()) };
        local.built();
        // SAFETY: `local` is live; `p` is unconstructed.
        let p = new_results_from(|p| unsafe { results_move_c1(p, local.ptr()) });
        local.destroy();
        Ptr(p)
    })
    .0
}
