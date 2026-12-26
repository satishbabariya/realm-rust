//! Objects: creation (plain, linked, with primary key), removal, tombstones,
//! the object-id collision map, primary key columns, and the small
//! accessors that go with them.

use super::columns::{get_table_unchecked, is_tagged, make_tagged, tagged_int, top_get, vslot, CsLink, KeyPair};
use super::index::{do_add_search_index, remove_search_index, throw_invalid_column_key, FieldValue, MIXED_NULL};
use super::vec::OwnedVec;
use super::*;
use crate::array_mixed::Mixed;
use crate::cluster_tree::{tree_clear, tree_erase, tree_get_table_ref, tree_insert, tree_is_valid, tree_nullify_incoming_links, tree_try_get};
use crate::cxx::PendingException;
use crate::db::{p_bytes, p_callback, Printable};
use crate::obj::{throw_invalid_argument_fmt, CascadeState, State, MODE_STRONG};

pub(crate) const MODE_NONE: i32 = 2;
const _: () = assert!(crate::obj::MODE_ALL == 0 && MODE_STRONG == 1);

// Replication vtable slots.
const VS_REPL_CREATE_OBJECT: usize = 0xb8;
const VS_REPL_CREATE_OBJECT_WITH_PRIMARY_KEY: usize = 0xc0;
const VS_REPL_GET_HISTORY_TYPE: usize = L::Replication_get_history_type_VSLOT;
const HIST_SYNC_CLIENT: i32 = 3;
// SearchIndex vtable slots.
const VS_SI_FIND_FIRST: usize = 0x20;
const VS_SI_HAS_DUPLICATE_VALUES: usize = 0x50;

const S_COLLISION_MAP_LO: usize = 0;
const S_COLLISION_MAP_HI: usize = 1;
const S_COLLISION_MAP_LOCAL_ID: usize = 2;

/// `GlobalKey` {lo, hi}.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct GKey {
    pub(crate) lo: u64,
    pub(crate) hi: u64,
}
const _: () = assert!(core::mem::size_of::<GKey>() == 16);
impl GKey {
    /// `GlobalKey(uint64_t hi, uint64_t lo)`
    fn new(hi: u64, lo: u64) -> GKey {
        GKey { lo, hi }
    }
    /// `ObjKey GlobalKey::get_local_key(uint64_t sync_file_id)`
    fn local_key(self, sync_file_id: u64) -> i64 {
        let mut high = self.hi;
        if high == sync_file_id {
            high = 0;
        }
        let a = self.lo & 0xff;
        let b = (high & 0xff) << 8;
        let c = (self.lo & 0xffff_ff00) << 8;
        let d = (high & 0x3fff_ff00) << 32;
        (a | b | c | d) as i64
    }
    /// `GlobalKey(ObjKey squeezed, uint64_t sync_file_id)`
    fn from_squeezed(key: i64, sync_file_id: u64) -> GKey {
        let u = key as u64;
        let lo = (u & 0xff) | ((u & 0xff_ffff_0000) >> 8);
        let mut hi = ((u & 0xff00) >> 8) | ((u & 0xffff_ff00_0000_0000) >> 32);
        if hi == 0 {
            hi = sync_file_id;
        }
        GKey { lo, hi }
    }
}

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm9GlobalKeyC1ENS_5MixedE"]
    fn global_key_from_mixed(this: *mut GKey, pk: Mixed);
    #[link_name = "_ZN5realm5QueryC1ENS_13ConstTableRefEPNS_9TableViewE"]
    fn query_c1(this: *mut u8, table: TRef, tv: *mut u8);
    #[link_name = "_ZN5realm5QueryD1Ev"]
    fn query_d1(this: *mut u8);
    #[link_name = "_ZNK5realm5Query8find_allEm"]
    fn query_find_all(ret: *mut u8, this: *const u8, limit: usize) -> *mut u8;
    #[link_name = "_ZN5realm9TableViewD1Ev"]
    fn table_view_d1(this: *mut u8);
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_tree_insert_and_rebalance(insert_left: bool, node: *mut u8, parent: *mut u8, header: *mut u8);
    #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
    fn rb_tree_decrement(node: *mut u8) -> *mut u8;
}
#[allow(improper_ctypes)]
extern "C" {
    #[link_name = "_ZN5realm4util11LogCategory6objectE"]
    static LOG_CATEGORY_OBJECT: u8;
}
#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZN5realmlsERSoRKNS_5MixedE"]
    fn ostream_mixed(os: *mut crate::to_string::Ostream, m: *const Mixed) -> *mut crate::to_string::Ostream;
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    fn ostream_insert_long(os: *mut crate::to_string::Ostream, v: i64) -> *mut crate::to_string::Ostream;
}

const LOG_DEBUG: i32 = 5;

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// `Obj ClusterTree::get(ObjKey) const`
pub(crate) unsafe fn tree_get(tree: *const u8, key: i64) -> Obj {
    let mut o = Obj::null();
    crate::cluster::cluster_tree_get((&raw mut o).cast(), tree, key);
    o
}
/// `Obj ClusterTree::try_get_obj(ObjKey) const noexcept` (inline)
pub(crate) unsafe fn tree_try_get_obj(tree: *const u8, key: i64) -> Obj {
    let mut st = State::new();
    tree_try_get((&raw mut st).cast(), tree, key);
    let mut obj = Obj::null();
    if st.index != usize::MAX {
        let tr = tree_get_table_ref(tree);
        crate::obj::ctor_c1(&mut obj, tr.ptr as *mut u8, tr.ver, st.mem_addr, st.mem_ref, key, st.index);
    }
    obj
}
/// `Mixed Obj::get_any(ColKey) const`
pub(crate) unsafe fn obj_get_any(o: *const Obj, col: i64) -> Mixed {
    let mut m = MIXED_NULL;
    crate::obj::get_any(&mut m, o, col);
    m
}
/// `Mixed::operator==` / `!=` (through `Mixed::compare`)
#[inline]
pub(crate) unsafe fn mixed_eq(a: &Mixed, b: &Mixed) -> bool {
    crate::mixed::compare(a, b) == 0
}
/// `Table::is_embedded()` / `is_asymmetric()`
#[inline]
pub(crate) unsafe fn table_type(t: *const u8) -> u8 {
    rd(t, TABLE_TYPE)
}
/// `size_t Table::size() const`: `m_clusters.size()`
#[inline]
pub(crate) unsafe fn size(t: *const u8) -> usize {
    rd(t, CLUSTERS + L::ClusterTree_m_size)
}
/// `uint64_t Table::get_sync_file_id() const noexcept` (inline)
pub(crate) unsafe fn get_sync_file_id(t: *const u8) -> u64 {
    let g = get_parent_group(t);
    if g.is_null() {
        0
    } else {
        crate::group::get_sync_file_id(g)
    }
}
/// `ObjKey::get_unresolved()`: `-2 - value`
#[inline]
pub(crate) fn unresolved(k: i64) -> i64 {
    -2 - k
}
/// `Group::has_cascade_notification_handler()`
#[inline]
unsafe fn has_cascade_notification_handler(g: *const u8) -> bool {
    !rd::<*const u8>(g, L::Group_m_notify_handler_impl).is_null()
}
/// `CascadeState(mode, group)` with its group set.
fn cascade(mode: i32, g: *mut u8) -> CascadeState {
    let mut s = CascadeState::new(mode);
    s.group = g;
    s
}
#[inline]
unsafe fn cs_deleted(cs: &mut CascadeState) -> &mut Vec3<KeyPair> {
    &mut *(cs.ptr().add(L::CascadeState_m_to_be_deleted) as *mut Vec3<KeyPair>)
}

/// The logger callbacks for `Printable(const T&)`.
unsafe extern "C-unwind" fn print_mixed_cb(os: *mut crate::to_string::Ostream, p: *const u8) {
    ostream_mixed(os, p.cast());
}
/// `os << "ObjKey(" << key.value << ")"`
unsafe extern "C-unwind" fn print_obj_key_cb(os: *mut crate::to_string::Ostream, p: *const u8) {
    let os = ostream_insert(os, b"ObjKey(".as_ptr(), 7);
    let os = ostream_insert_long(os, *(p as *const i64));
    ostream_insert(os, b")".as_ptr(), 1);
}
fn p_sd(s: StringData) -> Printable {
    unsafe { p_bytes(core::slice::from_raw_parts(s.data, s.size)) }
}
fn p_cb(p: *const u8, f: unsafe extern "C-unwind" fn(*mut crate::to_string::Ostream, *const u8)) -> Printable {
    unsafe { p_callback(p, core::mem::transmute(f)) }
}

/// `Replication::would_log(level)`: the replication's logger if its
/// threshold for its own category lets `level` through.
unsafe fn repl_would_log(repl: *const u8, level: i32) -> *mut u8 {
    let logger: *mut u8 = rd(repl, L::Replication_m_logger);
    if logger.is_null() {
        return logger;
    }
    if crate::db::would_log(logger, crate::db::logger_category(logger), level) {
        logger
    } else {
        core::ptr::null_mut()
    }
}

/// `void Logger::do_log<StringData, Mixed&, ObjKey&>(const LogCategory&, Level, const char*, ...)`
#[export_name = "_ZN5realm4util6Logger6do_logIJNS_10StringDataERNS_5MixedERNS_6ObjKeyEEEEvRKNS0_11LogCategoryENS8_5LevelEPKcDpOT_"]
pub unsafe extern "C-unwind" fn logger_do_log_sd_mixed_key(
    logger: *mut u8,
    cat: *const u8,
    level: i32,
    fmt: *const u8,
    a: *const StringData,
    b: *const Mixed,
    c: *const i64,
) {
    let args = [p_sd(*a), p_cb(b.cast(), print_mixed_cb), p_cb(c.cast(), print_obj_key_cb)];
    crate::db::logger_do_log(logger, cat, level, core::ffi::CStr::from_ptr(fmt.cast()), &args);
}

/// `throw IllegalOperation(util::format(fmt, get_name()))`
#[cold]
unsafe fn throw_illegal_operation_name(fmt: &core::ffi::CStr, t: *const u8) -> ! {
    let n = get_name(t);
    throw_illegal_operation_fmt(fmt, &[p_sd(n)])
}

// ---------------------------------------------------------------------------
// Names and state
// ---------------------------------------------------------------------------

/// `StringData Table::get_name() const noexcept`
#[export_name = "_ZNK5realm5Table8get_nameEv"]
pub unsafe extern "C-unwind" fn get_name(t: *const u8) -> StringData {
    let g = arr(t, TOP).parent();
    if g.is_null() {
        return StringData { data: b"\0".as_ptr(), size: 0 };
    }
    let ndx = crate::group::group_key2ndx_checked(g, key(t));
    crate::array_string_short::get(g.add(L::Group_m_table_names), ndx)
}

/// `StringData Table::get_class_name() const noexcept`
#[export_name = "_ZNK5realm5Table14get_class_nameEv"]
pub unsafe extern "C-unwind" fn get_class_name(t: *const u8) -> StringData {
    crate::obj::table_name_to_class_name(get_name(t))
}

/// `const char* Table::get_state() const noexcept`
#[export_name = "_ZNK5realm5Table9get_stateEv"]
pub unsafe extern "C" fn get_state(t: *const u8) -> *const u8 {
    let s: &'static [u8] = match rd::<u32>(t, COOKIE) {
        COOKIE_CREATED => b"created\0",
        COOKIE_TRANSACTION_ENDED => b"transaction_ended\0",
        COOKIE_INITIALIZED => b"initialised\0",
        COOKIE_REMOVED => b"removed\0",
        COOKIE_VOID => b"void\0",
        COOKIE_DELETED => b"deleted\0",
        _ => b"\0",
    };
    s.as_ptr()
}

/// `bool Table::is_nullable(ColKey) const`
#[export_name = "_ZNK5realm5Table11is_nullableENS_6ColKeyE"]
pub extern "C" fn is_nullable(_t: *const u8, col_key: i64) -> bool {
    col_attrs(col_key) & ATTR_NULLABLE != 0
}

/// `size_t Table::get_index_in_group() const noexcept`
#[export_name = "_ZNK5realm5Table18get_index_in_groupEv"]
pub unsafe extern "C" fn get_index_in_group(t: *const u8) -> usize {
    let top = arr(t, TOP);
    if !top.is_attached() || top.parent().is_null() {
        return usize::MAX;
    }
    top.ndx_in_parent()
}

/// `ColKey Table::get_primary_key_column() const`
#[export_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
pub unsafe extern "C" fn get_primary_key_column(t: *const u8) -> i64 {
    rd(t, PRIMARY_KEY_COL)
}

/// `uint64_t Table::allocate_sequence_number()`
#[export_name = "_ZN5realm5Table24allocate_sequence_numberEv"]
pub unsafe extern "C-unwind" fn allocate_sequence_number(t: *mut u8) -> u64 {
    let rot = top_get(t, TOP_SEQUENCE_NUMBER);
    let sn = if is_tagged(rot) { tagged_int(rot) } else { 0 };
    arr(t, TOP).set(TOP_SEQUENCE_NUMBER, make_tagged(sn + 1));
    sn
}

/// `GlobalKey Table::allocate_object_id_squeezed()`
#[export_name = "_ZN5realm5Table27allocate_object_id_squeezedEv"]
pub unsafe extern "C-unwind" fn allocate_object_id_squeezed(t: *mut u8) -> GKey {
    let peer_id = get_sync_file_id(t);
    let sequence = allocate_sequence_number(t);
    GKey::new(peer_id, sequence)
}

/// `ObjKey Table::get_next_valid_key()`
#[export_name = "_ZN5realm5Table18get_next_valid_keyEv"]
pub unsafe extern "C-unwind" fn get_next_valid_key(t: *mut u8) -> i64 {
    loop {
        let key = allocate_sequence_number(t) as i64;
        if !tree_is_valid(t.add(CLUSTERS), key) {
            return key;
        }
    }
}

/// `bool Table::has_any_embedded_objects()`
#[export_name = "_ZN5realm5Table24has_any_embedded_objectsEv"]
pub unsafe extern "C-unwind" fn has_any_embedded_objects(t: *mut u8) -> bool {
    if rd::<u8>(t, HAS_ANY_EMBEDDED + 1) == 0 {
        wr::<u8>(t, HAS_ANY_EMBEDDED, 0);
        wr::<u8>(t, HAS_ANY_EMBEDDED + 1, 1);
        let v = *vec::<i64>(t, LEAF_NDX2COLKEY);
        let mut p = v.b;
        while p != v.e {
            let col_key = *p;
            p = p.add(1);
            if col_key == COLKEY_NULL || col_type(col_key) == COL_TYPE_BACKLINK {
                continue;
            }
            let target_table_key = super::columns::get_opposite_table_key(t, col_key);
            if target_table_key != TABLEKEY_NULL as u32 && col_type(col_key) == COL_TYPE_LINK {
                let target = get_table_unchecked(get_parent_group(t), target_table_key);
                if table_type(target) == TYPE_EMBEDDED {
                    wr::<u8>(t, HAS_ANY_EMBEDDED, 1);
                    break;
                }
            }
        }
    }
    rd::<u8>(t, HAS_ANY_EMBEDDED) != 0
}

// ---------------------------------------------------------------------------
// Creating objects
// ---------------------------------------------------------------------------

/// `Obj Table::create_object(ObjKey, const FieldValues&)`
#[export_name = "_ZN5realm5Table13create_objectENS_6ObjKeyERKNS_11FieldValuesE"]
pub unsafe extern "C-unwind" fn create_object(ret: *mut Obj, t: *mut u8, mut key: i64, values: *const u8) -> *mut Obj {
    if table_type(t) == TYPE_EMBEDDED {
        throw_illegal_operation_name(c"Explicit creation of embedded object not allowed in: %1", t);
    }
    if rd::<i64>(t, PRIMARY_KEY_COL) != COLKEY_NULL {
        throw_illegal_operation_name(c"Table has primary key: %1", t);
    }
    if key == NULL_KEY {
        let mut object_id = allocate_object_id_squeezed(t);
        key = object_id.local_key(get_sync_file_id(t));
        while tree_is_valid(t.add(CLUSTERS), key) {
            object_id = allocate_object_id_squeezed(t);
            key = object_id.local_key(get_sync_file_id(t));
        }
        let repl = get_repl(t);
        if !repl.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, GKey) = vslot(repl, VS_REPL_CREATE_OBJECT);
            f(repl, t, object_id);
        }
    }
    tree_insert(ret.cast(), t.add(CLUSTERS), key, values);
    ret
}
const NULL_KEY: i64 = -1;

/// `Obj Table::create_linked_object()`
#[export_name = "_ZN5realm5Table20create_linked_objectEv"]
pub unsafe extern "C-unwind" fn create_linked_object(ret: *mut Obj, t: *mut u8) -> *mut Obj {
    let object_id = allocate_object_id_squeezed(t);
    let key = object_id.local_key(get_sync_file_id(t));
    let repl = get_repl(t);
    if !repl.is_null() {
        crate::replication::create_linked_object(repl, t, key);
    }
    // m_clusters.insert(key, {}): an empty FieldValues temporary.
    let empty = OwnedVec::<FieldValue>::new();
    tree_insert(ret.cast(), t.add(CLUSTERS), key, (&raw const empty.0).cast());
    drop(empty);
    ret
}

/// `std::set<TableKey>::insert(key)` on `Group::m_tables_to_clear`.
unsafe fn tables_to_clear_insert(g: *mut u8, k: u32) {
    // _Rb_tree: compare at +0, header at +8, node count at +0x28.
    let header = g.add(L::Group_m_tables_to_clear + 8);
    let mut y = header;
    let mut x: *mut u8 = rd(header, 8);
    let mut comp = true;
    while !x.is_null() {
        y = x;
        comp = k < rd::<u32>(x, 0x20);
        x = if comp { rd(x, 0x10) } else { rd(x, 0x18) };
    }
    let mut j = y;
    if comp {
        if j == rd::<*mut u8>(header, 0x10) {
            // j == begin(): insert
        } else {
            j = rb_tree_decrement(j);
            if !(rd::<u32>(j, 0x20) < k) {
                return;
            }
        }
    } else if !(rd::<u32>(j, 0x20) < k) {
        return;
    }
    let insert_left = y == header || k < rd::<u32>(y, 0x20);
    let node = operator_new(0x28);
    wr::<u32>(node, 0x20, k);
    rb_tree_insert_and_rebalance(insert_left, node, y, header);
    let cnt: *mut usize = fld(header, 0x20);
    *cnt += 1;
}

/// `throw ObjectAlreadyExists(class_name, pk)`
#[cold]
unsafe fn throw_object_already_exists(class_name: StringData, pk: &Mixed) -> ! {
    throw_object_already_exists_in(PendingException::new(L::Exception_SIZE), class_name, pk)
}

/// `throw ObjectAlreadyExists(class_name, pk)` into an exception object
/// allocated by the caller: the C API allocates it before it evaluates the
/// constructor's arguments.
///
/// # Safety
/// `pe` holds an unconstructed exception object of `L::Exception_SIZE` bytes,
/// `class_name` points to readable bytes, and the caller's frames are
/// unwind-safe (`C-unwind`), because this throws a C++ exception.
#[cold]
pub(crate) unsafe fn throw_object_already_exists_in(pe: PendingException, class_name: StringData, pk: &Mixed) -> ! {
    use crate::exceptions::ObjectAlreadyExists as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let args = [p_sd(class_name), p_cb((pk as *const Mixed).cast(), print_mixed_cb)];
    let mut msg = crate::db::LocalString::format(
        c"Attempting to create an object of type '%1' with an existing primary key value '%2'",
        &args,
    );
    let e = pe.ptr();
    {
        let m = msg.bytes();
        crate::exceptions::runtime_error_c1(e, crate::error_codes::code::ObjectAlreadyExists, m.len(), m.as_ptr());
    }
    msg.destroy();
    *(e as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(T::TI.as_ptr().cast(), d1)
}

/// `SearchIndex::find_first(const Mixed&)`
pub(crate) unsafe fn index_find_first(index: *mut u8, v: &Mixed) -> i64 {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const Mixed) -> i64 = vslot(index, VS_SI_FIND_FIRST);
    f(index, v)
}

/// `Obj Table::create_object_with_primary_key(const Mixed&, FieldValues&&, UpdateMode, bool*)`
#[export_name = "_ZN5realm5Table30create_object_with_primary_keyERKNS_5MixedEONS_11FieldValuesENS0_10UpdateModeEPb"]
pub unsafe extern "C-unwind" fn create_object_with_primary_key(
    ret: *mut Obj,
    t: *mut u8,
    primary_key: *const Mixed,
    field_values: *mut Vec3<FieldValue>,
    mode: i32,
    did_create: *mut bool,
) -> *mut Obj {
    let pk = &*primary_key;
    let primary_key_col: i64 = rd(t, PRIMARY_KEY_COL);
    if table_type(t) == TYPE_EMBEDDED || primary_key_col == COLKEY_NULL {
        let n = get_name(t);
        throw_invalid_argument_fmt(crate::error_codes::code::UnexpectedPrimaryKey, c"Table has no primary key: %1", &[p_sd(n)]);
    }
    let ty = col_type(primary_key_col);
    let nullable = col_attrs(primary_key_col) & ATTR_NULLABLE != 0;
    if pk.m_type == 0 && !nullable {
        let n = crate::obj::table_name_to_class_name(get_name(t));
        throw_invalid_argument_fmt(
            crate::error_codes::code::PropertyNotNullable,
            c"Primary key for class %1 cannot be NULL",
            &[p_sd(n)],
        );
    }
    if !(pk.m_type == 0 && nullable) && pk.m_type as i32 - 1 != ty {
        let n = crate::obj::table_name_to_class_name(get_name(t));
        throw_invalid_argument_fmt(crate::error_codes::code::TypeMismatch, c"Wrong primary key type for class %1", &[p_sd(n)]);
    }
    if !did_create.is_null() {
        *did_create = false;
    }
    let index = (*vec::<*mut u8>(t, INDEX_ACCESSORS)).get(col_index(primary_key_col));
    let key = index_find_first(index, pk);
    if key != NULL_KEY {
        if mode == UPDATE_MODE_NEVER {
            throw_object_already_exists(get_class_name(t), pk);
        }
        *ret = tree_get(t.add(CLUSTERS), key);
        let fv = &*field_values;
        let mut p = fv.b;
        while p != fv.e {
            let val = &*p;
            if mode == UPDATE_MODE_ALL || !mixed_eq(&obj_get_any(ret, val.col_key), &val.value) {
                crate::obj::set::set_any(ret, val.col_key, val.value, (val.is_default) as u32);
            }
            p = p.add(1);
        }
        return ret;
    }

    let mut unres_key = NULL_KEY;
    let tomb: *mut u8 = rd(t, TOMBSTONES);
    if !tomb.is_null() {
        let mut object_id = GKey { lo: 0, hi: 0 };
        global_key_from_mixed(&mut object_id, *pk);
        let object_key = global_to_local_object_id_hashed(t, object_id);
        let k = unresolved(object_key);
        let obj = tree_try_get_obj(tomb, k);
        if obj.truthy() {
            let existing_pk_value = obj_get_any(&obj, primary_key_col);
            if mixed_eq(&existing_pk_value, pk) {
                unres_key = k;
            }
        }
    }

    let key = get_next_valid_key(t);
    let repl = get_repl(t);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, Mixed) = vslot(repl, VS_REPL_CREATE_OBJECT_WITH_PRIMARY_KEY);
        f(repl, t, key, *pk);
    }
    if !did_create.is_null() {
        *did_create = true;
    }
    crate::cluster::field_values_insert(field_values.cast(), primary_key_col, *pk, (false) as u32);
    tree_insert(ret.cast(), t.add(CLUSTERS), key, field_values.cast());

    if unres_key != NULL_KEY {
        let repl = get_repl(t);
        if !repl.is_null() {
            let logger = repl_would_log(repl, LOG_DEBUG);
            if !logger.is_null() {
                let cat = &raw const LOG_CATEGORY_OBJECT;
                if crate::db::would_log(logger, cat, LOG_DEBUG) {
                    let class_name = get_class_name(t);
                    let args = [p_sd(class_name), p_cb((&raw const unres_key).cast(), print_obj_key_cb)];
                    crate::db::logger_do_log(logger, cat, LOG_DEBUG, c"Cancel tombstone on '%1': %2", &args);
                }
            }
        }
        let tomb: *mut u8 = rd(t, TOMBSTONES);
        let mut tombstone = tree_get(tomb, unres_key);
        crate::obj::backlinks::assign_pk_and_backlinks(ret, &mut tombstone);
        if tree_is_valid(tomb, unres_key) {
            let mut state = CascadeState::new(MODE_NONE);
            tree_erase(tomb, unres_key, state.ptr());
        }
    }
    if table_type(t) == TYPE_TOP_LEVEL_ASYMMETRIC && !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*const u8) -> i32 = vslot(repl, VS_REPL_GET_HISTORY_TYPE);
        if f(repl) == HIST_SYNC_CLIENT {
            tables_to_clear_insert(get_parent_group(t), super::key(t));
        }
    }
    ret
}
pub(crate) const UPDATE_MODE_NEVER: i32 = 0;
pub(crate) const UPDATE_MODE_ALL: i32 = 2;

/// `ObjKey Table::find_primary_key(Mixed) const`
#[export_name = "_ZNK5realm5Table16find_primary_keyENS_5MixedE"]
pub unsafe extern "C-unwind" fn find_primary_key(t: *const u8, pk: Mixed) -> i64 {
    let primary_key_col: i64 = rd(t, PRIMARY_KEY_COL);
    let index = (*vec::<*mut u8>(t, INDEX_ACCESSORS)).get(col_index(primary_key_col));
    if !index.is_null() {
        return index_find_first(index, &pk);
    }
    let mut object_id = GKey { lo: 0, hi: 0 };
    global_key_from_mixed(&mut object_id, pk);
    let object_key = global_to_local_object_id_hashed(t, object_id);
    let obj = tree_try_get_obj(t.add(CLUSTERS), object_key);
    if obj.truthy() {
        let existing_pk_value = obj_get_any(&obj, primary_key_col);
        if mixed_eq(&existing_pk_value, &pk) {
            return object_key;
        }
    }
    NULL_KEY
}

/// `ObjKey Table::get_objkey_from_primary_key(const Mixed&)`
#[export_name = "_ZN5realm5Table27get_objkey_from_primary_keyERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn get_objkey_from_primary_key(t: *mut u8, pk: *const Mixed) -> i64 {
    let key = find_primary_key(t, *pk);
    if key != NULL_KEY {
        return key;
    }
    let mut object_id = GKey { lo: 0, hi: 0 };
    global_key_from_mixed(&mut object_id, *pk);
    let object_key = global_to_local_object_id_hashed(t, object_id);
    let mut o = Obj::null();
    get_or_create_tombstone(&mut o, t, object_key, rd(t, PRIMARY_KEY_COL), *pk);
    o.key
}

/// `GlobalKey Table::get_object_id(ObjKey) const`
#[export_name = "_ZNK5realm5Table13get_object_idENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn get_object_id(t: *const u8, key: i64) -> GKey {
    let col: i64 = rd(t, PRIMARY_KEY_COL);
    if col != COLKEY_NULL {
        let obj = tree_get(t.add(CLUSTERS), key);
        let val = obj_get_any(&obj, col);
        let mut g = GKey { lo: 0, hi: 0 };
        global_key_from_mixed(&mut g, val);
        g
    } else {
        GKey::from_squeezed(key, get_sync_file_id(t))
    }
}

/// `Obj Table::get_object_with_primary_key(Mixed) const`
#[export_name = "_ZNK5realm5Table27get_object_with_primary_keyENS_5MixedE"]
pub unsafe extern "C-unwind" fn get_object_with_primary_key(ret: *mut Obj, t: *const u8, pk: Mixed) -> *mut Obj {
    let primary_key_col: i64 = rd(t, PRIMARY_KEY_COL);
    let index = (*vec::<*mut u8>(t, INDEX_ACCESSORS)).get(col_index(primary_key_col));
    let k = index_find_first(index, &pk);
    *ret = if k != NULL_KEY { tree_get(t.add(CLUSTERS), k) } else { Obj::null() };
    ret
}

/// `Mixed Table::get_primary_key(ObjKey) const`
#[export_name = "_ZNK5realm5Table15get_primary_keyENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn get_primary_key(ret: *mut Mixed, t: *const u8, key: i64) -> *mut Mixed {
    let primary_key_col: i64 = rd(t, PRIMARY_KEY_COL);
    let tree = if key <= -2 { rd::<*const u8>(t, TOMBSTONES) } else { t.add(CLUSTERS) };
    let obj = tree_get(tree, key);
    *ret = obj_get_any(&obj, primary_key_col);
    ret
}

// ---------------------------------------------------------------------------
// Object id collision map
// ---------------------------------------------------------------------------

/// An `Array` accessor on the Rust stack.
struct LocalArray([u64; L::Array_SIZE / 8]);
impl LocalArray {
    unsafe fn new(alloc: *const u8) -> LocalArray {
        let mut a = LocalArray([0; L::Array_SIZE / 8]);
        let vt = (&raw const ARRAY_VTABLE).cast::<u8>();
        crate::abi::array::construct_array_at(a.0.as_mut_ptr().cast(), vt.add(0x10), vt.add(0x50), alloc);
        a
    }
    fn p(&mut self) -> ArrayPtr {
        ArrayPtr(self.0.as_mut_ptr().cast())
    }
}

/// `ObjKey Table::global_to_local_object_id_hashed(GlobalKey) const`
#[export_name = "_ZNK5realm5Table32global_to_local_object_id_hashedENS_9GlobalKeyE"]
pub unsafe extern "C-unwind" fn global_to_local_object_id_hashed(t: *const u8, object_id: GKey) -> i64 {
    let optimistic = (object_id.lo & 0x3fff_ffff_ffff_ffff) as i64;
    let collision_map_ref = top_get(t, TOP_COLLISION_MAP) as usize;
    if collision_map_ref != 0 {
        let alloc = arr(t, TOP).alloc_ptr();
        let mut cm = LocalArray::new(alloc);
        let collision_map = cm.p();
        collision_map.init_from_ref(collision_map_ref);
        let mut h = LocalArray::new(alloc);
        let hi = h.p();
        hi.init_from_ref(collision_map.get(S_COLLISION_MAP_HI) as usize);
        let found = hi.find_first(object_id.hi as i64, 0, usize::MAX);
        if found != usize::MAX && hi.get(found) as u64 == object_id.hi {
            let mut l = LocalArray::new(alloc);
            let lo = l.p();
            lo.init_from_ref(collision_map.get(S_COLLISION_MAP_LO) as usize);
            let candidate = lo.find_first(object_id.lo as i64, found, usize::MAX);
            if candidate != usize::MAX && hi.get(candidate) as u64 == object_id.hi {
                let mut li = LocalArray::new(alloc);
                let local_id = li.p();
                local_id.init_from_ref(collision_map.get(S_COLLISION_MAP_LOCAL_ID) as usize);
                return local_id.get(candidate);
            }
        }
    }
    optimistic
}

#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm5Array15lower_bound_intEl"]
    fn array_lower_bound_int(a: *const u8, v: i64) -> usize;
}

/// `ObjKey Table::allocate_local_id_after_hash_collision(GlobalKey, GlobalKey, ObjKey)`
#[export_name = "_ZN5realm5Table38allocate_local_id_after_hash_collisionENS_9GlobalKeyES1_NS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn allocate_local_id_after_hash_collision(
    t: *mut u8,
    incoming_id: GKey,
    colliding_id: GKey,
    colliding_local_id: i64,
) -> i64 {
    let alloc = arr(t, TOP).alloc_ptr();
    let mut cm = LocalArray::new(alloc);
    let mut h = LocalArray::new(alloc);
    let mut l = LocalArray::new(alloc);
    let mut li = LocalArray::new(alloc);
    let (collision_map, hi, lo, local_id) = (cm.p(), h.p(), l.p(), li.p());
    collision_map.set_parent(arr(t, TOP).as_array_parent(), TOP_COLLISION_MAP);
    hi.set_parent(collision_map.as_array_parent(), S_COLLISION_MAP_HI);
    lo.set_parent(collision_map.as_array_parent(), S_COLLISION_MAP_LO);
    local_id.set_parent(collision_map.as_array_parent(), S_COLLISION_MAP_LOCAL_ID);

    let collision_map_ref = top_get(t, TOP_COLLISION_MAP) as usize;
    if collision_map_ref != 0 {
        collision_map.init_from_parent();
    } else {
        let mem = crate::abi::array::create_static(L::NodeHeader_type_HasRefs, false, L::NodeHeader_wtype_Bits, 0, 0, alloc);
        collision_map.init_from_mem(mem);
        collision_map.update_parent();
        let mk = || crate::abi::array::create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, 0, 0, alloc).r#ref;
        let lo_ref = mk();
        let hi_ref = mk();
        let local_id_ref = mk();
        collision_map.add(lo_ref as i64);
        collision_map.add(hi_ref as i64);
        collision_map.add(local_id_ref as i64);
    }
    hi.init_from_parent();
    lo.init_from_parent();
    local_id.init_from_parent();
    let mut num_entries = hi.size();

    let mut insert_collision = |object_id: GKey, new_local_id: i64| {
        let mut i = array_lower_bound_int(hi.0, object_id.hi as i64);
        while i < num_entries && hi.get(i) as u64 == object_id.hi && (lo.get(i) as u64) < object_id.lo {
            i += 1;
        }
        if i != num_entries {
            let existing = GKey::new(hi.get(i) as u64, lo.get(i) as u64);
            if existing == object_id {
                return;
            }
        }
        hi.insert(i, object_id.hi as i64);
        lo.insert(i, object_id.lo as i64);
        local_id.insert(i, new_local_id);
        num_entries += 1;
    };

    let sequence_number_for_local_id = allocate_sequence_number(t);
    let new_local_id = (0x4000_0000_0000_0000u64 | sequence_number_for_local_id) as i64;
    insert_collision(incoming_id, new_local_id);
    insert_collision(colliding_id, colliding_local_id);
    new_local_id
}

/// `void Table::ensure_graveyard()`
#[export_name = "_ZN5realm5Table16ensure_graveyardEv"]
pub unsafe extern "C-unwind" fn ensure_graveyard(t: *mut u8) {
    if !rd::<*mut u8>(t, TOMBSTONES).is_null() {
        return;
    }
    let top = arr(t, TOP);
    while top.size() < TOP_TOMBSTONES {
        top.add(0);
    }
    let mem = crate::cluster::create_empty_cluster(t);
    top.set_as_ref(TOP_TOMBSTONES, mem.r#ref);
    let tomb = operator_new(super::columns::CLUSTER_TREE_SIZE);
    let g = DeleteGuard::new(tomb, super::columns::CLUSTER_TREE_SIZE);
    cluster_tree_c1(tomb, t, t, TOP_TOMBSTONES);
    g.release();
    wr(t, TOMBSTONES, tomb);
    crate::cluster_tree::tree_init_from_parent(tomb);
    let v = *vec::<i64>(t, LEAF_NDX2COLKEY);
    let mut p = v.b;
    while p != v.e {
        let col = *p;
        p = p.add(1);
        if col == COLKEY_NULL {
            continue;
        }
        super::columns::tree_insert_column(tomb, col);
    }
}

/// `Obj Table::get_or_create_tombstone(ObjKey, ColKey, Mixed)`
#[export_name = "_ZN5realm5Table23get_or_create_tombstoneENS_6ObjKeyENS_6ColKeyENS_5MixedE"]
pub unsafe extern "C-unwind" fn get_or_create_tombstone(ret: *mut Obj, t: *mut u8, key: i64, pk_col: i64, pk_val: Mixed) -> *mut Obj {
    let unres_key = unresolved(key);
    ensure_graveyard(t);
    let tomb: *mut u8 = rd(t, TOMBSTONES);
    let tombstone = tree_try_get_obj(tomb, unres_key);
    if tombstone.truthy() {
        if pk_col != COLKEY_NULL {
            let existing_pk_value = obj_get_any(&tombstone, pk_col);
            if !mixed_eq(&existing_pk_value, &pk_val) {
                let mut a = GKey { lo: 0, hi: 0 };
                global_key_from_mixed(&mut a, pk_val);
                let mut b = GKey { lo: 0, hi: 0 };
                global_key_from_mixed(&mut b, existing_pk_value);
                let key = allocate_local_id_after_hash_collision(t, a, b, key);
                return get_or_create_tombstone(ret, t, key, pk_col, pk_val);
            }
        }
        *ret = tombstone;
        return ret;
    }
    let repl = get_repl(t);
    if !repl.is_null() {
        let logger = repl_would_log(repl, LOG_DEBUG);
        if !logger.is_null() {
            let cat = &raw const LOG_CATEGORY_OBJECT;
            if crate::db::would_log(logger, cat, LOG_DEBUG) {
                let class_name = get_class_name(t);
                let mut uk = unres_key;
                let mut pv = pk_val;
                logger_do_log_sd_mixed_key(
                    logger,
                    cat,
                    LOG_DEBUG,
                    c"Create tombstone for object '%1' with primary key %2 : %3".as_ptr().cast(),
                    &class_name,
                    &mut pv,
                    &mut uk,
                );
            }
        }
    }
    // m_tombstones->insert(unres_key, {{pk_col, pk_val}})
    let mut fv = OwnedVec::<FieldValue>::new();
    fv.0.reserve(1);
    fv.0.push(FieldValue::new(pk_col, pk_val, false));
    tree_insert(ret.cast(), tomb, unres_key, (&raw const fv.0).cast());
    drop(fv);
    ret
}

/// `void Table::free_local_id_after_hash_collision(ObjKey)`
#[export_name = "_ZN5realm5Table34free_local_id_after_hash_collisionENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn free_local_id_after_hash_collision(t: *mut u8, mut key: i64) {
    let collision_map_ref = top_get(t, TOP_COLLISION_MAP) as usize;
    if collision_map_ref == 0 {
        return;
    }
    if key <= -2 {
        key = unresolved(key);
    }
    let mut cm = LocalArray::new(t);
    let mut li = LocalArray::new(t);
    let (collision_map, local_id) = (cm.p(), li.p());
    collision_map.set_parent(arr(t, TOP).as_array_parent(), TOP_COLLISION_MAP);
    local_id.set_parent(collision_map.as_array_parent(), S_COLLISION_MAP_LOCAL_ID);
    collision_map.init_from_ref(collision_map_ref);
    local_id.init_from_parent();
    let ndx = local_id.find_first(key, 0, usize::MAX);
    if ndx != usize::MAX {
        let mut h = LocalArray::new(t);
        let mut l = LocalArray::new(t);
        let (hi, lo) = (h.p(), l.p());
        hi.set_parent(collision_map.as_array_parent(), S_COLLISION_MAP_HI);
        lo.set_parent(collision_map.as_array_parent(), S_COLLISION_MAP_LO);
        hi.init_from_parent();
        lo.init_from_parent();
        array_erase(hi.0, ndx);
        array_erase(lo.0, ndx);
        array_erase(local_id.0, ndx);
        if hi.size() == 0 {
            free_collision_table(t);
        }
    }
}

#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZN5realm5Array5eraseEm"]
    fn array_erase_sym(a: *mut u8, ndx: usize);
}
/// `Array::erase(size_t)`
unsafe fn array_erase(a: *mut u8, ndx: usize) {
    ArrayPtr(a).erase(ndx);
    let _ = array_erase_sym as unsafe extern "C-unwind" fn(*mut u8, usize);
}

/// `void Table::free_collision_table()`
#[export_name = "_ZN5realm5Table20free_collision_tableEv"]
pub unsafe extern "C-unwind" fn free_collision_table(t: *mut u8) {
    let collision_map_ref = top_get(t, TOP_COLLISION_MAP) as usize;
    if collision_map_ref != 0 {
        crate::abi::array::destroy_deep_ref(collision_map_ref, t);
        arr(t, TOP).set(TOP_COLLISION_MAP, 0);
    }
}

// ---------------------------------------------------------------------------
// Removing objects
// ---------------------------------------------------------------------------

/// `void Table::remove_object(ObjKey)`
#[export_name = "_ZN5realm5Table13remove_objectENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn remove_object(t: *mut u8, key: i64) {
    let g = get_parent_group(t);
    if has_any_embedded_objects(t) || (!g.is_null() && has_cascade_notification_handler(g)) {
        let mut state = cascade(MODE_STRONG, g);
        cs_deleted(&mut state).push(KeyPair { table: super::key(t), _pad: 0, key });
        tree_nullify_incoming_links(t.add(CLUSTERS), key, state.ptr());
        super::columns::remove_recursive(t, state.ptr());
    } else {
        let mut state = cascade(MODE_NONE, g);
        if !g.is_null() {
            tree_nullify_incoming_links(t.add(CLUSTERS), key, state.ptr());
        }
        tree_erase(t.add(CLUSTERS), key, state.ptr());
    }
}

/// `ObjKey Table::invalidate_object(ObjKey)`
#[export_name = "_ZN5realm5Table17invalidate_objectENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn invalidate_object(t: *mut u8, key: i64) -> i64 {
    if table_type(t) == TYPE_EMBEDDED {
        throw_illegal_operation(b"Deletion of embedded object not allowed");
    }
    let mut tombstone = Obj::null();
    let mut obj = tree_get(t.add(CLUSTERS), key);
    if crate::obj::backlinks::has_backlinks(&obj, (false) as u32) {
        let primary_key_col: i64 = rd(t, PRIMARY_KEY_COL);
        if primary_key_col != COLKEY_NULL {
            let pk = obj_get_any(&obj, primary_key_col);
            let mut object_id = GKey { lo: 0, hi: 0 };
            global_key_from_mixed(&mut object_id, pk);
            let unres_key = global_to_local_object_id_hashed(t, object_id);
            get_or_create_tombstone(&mut tombstone, t, unres_key, primary_key_col, pk);
        } else {
            get_or_create_tombstone(&mut tombstone, t, key, COLKEY_NULL, MIXED_NULL);
        }
        crate::obj::backlinks::assign_pk_and_backlinks(&mut tombstone, &mut obj);
    }
    remove_object(t, key);
    tombstone.key
}

/// `void Table::batch_erase_objects(std::vector<ObjKey>&)`
#[export_name = "_ZN5realm5Table19batch_erase_objectsERSt6vectorINS_6ObjKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn batch_erase_objects(t: *mut u8, keys: *mut Vec3<i64>) {
    let g = get_parent_group(t);
    let maybe_has_incoming_links = !g.is_null() && table_type(t) != TYPE_TOP_LEVEL_ASYMMETRIC;
    let ks = &mut *keys;
    if has_any_embedded_objects(t) || (!g.is_null() && has_cascade_notification_handler(g)) {
        let mut state = cascade(MODE_STRONG, g);
        for i in 0..ks.len() {
            let k = ks.get(i);
            cs_deleted(&mut state).push(KeyPair { table: super::key(t), _pad: 0, key: k });
        }
        if maybe_has_incoming_links {
            super::columns::nullify_links(t, state.ptr());
        }
        super::columns::remove_recursive(t, state.ptr());
    } else {
        let mut state = cascade(MODE_NONE, g);
        for i in 0..ks.len() {
            let k = ks.get(i);
            if maybe_has_incoming_links {
                tree_nullify_incoming_links(t.add(CLUSTERS), k, state.ptr());
            }
            tree_erase(t.add(CLUSTERS), k, state.ptr());
        }
    }
    ks.clear();
}

/// `void Table::batch_erase_rows(const KeyColumn&)`
#[export_name = "_ZN5realm5Table16batch_erase_rowsERKNS_9BPlusTreeINS_6ObjKeyEEE"]
pub unsafe extern "C-unwind" fn batch_erase_rows(t: *mut u8, keys: *const u8) {
    let num_objs: usize = rd(keys, L::BPlusTreeBase_m_size);
    let mut v = OwnedVec::<i64>::new();
    v.0.reserve(num_objs);
    for i in 0..num_objs {
        let key = bptree_objkey_get(keys, i);
        if key != NULL_KEY && tree_is_valid(t.add(CLUSTERS), key) {
            v.0.push(key);
        }
    }
    // std::sort, then erase(unique(...), end())
    let s: &mut [i64] = if v.0.len() == 0 { &mut [] } else { core::slice::from_raw_parts_mut(v.0.b, v.0.len()) };
    s.sort_unstable();
    let mut w = 0usize;
    for r in 0..s.len() {
        if w == 0 || s[w - 1] != s[r] {
            s[w] = s[r];
            w += 1;
        }
    }
    v.0.e = v.0.b.add(w);
    batch_erase_objects(t, &mut v.0);
    drop(v);
}

#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm9BPlusTreeINS_6ObjKeyEE3getEm"]
    fn bptree_objkey_get(tree: *const u8, n: usize) -> i64;
}

/// `void Table::clear()`
#[export_name = "_ZN5realm5Table5clearEv"]
pub unsafe extern "C-unwind" fn clear(t: *mut u8) {
    let mut state = cascade(MODE_STRONG, get_parent_group(t));
    tree_clear(t.add(CLUSTERS), state.ptr());
    free_collision_table(t);
    drop(state);
}

/// `Table::Iterator Table::begin() const`
#[export_name = "_ZNK5realm5Table5beginEv"]
pub unsafe extern "C-unwind" fn begin(ret: *mut u8, t: *const u8) -> *mut u8 {
    crate::cluster_tree::iterator_c1(ret, t.add(CLUSTERS).cast_mut(), 0);
    ret
}
/// `Table::Iterator Table::end() const`
#[export_name = "_ZNK5realm5Table3endEv"]
pub unsafe extern "C-unwind" fn end(ret: *mut u8, t: *const u8) -> *mut u8 {
    crate::cluster_tree::iterator_c1(ret, t.add(CLUSTERS).cast_mut(), size(t));
    ret
}

// ---------------------------------------------------------------------------
// Primary key column
// ---------------------------------------------------------------------------

/// `void Table::do_set_primary_key_column(ColKey)`
#[export_name = "_ZN5realm5Table25do_set_primary_key_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn do_set_primary_key_column(t: *mut u8, col_key: i64) {
    if col_key != COLKEY_NULL {
        let spec_ndx = leaf_ndx2spec_ndx(t, col_index(col_key));
        if spec_column_attr(t, spec_ndx) & ATTR_FULLTEXT_INDEXED != 0 {
            throw_invalid_column_key(b"primary key cannot have a full text index");
        }
    }
    let pk: i64 = rd(t, PRIMARY_KEY_COL);
    if pk != COLKEY_NULL {
        let spec_ndx = leaf_ndx2spec_ndx(t, col_index(pk));
        if spec_column_attr(t, spec_ndx) & ATTR_INDEXED == 0 {
            remove_search_index(t, pk);
        }
    }
    if col_key != COLKEY_NULL {
        arr(t, TOP).set(TOP_PK_COL, make_tagged(col_key as u64));
        do_add_search_index(t, col_key, super::index::INDEX_GENERAL);
    } else {
        arr(t, TOP).set(TOP_PK_COL, 0);
    }
    wr(t, PRIMARY_KEY_COL, col_key);
}

/// `void Table::set_primary_key_column(ColKey)`
#[export_name = "_ZN5realm5Table22set_primary_key_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn set_primary_key_column(t: *mut u8, col_key: i64) {
    if col_key == rd::<i64>(t, PRIMARY_KEY_COL) {
        return;
    }
    let repl = get_repl(t);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*const u8) -> i32 = vslot(repl, VS_REPL_GET_HISTORY_TYPE);
        if f(repl) == HIST_SYNC_CLIENT {
            let n = get_name(t);
            throw_runtime_error_fmt(
                crate::error_codes::code::BrokenInvariant,
                c"Cannot change primary key property in '%1' when realm is synchronized",
                &[p_sd(n)],
            );
        }
    }
    if col_key < 0 {
        super::columns::assert_release_failed(b"Assertion failed: col_key.value >= 0\0", 2909);
    }
    if col_key != COLKEY_NULL {
        check_column(t, col_key);
        validate_column_is_unique(t, col_key);
    }
    do_set_primary_key_column(t, col_key);
}

/// `throw RuntimeError(code, util::format(fmt, args...))`
#[cold]
pub(crate) unsafe fn throw_runtime_error_fmt(code: i32, fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    use crate::exceptions::RuntimeError as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let mut msg = crate::db::LocalString::format(fmt, args);
    let e = pe.ptr();
    {
        let m = msg.bytes();
        crate::exceptions::runtime_error_c1(e, code, m.len(), m.as_ptr());
    }
    msg.destroy();
    *(e as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(T::TI.as_ptr().cast(), d1)
}

/// `throw LogicError(code, util::format(fmt, args...))`
#[cold]
pub(crate) unsafe fn throw_logic_error_fmt(code: i32, fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    use crate::exceptions::LogicError as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let mut msg = crate::db::LocalString::format(fmt, args);
    let e = pe.ptr();
    {
        let m = msg.bytes();
        crate::exceptions::logic_error_c1(e, code, m.len(), m.as_ptr());
    }
    msg.destroy();
    *(e as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(T::TI.as_ptr().cast(), d1)
}

/// `bool Table::contains_unique_values(ColKey) const`
#[export_name = "_ZNK5realm5Table22contains_unique_valuesENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn contains_unique_values(t: *const u8, col: i64) -> bool {
    if super::index::search_index_type(t, col) == super::index::INDEX_GENERAL {
        let search_index = super::index::get_search_index(t, col);
        let f: unsafe extern "C-unwind" fn(*const u8) -> bool = vslot(search_index, VS_SI_HAS_DUPLICATE_VALUES);
        return !f(search_index);
    }
    // TableView tv = where().find_all(); tv.distinct(col);
    let mut q = crate::cxx::CxxObj::<{ L::Query_SIZE / 8 }>::new();
    query_c1(q.ptr(), rd::<TRef>(t, OWN_REF), core::ptr::null_mut());
    q.constructed(query_d1_shim);
    let mut tv = crate::cxx::CxxObj::<{ L::TableView_SIZE / 8 }>::new();
    query_find_all(tv.ptr(), q.ptr(), usize::MAX);
    tv.constructed(table_view_d1_shim);
    q.destroy();
    crate::table_view::table_view_distinct_col(tv.ptr(), col);
    let kv = tv.ptr().add(L::TableView_m_key_values);
    let n = (crate::table_view::vend(kv) as usize - crate::table_view::vbegin(kv) as usize) / 8;
    let r = n == size(t);
    tv.destroy();
    r
}
unsafe fn query_d1_shim(p: *mut u8) {
    query_d1(p)
}
unsafe fn table_view_d1_shim(p: *mut u8) {
    table_view_d1(p)
}

/// `void Table::validate_column_is_unique(ColKey) const`
#[export_name = "_ZNK5realm5Table25validate_column_is_uniqueENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn validate_column_is_unique(t: *const u8, col: i64) {
    if !contains_unique_values(t, col) {
        use crate::exceptions::MigrationFailed as T;
        unsafe extern "C" fn d1(p: *mut u8) {
            T::d1(p)
        }
        let pe = PendingException::new(L::Exception_SIZE);
        // GCC evaluates the format arguments right to left.
        let col_name = super::index::get_column_name(t, col);
        let class_name = get_class_name(t);
        let mut msg = crate::db::LocalString::format(
            c"Primary key property '%1.%2' has duplicate values after migration.",
            &[p_sd(class_name), p_sd(col_name)],
        );
        let e = pe.ptr();
        {
            let m = msg.bytes();
            crate::exceptions::logic_error_c1(e, crate::error_codes::code::MigrationFailed, m.len(), m.as_ptr());
        }
        msg.destroy();
        *(e as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}

/// `void Table::validate_primary_column()`
#[export_name = "_ZN5realm5Table23validate_primary_columnEv"]
pub unsafe extern "C-unwind" fn validate_primary_column(t: *mut u8) {
    let col: i64 = rd(t, PRIMARY_KEY_COL);
    if col != COLKEY_NULL {
        validate_column_is_unique(t, col);
    }
}

// ---------------------------------------------------------------------------
// Backlinks
// ---------------------------------------------------------------------------

/// `std::optional<BacklinkOrigin>` {ConstTableRef, ColKey; engaged} (32 bytes).
#[repr(C)]
pub(crate) struct OptBacklinkOrigin {
    table: TRef,
    col: i64,
    engaged: bool,
    _pad: [u8; 7],
}
const _: () = assert!(core::mem::size_of::<OptBacklinkOrigin>() == 32);

/// `std::optional<BacklinkOrigin> Table::find_backlink_origin(ColKey) const noexcept`
#[export_name = "_ZNK5realm5Table20find_backlink_originENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn find_backlink_origin(ret: *mut OptBacklinkOrigin, t: *const u8, backlink_col: i64) -> *mut OptBacklinkOrigin {
    let linked_table_key = super::columns::get_opposite_table_key(t, backlink_col);
    let linked_column_key = get_opposite_column(t, backlink_col);
    if linked_table_key == super::key(t) {
        *ret = OptBacklinkOrigin { table: rd(t, OWN_REF), col: linked_column_key, engaged: true, _pad: [0; 7] };
        return ret;
    }
    let g = get_parent_group(t);
    if !g.is_null() {
        // try { group->get_table(key) } catch (...) {}
        let mut r = TRef { ptr: core::ptr::null_mut(), ver: 0 };
        let caught = crate::cxx::try_catch_all(|| {
            let tr = crate::transaction::group_get_table(g, linked_table_key);
            r = TRef { ptr: tr.table, ver: tr.version };
        });
        if !caught {
            *ret = OptBacklinkOrigin { table: r, col: linked_column_key, engaged: true, _pad: [0; 7] };
            return ret;
        }
    }
    (*ret).engaged = false;
    ret
}

// The cascade link vector type is shared with columns.rs.
const _: () = assert!(core::mem::size_of::<CsLink>() == 40);

// ---------------------------------------------------------------------------
// Global keys, bulk creation, recursive removal
// ---------------------------------------------------------------------------

crate::cxx::try_catch_type!(realm_rs_table_catch_key_already_used, "_ZTIN5realm14KeyAlreadyUsedE");
extern "C-unwind" {
    fn realm_rs_table_catch_key_already_used(f: unsafe extern "C-unwind" fn(*mut u8), data: *mut u8) -> bool;
}
/// `try { f(); } catch (const KeyAlreadyUsed&) { return true; }`
fn try_catch_key_already_used<F: FnOnce()>(f: F) -> bool {
    unsafe extern "C-unwind" fn trampoline<F: FnOnce()>(data: *mut u8) {
        let f = (*(data as *mut Option<F>)).take().unwrap();
        f()
    }
    let mut slot = Some(f);
    unsafe { realm_rs_table_catch_key_already_used(trampoline::<F>, (&raw mut slot).cast()) }
}

/// `Obj Table::create_object(GlobalKey, const FieldValues&)`
#[export_name = "_ZN5realm5Table13create_objectENS_9GlobalKeyERKNS_11FieldValuesE"]
pub unsafe extern "C-unwind" fn create_object_gk(ret: *mut Obj, t: *mut u8, object_id: GKey, values: *const u8) -> *mut Obj {
    if table_type(t) == TYPE_EMBEDDED {
        throw_illegal_operation_name(c"Explicit creation of embedded object not allowed in: %1", t);
    }
    if rd::<i64>(t, PRIMARY_KEY_COL) != COLKEY_NULL {
        throw_illegal_operation_name(c"Table has primary key: %1", t);
    }
    let key = object_id.local_key(get_sync_file_id(t));
    let repl = get_repl(t);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, GKey) = vslot(repl, VS_REPL_CREATE_OBJECT);
        f(repl, t, object_id);
    }
    let caught = try_catch_key_already_used(|| {
        tree_insert(ret.cast(), t.add(CLUSTERS), key, values);
        let tomb: *mut u8 = rd(t, TOMBSTONES);
        let unres_key = unresolved(key);
        if !tomb.is_null() && tree_is_valid(tomb, unres_key) {
            let mut tombstone = tree_get(tomb, unres_key);
            crate::obj::backlinks::assign_pk_and_backlinks(ret, &mut tombstone);
            if tree_is_valid(tomb, unres_key) {
                let mut state = CascadeState::new(MODE_NONE);
                tree_erase(tomb, unres_key, state.ptr());
            }
        }
    });
    if caught {
        *ret = tree_get(t.add(CLUSTERS), key);
    }
    ret
}

/// `ObjKey Table::get_objkey_from_global_key(GlobalKey)`
#[export_name = "_ZN5realm5Table26get_objkey_from_global_keyENS_9GlobalKeyE"]
pub unsafe extern "C-unwind" fn get_objkey_from_global_key(t: *mut u8, global_key: GKey) -> i64 {
    let object_key = global_key.local_key(get_sync_file_id(t));
    if tree_is_valid(t.add(CLUSTERS), object_key) {
        return object_key;
    }
    let mut tombstone = Obj::null();
    get_or_create_tombstone(&mut tombstone, t, object_key, COLKEY_NULL, MIXED_NULL);
    tombstone.key
}

/// `ObjKey Table::get_objkey(GlobalKey) const`
#[export_name = "_ZNK5realm5Table10get_objkeyENS_9GlobalKeyE"]
pub unsafe extern "C-unwind" fn get_objkey(t: *const u8, global_key: GKey) -> i64 {
    let mut key = NULL_KEY;
    let max = u32::MAX as u64;
    if global_key.hi <= max && global_key.lo <= max {
        key = global_key.local_key(get_sync_file_id(t));
    }
    if key != NULL_KEY && !tree_is_valid(t.add(CLUSTERS), key) {
        key = NULL_KEY;
    }
    key
}

/// `void Table::create_objects(size_t, std::vector<ObjKey>&)`
#[export_name = "_ZN5realm5Table14create_objectsEmRSt6vectorINS_6ObjKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn create_objects_n(t: *mut u8, mut number: usize, keys: *mut Vec3<i64>) {
    while number != 0 {
        number -= 1;
        let mut obj = Obj::null();
        {
            // create_object(ObjKey{}, FieldValues{}): an empty temporary.
            let empty = OwnedVec::<FieldValue>::new();
            create_object(&mut obj, t, NULL_KEY, (&raw const empty.0).cast());
        }
        (*keys).push(obj.key);
    }
}

/// `void Table::create_objects(const std::vector<ObjKey>&)`
#[export_name = "_ZN5realm5Table14create_objectsERKSt6vectorINS_6ObjKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn create_objects_keys(t: *mut u8, keys: *const Vec3<i64>) {
    let v = *keys;
    let mut p = v.b;
    while p != v.e {
        let k = *p;
        p = p.add(1);
        let mut obj = Obj::null();
        let empty = OwnedVec::<FieldValue>::new();
        create_object(&mut obj, t, k, (&raw const empty.0).cast());
    }
}

/// `void Table::remove_object_recursive(ObjKey)`
#[export_name = "_ZN5realm5Table23remove_object_recursiveENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn remove_object_recursive(t: *mut u8, key: i64) {
    let table_ndx = get_index_in_group(t);
    if table_ndx != usize::MAX {
        let mut state = cascade(crate::obj::MODE_ALL, get_parent_group(t));
        cs_deleted(&mut state).push(KeyPair { table: super::key(t), _pad: 0, key });
        super::columns::nullify_links(t, state.ptr());
        super::columns::remove_recursive(t, state.ptr());
    } else {
        let mut state = CascadeState::new(MODE_NONE);
        tree_erase(t.add(CLUSTERS), key, state.ptr());
    }
}

/// `ClusterNode::dump_objects(int64_t key_offset, std::string lead) const`
const VS_NODE_DUMP_OBJECTS: usize = 0xd0;
const TREE_ROOT: usize = 0x20;

/// `ClusterTree::dump_objects()`: `m_root->dump_objects(0, "")`, the
/// by-value string a caller-owned temporary.
unsafe fn tree_dump_objects(tree: *mut u8) {
    let root: *mut u8 = rd(tree, TREE_ROOT);
    let mut s = [0u64; 4];
    let sp = s.as_mut_ptr().cast::<u8>();
    wr(sp, 0, sp.add(16));
    let f: unsafe extern "C-unwind" fn(*mut u8, i64, *mut u8) = vslot(root, VS_NODE_DUMP_OBJECTS);
    struct Dispose(*mut u8);
    impl Drop for Dispose {
        fn drop(&mut self) {
            unsafe { crate::unicode::std_string_dispose(self.0) }
        }
    }
    let _d = Dispose(sp);
    f(root, 0, sp);
}

/// `void Table::dump_objects()`
#[export_name = "_ZN5realm5Table12dump_objectsEv"]
pub unsafe extern "C-unwind" fn dump_objects(t: *mut u8) {
    tree_dump_objects(t.add(CLUSTERS));
    let tomb: *mut u8 = rd(t, TOMBSTONES);
    if !tomb.is_null() && rd::<usize>(tomb, L::ClusterTree_m_size) != 0 {
        tree_dump_objects(tomb);
    }
}

impl OptBacklinkOrigin {
    /// `BacklinkOrigin ret;` (disengaged)
    pub(crate) fn clear(&mut self) {
        self.engaged = false;
    }
    /// `ret = BacklinkOrigin{{table, col}};`
    pub(crate) fn set(&mut self, table: TRef, col: i64) {
        *self = OptBacklinkOrigin { table, col, engaged: true, _pad: [0; 7] };
    }
}
