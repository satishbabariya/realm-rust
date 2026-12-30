//! `object-store/c_api/object.cpp`: `realm_object_t` and the thread-safe references to one, and the
//! `realm_object_*`, `realm_get_*` and `realm_set_*` entry points.
//!
//! An output argument can be null, except where the C++ function writes it without a check.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_void, CStr};
use core::mem::{size_of, MaybeUninit};
use core::ptr::null;

use super::collection::{catch_resolve_errors, put, throw_tsr_mismatch, CollectionHandle};
use super::conversion::{
    check_value_assignable_in, from_capi, report_type_mismatch, schema_for_table, to_capi, RealmValue,
};
use super::handles::{
    new_results_handle, realm_rs_h_wrapc_clone, realm_rs_h_wrapc_equals, realm_rs_h_wrapc_get_tsr,
    realm_rs_h_wrapc_is_frozen, NewHandle, Ptr, RealmHandle, ResultsHandle, StackResults, WrapC, TI_TSR, TI_WRAPC,
    WRAPC_COOKIE,
};
use super::wrap_err;
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, si_class_type_info, Slot};
use crate::cluster_tree::FieldValue;
use crate::collection::base::CollectionType;
use crate::cxx::PendingException;
use crate::db::{p_bytes, LocalString};
use crate::error_codes::code;
use crate::group::Group;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::obj::Obj;
use crate::object_store::collection::{Accessor, Collection, Dictionary, List, Set};
use crate::object_store::object::Object;
use crate::object_store::results::results_table_c1;
use crate::object_store::schema::{vbegin, OS_PERSISTED, PROPERTY_SIZE, P_COLUMN_KEY};
use crate::object_store::shared_realm::read_group;
use crate::object_store::thread_safe_reference::ThreadSafeReference;
use crate::query::inline::rd;
use crate::serializer::s_bytes;
use crate::shared_ptr::SharedPtr;
use crate::table::columns::get_link_target;
use crate::table::objects::{
    class_name_of, create_object, create_object_with_primary_key, find_primary_key, get_primary_key_column,
    throw_object_already_exists_in,
};
use crate::table::Table;
use crate::throw::{throw_format, Class};
use crate::types::{data_type, Mixed, ObjLink, StringData, TableRef};

/// The null `ColKey` and `ObjKey`.
const NULL_COL_KEY: i64 = i64::MAX;
const NULL_OBJ_KEY: i64 = -1;
// `ColKey` bits: the type at 16..22, the attributes above.
const COL_TYPE_SHIFT: u32 = 16;
const COL_TYPE_MASK: i64 = 0x3f;
const COL_TYPE_MIXED: i64 = 6;
const COL_ATTR_NULLABLE: i64 = 0x0400_0000;
const COL_ATTR_LIST: i64 = 0x0800_0000;
const COL_ATTR_DICTIONARY: i64 = 0x1000_0000;
const COL_ATTR_SET: i64 = 0x2000_0000;
const COL_ATTR_COLLECTION: i64 = COL_ATTR_LIST | COL_ATTR_DICTIONARY | COL_ATTR_SET;
/// `Table::UpdateMode::all`, the mode of the two-argument `create_object_with_primary_key`.
const UPDATE_MODE_ALL: i32 = 2;

extern "C" {
    // The C signature; older modules declare it returning `*mut u8`.
    #[allow(clashing_extern_declarations)]
    fn malloc(size: usize) -> *mut c_void;
}

// ---------------------------------------------------------------------------
// The handle
// ---------------------------------------------------------------------------

/// `realm_object_t`
#[repr(C)]
pub(crate) struct ObjectHandle {
    base: WrapC,
    pub(super) value: Object,
}

static HANDLE_TYPE_INFO: [Slot; 3] = si_class_type_info(b"12realm_object\0", &raw const TI_WRAPC);
static HANDLE_VTABLE: [Slot; 8] = [
    Slot::new(null()),
    Slot::new((&raw const HANDLE_TYPE_INFO).cast()),
    Slot::new(handle_drop as *const u8),
    Slot::new(handle_delete as *const u8),
    Slot::new(handle_clone as *const u8),
    Slot::new(handle_is_frozen as *const u8),
    Slot::new(handle_equals as *const u8),
    Slot::new(handle_reference as *const u8),
];

impl ObjectHandle {
    pub(super) fn new(value: Object) -> Box<Self> {
        Box::new(ObjectHandle { base: WrapC { vptr: address_point(&HANDLE_VTABLE), cookie: WRAPC_COOKIE }, value })
    }

    /// `new realm_object_t({realm, obj})`
    ///
    /// # Safety
    /// `realm` must be a live `Realm`, and `obj` an object of it.
    pub(super) unsafe fn for_object(realm: &SharedPtr, obj: Obj) -> Box<Self> {
        // SAFETY: same contract.
        Self::new(unsafe { Object::new(realm, obj) }) // Throws
    }
}

/// The destructor that keeps the memory.
///
/// # Safety
/// `this` must be a handle, which is not used again.
unsafe extern "C-unwind" fn handle_drop(this: *mut ObjectHandle) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

extern "C-unwind" fn handle_delete(this: Box<ObjectHandle>) {
    drop(this);
}

extern "C-unwind" fn handle_clone(this: &ObjectHandle) -> Box<ObjectHandle> {
    Box::new(ObjectHandle { base: WrapC { ..this.base }, value: this.value.clone() })
}

extern "C-unwind" fn handle_is_frozen(this: &ObjectHandle) -> bool {
    this.value.is_frozen()
}

extern "C-unwind" fn handle_equals(this: &ObjectHandle, other: &WrapC) -> bool {
    if other.vptr != this.base.vptr {
        return false;
    }
    // SAFETY: only these handles have this vptr.
    let other = unsafe { &*(&raw const *other).cast::<ObjectHandle>() };
    let (a, b) = (this.value.obj(), other.value.obj());
    a.table_ref() == b.table_ref() && a.key == b.key
}

extern "C-unwind" fn handle_reference(this: &ObjectHandle) -> Box<ObjectReference> {
    let reference = ThreadSafeReference::of_object(&this.value); // Throws
    Box::new(ObjectReference { base: WrapC { vptr: address_point(&REFERENCE_VTABLE), cookie: WRAPC_COOKIE }, reference })
}

// ---------------------------------------------------------------------------
// Thread-safe references
// ---------------------------------------------------------------------------

/// The `realm_thread_safe_reference_t` of an object.
#[repr(C)]
struct ObjectReference {
    base: WrapC,
    reference: ThreadSafeReference,
}

static REFERENCE_TYPE_INFO: [Slot; 3] = si_class_type_info(b"22realm_object_reference\0", &raw const TI_TSR);
static REFERENCE_VTABLE: [Slot; 8] = [
    Slot::new(null()),
    Slot::new((&raw const REFERENCE_TYPE_INFO).cast()),
    Slot::new(reference_drop as *const u8),
    Slot::new(reference_delete as *const u8),
    Slot::new(realm_rs_h_wrapc_clone as *const u8),
    Slot::new(realm_rs_h_wrapc_is_frozen as *const u8),
    Slot::new(realm_rs_h_wrapc_equals as *const u8),
    Slot::new(realm_rs_h_wrapc_get_tsr as *const u8),
];

/// The destructor that keeps the memory.
///
/// # Safety
/// `this` must be a reference, which is not used again.
unsafe extern "C-unwind" fn reference_drop(this: *mut ObjectReference) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

extern "C-unwind" fn reference_delete(this: Box<ObjectReference>) {
    drop(this);
}

/// `realm_object_t* realm_object_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`:
/// a detached object if it was deleted after the reference was made.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_from_thread_safe_reference(
    realm: &RealmHandle,
    reference: Option<&WrapC>,
) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        let of_object = |reference: &&WrapC| reference.vptr == address_point(&REFERENCE_VTABLE);
        let Some(reference) = reference.filter(of_object) else { throw_tsr_mismatch() };
        // SAFETY: only these references have this vptr. The realm of a handle is alive.
        let object = unsafe {
            let reference = &*(&raw const *reference).cast::<ObjectReference>();
            reference.reference.resolve_object(realm.shared()) // Throws
        };
        Some(ObjectHandle::new(object))
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// `ColKey::get_type()`
fn col_type(col: i64) -> i64 {
    (col >> COL_TYPE_SHIFT) & COL_TYPE_MASK
}

/// `rlm.read_group()`
fn group_of(realm: &RealmHandle) -> &Group {
    // SAFETY: the realm of a handle is alive, and it keeps its group.
    unsafe { Group::at(read_group(realm.realm)) } // Throws
}

/// `rlm.read_group().get_table(key)`. Throws if there is no such table.
fn table_ref_of(realm: &RealmHandle, key: u32) -> TableRef {
    group_of(realm).table_ref(key) // Throws
}

/// `*rlm.read_group().get_table(key)`
fn table_of(realm: &RealmHandle, key: u32) -> &Table {
    // SAFETY: the group keeps its table accessors.
    unsafe { Table::from_ref(&table_ref_of(realm, key)) } // Throws
}

/// `throw PropertyTypeMismatch{schema.name, column_name}`
#[cold]
fn throw_type_mismatch(object: &Object, table: &Table, col: i64) -> ! {
    // SAFETY: an object that exists has a live realm, and the table is that of the object.
    unsafe { report_type_mismatch(object.realm().get(), table.as_ptr(), col) }
}

/// The values of an argument that points to `len` of them.
///
/// # Safety
/// `data` must have `len` values, which nothing changes for as long as the slice is used.
unsafe fn values<'a, T>(data: *const T, len: usize) -> &'a [T] {
    if len == 0 {
        return &[];
    }
    // SAFETY: same contract.
    unsafe { core::slice::from_raw_parts(data, len) }
}

/// The value of a property as the C API has it: a link to an object of one class also has the key of
/// the class there (`objkey_to_typed_link()`).
fn value_of(obj: &Obj, col: i64) -> RealmValue {
    let value = obj.value(col); // Throws
    if !value.is_type(data_type::LINK) {
        return to_capi(&value);
    }
    let target = get_link_target(obj.table(), col); // Throws
    // SAFETY: the target of a link column is a table of the same group.
    let target = unsafe { Table::from_ref(&target) }; // Throws
    to_capi(&Mixed::from_link(ObjLink::new(value.int_val(), target.key())))
}

// ---------------------------------------------------------------------------
// Finding and creating objects
// ---------------------------------------------------------------------------

/// `bool realm_get_num_objects(const realm_t*, realm_class_key_t, size_t* out_count)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_num_objects(
    realm: &RealmHandle,
    class: u32,
    out_count: Option<&mut MaybeUninit<usize>>,
) -> bool {
    wrap_err(|| {
        put(out_count, table_of(realm, class).clusters.len()); // Throws
        true
    })
}

/// `realm_object_t* realm_get_object(const realm_t*, realm_class_key_t, realm_object_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_object(realm: &RealmHandle, class: u32, key: i64) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        let obj = table_of(realm, class).clusters.get(key); // Throws
        // SAFETY: the object is one of this realm.
        Some(unsafe { ObjectHandle::for_object(realm.shared(), obj) }) // Throws
    })
}

/// `bool realm_object_get_parent(const realm_object_t*, realm_object_t** parent, realm_class_key_t* class_key)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_get_parent(
    object: &ObjectHandle,
    parent: Option<&mut MaybeUninit<Box<ObjectHandle>>>,
    class: Option<&mut MaybeUninit<u32>>,
) -> bool {
    wrap_err(|| {
        let obj = object.value.obj().parent_object(); // Throws
        if let Some(class) = class {
            class.write(obj.table().key()); // Throws
        }
        if let Some(parent) = parent {
            // SAFETY: the parent is in the same realm.
            parent.write(unsafe { ObjectHandle::for_object(object.value.realm(), obj) }); // Throws
        }
        true
    })
}

/// `realm_object_t* realm_object_find_with_primary_key(const realm_t*, realm_class_key_t, realm_value_t pk, bool* out_found)`:
/// null if there is no such object.
///
/// # Safety
/// The data of a string or binary in `pk` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_object_find_with_primary_key(
    realm: &RealmHandle,
    class: u32,
    pk: RealmValue,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        let table = table_of(realm, class); // Throws
        // SAFETY: same contract.
        let pk = unsafe { from_capi(pk) };
        let col = get_primary_key_column(table);
        // The key cannot be there if the property cannot have it.
        let is_possible = if pk.is_null() {
            col & COL_ATTR_NULLABLE != 0
        } else {
            col_type(col) == COL_TYPE_MIXED || i64::from(pk.m_type) == col_type(col) + 1
        };
        let key = if is_possible { find_primary_key(table, pk) } else { NULL_OBJ_KEY }; // Throws
        put(out_found, key != NULL_OBJ_KEY);
        // SAFETY: the object is one of this realm.
        (key != NULL_OBJ_KEY).then(|| unsafe { ObjectHandle::for_object(realm.shared(), table.clusters.get(key)) }) // Throws
    })
}

/// `realm_results_t* realm_object_find_all(const realm_t*, realm_class_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_find_all(realm: &RealmHandle, class: u32) -> *mut u8 {
    wrap_err(|| {
        let table = table_ref_of(realm, class); // Throws
        let block = NewHandle::alloc(size_of::<ResultsHandle>());
        let mut realm = realm.shared().clone();
        let mut results = StackResults::new();
        // SAFETY: the table is one of the realm. The results are constructed in their place, and then
        // moved to the new handle.
        Ptr(unsafe {
            results_table_c1(results.ptr(), realm.0.as_mut_ptr().cast(), table); // Throws
            results.built();
            new_results_handle(block, &mut results)
        })
    })
    .0
}

/// `realm_object_t* realm_object_create(realm_t*, realm_class_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_create(realm: &RealmHandle, class: u32) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        let table = table_of(realm, class); // Throws
        if get_primary_key_column(table) != NULL_COL_KEY {
            // SAFETY: the realm of a handle is alive. An `ObjectSchema` starts with its name.
            let name = unsafe { s_bytes(schema_for_table(realm.realm, class)) }; // Throws
            let format = c"'%1' does not have a primary key defined";
            throw_format(Class::LogicError, code::MissingPrimaryKey, format, &[p_bytes(name)]);
        }
        let obj = create_object(table, NULL_OBJ_KEY, &StdVec::EMPTY); // Throws
        // SAFETY: the object is one of this realm.
        Some(unsafe { ObjectHandle::for_object(realm.shared(), obj) }) // Throws
    })
}

/// The object with this primary key, and whether it is a new one.
fn get_or_create(realm: &RealmHandle, table: &Table, pk: &Mixed) -> (Box<ObjectHandle>, bool) {
    let mut created = false;
    let mut values = LocalVec::<FieldValue>::new();
    let obj = create_object_with_primary_key(table, pk, &mut values.0, UPDATE_MODE_ALL, Some(&mut created)); // Throws
    // SAFETY: the table is one of this realm.
    (unsafe { ObjectHandle::for_object(realm.shared(), obj) }, created) // Throws
}

/// `realm_object_t* realm_object_create_with_primary_key(realm_t*, realm_class_key_t, realm_value_t pk)`:
/// an error if the object already exists.
///
/// # Safety
/// The data of a string or binary in `pk` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_object_create_with_primary_key(
    realm: &RealmHandle,
    class: u32,
    pk: RealmValue,
) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        // SAFETY: same contract.
        let pk = unsafe { from_capi(pk) };
        let (object, created) = get_or_create(realm, table_of(realm, class), &pk); // Throws
        if !created {
            let pending = PendingException::new(L::Exception_SIZE);
            // SAFETY: the name is one in the group.
            let name = unsafe { class_name_of(group_of(realm).table_name(class)) }; // Throws
            throw_object_already_exists_in(pending, name, &pk);
        }
        Some(object)
    })
}

/// `realm_object_t* realm_object_get_or_create_with_primary_key(realm_t*, realm_class_key_t, realm_value_t pk, bool* did_create)`
///
/// # Safety
/// The data of a string or binary in `pk` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_object_get_or_create_with_primary_key(
    realm: &RealmHandle,
    class: u32,
    pk: RealmValue,
    mut did_create: Option<&mut MaybeUninit<bool>>,
) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        let table = table_of(realm, class); // Throws
        put(did_create.as_deref_mut(), false);
        // SAFETY: same contract.
        let (object, created) = get_or_create(realm, table, &unsafe { from_capi(pk) }); // Throws
        put(did_create, created);
        Some(object)
    })
}

/// `bool realm_object_delete(realm_object_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_delete(object: &ObjectHandle) -> bool {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        object.value.obj().clone().remove(); // Throws
        true
    })
}

// ---------------------------------------------------------------------------
// The object itself
// ---------------------------------------------------------------------------

/// `REALM_ASSERT_RELEASE(n == sizeof(Object))`
fn check_native_size(size: usize, line: i64) {
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/object.cpp\0");
    // The size of the C++ class, which the callers have
    const NATIVE_SIZE: usize = 0x68;
    if size != NATIVE_SIZE {
        let message = c"Assertion failed: n == sizeof(Object)";
        // SAFETY: both strings end with a NUL, and there are no values.
        unsafe { crate::terminate::terminate(message.as_ptr().cast(), FILE.as_ptr(), line, &mut [0; 2]) }
    }
}

/// `realm_object_t* _realm_object_from_native_copy(const void* pobj, size_t n)`
///
/// # Safety
/// `object` must be what [`_realm_object_get_native_ptr`] returned if `size` is right.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn _realm_object_from_native_copy(
    object: *const Object,
    size: usize,
) -> Option<Box<ObjectHandle>> {
    check_native_size(size, 155);
    // SAFETY: same contract.
    wrap_err(|| Some(ObjectHandle::new(unsafe { &*object }.clone())))
}

/// `realm_object_t* _realm_object_from_native_move(void* pobj, size_t n)`: `object` is detached then.
///
/// # Safety
/// `object` must be what [`_realm_object_get_native_ptr`] returned if `size` is right.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn _realm_object_from_native_move(
    object: *mut Object,
    size: usize,
) -> Option<Box<ObjectHandle>> {
    check_native_size(size, 165);
    // SAFETY: same contract.
    wrap_err(|| Some(ObjectHandle::new(unsafe { object.replace(Object::detached()) })))
}

/// `const void* _realm_object_get_native_ptr(realm_object_t*)`
#[no_mangle]
pub(crate) extern "C" fn _realm_object_get_native_ptr(object: Option<&ObjectHandle>) -> *const Object {
    object.map_or(null(), |object| &raw const object.value)
}

/// `bool realm_object_resolve_in(const realm_object_t*, const realm_t*, realm_object_t** resolved)`:
/// null if the object is not in the other realm.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_resolve_in(
    object: &ObjectHandle,
    realm: &RealmHandle,
    resolved: &mut MaybeUninit<Option<Box<ObjectHandle>>>,
) -> bool {
    wrap_err(|| {
        let mut found = None;
        catch_resolve_errors(|| {
            // SAFETY: the realm of a handle is alive.
            let frozen = unsafe { object.value.freeze(realm.shared()) }; // Throws
            if frozen.is_valid() {
                found = Some(ObjectHandle::new(frozen));
            }
        });
        resolved.write(found);
        true
    })
}

/// `bool realm_object_add_int(realm_object_t*, realm_property_key_t, int64_t value)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_add_int(object: &ObjectHandle, property: i64, value: i64) -> bool {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        object.value.obj().add_int(property, value); // Throws
        true
    })
}

/// `bool realm_object_is_valid(const realm_object_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_is_valid(object: &ObjectHandle) -> bool {
    object.value.is_valid()
}

/// `realm_object_key_t realm_object_get_key(const realm_object_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_get_key(object: &ObjectHandle) -> i64 {
    object.value.obj().key
}

/// `realm_class_key_t realm_object_get_table(const realm_object_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_get_table(object: &ObjectHandle) -> u32 {
    object.value.obj().table().key() // Throws
}

/// `realm_link_t`
#[repr(C)]
pub(crate) struct RealmLink {
    target_table: u32,
    target: i64,
}

/// `realm_link_t realm_object_as_link(const realm_object_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_as_link(object: &ObjectHandle) -> RealmLink {
    let link = object.value.obj().link(); // Throws
    RealmLink { target_table: link.table, target: link.key }
}

/// `char* realm_object_to_string(realm_object_t*)`: the caller frees the string.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_object_to_string(object: &ObjectHandle) -> *mut u8 {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        // SAFETY: the function constructs the string.
        let mut text = unsafe { LocalString::with(|text| _ = crate::obj::path::to_string(text, object.value.obj())) }; // Throws
        let bytes = text.bytes();
        // SAFETY: the new memory has room for the text and the NUL.
        Ptr(unsafe {
            let copy = malloc(bytes.len() + 1).cast::<u8>();
            if !copy.is_null() {
                bytes.as_ptr().copy_to_nonoverlapping(copy, bytes.len());
                copy.add(bytes.len()).write(0);
            }
            copy
        })
    })
    .0
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// Writes the values of the properties. Throws for a collection.
fn get_values(object: &Object, properties: &[i64], mut write: impl FnMut(usize, RealmValue)) {
    object.verify_attached(); // Throws
    let obj = object.obj().clone();
    for (index, &col) in properties.iter().enumerate() {
        if col & COL_ATTR_COLLECTION != 0 {
            throw_type_mismatch(object, obj.table(), col);
        }
        write(index, value_of(&obj, col)); // Throws
    }
}

/// `bool realm_get_value(const realm_object_t*, realm_property_key_t, realm_value_t* out_value)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_value(
    object: &ObjectHandle,
    property: i64,
    mut out_value: Option<&mut MaybeUninit<RealmValue>>,
) -> bool {
    wrap_err(|| {
        get_values(&object.value, &[property], |_, value| put(out_value.as_deref_mut(), value)); // Throws
        true
    })
}

/// `bool realm_get_values(const realm_object_t*, size_t num_values, const realm_property_key_t*, realm_value_t* out_values)`
///
/// # Safety
/// `properties` must have `num_values` keys. `out_values` must be null or have room for as many values.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_get_values(
    object: &ObjectHandle,
    num_values: usize,
    properties: *const i64,
    out_values: *mut RealmValue,
) -> bool {
    wrap_err(|| {
        // SAFETY: same contract.
        get_values(&object.value, unsafe { values(properties, num_values) }, |index, value| {
            if !out_values.is_null() {
                // SAFETY: same contract. There is one value for each property.
                unsafe { out_values.add(index).write(value) };
            }
        }); // Throws
        true
    })
}

/// The value of a persisted property, for `realm_get_value_by_property_index()`.
pub(super) fn value_by_property_index(object: &Object, index: usize) -> RealmValue {
    object.verify_attached(); // Throws
    let Some(class) = object.schema() else { crate::group::throw_no_such_table() };
    // SAFETY: the class is one in the schema of the realm, and it has a vector of properties.
    let col = unsafe {
        let properties = class.add(OS_PERSISTED);
        let count = (rd::<usize>(properties, size_of::<usize>()) - vbegin(properties) as usize) / PROPERTY_SIZE;
        if index >= count {
            crate::throw::throw_out_of_bounds(b"realm_get_value_by_property_index()", index, count);
        }
        rd(vbegin(properties).add(index * PROPERTY_SIZE), P_COLUMN_KEY)
    };
    value_of(object.obj(), col) // Throws
}

/// Checks all values, and then sets them.
fn set_values(object: &Object, values: impl Iterator<Item = (i64, Mixed)> + Clone, is_default: bool) {
    object.verify_attached(); // Throws
    let obj = object.obj();
    let table = obj.table(); // Throws
    for (col, value) in values.clone() {
        table.check_column(col); // Throws
        if col & COL_ATTR_COLLECTION != 0 {
            throw_type_mismatch(object, table, col);
        }
        // SAFETY: the table is that of the object, whose realm is alive. It has the column.
        unsafe { check_value_assignable_in(object.realm().get(), table.as_ptr(), col, &value) }; // Throws
    }
    for (col, value) in values {
        obj.set_value(col, value, is_default); // Throws
    }
}

/// `bool realm_set_value(realm_object_t*, realm_property_key_t, realm_value_t new_value, bool is_default)`
///
/// # Safety
/// The data of a string or binary in `new_value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_set_value(
    object: &ObjectHandle,
    property: i64,
    new_value: RealmValue,
    is_default: bool,
) -> bool {
    wrap_err(|| {
        // SAFETY: same contract.
        let value = unsafe { from_capi(new_value) };
        set_values(&object.value, core::iter::once((property, value)), is_default); // Throws
        true
    })
}

/// `bool realm_set_values(realm_object_t*, size_t num_values, const realm_property_key_t*, const realm_value_t*, bool is_default)`
///
/// # Safety
/// `properties` and `new_values` must have `num_values` elements. The data of a string or binary must
/// be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_set_values(
    object: &ObjectHandle,
    num_values: usize,
    properties: *const i64,
    new_values: *const RealmValue,
    is_default: bool,
) -> bool {
    wrap_err(|| {
        // SAFETY: same contract.
        let (properties, new_values) = unsafe { (values(properties, num_values), values(new_values, num_values)) };
        // SAFETY: same contract.
        let value = |(&col, &value)| (col, unsafe { from_capi(value) });
        set_values(&object.value, properties.iter().zip(new_values).map(value), is_default); // Throws
        true
    })
}

/// `bool realm_set_json(realm_object_t*, realm_property_key_t, const char* json_string)`
///
/// # Safety
/// `json` must be null or a C string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_set_json(object: &ObjectHandle, property: i64, json: *const c_char) -> bool {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        let mut obj = object.value.obj().clone();
        if col_type(property) != COL_TYPE_MIXED {
            throw_type_mismatch(&object.value, obj.table(), property);
        }
        // SAFETY: same contract. The object exists.
        unsafe {
            let size = if json.is_null() { 0 } else { CStr::from_ptr(json).count_bytes() };
            crate::to_json::insert::obj_set_json((&raw mut obj).cast(), property, StringData { data: json.cast(), size }); // Throws
        }
        true
    })
}

// ---------------------------------------------------------------------------
// Links and collections
// ---------------------------------------------------------------------------

/// `realm_object_t* realm_set_embedded(realm_object_t*, realm_property_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_embedded(object: &ObjectHandle, property: i64) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        let embedded = object.value.obj().create_and_set_linked(property, false); // Throws
        // SAFETY: the embedded object is in the same realm.
        Some(unsafe { ObjectHandle::for_object(object.value.realm(), embedded) }) // Throws
    })
}

/// `realm_object_t* realm_get_linked_object(realm_object_t*, realm_property_key_t)`: null for a null
/// link.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_linked_object(object: &ObjectHandle, property: i64) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        let linked = object.value.obj().linked(property); // Throws
        // SAFETY: the linked object is in the same realm.
        linked.truthy().then(|| unsafe { ObjectHandle::for_object(object.value.realm(), linked) }) // Throws
    })
}

/// A new handle for the collection at a property of an object that exists.
fn new_collection<T: Accessor>(object: &Object, property: i64) -> Option<Box<CollectionHandle<T>>> {
    // SAFETY: an object that exists is one of its realm, which is alive.
    Some(CollectionHandle::new(unsafe { Collection::of_object(object.realm(), object.obj(), property) })) // Throws
}

/// `realm_list_t* realm_set_list(realm_object_t*, realm_property_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_list(object: &ObjectHandle, property: i64) -> Option<Box<CollectionHandle<List>>> {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        object.value.obj().set_collection(property, CollectionType::List); // Throws
        new_collection(&object.value, property) // Throws
    })
}

/// `realm_dictionary_t* realm_set_dictionary(realm_object_t*, realm_property_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_dictionary(
    object: &ObjectHandle,
    property: i64,
) -> Option<Box<CollectionHandle<Dictionary>>> {
    wrap_err(|| {
        object.value.verify_attached(); // Throws
        object.value.obj().set_collection(property, CollectionType::Dictionary); // Throws
        new_collection(&object.value, property) // Throws
    })
}

/// The collection at a property that has this kind of collection (`attribute`), or any value.
fn get_collection<T: Accessor>(object: &Object, property: i64, attribute: i64) -> Option<Box<CollectionHandle<T>>> {
    wrap_err(|| {
        object.verify_attached(); // Throws
        let table = object.obj().table(); // Throws
        table.check_column(property); // Throws
        if property & attribute == 0 && col_type(property) != COL_TYPE_MIXED {
            throw_type_mismatch(object, table, property);
        }
        new_collection(object, property) // Throws
    })
}

/// `realm_list_t* realm_get_list(realm_object_t*, realm_property_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_list(object: &ObjectHandle, property: i64) -> Option<Box<CollectionHandle<List>>> {
    get_collection(&object.value, property, COL_ATTR_LIST)
}

/// `realm_set_t* realm_get_set(realm_object_t*, realm_property_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_set(object: &ObjectHandle, property: i64) -> Option<Box<CollectionHandle<Set>>> {
    get_collection(&object.value, property, COL_ATTR_SET)
}

/// `realm_dictionary_t* realm_get_dictionary(realm_object_t*, realm_property_key_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_dictionary(
    object: &ObjectHandle,
    property: i64,
) -> Option<Box<CollectionHandle<Dictionary>>> {
    get_collection(&object.value, property, COL_ATTR_DICTIONARY)
}
