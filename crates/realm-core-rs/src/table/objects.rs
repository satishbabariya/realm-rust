//! Objects: creation (plain, linked, with primary key), removal, tombstones,
//! the object-id collision map, primary key columns, and the small
//! accessors that go with them.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};

use super::columns::{
    get_opposite_column, get_opposite_table_key, nullify_links, remove_recursive, terminate, throw_illegal,
};
use super::index::{
    do_add_search_index, remove_search_index, search_index_type, throw_fulltext_primary_key, INDEX_GENERAL,
};
use super::misc::{text, throw_illegal_operation};
use super::*;
use crate::bpt::Tree;
use crate::lst::key::KeyE;
use crate::abi::array::{create_static, destroy_deep_ref, LocalArray};
use crate::cluster_tree::handle::FieldValue;
use crate::cxx::PendingException;
use crate::error_codes::code;
use crate::global_key::GlobalKey;
use crate::libstdcxx::LocalVec;
use crate::obj::{key_unresolved, CascadeState, Obj, MODE_ALL, MODE_NONE, MODE_STRONG, NULL_KEY};
use crate::throw::{throw_format, throw_format_in, Class};
use crate::to_string::OStream;
use crate::types::{Mixed, ObjectKeys, Printable};

// The slots of the collision map: three arrays with an element for each object in it.
const COLLISION_MAP_LO: usize = 0;
const COLLISION_MAP_HI: usize = 1;
const COLLISION_MAP_LOCAL_ID: usize = 2;

// `UpdateMode`
pub(crate) const UPDATE_MODE_NEVER: i32 = 0;
pub(crate) const UPDATE_MODE_ALL: i32 = 2;

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// `Mixed::operator==`
fn mixed_eq(a: &Mixed, b: &Mixed) -> bool {
    // SAFETY: strings in values of live objects, and those of the caller, can be read.
    unsafe { crate::mixed::compare(a, b) == 0 }
}

/// `ObjKey::get_unresolved()`: the key of the tombstone of an object, or the reverse.
pub(crate) fn unresolved(key: i64) -> i64 {
    -2 - key
}

/// `GlobalKey(primary_key)`
fn global_key(primary_key: &Mixed) -> GlobalKey {
    // SAFETY: a string in it is that of a live object, or of the caller.
    unsafe { GlobalKey::from_mixed(primary_key) } // Throws
}

/// `Printable(const Mixed&)`
fn print_mixed(value: &Mixed) -> Printable {
    /// # Safety
    /// `out` must be a constructed stream, and `value` a readable `Mixed`.
    unsafe extern "C-unwind" fn print(out: *mut Ostream, value: *const u8) {
        // SAFETY: same contract.
        unsafe { crate::mixed::ostream_mixed(out, value.cast()) }; // Throws
    }
    Printable::callback((&raw const *value).cast(), print)
}

/// `Printable(const ObjKey&)`
fn print_obj_key(key: &i64) -> Printable {
    /// # Safety
    /// `out` must be a constructed stream, and `key` readable.
    unsafe extern "C-unwind" fn print(out: *mut Ostream, key: *const u8) {
        // SAFETY: same contract.
        let (out, key) = unsafe { (OStream::from_raw(out), *key.cast::<i64>()) };
        out.write(b"ObjKey(").long(key).write(b")"); // Throws
    }
    Printable::callback((&raw const *key).cast(), print)
}

/// `void Logger::do_log<StringData, Mixed&, ObjKey&>(const LogCategory&, Level, const char*, ...)`
///
/// # Safety
/// `logger` and `category` must be live, `fmt` a string that ends with a zero, and the arguments
/// readable.
#[export_name = "_ZN5realm4util6Logger6do_logIJNS_10StringDataERNS_5MixedERNS_6ObjKeyEEEEvRKNS0_11LogCategoryENS8_5LevelEPKcDpOT_"]
pub unsafe extern "C-unwind" fn logger_do_log_sd_mixed_key(
    logger: *mut u8,
    category: *const u8,
    level: i32,
    fmt: *const c_char,
    a: &StringData,
    b: &Mixed,
    c: &i64,
) {
    let args = [text(*a), print_mixed(b), print_obj_key(c)];
    // SAFETY: same contract.
    unsafe { crate::db::logger_do_log(logger, category, level, CStr::from_ptr(fmt), &args) } // Throws
}

impl Table {
    /// `get_sync_file_id()`
    fn sync_file_id(&self) -> u64 {
        self.parent_group().map_or(0, Group::sync_file_id)
    }

    /// Whether removing an object can remove others, or has to be told to a handler.
    fn removal_cascades(&self) -> bool {
        has_any_embedded_objects(self) || self.parent_group().is_some_and(Group::has_cascade_handler)
    }

    /// The state of a cascade that starts in this table.
    fn cascade(&self, mode: i32) -> CascadeState {
        CascadeState::with_group(mode, self.parent_group())
    }
}

// ---------------------------------------------------------------------------
// Names and state
// ---------------------------------------------------------------------------

/// `StringData Table::get_name() const noexcept`
#[export_name = "_ZNK5realm5Table8get_nameEv"]
pub extern "C-unwind" fn get_name(t: &Table) -> StringData {
    // SAFETY: a parent of the top array is a group, also after the table is detached.
    let group = unsafe { Group::from_ptr(t.top.parent()) };
    group.map_or(EMPTY_NAME, |group| group.table_name(t.key()))
}

/// `StringData Table::get_class_name() const noexcept`
#[export_name = "_ZNK5realm5Table14get_class_nameEv"]
pub extern "C-unwind" fn get_class_name(t: &Table) -> StringData {
    // SAFETY: the name can be read.
    unsafe { class_name_of(get_name(t)) }
}

/// `Group::table_name_to_class_name(name)`: the name without `class_` at its start.
///
/// # Safety
/// The name must be readable.
pub(crate) unsafe fn class_name_of(name: StringData) -> StringData {
    // SAFETY: same contract.
    let class_name = unsafe { name.as_bytes() }.and_then(|name| name.strip_prefix(b"class_"));
    class_name.map_or(name, |name| StringData { data: name.as_ptr(), size: name.len() })
}

/// `const char* Table::get_state() const noexcept`
#[export_name = "_ZNK5realm5Table9get_stateEv"]
pub extern "C" fn get_state(t: &Table) -> *const c_char {
    let state = match t.cookie.load(Ordering::Relaxed) {
        COOKIE_CREATED => c"created",
        COOKIE_TRANSACTION_ENDED => c"transaction_ended",
        COOKIE_INITIALIZED => c"initialised",
        COOKIE_REMOVED => c"removed",
        COOKIE_VOID => c"void",
        COOKIE_DELETED => c"deleted",
        _ => c"",
    };
    state.as_ptr()
}

/// `bool Table::is_nullable(ColKey) const`
#[export_name = "_ZNK5realm5Table11is_nullableENS_6ColKeyE"]
pub extern "C" fn is_nullable(_t: *const u8, col_key: i64) -> bool {
    col_attrs(col_key) & ATTR_NULLABLE != 0
}

/// `size_t Table::get_index_in_group() const noexcept`
#[export_name = "_ZNK5realm5Table18get_index_in_groupEv"]
pub extern "C" fn get_index_in_group(t: &Table) -> usize {
    if t.parent_group().is_some() { t.top.ndx_in_parent() } else { usize::MAX }
}

/// `ColKey Table::get_primary_key_column() const`
#[export_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
pub extern "C" fn get_primary_key_column(t: &Table) -> i64 {
    t.primary_key_col()
}

/// `uint64_t Table::allocate_sequence_number()`
#[export_name = "_ZN5realm5Table24allocate_sequence_numberEv"]
pub extern "C-unwind" fn allocate_sequence_number(t: &Table) -> u64 {
    let sequence_number = t.top.get_tagged(TOP_SEQUENCE_NUMBER).unwrap_or_default();
    t.top.set_tagged(TOP_SEQUENCE_NUMBER, sequence_number + 1); // Throws
    sequence_number
}

/// `GlobalKey Table::allocate_object_id_squeezed()`
#[export_name = "_ZN5realm5Table27allocate_object_id_squeezedEv"]
pub extern "C-unwind" fn allocate_object_id_squeezed(t: &Table) -> GlobalKey {
    let peer_id = t.sync_file_id();
    GlobalKey::new(peer_id, allocate_sequence_number(t)) // Throws
}

/// `ObjKey Table::get_next_valid_key()`
#[export_name = "_ZN5realm5Table18get_next_valid_keyEv"]
pub extern "C-unwind" fn get_next_valid_key(t: &Table) -> i64 {
    loop {
        let key = allocate_sequence_number(t) as i64; // Throws
        if !t.clusters.contains(key) {
            return key;
        }
    }
}

/// `bool Table::has_any_embedded_objects()`
#[export_name = "_ZN5realm5Table24has_any_embedded_objectsEv"]
pub extern "C-unwind" fn has_any_embedded_objects(t: &Table) -> bool {
    let [value, is_known] = &t.has_any_embedded_objects;
    if !is_known.get() {
        let links_to_embedded = |col_key: i64| {
            if col_key == COLKEY_NULL || col_type(col_key) != COL_TYPE_LINK {
                return false;
            }
            let target = get_opposite_table_key(t, col_key);
            target != TABLEKEY_NULL && t.group().table(target).table_type() == TYPE_EMBEDDED // Throws
        };
        value.set(false);
        is_known.set(true);
        value.set(t.leaf_ndx2colkey.iter().any(links_to_embedded)); // Throws
    }
    value.get()
}

// ---------------------------------------------------------------------------
// Creating objects
// ---------------------------------------------------------------------------

/// Throws if objects in this table cannot be created without a primary key.
fn check_can_create_without_primary_key(t: &Table) {
    if t.table_type() == TYPE_EMBEDDED {
        let fmt = c"Explicit creation of embedded object not allowed in: %1";
        throw_illegal_operation(fmt, &[text(get_name(t))]);
    }
    if t.primary_key_col() != COLKEY_NULL {
        throw_illegal_operation(c"Table has primary key: %1", &[text(get_name(t))]);
    }
}

/// `Obj Table::create_object(ObjKey, const FieldValues&)`
#[export_name = "_ZN5realm5Table13create_objectENS_6ObjKeyERKNS_11FieldValuesE"]
pub extern "C-unwind" fn create_object(t: &Table, key: i64, values: &StdVec<FieldValue>) -> Obj {
    check_can_create_without_primary_key(t); // Throws
    if key != NULL_KEY {
        return t.clusters.insert(key, values); // Throws
    }
    let (object_id, key) = loop {
        let object_id = allocate_object_id_squeezed(t); // Throws
        let key = object_id.local_key(t.sync_file_id());
        if !t.clusters.contains(key) {
            break (object_id, key);
        }
    };
    if let Some(repl) = t.repl() {
        repl.create_object(t, object_id); // Throws
    }
    t.clusters.insert(key, values) // Throws
}

/// `Obj Table::create_linked_object()`
#[export_name = "_ZN5realm5Table20create_linked_objectEv"]
pub extern "C-unwind" fn create_linked_object(t: &Table) -> Obj {
    let object_id = allocate_object_id_squeezed(t); // Throws
    let key = object_id.local_key(t.sync_file_id());
    if let Some(repl) = t.repl() {
        repl.create_linked_object(t, key); // Throws
    }
    t.clusters.insert(key, &StdVec::EMPTY) // Throws
}

/// `throw ObjectAlreadyExists(class_name, primary_key)`, in storage that the caller allocated
/// before it evaluated the arguments.
#[cold]
pub(crate) fn throw_object_already_exists_in(
    pending: PendingException,
    class_name: StringData,
    primary_key: &Mixed,
) -> ! {
    throw_format_in(
        pending,
        Class::ObjectAlreadyExists,
        code::ObjectAlreadyExists,
        c"Attempting to create an object of type '%1' with an existing primary key value '%2'",
        &[text(class_name), print_mixed(primary_key)],
    )
}

/// Throws if this cannot be the primary key of an object in the table.
fn check_primary_key(t: &Table, primary_key: &Mixed) {
    let fail = |code, fmt, name| throw_format(Class::InvalidArgument, code, fmt, &[text(name)]);
    let primary_key_col = t.primary_key_col();
    if t.table_type() == TYPE_EMBEDDED || primary_key_col == COLKEY_NULL {
        fail(code::UnexpectedPrimaryKey, c"Table has no primary key: %1", get_name(t));
    }
    let nullable = col_attrs(primary_key_col) & ATTR_NULLABLE != 0;
    if primary_key.is_null() {
        if !nullable {
            fail(code::PropertyNotNullable, c"Primary key for class %1 cannot be NULL", get_class_name(t));
        }
    } else if !primary_key.is_type(col_type(primary_key_col)) {
        fail(code::TypeMismatch, c"Wrong primary key type for class %1", get_class_name(t));
    }
}

/// `Obj Table::create_object_with_primary_key(const Mixed&, FieldValues&&, UpdateMode, bool*)`
#[export_name = "_ZN5realm5Table30create_object_with_primary_keyERKNS_5MixedEONS_11FieldValuesENS0_10UpdateModeEPb"]
pub extern "C-unwind" fn create_object_with_primary_key(
    t: &Table,
    primary_key: &Mixed,
    field_values: &mut StdVec<FieldValue>,
    mode: i32,
    did_create: Option<&mut bool>,
) -> Obj {
    check_primary_key(t, primary_key); // Throws
    let mut unused = false;
    let did_create = did_create.unwrap_or(&mut unused);
    *did_create = false;

    let primary_key_col = t.primary_key_col();
    let index = t.index(col_index(primary_key_col)).expect("a primary key has an index");
    if let Some(key) = index.find_first(primary_key) {
        if mode == UPDATE_MODE_NEVER {
            let pending = PendingException::new(L::Exception_SIZE);
            throw_object_already_exists_in(pending, get_class_name(t), primary_key);
        }
        let obj = t.clusters.get(key); // Throws
        for field in field_values.as_slice() {
            if mode == UPDATE_MODE_ALL || !mixed_eq(&obj.value(field.col_key), &field.value) {
                obj.set_value(field.col_key, field.value, field.is_default); // Throws
            }
        }
        return obj;
    }

    let tombstone_key = t.tombstones().and_then(|tombstones| {
        let object_key = global_to_local_object_id_hashed(t, global_key(primary_key)); // Throws
        let tombstone = tombstones.find(unresolved(object_key))?;
        mixed_eq(&tombstone.value(primary_key_col), primary_key).then_some(tombstone.key) // Throws
    });

    let key = get_next_valid_key(t); // Throws
    let repl = t.repl();
    if let Some(repl) = repl {
        repl.create_object_with_primary_key(t, key, *primary_key); // Throws
    }
    *did_create = true;
    // SAFETY: the vector is a `FieldValues`.
    unsafe {
        let field_values = (&raw mut *field_values).cast();
        crate::cluster::field_values_insert(field_values, primary_key_col, *primary_key, 0) // Throws
    };
    let mut obj = t.clusters.insert(key, field_values); // Throws

    if let Some(tombstone_key) = tombstone_key {
        if let Some(repl) = repl {
            repl.log_object(c"Cancel tombstone on '%1': %2", || {
                [text(get_class_name(t)), print_obj_key(&tombstone_key)]
            }); // Throws
        }
        replace_tombstone(t, tombstone_key, &mut obj); // Throws
    }
    if t.table_type() == TYPE_TOP_LEVEL_ASYMMETRIC && repl.is_some_and(Replication::is_sync_client) {
        t.group().add_table_to_clear(t.key()); // Throws
    }
    obj
}

/// Gives `obj` the primary key and the backlinks of a tombstone, which it then removes.
fn replace_tombstone(t: &Table, tombstone_key: i64, obj: &mut Obj) {
    let tombstones = t.tombstones().expect("the table has tombstones");
    let tombstone = tombstones.get(tombstone_key); // Throws
    obj.assign_pk_and_backlinks(&tombstone); // Throws
    // Its last backlink can have removed it.
    if tombstones.contains(tombstone_key) {
        tombstones.erase(tombstone_key, &mut CascadeState::new(MODE_NONE)); // Throws
    }
}

// ---------------------------------------------------------------------------
// Finding objects
// ---------------------------------------------------------------------------

/// `ObjKey Table::find_primary_key(Mixed) const`
#[export_name = "_ZNK5realm5Table16find_primary_keyENS_5MixedE"]
pub extern "C-unwind" fn find_primary_key(t: &Table, primary_key: Mixed) -> i64 {
    let primary_key_col = t.primary_key_col();
    if let Some(index) = t.index(col_index(primary_key_col)) {
        return index.find_first(&primary_key).unwrap_or(NULL_KEY);
    }
    // While an old file is upgraded, there is no index yet, and the keys are hashes.
    let object_key = global_to_local_object_id_hashed(t, global_key(&primary_key)); // Throws
    let is_match = |obj: &Obj| mixed_eq(&obj.value(primary_key_col), &primary_key); // Throws
    t.clusters.find(object_key).filter(is_match).map_or(NULL_KEY, |_| object_key)
}

/// `ObjKey Table::get_objkey_from_primary_key(const Mixed&)`
#[export_name = "_ZN5realm5Table27get_objkey_from_primary_keyERKNS_5MixedE"]
pub extern "C-unwind" fn get_objkey_from_primary_key(t: &Table, primary_key: &Mixed) -> i64 {
    let key = find_primary_key(t, *primary_key); // Throws
    if key != NULL_KEY {
        return key;
    }
    let object_key = global_to_local_object_id_hashed(t, global_key(primary_key)); // Throws
    get_or_create_tombstone(t, object_key, t.primary_key_col(), *primary_key).key // Throws
}

/// `GlobalKey Table::get_object_id(ObjKey) const`
#[export_name = "_ZNK5realm5Table13get_object_idENS_6ObjKeyE"]
pub extern "C-unwind" fn get_object_id(t: &Table, key: i64) -> GlobalKey {
    match t.primary_key_col() {
        COLKEY_NULL => GlobalKey::from_local_key(key, t.sync_file_id()),
        primary_key_col => global_key(&t.clusters.get(key).value(primary_key_col)), // Throws
    }
}

/// `Obj Table::get_object_with_primary_key(Mixed) const`
#[export_name = "_ZNK5realm5Table27get_object_with_primary_keyENS_5MixedE"]
pub extern "C-unwind" fn get_object_with_primary_key(t: &Table, primary_key: Mixed) -> Obj {
    let index = t.index(col_index(t.primary_key_col())).expect("a primary key has an index");
    index.find_first(&primary_key).map_or(Obj::null(), |key| t.clusters.get(key)) // Throws
}

/// `Mixed Table::get_primary_key(ObjKey) const`
#[export_name = "_ZNK5realm5Table15get_primary_keyENS_6ObjKeyE"]
pub extern "C-unwind" fn get_primary_key(t: &Table, key: i64) -> Mixed {
    let tree = if key_unresolved(key) { t.tombstones().expect("the table has tombstones") } else { &t.clusters };
    tree.get(key).value(t.primary_key_col()) // Throws
}

// ---------------------------------------------------------------------------
// Object id collision map
// ---------------------------------------------------------------------------

/// An accessor of the array in a slot of the collision map, or of the map in the top array.
fn attached_child(parent: &ArrayCell, ndx: usize) -> LocalArray<'_> {
    let child = LocalArray::with_parent(parent, ndx);
    // SAFETY: the callers know that the slot has the ref of an array.
    unsafe { child.as_ptr().init_from_parent() }
    child
}

/// `ObjKey Table::global_to_local_object_id_hashed(GlobalKey) const`
#[export_name = "_ZNK5realm5Table32global_to_local_object_id_hashedENS_9GlobalKeyE"]
pub extern "C-unwind" fn global_to_local_object_id_hashed(t: &Table, object_id: GlobalKey) -> i64 {
    find_collision(t, object_id).unwrap_or((object_id.lo() & 0x3fff_ffff_ffff_ffff) as i64)
}

/// The key of an object in the collision map.
fn find_collision(t: &Table, object_id: GlobalKey) -> Option<i64> {
    if t.top.get_ref(TOP_COLLISION_MAP) == 0 {
        return None;
    }
    let collision_map = attached_child(&t.top, TOP_COLLISION_MAP);
    let hi = attached_child(&collision_map, COLLISION_MAP_HI);
    // The map is sorted by the high half, then by the low half.
    let first = hi.find_first(object_id.hi() as i64, 0)?;
    let lo = attached_child(&collision_map, COLLISION_MAP_LO);
    let candidate = lo.find_first(object_id.lo() as i64, first)?;
    if hi.get(candidate) as u64 != object_id.hi() {
        return None;
    }
    Some(attached_child(&collision_map, COLLISION_MAP_LOCAL_ID).get(candidate))
}

/// `ObjKey Table::allocate_local_id_after_hash_collision(GlobalKey, GlobalKey, ObjKey)`
#[export_name = "_ZN5realm5Table38allocate_local_id_after_hash_collisionENS_9GlobalKeyES1_NS_6ObjKeyE"]
pub extern "C-unwind" fn allocate_local_id_after_hash_collision(
    t: &Table,
    incoming_id: GlobalKey,
    colliding_id: GlobalKey,
    colliding_local_id: i64,
) -> i64 {
    if t.top.get_ref(TOP_COLLISION_MAP) == 0 {
        create_collision_map(t); // Throws
    }
    let collision_map = attached_child(&t.top, TOP_COLLISION_MAP);
    let hi = attached_child(&collision_map, COLLISION_MAP_HI);
    let lo = attached_child(&collision_map, COLLISION_MAP_LO);
    let local_id = attached_child(&collision_map, COLLISION_MAP_LOCAL_ID);

    let insert_collision = |object_id: GlobalKey, new_local_id: i64| {
        let id_at = |ndx| GlobalKey::new(hi.get(ndx) as u64, lo.get(ndx) as u64);
        // SAFETY: the array is attached.
        let mut ndx = unsafe { crate::array::lower_bound_int(hi.as_ptr().0, object_id.hi() as i64) };
        while ndx < hi.len() && id_at(ndx).hi() == object_id.hi() && id_at(ndx).lo() < object_id.lo() {
            ndx += 1;
        }
        if ndx < hi.len() && id_at(ndx) == object_id {
            return;
        }
        hi.insert(ndx, object_id.hi() as i64); // Throws
        lo.insert(ndx, object_id.lo() as i64); // Throws
        local_id.insert(ndx, new_local_id); // Throws
    };

    let new_local_id = (0x4000_0000_0000_0000 | allocate_sequence_number(t)) as i64; // Throws
    insert_collision(incoming_id, new_local_id); // Throws
    insert_collision(colliding_id, colliding_local_id); // Throws
    new_local_id
}

/// Gives the table an empty collision map.
fn create_collision_map(t: &Table) {
    let create = |node_type| {
        // SAFETY: the allocator is that of the table.
        unsafe { create_static(node_type, false, L::NodeHeader_wtype_Bits, 0, 0, t.allocator()) } // Throws
    };
    let collision_map = LocalArray::with_parent(&t.top, TOP_COLLISION_MAP);
    let mem = create(L::NodeHeader_type_HasRefs);
    // SAFETY: the node is new.
    unsafe { collision_map.as_ptr().init_from_mem(mem) }
    collision_map.update_parent(); // Throws
    let children = [(); 3].map(|()| create(L::NodeHeader_type_Normal));
    for child in children {
        collision_map.push(child.r#ref as i64); // Throws
    }
}

/// `void Table::free_local_id_after_hash_collision(ObjKey)`
#[export_name = "_ZN5realm5Table34free_local_id_after_hash_collisionENS_6ObjKeyE"]
pub extern "C-unwind" fn free_local_id_after_hash_collision(t: &Table, key: i64) {
    if t.top.get_ref(TOP_COLLISION_MAP) == 0 {
        return;
    }
    let key = if key_unresolved(key) { unresolved(key) } else { key };
    let collision_map = attached_child(&t.top, TOP_COLLISION_MAP);
    let local_id = attached_child(&collision_map, COLLISION_MAP_LOCAL_ID);
    if let Some(ndx) = local_id.find_first(key, 0) {
        let hi = attached_child(&collision_map, COLLISION_MAP_HI);
        let lo = attached_child(&collision_map, COLLISION_MAP_LO);
        hi.remove(ndx); // Throws
        lo.remove(ndx); // Throws
        local_id.remove(ndx); // Throws
        if hi.len() == 0 {
            free_collision_table(t); // Throws
        }
    }
}

/// `void Table::free_collision_table()`
#[export_name = "_ZN5realm5Table20free_collision_tableEv"]
pub extern "C-unwind" fn free_collision_table(t: &Table) {
    let collision_map_ref = t.top.get_ref(TOP_COLLISION_MAP);
    if collision_map_ref != 0 {
        // SAFETY: the top array owns the map, and does not have it after this.
        unsafe { destroy_deep_ref(collision_map_ref, t.allocator()) }
        t.top.set(TOP_COLLISION_MAP, 0); // Throws
    }
}

// ---------------------------------------------------------------------------
// Tombstones
// ---------------------------------------------------------------------------

/// `void Table::ensure_graveyard()`
#[export_name = "_ZN5realm5Table16ensure_graveyardEv"]
pub extern "C-unwind" fn ensure_graveyard(t: &Table) {
    if t.tombstones().is_some() {
        return;
    }
    while t.top.len() < TOP_TOMBSTONES {
        t.top.push(0); // Throws
    }
    // SAFETY: the allocator is that of the table. The loop is one short, as in the C++: in a file
    // from before there were tombstones, this sets the element after the last one. The node has
    // room for that, and `init_from_parent` reads it again.
    unsafe {
        let mem = crate::cluster::create_empty_cluster(t.allocator()); // Throws
        t.top.as_ptr().set_as_ref(TOP_TOMBSTONES, mem.r#ref); // Throws
        t.tombstones.set(ClusterTree::new(t.as_ptr().cast(), TOP_TOMBSTONES)); // Throws
    }
    let tombstones = t.tombstones().unwrap();
    tombstones.init_from_parent(); // Throws
    for col_key in t.leaf_ndx2colkey.iter().filter(|col_key| *col_key != COLKEY_NULL) {
        tombstones.insert_column(col_key); // Throws
    }
}

/// `Obj Table::get_or_create_tombstone(ObjKey, ColKey, Mixed)`
#[export_name = "_ZN5realm5Table23get_or_create_tombstoneENS_6ObjKeyENS_6ColKeyENS_5MixedE"]
pub extern "C-unwind" fn get_or_create_tombstone(t: &Table, key: i64, pk_col: i64, pk_val: Mixed) -> Obj {
    let tombstone_key = unresolved(key);
    ensure_graveyard(t); // Throws
    let tombstones = t.tombstones().unwrap();
    if let Some(tombstone) = tombstones.find(tombstone_key) {
        if pk_col != COLKEY_NULL {
            let existing = tombstone.value(pk_col); // Throws
            if !mixed_eq(&existing, &pk_val) {
                // Two primary keys have the same hash.
                let (id, existing_id) = (global_key(&pk_val), global_key(&existing)); // Throws
                let key = allocate_local_id_after_hash_collision(t, id, existing_id, key); // Throws
                return get_or_create_tombstone(t, key, pk_col, pk_val); // Throws
            }
        }
        return tombstone;
    }
    if let Some(repl) = t.repl() {
        repl.log_object(c"Create tombstone for object '%1' with primary key %2 : %3", || {
            [text(get_class_name(t)), print_mixed(&pk_val), print_obj_key(&tombstone_key)]
        }); // Throws
    }
    let mut values = LocalVec::new();
    values.push(FieldValue { col_key: pk_col, value: pk_val, is_default: false }); // Throws
    tombstones.insert(tombstone_key, &values.0) // Throws
}

// ---------------------------------------------------------------------------
// Removing objects
// ---------------------------------------------------------------------------

/// `void Table::remove_object(ObjKey)`
#[export_name = "_ZN5realm5Table13remove_objectENS_6ObjKeyE"]
pub extern "C-unwind" fn remove_object(t: &Table, key: i64) {
    if t.removal_cascades() {
        let mut state = t.cascade(MODE_STRONG);
        state.to_be_deleted.push(ObjectKeys { table: t.key(), object: key }); // Throws
        t.clusters.nullify_incoming_links(key, &mut state); // Throws
        remove_recursive(t, &mut state); // Throws
    } else {
        let mut state = t.cascade(MODE_NONE);
        if t.parent_group().is_some() {
            t.clusters.nullify_incoming_links(key, &mut state); // Throws
        }
        t.clusters.erase(key, &mut state); // Throws
    }
}

/// `ObjKey Table::invalidate_object(ObjKey)`
#[export_name = "_ZN5realm5Table17invalidate_objectENS_6ObjKeyE"]
pub extern "C-unwind" fn invalidate_object(t: &Table, key: i64) -> i64 {
    if t.table_type() == TYPE_EMBEDDED {
        throw_illegal(b"Deletion of embedded object not allowed");
    }
    let obj = t.clusters.get(key); // Throws
    let mut tombstone = Obj::null();
    // Without backlinks, nothing needs a tombstone.
    if obj.has_backlinks(false) {
        let primary_key_col = t.primary_key_col();
        tombstone = if primary_key_col != COLKEY_NULL {
            let primary_key = obj.value(primary_key_col); // Throws
            let object_key = global_to_local_object_id_hashed(t, global_key(&primary_key)); // Throws
            get_or_create_tombstone(t, object_key, primary_key_col, primary_key) // Throws
        } else {
            get_or_create_tombstone(t, key, COLKEY_NULL, Mixed::NULL) // Throws
        };
        tombstone.assign_pk_and_backlinks(&obj); // Throws
    }
    remove_object(t, key); // Throws
    tombstone.key
}

/// `void Table::batch_erase_objects(std::vector<ObjKey>&)`
#[export_name = "_ZN5realm5Table19batch_erase_objectsERSt6vectorINS_6ObjKeyESaIS2_EE"]
pub extern "C-unwind" fn batch_erase_objects(t: &Table, keys: &mut StdVec<i64>) {
    let may_have_incoming_links = t.parent_group().is_some() && t.table_type() != TYPE_TOP_LEVEL_ASYMMETRIC;
    if t.removal_cascades() {
        let mut state = t.cascade(MODE_STRONG);
        for key in keys.as_slice() {
            state.to_be_deleted.push(ObjectKeys { table: t.key(), object: *key }); // Throws
        }
        if may_have_incoming_links {
            nullify_links(t, &mut state); // Throws
        }
        remove_recursive(t, &mut state); // Throws
    } else {
        let mut state = t.cascade(MODE_NONE);
        for key in keys.as_slice() {
            if may_have_incoming_links {
                t.clusters.nullify_incoming_links(*key, &mut state); // Throws
            }
            t.clusters.erase(*key, &mut state); // Throws
        }
    }
    keys.clear();
}

/// `void Table::batch_erase_rows(const KeyColumn&)`
///
/// # Safety
/// `keys` must be an attached `BPlusTree<ObjKey>`.
#[export_name = "_ZN5realm5Table16batch_erase_rowsERKNS_9BPlusTreeINS_6ObjKeyEEE"]
pub unsafe extern "C-unwind" fn batch_erase_rows(t: &Table, keys: *const u8) {
    // SAFETY: same contract.
    let keys = unsafe { Tree::<KeyE>::from_ptr(keys) };
    let num_keys = keys.len();
    let mut valid_keys = LocalVec::new();
    valid_keys.reserve(num_keys); // Throws
    for ndx in 0..num_keys {
        let key = keys.get(ndx); // Throws
        if key != NULL_KEY && t.clusters.contains(key) {
            valid_keys.push(key); // Throws
        }
    }
    let sorted = valid_keys.0.as_mut_slice();
    sorted.sort_unstable();
    // keys.erase(std::unique(keys.begin(), keys.end()), keys.end())
    let mut num_unique = 0;
    for ndx in 0..sorted.len() {
        if ndx == 0 || sorted[ndx] != sorted[num_unique - 1] {
            sorted[num_unique] = sorted[ndx];
            num_unique += 1;
        }
    }
    valid_keys.0.truncate(num_unique);
    batch_erase_objects(t, &mut valid_keys.0); // Throws
}

/// `void Table::clear()`
#[export_name = "_ZN5realm5Table5clearEv"]
pub extern "C-unwind" fn clear(t: &Table) {
    let mut state = t.cascade(MODE_STRONG);
    t.clusters.clear(&mut state); // Throws
    free_collision_table(t); // Throws
}

/// `void Table::remove_object_recursive(ObjKey)`
#[export_name = "_ZN5realm5Table23remove_object_recursiveENS_6ObjKeyE"]
pub extern "C-unwind" fn remove_object_recursive(t: &Table, key: i64) {
    if t.parent_group().is_some() {
        let mut state = t.cascade(MODE_ALL);
        state.to_be_deleted.push(ObjectKeys { table: t.key(), object: key }); // Throws
        nullify_links(t, &mut state); // Throws
        remove_recursive(t, &mut state); // Throws
    } else {
        // There are no links to a table that is in no group.
        t.clusters.erase(key, &mut CascadeState::new(MODE_NONE)); // Throws
    }
}

// ---------------------------------------------------------------------------
// Iterators
// ---------------------------------------------------------------------------

/// `Table::Iterator Table::begin() const`
///
/// # Safety
/// `ret` must be writable for an iterator, which must stay in place.
#[export_name = "_ZNK5realm5Table5beginEv"]
pub unsafe extern "C-unwind" fn begin(ret: *mut u8, t: &Table) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { crate::cluster_tree::iterator_c1(ret, t.clusters.as_ptr(), 0) }; // Throws
    ret
}

/// `Table::Iterator Table::end() const`
///
/// # Safety
/// As for [`begin`].
#[export_name = "_ZNK5realm5Table3endEv"]
pub unsafe extern "C-unwind" fn end(ret: *mut u8, t: &Table) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { crate::cluster_tree::iterator_c1(ret, t.clusters.as_ptr(), t.clusters.len()) }; // Throws
    ret
}

// ---------------------------------------------------------------------------
// Primary key column
// ---------------------------------------------------------------------------

/// `void Table::do_set_primary_key_column(ColKey)`
#[export_name = "_ZN5realm5Table25do_set_primary_key_columnENS_6ColKeyE"]
pub extern "C-unwind" fn do_set_primary_key_column(t: &Table, col_key: i64) {
    if col_key != COLKEY_NULL && t.column_attr(col_key) & ATTR_FULLTEXT_INDEXED != 0 {
        throw_fulltext_primary_key();
    }
    let old_col_key = t.primary_key_col();
    // The index of the old column stays if it has one of its own.
    if old_col_key != COLKEY_NULL && t.column_attr(old_col_key) & ATTR_INDEXED == 0 {
        remove_search_index(t, old_col_key); // Throws
    }
    if col_key != COLKEY_NULL {
        t.top.set_tagged(TOP_PK_COL, col_key as u64); // Throws
        do_add_search_index(t, col_key, INDEX_GENERAL); // Throws
    } else {
        t.top.set(TOP_PK_COL, 0); // Throws
    }
    t.primary_key_col.set(col_key);
}

/// `void Table::set_primary_key_column(ColKey)`
#[export_name = "_ZN5realm5Table22set_primary_key_columnENS_6ColKeyE"]
pub extern "C-unwind" fn set_primary_key_column(t: &Table, col_key: i64) {
    if col_key == t.primary_key_col() {
        return;
    }
    if t.repl().is_some_and(Replication::is_sync_client) {
        let fmt = c"Cannot change primary key property in '%1' when realm is synchronized";
        throw_format(Class::RuntimeError, code::BrokenInvariant, fmt, &[text(get_name(t))]);
    }
    if col_key < 0 {
        terminate(c"Assertion failed: col_key.value >= 0", 2909);
    }
    if col_key != COLKEY_NULL {
        t.check_column(col_key); // Throws
        validate_column_is_unique(t, col_key); // Throws
    }
    do_set_primary_key_column(t, col_key); // Throws
}

/// `bool Table::contains_unique_values(ColKey) const`
#[export_name = "_ZNK5realm5Table22contains_unique_valuesENS_6ColKeyE"]
pub extern "C-unwind" fn contains_unique_values(t: &Table, col_key: i64) -> bool {
    use crate::cxx::CxxObj;
    use crate::query::{inline::table_view_d1, q::query_c1_tv, q::query_d1, q_exec::find_all};

    if search_index_type(t, col_key) == INDEX_GENERAL {
        t.check_column(col_key); // Throws
        return !t.index(col_index(col_key)).unwrap().has_duplicate_values();
    }
    let mut query = CxxObj::<{ L::Query_SIZE / 8 }>::new();
    let mut view = CxxObj::<{ L::TableView_SIZE / 8 }>::new();
    // SAFETY: both objects stay in place, and are used only while they are constructed. The view
    // has a vector of keys.
    let num_distinct = unsafe {
        // TableView tv = where().find_all();
        query_c1_tv(query.ptr(), t.own_ref(), null_mut()); // Throws
        query.constructed(|query| query_d1(query));
        find_all(view.ptr(), query.ptr(), usize::MAX); // Throws
        view.constructed(|view| table_view_d1(view));
        query.destroy();
        crate::table_view::table_view_distinct_col(view.ptr(), col_key); // Throws
        (*view.ptr().add(L::TableView_m_key_values).cast::<StdVec<i64>>()).len()
    };
    num_distinct == t.clusters.len()
}

/// `void Table::validate_column_is_unique(ColKey) const`
#[export_name = "_ZNK5realm5Table25validate_column_is_uniqueENS_6ColKeyE"]
pub extern "C-unwind" fn validate_column_is_unique(t: &Table, col_key: i64) {
    if !contains_unique_values(t, col_key) {
        throw_format(
            Class::MigrationFailed,
            code::MigrationFailed,
            c"Primary key property '%1.%2' has duplicate values after migration.",
            &[text(get_class_name(t)), text(t.column_name(col_key))],
        );
    }
}

/// `void Table::validate_primary_column()`
#[export_name = "_ZN5realm5Table23validate_primary_columnEv"]
pub extern "C-unwind" fn validate_primary_column(t: &Table) {
    let col_key = t.primary_key_col();
    if col_key != COLKEY_NULL {
        validate_column_is_unique(t, col_key); // Throws
    }
}

// ---------------------------------------------------------------------------
// Backlinks
// ---------------------------------------------------------------------------

/// `std::optional<BacklinkOrigin>`: a table and its column. They mean nothing unless `engaged`.
#[repr(C)]
pub struct OptBacklinkOrigin {
    table: TableRef,
    col_key: i64,
    engaged: bool,
}
const _: () = assert!(size_of::<OptBacklinkOrigin>() == 32);

impl OptBacklinkOrigin {
    pub(super) const NONE: Self = OptBacklinkOrigin { table: TableRef::NULL, col_key: 0, engaged: false };

    /// The table and the column, if there is one.
    pub(crate) fn get(&self) -> Option<(TableRef, i64)> {
        self.engaged.then_some((self.table, self.col_key))
    }

    pub(super) const fn some(table: TableRef, col_key: i64) -> Self {
        OptBacklinkOrigin { table, col_key, engaged: true }
    }
}

/// `std::optional<BacklinkOrigin> Table::find_backlink_origin(ColKey) const noexcept`
#[export_name = "_ZNK5realm5Table20find_backlink_originENS_6ColKeyE"]
pub extern "C-unwind" fn find_backlink_origin(t: &Table, backlink_col: i64) -> OptBacklinkOrigin {
    let origin_table_key = get_opposite_table_key(t, backlink_col);
    let origin_col_key = get_opposite_column(t, backlink_col);
    if origin_table_key == t.key() {
        return OptBacklinkOrigin::some(t.own_ref(), origin_col_key);
    }
    let Some(group) = t.parent_group() else { return OptBacklinkOrigin::NONE };
    let mut origin_table = TableRef::NULL;
    if crate::cxx::try_catch_all(|| origin_table = group.table_ref(origin_table_key)) {
        return OptBacklinkOrigin::NONE;
    }
    OptBacklinkOrigin::some(origin_table, origin_col_key)
}

// ---------------------------------------------------------------------------
// Global keys, bulk creation
// ---------------------------------------------------------------------------

crate::catch::catchable! {
    /// `realm::KeyAlreadyUsed`.
    struct KeyAlreadyUsed: Exception => realm_rs_table_catch_key_already_used, "_ZTIN5realm14KeyAlreadyUsedE"
}

/// `Obj Table::create_object(GlobalKey, const FieldValues&)`
#[export_name = "_ZN5realm5Table13create_objectENS_9GlobalKeyERKNS_11FieldValuesE"]
pub extern "C-unwind" fn create_object_gk(t: &Table, object_id: GlobalKey, values: &StdVec<FieldValue>) -> Obj {
    check_can_create_without_primary_key(t); // Throws
    let key = object_id.local_key(t.sync_file_id());
    if let Some(repl) = t.repl() {
        repl.create_object(t, object_id); // Throws
    }
    let mut obj = Obj::null();
    let create = || {
        obj = t.clusters.insert(key, values); // Throws
        // The object can have been removed while there were links to it.
        let tombstone_key = unresolved(key);
        if t.tombstones().is_some_and(|tombstones| tombstones.contains(tombstone_key)) {
            replace_tombstone(t, tombstone_key, &mut obj); // Throws
        }
    };
    if crate::catch::catch::<KeyAlreadyUsed>(create, |_| ()) {
        obj = t.clusters.get(key); // Throws
    }
    obj
}

/// `ObjKey Table::get_objkey_from_global_key(GlobalKey)`
#[export_name = "_ZN5realm5Table26get_objkey_from_global_keyENS_9GlobalKeyE"]
pub extern "C-unwind" fn get_objkey_from_global_key(t: &Table, global_key: GlobalKey) -> i64 {
    let object_key = global_key.local_key(t.sync_file_id());
    if t.clusters.contains(object_key) {
        return object_key;
    }
    get_or_create_tombstone(t, object_key, COLKEY_NULL, Mixed::NULL).key // Throws
}

/// `ObjKey Table::get_objkey(GlobalKey) const`
#[export_name = "_ZNK5realm5Table10get_objkeyENS_9GlobalKeyE"]
pub extern "C-unwind" fn get_objkey(t: &Table, global_key: GlobalKey) -> i64 {
    let max = u64::from(u32::MAX);
    if global_key.hi() > max || global_key.lo() > max {
        return NULL_KEY;
    }
    let key = global_key.local_key(t.sync_file_id());
    if key != NULL_KEY && t.clusters.contains(key) { key } else { NULL_KEY }
}

/// `void Table::create_objects(size_t, std::vector<ObjKey>&)`
#[export_name = "_ZN5realm5Table14create_objectsEmRSt6vectorINS_6ObjKeyESaIS2_EE"]
pub extern "C-unwind" fn create_objects_n(t: &Table, number: usize, keys: &mut StdVec<i64>) {
    for _ in 0..number {
        keys.push(create_object(t, NULL_KEY, &StdVec::EMPTY).key); // Throws
    }
}

/// `void Table::create_objects(const std::vector<ObjKey>&)`
#[export_name = "_ZN5realm5Table14create_objectsERKSt6vectorINS_6ObjKeyESaIS2_EE"]
pub extern "C-unwind" fn create_objects_keys(t: &Table, keys: &StdVec<i64>) {
    for key in keys.as_slice() {
        create_object(t, *key, &StdVec::EMPTY); // Throws
    }
}

/// `void Table::dump_objects()`
#[export_name = "_ZN5realm5Table12dump_objectsEv"]
pub extern "C-unwind" fn dump_objects(t: &Table) {
    t.clusters.dump_objects(); // Throws
    if let Some(tombstones) = t.tombstones().filter(|tombstones| tombstones.len() != 0) {
        tombstones.dump_objects(); // Throws
    }
}
