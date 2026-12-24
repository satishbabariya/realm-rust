//! Port of `realm/replication.cpp`: the `Replication` base class, which turns
//! every mutation of a write transaction into an instruction of the
//! transaction log (`_impl::TransactLogEncoder`), and logs the mutation at
//! debug/trace level when the DB has a logger that wants it.
//!
//! With in-realm history the transaction log is stored in the file (one
//! `BinaryColumn` entry per commit, `history.rs`), so the encoded bytes are
//! format: which instruction is emitted, with which operands, and when a
//! `SelectTable` / `SelectCollection` is (re)emitted is decided here by the
//! selection state (`m_selected_table`, `m_selected_obj`,
//! `m_selected_obj_is_newly_created`, `m_selected_collection`,
//! `m_most_recently_created_object`). Objects created in the current
//! transaction are not re-selected for `Set` / collection instructions (the
//! "newly created" shortcut), so `track_new_object` and
//! `check_for_newly_created_object` decide whether those instructions appear
//! at all.
//!
//! `m_most_recently_created_object` is a `std::vector<ObjKey>` grown with
//! `reserve(index * 2)` then `resize(index + 1)` (new slots are null keys,
//! `memset` 0xff); the allocation sizes follow libstdc++ exactly, because the
//! heap history before compaction can reach the file (JOURNAL: oracle heap
//! leak).
//!
//! The header-inline members the unit compiles (`select_table`,
//! `select_obj`, `select_collection`, `unselect_all`, the `CollectionId`
//! constructor/comparison, `Table::get_column_name`, `Table::get_object`,
//! `CollectionBase::get_owner_key` / `get_table`, the encoder's
//! `append_simple_instr`) are inlined here. Every log message is built the
//! way `Logger::log` -> `Logger::do_log<Params...>` builds it: the
//! arguments are evaluated first (in GCC's right-to-left order where one of
//! them allocates), then the object category's threshold is checked, then
//! `util::format` with one `Printable` per argument, then the virtual
//! `do_log(const LogCategory&, Level, const std::string&)`.
//!
//! `vtable for Replication` and its RTTI are defined here (this object was
//! their only definer), with the header-inline virtuals that only this object
//! emitted (`rename_class`, the history hooks, `prepare_changeset`,
//! `finalize_changeset`, the destructors). `rename_column` and
//! `typed_link_change` live in `history.rs`.
//!
//! Deviations (unobservable): GCC's speculative devirtualisations of
//! `CollectionBase` / `Lst<ObjKey>` members (`get_obj`, `get_stable_path`,
//! `translate_index`, `size`, ...) and of `prepare_changeset` are plain
//! virtual calls; the `Printable` callbacks are Rust functions doing what the
//! C++ lambdas do.

use crate::abi::layout as L;
use crate::array_string_short::StringData;
use crate::cxx::{operator_new, CxxObj, StdStringObj};
use crate::to_string::Ostream;
use crate::transact_log::{encode_i64, encode_uint, TransactLogEncoder, MAX_ENC_BYTES_PER_INT};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ffi::CStr;

// --- layout ---------------------------------------------------------------------

const R_STREAM: usize = L::Replication_m_stream;
const R_STREAM_DATA: usize = R_STREAM + L::TransactLogBufferStream_m_buffer + L::CharBuffer_m_data;
const R_STREAM_SIZE: usize = R_STREAM + L::TransactLogBufferStream_m_buffer + L::CharBuffer_m_size;
const R_ENCODER: usize = L::Replication_m_encoder;
const R_LOGGER: usize = L::Replication_m_logger;
const R_SEL_TABLE: usize = L::Replication_m_selected_table;
const R_SEL_OBJ: usize = L::Replication_m_selected_obj;
const R_NEWLY: usize = L::Replication_m_selected_obj_is_newly_created;
const R_SC_TABLE: usize = L::Replication_m_selected_collection + L::CollectionId_table_key;
const R_SC_OBJ: usize = L::Replication_m_selected_collection + L::CollectionId_object_key;
const R_SC_PATH: usize = L::Replication_m_selected_collection + L::CollectionId_path;
const R_RECENT: usize = L::Replication_m_most_recently_created_object;
const _: () = assert!(R_STREAM_DATA == 0x10 && R_STREAM_SIZE == 0x18 && R_ENCODER == 0x20 && R_LOGGER == 0x38);
const _: () = assert!(R_SEL_TABLE == 0x40 && R_SEL_OBJ == 0x48 && R_NEWLY == 0x50 && R_SC_TABLE == 0x58);
const _: () = assert!(R_SC_OBJ == 0x60 && R_SC_PATH == 0x68 && R_RECENT == 0x80 && L::Replication_SIZE == 0x98);
const _: () = assert!(L::LstObjKey_COLLECTION_BASE == 0);

const VEC_BEGIN: usize = L::StdVector_start;
const VEC_END: usize = L::StdVector_finish;
const VEC_CAP: usize = L::StdVector_end_of_storage;

/// `std::vector<ObjKey>::max_size()`
const OBJKEY_VEC_MAX: usize = usize::MAX / 2 / L::ObjKey_SIZE;

const NULL_OBJ_KEY: i64 = L::ObjKey_null_value;
const NULL_COL_KEY: i64 = i64::MAX;
const TRACE: i32 = L::Logger_Level_trace;
const DEBUG: i32 = L::Logger_Level_debug;
const NPOS: usize = usize::MAX;

// --- externs --------------------------------------------------------------------

/// `{ Table*, instance_version }`, returned in RAX:RDX.
#[repr(C)]
#[derive(Clone, Copy)]
struct TableRef {
    table: *mut u8,
    version: u64,
}
const _: () = assert!(core::mem::size_of::<TableRef>() == L::TableRef_SIZE);
const _: () = assert!(L::ConstTableRef_m_table == 0 && L::ConstTableRef_m_instance_version == 8);

/// `realm::MemRef` (16 bytes, by value in two registers).
#[repr(C)]
struct MemRef {
    addr: *mut u8,
    r#ref: usize,
}

/// `realm::Mixed` passed by value (24 bytes: in memory, as for the C++ type).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Mixed {
    m_type: u32,
    _pad: u32,
    w: [u64; 2],
}
const _: () = assert!(core::mem::size_of::<Mixed>() == L::Mixed_SIZE);
const _: () = assert!(L::Mixed_m_type == 0 && L::Mixed_int_val == 8 && L::Mixed_link_val == 8);

/// `util::Printable` (24 bytes): type, then the value.
#[repr(C)]
struct Printable {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
}
const _: () = assert!(core::mem::size_of::<Printable>() == L::Printable_SIZE);
const _: () = assert!(L::Printable_m_uint == 8 && L::Printable_m_string_len == 8 && L::StringView_len_then_ptr);
const _: () = assert!(L::Printable_m_callback_data == 8 && L::Printable_m_callback_fn == 16);

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
    fn memset(p: *mut u8, c: i32, n: usize) -> *mut u8;
    fn strlen(s: *const u8) -> usize;

    #[link_name = "_ZN5realm4util11LogCategory6objectE"]
    static LOG_CATEGORY_OBJECT: u8;

    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm5_impl23TransactLogBufferStreamE"]
    static VTABLE_TRANSACT_LOG_BUFFER_STREAM: [*const u8; 0];

    // Slots defined in history.rs.
    #[link_name = "_ZN5realm11Replication13rename_columnEPKNS_5TableENS_6ColKeyENS_10StringDataE"]
    fn r_rename_column();
    #[link_name = "_ZN5realm11Replication17typed_link_changeEPKNS_5TableENS_6ColKeyENS_8TableKeyE"]
    fn r_typed_link_change();
}

// Declared with this unit's own repr(C) mirrors (array_backlink.rs binds some
// of the same symbols with its own, ABI-identical, types).
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm5Table14get_class_nameEv"]
    fn table_get_class_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table18get_index_in_groupEv"]
    fn table_get_index_in_group(t: *const u8) -> usize;
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    fn table_get_primary_key_column(t: *const u8) -> i64;
    #[link_name = "_ZNK5realm5Table15get_primary_keyENS_6ObjKeyE"]
    fn table_get_primary_key(ret: *mut Mixed, t: *const u8, key: i64) -> *mut Mixed;
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    fn table_get_opposite_table(t: *const u8, col_key: i64) -> TableRef;
    #[link_name = "_ZNK5realm11ClusterNode3getENS_6ObjKeyERNS0_5StateE"]
    fn cluster_node_get(node: *const u8, key: i64, state: *mut u8);
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    fn cluster_tree_get_table_ref(tree: *const u8) -> TableRef;
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_ctor(this: *mut u8, table: TableRef, mem: MemRef, key: i64, row: usize);
    #[link_name = "_ZNK5realm3Obj6get_idB5cxx11Ev"]
    fn obj_get_id(ret: *mut u8, this: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm5Mixed9to_stringB5cxx11Em"]
    fn mixed_to_string(ret: *mut u8, this: *const Mixed, max_size: usize) -> *mut u8;
    #[link_name = "_ZN5realm5_impl18TransactLogEncoder12select_tableENS_8TableKeyE"]
    fn encoder_select_table(this: *mut TransactLogEncoder, key: u32) -> bool;
    #[link_name = "_ZN5realm5_impl18TransactLogEncoder17select_collectionENS_6ColKeyENS_6ObjKeyERKNS_10StablePathE"]
    fn encoder_select_collection(this: *mut TransactLogEncoder, col_key: i64, key: i64, path: *const u8) -> bool;

    #[link_name = "_ZN5realmlsERSoNS_5Table4TypeE"]
    fn ostream_table_type(os: *mut Ostream, t: i32) -> *mut Ostream;
    #[link_name = "_ZN5realmlsERSoRKNS_5MixedE"]
    fn ostream_mixed(os: *mut Ostream, m: *const Mixed) -> *mut Ostream;
    #[link_name = "_ZN5realmlsERSoRKSt6vectorINS_11PathElementESaIS2_EE"]
    fn ostream_path(os: *mut Ostream, path: *const u8) -> *mut Ostream;
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(out: *mut Ostream, s: *const u8, n: isize) -> *mut Ostream;
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    fn ostream_insert_long(out: *mut Ostream, v: i64) -> *mut Ostream;

    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE9_M_assignERKS4_"]
    fn std_string_assign(this: *mut u8, other: *const u8);
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(what: *const u8) -> !;
}

unsafe fn const_table_ref_arrow(r: *const TableRef) -> *const u8 {
    crate::table_ref::const_table_ref_arrow(r.cast())
}
unsafe fn table_ref_arrow(r: *const TableRef) -> *mut u8 {
    crate::table_ref::table_ref_arrow(r.cast())
}
unsafe fn util_format(ret: *mut u8, fmt: *const u8, values: *const Printable, len: usize) {
    crate::to_string::format(ret, fmt, values.cast(), len);
}
unsafe fn printable_from_string_data(this: *mut Printable, data: *const u8, size: usize) {
    crate::to_string::printable_ctor_c1(this.cast(), data, size)
}

// --- small helpers --------------------------------------------------------------

#[inline]
unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

#[inline]
unsafe fn vslot(obj: *const u8, off: usize) -> *const u8 {
    let vt = *(obj as *const *const u8);
    *(vt.add(off) as *const *const u8)
}

#[inline]
unsafe fn encoder(this: *mut u8) -> &'static mut TransactLogEncoder {
    &mut *(this.add(R_ENCODER) as *mut TransactLogEncoder)
}

/// An operand of `TransactLogEncoder::append_simple_instr`: keys and
/// `int64_t` are encoded as `int64_t`, `size_t` as unsigned (both reserve
/// `max_enc_bytes_per_int`).
#[derive(Clone, Copy)]
enum Arg {
    I(i64),
    U(u64),
}

/// `append_simple_instr(instr, args...)`: reserve `1 + 10 * n` bytes (the
/// instruction counts 1), then encode everything and advance.
unsafe fn append_simple_instr(this: *mut u8, instr: i64, args: &[Arg]) {
    let enc = encoder(this);
    let mut ptr = enc.reserve(1 + MAX_ENC_BYTES_PER_INT * args.len());
    ptr = encode_i64(ptr, instr);
    for a in args {
        ptr = match *a {
            Arg::I(v) => encode_i64(ptr, v),
            Arg::U(v) => encode_uint(ptr, v, MAX_ENC_BYTES_PER_INT),
        };
    }
    enc.m_transact_log_free_begin = ptr;
}

/// `TableKey(table->m_key)` (inline `Table::get_key`).
#[inline]
unsafe fn table_key(t: *const u8) -> u32 {
    *fld::<u32>(t, L::Table_m_key)
}

/// `Table::is_embedded()`
#[inline]
unsafe fn table_is_embedded(t: *const u8) -> bool {
    *fld::<u8>(t, L::Table_m_table_type) == L::Table_Type_Embedded
}

/// `Table::get_column_name(ColKey)` (inline):
/// `m_spec.m_names.get(m_leaf_ndx2spec_ndx[col_key.get_index().val])`.
pub(crate) unsafe fn table_get_column_name(t: *const u8, col_key: i64) -> StringData {
    let leaf_ndx = (col_key as u64 & 0xFFFF) as usize;
    let map = *fld::<*const usize>(t, L::Table_m_leaf_ndx2spec_ndx + VEC_BEGIN);
    let spec_ndx = *map.add(leaf_ndx);
    crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), spec_ndx)
}

/// `Group::table_name_to_class_name(name)`: strip a leading `"class_"`.
fn table_name_to_class_name(name: StringData) -> StringData {
    const PREFIX: &[u8] = b"class_";
    if !name.data.is_null() && name.size >= PREFIX.len() {
        let head = unsafe { core::slice::from_raw_parts(name.data, PREFIX.len()) };
        if head == PREFIX {
            return StringData { data: unsafe { name.data.add(PREFIX.len()) }, size: name.size - PREFIX.len() };
        }
    }
    name
}

/// `ColKey::get_type()` is `col_type_Link`.
#[inline]
fn col_is_link(col_key: i64) -> bool {
    ((col_key as u64 >> 16) & 0x3F) as u32 == L::ColType_Link
}

#[inline]
fn col_attrs(col_key: i64) -> u32 {
    ((col_key as u64 >> 22) & 0xFF) as u32
}

#[inline]
fn mixed_is_link(m: &Mixed) -> bool {
    m.m_type == L::Mixed_TYPE_LINK
}

/// `Mixed(int64_t)`
fn mixed_int(v: i64) -> Mixed {
    Mixed { m_type: L::Mixed_TYPE_INT as u32, _pad: 0, w: [v as u64, 0] }
}

// --- CollectionBase (virtual calls and the inline members built on them) ---------

unsafe fn coll_get_obj(c: *const u8) -> *const u8 {
    let f: unsafe extern "C-unwind" fn(*const u8) -> *const u8 =
        core::mem::transmute(vslot(c, L::CollectionBase_get_obj_VSLOT));
    f(c)
}
/// `CollectionBase::get_owner_key()` (final, inline): `get_obj().get_key()`.
unsafe fn coll_owner_key(c: *const u8) -> i64 {
    *fld::<i64>(coll_get_obj(c), L::Obj_m_key)
}
/// `ConstTableRef CollectionBase::get_table()` (inline): `get_obj().get_table()`.
unsafe fn coll_table(c: *const u8) -> TableRef {
    *fld::<TableRef>(coll_get_obj(c), L::Obj_m_table)
}
unsafe fn coll_col_key(c: *const u8) -> i64 {
    let f: unsafe extern "C-unwind" fn(*const u8) -> i64 =
        core::mem::transmute(vslot(c, L::CollectionBase_get_col_key_VSLOT));
    f(c)
}
unsafe fn coll_translate_index(c: *const u8, ndx: usize) -> usize {
    let f: unsafe extern "C-unwind" fn(*const u8, usize) -> usize =
        core::mem::transmute(vslot(c, L::CollectionBase_translate_index_VSLOT));
    f(c, ndx)
}
unsafe fn coll_size(c: *const u8) -> usize {
    let f: unsafe extern "C-unwind" fn(*const u8) -> usize =
        core::mem::transmute(vslot(c, L::CollectionBase_size_VSLOT));
    f(c)
}

/// A `std::vector` (StablePath or Path) returned by value into a guard.
type VecObj = CxxObj<3>;

/// `StablePath CollectionBase::get_stable_path()` (sret) into `out`.
unsafe fn coll_stable_path(out: &mut VecObj, c: *const u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
        core::mem::transmute(vslot(c, L::CollectionBase_get_stable_path_VSLOT));
    f(out.ptr(), c);
    out.constructed(trivial_vec_dispose);
}

/// `Path CollectionBase::get_short_path()` (sret) into `out`.
unsafe fn coll_short_path(out: &mut VecObj, c: *const u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
        core::mem::transmute(vslot(c, L::CollectionBase_get_short_path_VSLOT));
    f(out.ptr(), c);
    out.constructed(path_dispose);
}

/// `~vector()` of trivially destructible elements (StablePath).
unsafe fn trivial_vec_dispose(v: *mut u8) {
    let p = *fld::<*mut u8>(v, VEC_BEGIN);
    if !p.is_null() {
        operator_delete(p, *fld::<*mut u8>(v, VEC_CAP) as usize - p as usize);
    }
}

/// `std::vector<PathElement>::~vector()`: a `key` element owns a string.
unsafe fn path_dispose(v: *mut u8) {
    let begin = *fld::<*mut u8>(v, VEC_BEGIN);
    let end = *fld::<*mut u8>(v, VEC_END);
    let mut e = begin;
    while e != end {
        if *fld::<i32>(e, L::PathElement_m_type) == L::PathElement_Type_key {
            std_string_dispose(e);
        }
        e = e.add(L::PathElement_SIZE);
    }
    if !begin.is_null() {
        operator_delete(begin, *fld::<*mut u8>(v, VEC_CAP) as usize - begin as usize);
    }
}

/// `std::string(StringData)` on the uninitialized 32 bytes at `s`.
unsafe fn std_string_from_string_data(s: *mut u8, sd: StringData) {
    if sd.data.is_null() && sd.size != 0 {
        throw_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast());
    }
    let bytes = if sd.size == 0 { &[][..] } else { core::slice::from_raw_parts(sd.data, sd.size) };
    std_string_from_bytes(s, bytes);
}

/// `path[0] = PathElement(prop_name)`: the temporary element's string, the
/// copy assignment (a column element gets a copy-constructed string, a key
/// element `_M_assign`s), then the temporary's destructor.
unsafe fn path_set_first_to_name(path: *mut u8, name: StringData) {
    let mut tmp = StdStringObj::new();
    std_string_from_string_data(tmp.ptr(), name);
    tmp.constructed(std_string_dispose);
    let e = *fld::<*mut u8>(path, VEC_BEGIN);
    if *fld::<i32>(e, L::PathElement_m_type) == L::PathElement_Type_key {
        std_string_assign(e, tmp.ptr());
    } else {
        let src = tmp.ptr();
        let n = *fld::<usize>(src, L::StdString_len);
        let p = *fld::<*const u8>(src, L::StdString_ptr);
        std_string_from_bytes(e, core::slice::from_raw_parts(p, n));
    }
    *fld::<i32>(e, L::PathElement_m_type) = L::PathElement_Type_key;
    tmp.destroy();
}

// --- logging --------------------------------------------------------------------

/// `Replication::would_log(level)`: the logger, if its threshold for its own
/// category lets `level` through.
unsafe fn would_log(this: *const u8, level: i32) -> *mut u8 {
    let logger = *fld::<*mut u8>(this, R_LOGGER);
    if logger.is_null() {
        return logger;
    }
    let cat = *fld::<*const u8>(logger, L::Logger_m_category);
    let index = *fld::<usize>(cat, L::LogCategory_m_index);
    if level >= threshold(logger, index) {
        logger
    } else {
        core::ptr::null_mut()
    }
}

/// `m_level_thresholds[index]` (a relaxed atomic load).
unsafe fn threshold(logger: *const u8, index: usize) -> i32 {
    let levels = *fld::<*const i32>(logger, L::Logger_m_level_thresholds);
    (*(levels.add(index) as *const core::sync::atomic::AtomicI32)).load(core::sync::atomic::Ordering::Relaxed)
}

/// `logger->log(LogCategory::object, level, fmt, args...)` once the arguments
/// are evaluated: `would_log(object, level)`, then `do_log<Params...>`
/// (format, the virtual `do_log`, the message's destructor).
unsafe fn log(logger: *mut u8, level: i32, fmt: &CStr, args: &[Printable]) {
    let cat = &raw const LOG_CATEGORY_OBJECT;
    let index = *fld::<usize>(cat, L::LogCategory_m_index);
    if level < threshold(logger, index) {
        return;
    }
    let mut msg = StdStringObj::new();
    util_format(msg.ptr(), fmt.as_ptr().cast(), args.as_ptr(), args.len());
    msg.constructed(std_string_dispose);
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32, *const u8) =
        core::mem::transmute(vslot(logger, L::Logger_do_log_VSLOT));
    f(logger, cat, level, msg.ptr());
    msg.destroy();
}

fn p_cstr(s: *const u8) -> Printable {
    Printable { kind: L::Printable_Type_String, _pad: 0, a: unsafe { strlen(s) } as u64, b: s as u64 }
}
fn p_std_string(s: *const u8) -> Printable {
    unsafe {
        Printable {
            kind: L::Printable_Type_String,
            _pad: 0,
            a: *fld::<usize>(s, L::StdString_len) as u64,
            b: *fld::<*const u8>(s, L::StdString_ptr) as u64,
        }
    }
}
fn p_sd(s: StringData) -> Printable {
    let mut p = Printable { kind: 0, _pad: 0, a: 0, b: 0 };
    unsafe { printable_from_string_data(&mut p, s.data, s.size) };
    p
}
fn p_int(v: i64) -> Printable {
    Printable { kind: L::Printable_Type_Int, _pad: 0, a: v as u64, b: 0 }
}
fn p_uint(v: u64) -> Printable {
    Printable { kind: L::Printable_Type_Uint, _pad: 0, a: v, b: 0 }
}
fn p_callback(data: *const u8, f: unsafe extern "C-unwind" fn(*mut Ostream, *const u8)) -> Printable {
    Printable { kind: L::Printable_Type_Callback, _pad: 0, a: data as u64, b: f as usize as u64 }
}
fn p_mixed(m: *const Mixed) -> Printable {
    p_callback(m.cast(), print_mixed_cb)
}
fn p_obj_key(k: *const i64) -> Printable {
    p_callback(k.cast(), print_obj_key_cb)
}
fn p_path(path: *const u8) -> Printable {
    p_callback(path, print_path_cb)
}
fn p_table_type(t: *const u8) -> Printable {
    p_callback(t, print_table_type_cb)
}

/// `DataType::operator util::Printable()`: the type's name.
fn p_data_type(t: i32) -> Printable {
    let s: &CStr = match t {
        0 => c"type_Int",
        1 => c"type_Bool",
        2 => c"type_String",
        4 => c"type_Binary",
        6 => c"type_Mixed",
        8 => c"type_Timestamp",
        9 => c"type_Float",
        10 => c"type_Double",
        11 => c"type_Decimal",
        12 => c"type_Link",
        15 => c"type_ObjectId",
        16 => c"type_TypedLink",
        17 => c"type_UUID",
        5 => c"type_OldTable",
        7 => c"type_OldDateTime",
        18 => c"type_TypeOfValue",
        19 => c"type_List",
        20 => c"type_Set",
        21 => c"type_Dictionary",
        22 => c"type_Geospatial",
        _ => c"type_UNKNOWN",
    };
    p_cstr(s.as_ptr().cast())
}

unsafe extern "C-unwind" fn print_mixed_cb(os: *mut Ostream, p: *const u8) {
    ostream_mixed(os, p.cast());
}
/// `ostr << "ObjKey(" << key.value << ")"`
pub(crate) unsafe extern "C-unwind" fn print_obj_key_cb(os: *mut Ostream, p: *const u8) {
    ostream_insert(os, c"ObjKey(".as_ptr().cast(), 7);
    ostream_insert_long(os, *(p as *const i64));
    ostream_insert(os, c")".as_ptr().cast(), 1);
}
unsafe extern "C-unwind" fn print_path_cb(os: *mut Ostream, p: *const u8) {
    ostream_path(os, p);
}
unsafe extern "C-unwind" fn print_table_type_cb(os: *mut Ostream, p: *const u8) {
    ostream_table_type(os, *p as i32);
}

// --- selection state ------------------------------------------------------------

/// `m_selected_collection = CollectionId()`: null keys, the old path freed.
unsafe fn reset_selected_collection(this: *mut u8) {
    let old = *fld::<*mut u8>(this, R_SC_PATH + VEC_BEGIN);
    let old_cap = *fld::<*mut u8>(this, R_SC_PATH + VEC_CAP);
    *fld::<u32>(this, R_SC_TABLE) = L::TableKey_null_value;
    *fld::<i64>(this, R_SC_OBJ) = NULL_OBJ_KEY;
    *fld::<[usize; 3]>(this, R_SC_PATH) = [0; 3];
    if !old.is_null() {
        operator_delete(old, old_cap as usize - old as usize);
    }
}

/// `void Replication::unselect_all() noexcept` (inline)
pub(crate) unsafe fn unselect_all(this: *mut u8) {
    *fld::<*const u8>(this, R_SEL_TABLE) = core::ptr::null();
    reset_selected_collection(this);
    *fld::<u8>(this, R_NEWLY) = 0;
}

/// `void Replication::select_table(const Table*)` (inline)
unsafe fn select_table(this: *mut u8, t: *const u8) {
    if t != *fld::<*const u8>(this, R_SEL_TABLE) {
        do_select_table(this, t);
    }
}

/// `bool Replication::select_obj(ObjKey, const Table*)` (inline)
unsafe fn select_obj(this: *mut u8, key: i64, t: *const u8) -> bool {
    if key != *fld::<i64>(this, R_SEL_OBJ) || t != *fld::<*const u8>(this, R_SEL_TABLE) {
        return !do_select_obj(this, key, t);
    }
    *fld::<u8>(this, R_NEWLY) == 0
}

/// The `CollectionId(coll)` members, in declaration order: the table key
/// (through `ConstTableRef::operator->`), the owner key, the stable path.
unsafe fn collection_id(c: *const u8, path: &mut VecObj) -> (u32, i64) {
    let tr = coll_table(c);
    let tk = table_key(const_table_ref_arrow(&tr));
    let ok = coll_owner_key(c);
    coll_stable_path(path, c);
    (tk, ok)
}

/// `StableIndex::operator==`: the column index for a column element, else
/// the salt (the left operand decides).
unsafe fn stable_index_eq(a: *const u8, b: *const u8) -> bool {
    if *fld::<u8>(a, L::StableIndex_m_is_column) != 0 {
        *fld::<i16>(a, L::StableIndex_m_col_index) == *fld::<i16>(b, L::StableIndex_m_col_index)
    } else {
        *fld::<i32>(a, L::StableIndex_m_salt) == *fld::<i32>(b, L::StableIndex_m_salt)
    }
}

/// `CollectionId::operator!=`, `self` being the temporary.
unsafe fn collection_id_ne(this: *const u8, tk: u32, ok: i64, path: *const u8) -> bool {
    if ok != *fld::<i64>(this, R_SC_OBJ) || tk != *fld::<u32>(this, R_SC_TABLE) {
        return true;
    }
    let (b1, e1) = (*fld::<*const u8>(path, VEC_BEGIN), *fld::<*const u8>(path, VEC_END));
    let (b2, e2) = (*fld::<*const u8>(this, R_SC_PATH + VEC_BEGIN), *fld::<*const u8>(this, R_SC_PATH + VEC_END));
    if e1 as usize - b1 as usize != e2 as usize - b2 as usize {
        return true;
    }
    let n = (e1 as usize - b1 as usize) / L::StableIndex_SIZE;
    for i in 0..n {
        if !stable_index_eq(b1.add(i * L::StableIndex_SIZE), b2.add(i * L::StableIndex_SIZE)) {
            return true;
        }
    }
    false
}

/// `bool Replication::select_collection(const CollectionBase&)` (inline):
/// true unless the owner was created in this transaction.
unsafe fn select_collection(this: *mut u8, c: *const u8) -> bool {
    let tr = coll_table(c);
    let newly = check_for_newly_created_object(this, coll_owner_key(c), tr.table);
    let mut path = VecObj::new();
    let (tk, ok) = collection_id(c, &mut path);
    let ne = collection_id_ne(this, tk, ok, path.ptr());
    path.destroy();
    if ne {
        do_select_collection(this, c);
    }
    !newly
}

// --- exported members -------------------------------------------------------------

/// `static const char* Replication::history_type_name(int)`
#[export_name = "_ZN5realm11Replication17history_type_nameEi"]
pub extern "C" fn history_type_name(t: i32) -> *const u8 {
    let s: &CStr = match t {
        L::Replication_hist_None => c"None",
        L::Replication_hist_OutOfRealm => c"Local out of Realm",
        L::Replication_hist_InRealm => c"Local in-Realm",
        L::Replication_hist_SyncClient => c"SyncClient",
        L::Replication_hist_SyncServer => c"SyncServer",
        _ => c"Unknown",
    };
    s.as_ptr().cast()
}

/// `void Replication::initialize(DB&)`: nothing.
#[export_name = "_ZN5realm11Replication10initializeERNS_2DBE"]
pub extern "C" fn initialize(_this: *mut u8, _db: *mut u8) {}

/// `void Replication::do_initiate_transact(Group&, version_type, bool)`
#[export_name = "_ZN5realm11Replication20do_initiate_transactERNS_5GroupEmb"]
pub unsafe extern "C" fn do_initiate_transact(this: *mut u8, _group: *mut u8, _version: u64, _updated: i32) {
    let data = *fld::<*mut u8>(this, R_STREAM_DATA);
    let size = *fld::<usize>(this, R_STREAM_SIZE);
    let enc = encoder(this);
    enc.m_transact_log_free_begin = data;
    enc.m_transact_log_free_end = data.wrapping_add(size);
    // m_most_recently_created_object.clear()
    *fld::<*mut u8>(this, R_RECENT + VEC_END) = *fld::<*mut u8>(this, R_RECENT + VEC_BEGIN);
}

/// `BinaryData get_uncommitted_changes() const noexcept` (inline): the
/// stream's data up to the encoder's write position.
pub(crate) unsafe fn uncommitted_changes(this: *mut u8) -> (*const u8, usize) {
    let data = *fld::<*const u8>(this, R_STREAM_DATA);
    let size = encoder(this).m_transact_log_free_begin as usize - data as usize;
    (data, size)
}

/// `version_type Replication::prepare_commit(version_type)`: the virtual
/// `prepare_changeset(data, size, orig_version)`.
#[export_name = "_ZN5realm11Replication14prepare_commitEm"]
pub unsafe extern "C-unwind" fn prepare_commit(this: *mut u8, orig_version: u64) -> u64 {
    let data = *fld::<*const u8>(this, R_STREAM_DATA);
    let size = encoder(this).m_transact_log_free_begin as usize - data as usize;
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, u64) -> u64 =
        core::mem::transmute(vslot(this, V_PREPARE_CHANGESET));
    f(this, data, size, orig_version)
}

/// `void Replication::add_class(TableKey, StringData, Table::Type)`
#[export_name = "_ZN5realm11Replication9add_classENS_8TableKeyENS_10StringDataENS_5Table4TypeE"]
pub unsafe extern "C-unwind" fn add_class(this: *mut u8, tk: u32, name_data: *const u8, name_size: usize, ty: i32) {
    let name = StringData { data: name_data, size: name_size };
    let ty = ty as u8;
    let logger = would_log(this, DEBUG);
    if !logger.is_null() {
        if ty == L::Table_Type_Embedded {
            log(logger, DEBUG, c"Add %1 class '%2'", &[p_table_type(&ty), p_sd(name)]);
        } else {
            log(logger, DEBUG, c"Add class '%1'", &[p_sd(name)]);
        }
    }
    unselect_all(this);
    append_simple_instr(this, L::Instruction_InsertGroupLevelTable, &[Arg::I(tk as i64)]);
}

/// `void Replication::add_class_with_primary_key(TableKey, StringData, DataType,
/// StringData, bool, Table::Type)`
#[export_name = "_ZN5realm11Replication26add_class_with_primary_keyENS_8TableKeyENS_10StringDataENS_8DataTypeES2_bNS_5Table4TypeE"]
pub unsafe extern "C-unwind" fn add_class_with_primary_key(
    this: *mut u8,
    tk: u32,
    name_data: *const u8,
    name_size: usize,
    pk_type: i32,
    // 16 bytes with one integer register left: passed in memory, as the C++
    // `StringData` is; `nullable` then still takes R9.
    pk_name: StringData,
    _nullable: i32,
    table_type: i32,
) {
    let table_type = table_type as u8;
    let logger = would_log(this, DEBUG);
    if !logger.is_null() {
        let class_name = table_name_to_class_name(StringData { data: name_data, size: name_size });
        log(
            logger,
            DEBUG,
            c"Add %1 class '%2' with primary key property '%3' of %4",
            &[p_table_type(&table_type), p_sd(class_name), p_sd(pk_name), p_data_type(pk_type)],
        );
    }
    unselect_all(this);
    append_simple_instr(this, L::Instruction_InsertGroupLevelTable, &[Arg::I(tk as i64)]);
}

/// `void Replication::erase_class(TableKey, StringData, size_t)`
#[export_name = "_ZN5realm11Replication11erase_classENS_8TableKeyENS_10StringDataEm"]
pub unsafe extern "C-unwind" fn erase_class(this: *mut u8, tk: u32, name_data: *const u8, name_size: usize, _n: usize) {
    let logger = would_log(this, DEBUG);
    if !logger.is_null() {
        let class_name = table_name_to_class_name(StringData { data: name_data, size: name_size });
        log(logger, DEBUG, c"Remove class '%1'", &[p_sd(class_name)]);
    }
    unselect_all(this);
    append_simple_instr(this, L::Instruction_EraseGroupLevelTable, &[Arg::I(tk as i64)]);
}

/// `void Replication::rename_class(TableKey, StringData)` (header-inline)
#[export_name = "_ZN5realm11Replication12rename_classENS_8TableKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn rename_class(this: *mut u8, tk: u32, _data: *const u8, _size: usize) {
    unselect_all(this);
    append_simple_instr(this, L::Instruction_RenameGroupLevelTable, &[Arg::I(tk as i64)]);
}

/// `void Replication::insert_column(const Table*, ColKey, DataType, StringData, Table*)`
#[export_name = "_ZN5realm11Replication13insert_columnEPKNS_5TableENS_6ColKeyENS_8DataTypeENS_10StringDataEPS1_"]
pub unsafe extern "C-unwind" fn insert_column(
    this: *mut u8,
    t: *const u8,
    col_key: i64,
    ty: i32,
    name_data: *const u8,
    name_size: usize,
    target: *const u8,
) {
    let logger = would_log(this, DEBUG);
    if !logger.is_null() {
        let attrs = col_attrs(col_key);
        let collection_type: &CStr = if attrs & L::ColAttr_Collection != 0 {
            if attrs & L::ColAttr_List != 0 {
                c"list "
            } else if attrs & L::ColAttr_Dictionary != 0 {
                c"dictionary "
            } else {
                c"set "
            }
        } else {
            c""
        };
        let col_name = StringData { data: name_data, size: name_size };
        if !target.is_null() {
            let target_name = table_get_class_name(target);
            let class_name = table_get_class_name(t);
            log(
                logger,
                DEBUG,
                c"On class '%1': Add property '%2' %3linking '%4'",
                &[p_sd(class_name), p_sd(col_name), p_cstr(collection_type.as_ptr().cast()), p_sd(target_name)],
            );
        } else {
            let class_name = table_get_class_name(t);
            log(
                logger,
                DEBUG,
                c"On class '%1': Add property '%2' %3of %4",
                &[p_sd(class_name), p_sd(col_name), p_cstr(collection_type.as_ptr().cast()), p_data_type(ty)],
            );
        }
    }
    select_table(this, t);
    append_simple_instr(this, L::Instruction_InsertColumn, &[Arg::I(col_key)]);
}

/// `void Replication::erase_column(const Table*, ColKey)`
#[export_name = "_ZN5realm11Replication12erase_columnEPKNS_5TableENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn erase_column(this: *mut u8, t: *const u8, col_key: i64) {
    let logger = would_log(this, DEBUG);
    if !logger.is_null() {
        let col_name = table_get_column_name(t, col_key);
        let class_name = table_get_class_name(t);
        log(logger, DEBUG, c"On class '%1': Remove property '%2'", &[p_sd(class_name), p_sd(col_name)]);
    }
    select_table(this, t);
    append_simple_instr(this, L::Instruction_EraseColumn, &[Arg::I(col_key)]);
}

/// `void Replication::track_new_object(const Table*, ObjKey)`
#[export_name = "_ZN5realm11Replication16track_new_objectEPKNS_5TableENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn track_new_object(this: *mut u8, t: *const u8, key: i64) {
    if t == *fld::<*const u8>(this, R_SEL_TABLE) {
        *fld::<i64>(this, R_SEL_OBJ) = key;
        *fld::<u8>(this, R_NEWLY) = 1;
    }
    let table_index = table_get_index_in_group(t);
    let v = this.add(R_RECENT);
    let size = (*fld::<usize>(v, VEC_END) - *fld::<usize>(v, VEC_BEGIN)) / 8;
    if table_index >= size {
        let capacity = (*fld::<usize>(v, VEC_CAP) - *fld::<usize>(v, VEC_BEGIN)) / 8;
        if table_index >= capacity {
            objkey_vec_reserve(v, table_index.wrapping_mul(2));
        }
        objkey_vec_resize(v, table_index + 1);
    }
    *(*fld::<*mut i64>(v, VEC_BEGIN)).add(table_index) = key;
}

/// `std::vector<ObjKey>::reserve(n)`
unsafe fn objkey_vec_reserve(v: *mut u8, n: usize) {
    if n > OBJKEY_VEC_MAX {
        throw_length_error(c"vector::reserve".as_ptr().cast());
    }
    let begin = *fld::<*mut u8>(v, VEC_BEGIN);
    let end = *fld::<*mut u8>(v, VEC_END);
    let cap_end = *fld::<*mut u8>(v, VEC_CAP);
    if (cap_end as usize - begin as usize) / 8 >= n {
        return;
    }
    let bytes = end as usize - begin as usize;
    let p = operator_new(n * 8);
    if bytes != 0 {
        core::ptr::copy_nonoverlapping(begin, p, bytes);
    }
    if !begin.is_null() {
        operator_delete(begin, cap_end as usize - begin as usize);
    }
    *fld::<*mut u8>(v, VEC_BEGIN) = p;
    *fld::<*mut u8>(v, VEC_END) = p.add(bytes);
    *fld::<*mut u8>(v, VEC_CAP) = p.add(n * 8);
}

/// `std::vector<ObjKey>::resize(n)` (growing): `_M_default_append` of null
/// keys (`memset` 0xff), reallocating to `size + max(size, extra)`.
unsafe fn objkey_vec_resize(v: *mut u8, n: usize) {
    let begin = *fld::<*mut u8>(v, VEC_BEGIN);
    let end = *fld::<*mut u8>(v, VEC_END);
    let cap_end = *fld::<*mut u8>(v, VEC_CAP);
    let size = (end as usize - begin as usize) / 8;
    if n <= size {
        if n < size {
            *fld::<*mut u8>(v, VEC_END) = begin.add(n * 8);
        }
        return;
    }
    let extra = n - size;
    if (cap_end as usize - end as usize) / 8 >= extra {
        memset(end, 0xff, extra * 8);
        *fld::<*mut u8>(v, VEC_END) = end.add(extra * 8);
        return;
    }
    if OBJKEY_VEC_MAX - size < extra {
        throw_length_error(c"vector::_M_default_append".as_ptr().cast());
    }
    let len = (size + size.max(extra)).min(OBJKEY_VEC_MAX);
    let p = operator_new(len * 8);
    memset(p.add(size * 8), 0xff, extra * 8);
    if size != 0 {
        core::ptr::copy_nonoverlapping(begin, p, size * 8);
    }
    if !begin.is_null() {
        operator_delete(begin, cap_end as usize - begin as usize);
    }
    *fld::<*mut u8>(v, VEC_BEGIN) = p;
    *fld::<*mut u8>(v, VEC_END) = p.add(n * 8);
    *fld::<*mut u8>(v, VEC_CAP) = p.add(len * 8);
}

/// `ObjKey GlobalKey::get_local_key(0)` (inline)
fn global_key_local_key(lo: u64, hi: u64) -> i64 {
    let a = lo & 0xff;
    let b = (hi & 0xff) << 8;
    let c = (lo & 0xffff_ff00) << 8;
    let d = (hi & 0x3fff_ff00) << 32;
    (a | b | c | d) as i64
}

/// `void Replication::create_object(const Table*, GlobalKey)`
#[export_name = "_ZN5realm11Replication13create_objectEPKNS_5TableENS_9GlobalKeyE"]
pub unsafe extern "C-unwind" fn create_object(this: *mut u8, t: *const u8, lo: u64, hi: u64) {
    let logger = would_log(this, DEBUG);
    if !logger.is_null() {
        let class_name = table_get_class_name(t);
        log(logger, DEBUG, c"Create object '%1'", &[p_sd(class_name)]);
    }
    select_table(this, t);
    let key = global_key_local_key(lo, hi);
    append_simple_instr(this, L::Instruction_CreateObject, &[Arg::I(key)]);
    track_new_object(this, t, key);
}

/// `void Replication::create_object_with_primary_key(const Table*, ObjKey, Mixed)`
#[export_name = "_ZN5realm11Replication30create_object_with_primary_keyEPKNS_5TableENS_6ObjKeyENS_5MixedE"]
pub unsafe extern "C-unwind" fn create_object_with_primary_key(this: *mut u8, t: *const u8, key: i64, pk: Mixed) {
    let logger = would_log(this, DEBUG);
    if !logger.is_null() {
        let class_name = table_get_class_name(t);
        log(logger, DEBUG, c"Create object '%1' with primary key %2", &[p_sd(class_name), p_mixed(&pk)]);
    }
    select_table(this, t);
    append_simple_instr(this, L::Instruction_CreateObject, &[Arg::I(key)]);
    track_new_object(this, t, key);
}

/// `void Replication::create_linked_object(const Table*, ObjKey)`
#[export_name = "_ZN5realm11Replication20create_linked_objectEPKNS_5TableENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn create_linked_object(this: *mut u8, t: *const u8, key: i64) {
    track_new_object(this, t, key);
}

/// `void Replication::remove_object(const Table*, ObjKey)`
#[export_name = "_ZN5realm11Replication13remove_objectEPKNS_5TableENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn remove_object(this: *mut u8, t: *const u8, key: i64) {
    let logger = would_log(this, DEBUG);
    if !logger.is_null() {
        if table_is_embedded(t) {
            let class_name = table_get_class_name(t);
            log(logger, DEBUG, c"Remove embedded object '%1'", &[p_sd(class_name)]);
        } else if table_get_primary_key_column(t) != NULL_COL_KEY {
            let mut pk = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
            table_get_primary_key(&mut pk, t, key);
            let class_name = table_get_class_name(t);
            log(logger, DEBUG, c"Remove object '%1' with primary key %2", &[p_sd(class_name), p_mixed(&pk)]);
        } else {
            let class_name = table_get_class_name(t);
            log(logger, DEBUG, c"Remove object '%1'[%2]", &[p_sd(class_name), p_obj_key(&key)]);
        }
    }
    select_table(this, t);
    append_simple_instr(this, L::Instruction_RemoveObject, &[Arg::I(key)]);
}

/// `void Replication::do_select_table(const Table*)`
#[export_name = "_ZN5realm11Replication15do_select_tableEPKNS_5TableE"]
pub unsafe extern "C-unwind" fn do_select_table(this: *mut u8, t: *const u8) {
    encoder_select_table(encoder(this), table_key(t));
    *fld::<*const u8>(this, R_SEL_TABLE) = t;
    reset_selected_collection(this);
    *fld::<i64>(this, R_SEL_OBJ) = NULL_OBJ_KEY;
    *fld::<u8>(this, R_NEWLY) = 0;
}

/// `bool Replication::check_for_newly_created_object(ObjKey, const Table*)`
#[export_name = "_ZN5realm11Replication30check_for_newly_created_objectENS_6ObjKeyEPKNS_5TableE"]
pub unsafe extern "C-unwind" fn check_for_newly_created_object(this: *mut u8, key: i64, t: *const u8) -> bool {
    let table_index = table_get_index_in_group(t);
    let begin = *fld::<*const i64>(this, R_RECENT + VEC_BEGIN);
    let end = *fld::<*const i64>(this, R_RECENT + VEC_END);
    if table_index < (end as usize - begin as usize) / 8 {
        return *begin.add(table_index) == key;
    }
    false
}

/// `Obj Table::get_object(ObjKey)` (inline): `m_clusters.get(key)`.
pub(crate) unsafe fn table_get_object(obj: *mut u8, t: *const u8, key: i64) {
    let mut state = [0u64; L::ClusterNodeState_SIZE / 8];
    let st = state.as_mut_ptr().cast::<u8>();
    *fld::<[u64; 2]>(st, L::ClusterNodeState_mem) = [0, 0];
    *fld::<usize>(st, L::ClusterNodeState_index) = NPOS;
    let clusters = t.add(L::Table_m_clusters);
    cluster_node_get(*fld::<*const u8>(clusters, L::ClusterTree_m_root), key, st);
    let mem = *fld::<[usize; 2]>(st, L::ClusterNodeState_mem);
    let index = *fld::<usize>(st, L::ClusterNodeState_index);
    let tr = cluster_tree_get_table_ref(clusters);
    obj_ctor(obj, tr, MemRef { addr: mem[0] as *mut u8, r#ref: mem[1] }, key, index);
}

/// `bool Replication::do_select_obj(ObjKey, const Table*)`
#[export_name = "_ZN5realm11Replication13do_select_objENS_6ObjKeyEPKNS_5TableE"]
pub unsafe extern "C-unwind" fn do_select_obj(this: *mut u8, key: i64, t: *const u8) -> bool {
    let newly_created = check_for_newly_created_object(this, key, t);
    if !newly_created {
        select_table(this, t);
        *fld::<i64>(this, R_SEL_OBJ) = key;
        *fld::<u8>(this, R_NEWLY) = 0;
        reset_selected_collection(this);
    }
    let logger = would_log(this, DEBUG);
    if !logger.is_null() {
        let class_name = table_get_class_name(t);
        if table_get_primary_key_column(t) != NULL_COL_KEY {
            let mut pk = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
            table_get_primary_key(&mut pk, t, key);
            log(logger, DEBUG, c"Mutating object '%1' with primary key %2", &[p_sd(class_name), p_mixed(&pk)]);
        } else if table_is_embedded(t) {
            let mut obj = CxxObj::<{ L::Obj_SIZE / 8 }>::new();
            table_get_object(obj.ptr(), t, key);
            let mut id = StdStringObj::new();
            obj_get_id(id.ptr(), obj.ptr());
            id.constructed(std_string_dispose);
            log(logger, DEBUG, c"Mutating object '%1' with path '%2'", &[p_sd(class_name), p_std_string(id.ptr())]);
            id.destroy();
        } else {
            log(logger, DEBUG, c"Mutating anonymous object '%1'[%2]", &[p_sd(class_name), p_obj_key(&key)]);
        }
    }
    newly_created
}

/// `void Replication::do_select_collection(const CollectionBase&)`
#[export_name = "_ZN5realm11Replication20do_select_collectionERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn do_select_collection(this: *mut u8, c: *const u8) {
    let owner = coll_owner_key(c);
    let table = coll_table(c).table;
    if select_obj(this, owner, table) {
        let mut sp = VecObj::new();
        coll_stable_path(&mut sp, c);
        let ok = coll_owner_key(c);
        let ck = coll_col_key(c);
        encoder_select_collection(encoder(this), ck, ok, sp.ptr());
        sp.destroy();
        // m_selected_collection = CollectionId(coll)
        let mut path = VecObj::new();
        let (tk, ok) = collection_id(c, &mut path);
        *fld::<u32>(this, R_SC_TABLE) = tk;
        *fld::<i64>(this, R_SC_OBJ) = ok;
        let old = *fld::<*mut u8>(this, R_SC_PATH + VEC_BEGIN);
        let old_cap = *fld::<*mut u8>(this, R_SC_PATH + VEC_CAP);
        *fld::<[usize; 3]>(this, R_SC_PATH) = *fld::<[usize; 3]>(path.ptr(), 0);
        *fld::<[usize; 3]>(path.ptr(), 0) = [0; 3];
        if !old.is_null() {
            operator_delete(old, old_cap as usize - old as usize);
        }
        path.destroy();
    }
}

/// `void Replication::do_set(const Table*, ColKey, ObjKey, _impl::Instruction)`
#[export_name = "_ZN5realm11Replication6do_setEPKNS_5TableENS_6ColKeyENS_6ObjKeyENS_5_impl11InstructionE"]
pub unsafe extern "C-unwind" fn do_set(this: *mut u8, t: *const u8, col_key: i64, key: i64, variant: i32) {
    if variant as i64 != L::Instruction_SetDefault && select_obj(this, key, t) {
        append_simple_instr(this, L::Instruction_Set, &[Arg::I(col_key), Arg::I(key)]);
    }
}

/// `void Replication::set(const Table*, ColKey, ObjKey, Mixed, _impl::Instruction)`
#[export_name = "_ZN5realm11Replication3setEPKNS_5TableENS_6ColKeyENS_6ObjKeyENS_5MixedENS_5_impl11InstructionE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, t: *const u8, col_key: i64, key: i64, value: Mixed, variant: i32) {
    do_set(this, t, col_key, key, variant);
    let logger = would_log(this, TRACE);
    if logger.is_null() {
        return;
    }
    if col_is_link(col_key) && mixed_is_link(&value) {
        let target = table_get_opposite_table(t, col_key);
        if table_is_embedded(table_ref_arrow(&target)) {
            let col_name = table_get_column_name(t, col_key);
            let target_name = table_get_class_name(table_ref_arrow(&target));
            log(
                logger,
                TRACE,
                c"   Creating embedded object '%1' in '%2'",
                &[p_sd(target_name), p_sd(col_name)],
            );
        } else if table_get_primary_key_column(table_ref_arrow(&target)) != NULL_COL_KEY {
            let link = value.w[0] as i64;
            let mut pk = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
            table_get_primary_key(&mut pk, table_ref_arrow(&target), link);
            let col_name = table_get_column_name(t, col_key);
            let target_name = table_get_class_name(table_ref_arrow(&target));
            log(
                logger,
                TRACE,
                c"   Linking object '%1' with primary key %2 from '%3'",
                &[p_sd(target_name), p_mixed(&pk), p_sd(col_name)],
            );
        } else {
            let col_name = table_get_column_name(t, col_key);
            let target_name = table_get_class_name(table_ref_arrow(&target));
            log(
                logger,
                TRACE,
                c"   Linking object '%1'[%2] from '%3'",
                &[p_sd(target_name), p_obj_key(&key), p_sd(col_name)],
            );
        }
    } else {
        let mut text = StdStringObj::new();
        mixed_to_string(text.ptr(), &value, L::Logger_max_width_of_value);
        text.constructed(std_string_dispose);
        let col_name = table_get_column_name(t, col_key);
        log(logger, TRACE, c"   Set '%1' to %2", &[p_sd(col_name), p_std_string(text.ptr())]);
        text.destroy();
    }
}

/// `void Replication::nullify_link(const Table*, ColKey, ObjKey)`
#[export_name = "_ZN5realm11Replication12nullify_linkEPKNS_5TableENS_6ColKeyENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn nullify_link(this: *mut u8, t: *const u8, col_key: i64, key: i64) {
    if select_obj(this, key, t) {
        append_simple_instr(this, L::Instruction_Set, &[Arg::I(col_key), Arg::I(key)]);
    }
    let logger = would_log(this, TRACE);
    if !logger.is_null() {
        let col_name = table_get_column_name(t, col_key);
        log(logger, TRACE, c"   Nullify '%1'", &[p_sd(col_name)]);
    }
}

/// `void Replication::add_int(const Table*, ColKey, ObjKey, int_fast64_t)`:
/// logs through `get_logger()`, so only the category threshold is checked.
#[export_name = "_ZN5realm11Replication7add_intEPKNS_5TableENS_6ColKeyENS_6ObjKeyEl"]
pub unsafe extern "C-unwind" fn add_int(this: *mut u8, t: *const u8, col_key: i64, key: i64, value: i64) {
    do_set(this, t, col_key, key, L::Instruction_Set as i32);
    let logger = *fld::<*mut u8>(this, R_LOGGER);
    if !logger.is_null() {
        let col_name = table_get_column_name(t, col_key);
        log(logger, TRACE, c"   Adding %1 to '%2'", &[p_int(value), p_sd(col_name)]);
    }
}

/// `Path Replication::get_prop_name(ConstTableRef, Path&&) const` (sret):
/// `path[0]` (a column) becomes the column's name; the path is moved out.
#[export_name = "_ZNK5realm11Replication13get_prop_nameENS_13ConstTableRefEOSt6vectorINS_11PathElementESaIS3_EE"]
pub unsafe extern "C-unwind" fn get_prop_name(
    ret: *mut u8,
    _this: *const u8,
    table: *mut u8,
    version: u64,
    path: *mut u8,
) -> *mut u8 {
    let tr = TableRef { table, version };
    let first = *fld::<*const u8>(path, VEC_BEGIN);
    let col_key = *fld::<i64>(first, L::PathElement_int_val);
    let t = const_table_ref_arrow(&tr);
    let prop_name = table_get_column_name(t, col_key);
    path_set_first_to_name(path, prop_name);
    *fld::<[usize; 3]>(ret, 0) = *fld::<[usize; 3]>(path, 0);
    *fld::<[usize; 3]>(path, 0) = [0; 3];
    ret
}

/// `get_prop_name(coll.get_table(), coll.get_short_path())` into `out`
/// (the moved-from short path is destroyed afterwards by the caller's guard).
unsafe fn prop_name_path(this: *const u8, c: *const u8, short: &mut VecObj, out: &mut VecObj) {
    coll_short_path(short, c);
    let tr = coll_table(c);
    get_prop_name(out.ptr(), this, tr.table, tr.version, short.ptr());
    out.constructed(path_dispose);
}

/// `void Replication::log_collection_operation(const char*, const CollectionBase&,
/// Mixed value, Mixed index) const`
#[export_name = "_ZNK5realm11Replication24log_collection_operationEPKcRKNS_14CollectionBaseENS_5MixedES6_"]
pub unsafe extern "C-unwind" fn log_collection_operation(
    this: *const u8,
    operation: *const u8,
    c: *const u8,
    value: Mixed,
    index: Mixed,
) {
    let logger = would_log(this, TRACE);
    if logger.is_null() {
        return;
    }
    let mut path = VecObj::new();
    coll_short_path(&mut path, c);
    let first = *fld::<*const u8>(path.ptr(), VEC_BEGIN);
    let col_key = *fld::<i64>(first, L::PathElement_int_val);
    let table = coll_table(c);
    let prop_name = table_get_column_name(const_table_ref_arrow(&table), col_key);
    path_set_first_to_name(path.ptr(), prop_name);
    // std::string position; if (!index.is_null()) position = format(" at position %1", index);
    let mut position = StdStringObj::new();
    if index.m_type != 0 {
        util_format(position.ptr(), c" at position %1".as_ptr().cast(), [p_mixed(&index)].as_ptr(), 1);
    } else {
        std_string_from_bytes(position.ptr(), &[]);
    }
    position.constructed(std_string_dispose);

    let op = p_cstr(operation);
    if col_is_link(col_key) && mixed_is_link(&value) {
        let target = table_get_opposite_table(const_table_ref_arrow(&table), col_key);
        if table_is_embedded(table_ref_arrow(&target)) {
            let target_name = table_get_class_name(table_ref_arrow(&target));
            log(
                logger,
                TRACE,
                c"   %1 embedded object '%2' in %3%4 ",
                &[op, p_sd(target_name), p_path(path.ptr()), p_std_string(position.ptr())],
            );
        } else if table_get_primary_key_column(table_ref_arrow(&target)) != NULL_COL_KEY {
            let link = value.w[0] as i64;
            let mut pk = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
            table_get_primary_key(&mut pk, table_ref_arrow(&target), link);
            let target_name = table_get_class_name(table_ref_arrow(&target));
            log(
                logger,
                TRACE,
                c"   %1 object '%2' with primary key %3 in %4%5",
                &[op, p_sd(target_name), p_mixed(&pk), p_path(path.ptr()), p_std_string(position.ptr())],
            );
        } else {
            let link = value.w[0] as i64;
            let target_name = table_get_class_name(table_ref_arrow(&target));
            log(
                logger,
                TRACE,
                c"   %1 object '%2'[%3] in %4%5",
                &[op, p_sd(target_name), p_obj_key(&link), p_path(path.ptr()), p_std_string(position.ptr())],
            );
        }
    } else {
        let mut text = StdStringObj::new();
        mixed_to_string(text.ptr(), &value, L::Logger_max_width_of_value);
        text.constructed(std_string_dispose);
        log(
            logger,
            TRACE,
            c"   %1 %2 in %3%4",
            &[op, p_std_string(text.ptr()), p_path(path.ptr()), p_std_string(position.ptr())],
        );
        text.destroy();
    }
    position.destroy();
    path.destroy();
}

/// `void Replication::list_insert(const CollectionBase&, size_t, Mixed, size_t)`
#[export_name = "_ZN5realm11Replication11list_insertERKNS_14CollectionBaseEmNS_5MixedEm"]
pub unsafe extern "C-unwind" fn list_insert(this: *mut u8, list: *const u8, ndx: usize, value: Mixed, _prior: usize) {
    if select_collection(this, list) {
        let i = coll_translate_index(list, ndx);
        append_simple_instr(this, L::Instruction_CollectionInsert, &[Arg::U(i as u64)]);
    }
    log_collection_operation(this, c"Insert".as_ptr().cast(), list, value, mixed_int(ndx as i64));
}

/// `void Replication::list_set(const CollectionBase&, size_t, Mixed)`
#[export_name = "_ZN5realm11Replication8list_setERKNS_14CollectionBaseEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn list_set(this: *mut u8, list: *const u8, ndx: usize, value: Mixed) {
    if select_collection(this, list) {
        let i = coll_translate_index(list, ndx);
        append_simple_instr(this, L::Instruction_CollectionSet, &[Arg::U(i as u64)]);
    }
    log_collection_operation(this, c"Set".as_ptr().cast(), list, value, mixed_int(ndx as i64));
}

/// `void Replication::list_erase(const CollectionBase&, size_t)`
#[export_name = "_ZN5realm11Replication10list_eraseERKNS_14CollectionBaseEm"]
pub unsafe extern "C-unwind" fn list_erase(this: *mut u8, list: *const u8, ndx: usize) {
    if select_collection(this, list) {
        let i = coll_translate_index(list, ndx);
        append_simple_instr(this, L::Instruction_CollectionErase, &[Arg::U(i as u64)]);
    }
    let logger = would_log(this, TRACE);
    if !logger.is_null() {
        let mut short = VecObj::new();
        let mut path = VecObj::new();
        prop_name_path(this, list, &mut short, &mut path);
        log(logger, TRACE, c"   Erase '%1' at position %2", &[p_path(path.ptr()), p_uint(ndx as u64)]);
        path.destroy();
        short.destroy();
    }
}

/// `void Replication::list_move(const CollectionBase&, size_t, size_t)`
#[export_name = "_ZN5realm11Replication9list_moveERKNS_14CollectionBaseEmm"]
pub unsafe extern "C-unwind" fn list_move(this: *mut u8, list: *const u8, from: usize, to: usize) {
    if select_collection(this, list) {
        let to_i = coll_translate_index(list, to);
        let from_i = coll_translate_index(list, from);
        // TransactLogEncoder::collection_move: nothing when the indexes agree.
        if from_i != to_i {
            append_simple_instr(this, L::Instruction_CollectionMove, &[Arg::U(from_i as u64), Arg::U(to_i as u64)]);
        }
    }
    let logger = would_log(this, TRACE);
    if !logger.is_null() {
        let mut short = VecObj::new();
        let mut path = VecObj::new();
        prop_name_path(this, list, &mut short, &mut path);
        log(
            logger,
            TRACE,
            c"   Move %1 to %2 in '%3'",
            &[p_uint(from as u64), p_uint(to as u64), p_path(path.ptr())],
        );
        path.destroy();
        short.destroy();
    }
}

/// `void Replication::set_insert(const CollectionBase&, size_t, Mixed)`
#[export_name = "_ZN5realm11Replication10set_insertERKNS_14CollectionBaseEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn set_insert(this: *mut u8, set: *const u8, ndx: usize, value: Mixed) {
    list_insert(this, set, ndx, value, 0);
}

/// `void Replication::set_erase(const CollectionBase&, size_t, Mixed)`
#[export_name = "_ZN5realm11Replication9set_eraseERKNS_14CollectionBaseEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn set_erase(this: *mut u8, set: *const u8, ndx: usize, _value: Mixed) {
    list_erase(this, set, ndx);
}

/// `void Replication::set_clear(const CollectionBase&)`
#[export_name = "_ZN5realm11Replication9set_clearERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn set_clear(this: *mut u8, set: *const u8) {
    list_clear(this, set);
}

/// `void Replication::list_clear(const CollectionBase&)`
#[export_name = "_ZN5realm11Replication10list_clearERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn list_clear(this: *mut u8, list: *const u8) {
    if select_collection(this, list) {
        let n = coll_size(list);
        append_simple_instr(this, L::Instruction_CollectionClear, &[Arg::U(n as u64)]);
    }
    let logger = would_log(this, TRACE);
    if !logger.is_null() {
        let mut short = VecObj::new();
        let mut path = VecObj::new();
        prop_name_path(this, list, &mut short, &mut path);
        log(logger, TRACE, c"   Clear '%1'", &[p_path(path.ptr())]);
        path.destroy();
        short.destroy();
    }
}

/// `void Replication::dictionary_clear(const CollectionBase&)`: the same
/// code as `list_clear` (the oracle folds the two).
#[export_name = "_ZN5realm11Replication16dictionary_clearERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn dictionary_clear(this: *mut u8, dict: *const u8) {
    list_clear(this, dict);
}

/// `void Replication::link_list_nullify(const Lst<ObjKey>&, size_t)`
#[export_name = "_ZN5realm11Replication17link_list_nullifyERKNS_3LstINS_6ObjKeyEEEm"]
pub unsafe extern "C-unwind" fn link_list_nullify(this: *mut u8, list: *const u8, ndx: usize) {
    if select_collection(this, list) {
        append_simple_instr(this, L::Instruction_CollectionErase, &[Arg::U(ndx as u64)]);
    }
    let logger = would_log(this, TRACE);
    if !logger.is_null() {
        let col_key = coll_col_key(list);
        let table = coll_table(list);
        let col_name = table_get_column_name(const_table_ref_arrow(&table), col_key);
        log(logger, TRACE, c"   Nullify '%1' position %2", &[p_sd(col_name), p_uint(ndx as u64)]);
    }
}

/// `void Replication::dictionary_insert(const CollectionBase&, size_t, Mixed, Mixed)`
#[export_name = "_ZN5realm11Replication17dictionary_insertERKNS_14CollectionBaseEmNS_5MixedES4_"]
pub unsafe extern "C-unwind" fn dictionary_insert(this: *mut u8, dict: *const u8, ndx: usize, key: Mixed, value: Mixed) {
    if select_collection(this, dict) {
        append_simple_instr(this, L::Instruction_CollectionInsert, &[Arg::U(ndx as u64)]);
    }
    log_collection_operation(this, c"Insert".as_ptr().cast(), dict, value, key);
}

/// `void Replication::dictionary_set(const CollectionBase&, size_t, Mixed, Mixed)`
#[export_name = "_ZN5realm11Replication14dictionary_setERKNS_14CollectionBaseEmNS_5MixedES4_"]
pub unsafe extern "C-unwind" fn dictionary_set(this: *mut u8, dict: *const u8, ndx: usize, key: Mixed, value: Mixed) {
    if select_collection(this, dict) {
        append_simple_instr(this, L::Instruction_CollectionSet, &[Arg::U(ndx as u64)]);
    }
    log_collection_operation(this, c"Set".as_ptr().cast(), dict, value, key);
}

/// `void Replication::dictionary_erase(const CollectionBase&, size_t, Mixed)`
#[export_name = "_ZN5realm11Replication16dictionary_eraseERKNS_14CollectionBaseEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn dictionary_erase(this: *mut u8, dict: *const u8, ndx: usize, key: Mixed) {
    if select_collection(this, dict) {
        append_simple_instr(this, L::Instruction_CollectionErase, &[Arg::U(ndx as u64)]);
    }
    let logger = would_log(this, TRACE);
    if !logger.is_null() {
        let mut short = VecObj::new();
        let mut path = VecObj::new();
        prop_name_path(this, dict, &mut short, &mut path);
        log(logger, TRACE, c"   Erase %1 from '%2'", &[p_mixed(&key), p_path(path.ptr())]);
        path.destroy();
        short.destroy();
    }
}

// --- header-inline virtuals, destructors, vtable, RTTI ------------------------------

#[export_name = "_ZNK5realm11Replication16get_history_typeEv"]
pub extern "C" fn get_history_type(_this: *const u8) -> i32 {
    L::Replication_hist_None
}
#[export_name = "_ZNK5realm11Replication26get_history_schema_versionEv"]
pub extern "C" fn get_history_schema_version(_this: *const u8) -> i32 {
    0
}
#[export_name = "_ZNK5realm11Replication28is_upgradable_history_schemaEi"]
pub extern "C" fn is_upgradable_history_schema(_this: *const u8, _stored: i32) -> bool {
    false
}
#[export_name = "_ZN5realm11Replication22upgrade_history_schemaEi"]
pub extern "C" fn upgrade_history_schema(_this: *mut u8, _stored: i32) {}
#[export_name = "_ZN5realm11Replication18_get_history_writeEv"]
pub extern "C" fn get_history_write(_this: *mut u8) -> *mut u8 {
    core::ptr::null_mut()
}
/// `std::unique_ptr<_impl::History> _create_history_read()` (sret): null.
#[export_name = "_ZN5realm11Replication20_create_history_readEv"]
pub unsafe extern "C" fn create_history_read(ret: *mut *mut u8, _this: *mut u8) -> *mut *mut u8 {
    *ret = core::ptr::null_mut();
    ret
}
#[export_name = "_ZN5realm11Replication17prepare_changesetEPKcmm"]
pub extern "C" fn prepare_changeset(_this: *mut u8, _data: *const u8, _size: usize, orig_version: u64) -> u64 {
    orig_version.wrapping_add(1)
}
#[export_name = "_ZN5realm11Replication18finalize_changesetEv"]
pub extern "C" fn finalize_changeset(_this: *mut u8) {}

/// `Replication::~Replication()` (D1/D2, header-inline): the members in
/// reverse order (the two vectors, then the stream's buffer).
#[export_name = "_ZN5realm11ReplicationD2Ev"]
pub unsafe extern "C" fn replication_d2(this: *mut u8) {
    for v in [R_RECENT, R_SC_PATH] {
        trivial_vec_dispose(this.add(v));
    }
    *fld::<*const u8>(this, R_STREAM) = (&raw const VTABLE_TRANSACT_LOG_BUFFER_STREAM).cast::<u8>().wrapping_add(16);
    let data = *fld::<*mut u8>(this, R_STREAM_DATA);
    if !data.is_null() {
        operator_delete_array(data);
    }
}
#[export_name = "_ZN5realm11ReplicationD1Ev"]
pub unsafe extern "C" fn replication_d1(this: *mut u8) {
    replication_d2(this)
}
#[export_name = "_ZN5realm11ReplicationD0Ev"]
pub unsafe extern "C" fn replication_d0(this: *mut u8) {
    replication_d2(this);
    operator_delete(this, L::Replication_SIZE);
}

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

const fn fp(f: unsafe extern "C" fn()) -> Slot {
    Slot(f as *const u8)
}

#[export_name = "_ZTSN5realm11ReplicationE"]
pub static REPLICATION_TYPEINFO_NAME: [u8; 22] = *b"N5realm11ReplicationE\0";

#[export_name = "_ZTIN5realm11ReplicationE"]
pub static REPLICATION_TYPEINFO: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(REPLICATION_TYPEINFO_NAME.as_ptr()),
];

/// Byte offset (from the address point) of `prepare_changeset`.
const V_PREPARE_CHANGESET: usize = 0x128;
const _: () = assert!(V_PREPARE_CHANGESET == (39 - 2) * 8);

/// `vtable for Replication` (order from `objdump -r` of the oracle object).
#[export_name = "_ZTVN5realm11ReplicationE"]
pub static REPLICATION_VTABLE: [Slot; 41] = [
    Slot(core::ptr::null()),
    Slot(REPLICATION_TYPEINFO.as_ptr().cast()),
    Slot(replication_d1 as *const u8),
    Slot(replication_d0 as *const u8),
    Slot(add_class as *const u8),
    Slot(add_class_with_primary_key as *const u8),
    Slot(erase_class as *const u8),
    Slot(rename_class as *const u8),
    Slot(insert_column as *const u8),
    Slot(erase_column as *const u8),
    fp(r_rename_column),
    Slot(add_int as *const u8),
    Slot(set as *const u8),
    Slot(list_set as *const u8),
    Slot(list_insert as *const u8),
    Slot(list_move as *const u8),
    Slot(list_erase as *const u8),
    Slot(list_clear as *const u8),
    Slot(set_insert as *const u8),
    Slot(set_erase as *const u8),
    Slot(set_clear as *const u8),
    Slot(dictionary_insert as *const u8),
    Slot(dictionary_set as *const u8),
    Slot(dictionary_erase as *const u8),
    Slot(dictionary_clear as *const u8),
    Slot(create_object as *const u8),
    Slot(create_object_with_primary_key as *const u8),
    Slot(remove_object as *const u8),
    fp(r_typed_link_change),
    Slot(nullify_link as *const u8),
    Slot(link_list_nullify as *const u8),
    Slot(initialize as *const u8),
    Slot(get_history_type as *const u8),
    Slot(get_history_schema_version as *const u8),
    Slot(is_upgradable_history_schema as *const u8),
    Slot(upgrade_history_schema as *const u8),
    Slot(get_history_write as *const u8),
    Slot(create_history_read as *const u8),
    Slot(do_initiate_transact as *const u8),
    Slot(prepare_changeset as *const u8),
    Slot(finalize_changeset as *const u8),
];
