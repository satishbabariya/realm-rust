//! `object-store/c_api/schema.cpp`: `realm_schema_t`, making a schema from the descriptions of its classes and
//! properties, and reading the schema of an open realm.
//!
//! The strings of the descriptions that this gives out are those of the schema, so they are valid until it changes.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};
use core::mem::{offset_of, size_of, MaybeUninit};
use core::ptr::{null, null_mut};

use super::collection::put;
use super::conversion::{conversion_terminate, schema_for_table, RealmValue};
use super::handles::{
    realm_rs_h_wrapc_get_tsr, realm_rs_h_wrapc_is_frozen, RealmHandle, WrapC, TI_WRAPC, WRAPC_COOKIE,
};
use super::wrap_err;
use crate::abi::vtable::{address_point, si_class_type_info, Slot};
use crate::db::p_bytes;
use crate::error_codes::code;
use crate::group::Group;
use crate::object_store::object_schema::{ObjectSchema, Property, PropertyType};
use crate::object_store::object_store::{class_name, schema_version, verify_valid};
use crate::object_store::schema::Schema;
use crate::object_store::shared_realm::{self as R, schema_of, StdFunction, R_SCHEMA_VERSION};
use crate::query::inline::rd;
use crate::serializer::{s_bytes, s_copy_assign};
use crate::throw::{throw_format, Class};

// realm_property_type_e
const RLM_PROPERTY_TYPE_INT: u32 = 0;
const RLM_PROPERTY_TYPE_BOOL: u32 = 1;
const RLM_PROPERTY_TYPE_STRING: u32 = 2;
const RLM_PROPERTY_TYPE_BINARY: u32 = 4;
const RLM_PROPERTY_TYPE_MIXED: u32 = 6;
const RLM_PROPERTY_TYPE_TIMESTAMP: u32 = 8;
const RLM_PROPERTY_TYPE_FLOAT: u32 = 9;
const RLM_PROPERTY_TYPE_DOUBLE: u32 = 10;
const RLM_PROPERTY_TYPE_DECIMAL128: u32 = 11;
const RLM_PROPERTY_TYPE_OBJECT: u32 = 12;
const RLM_PROPERTY_TYPE_LINKING_OBJECTS: u32 = 14;
const RLM_PROPERTY_TYPE_OBJECT_ID: u32 = 15;
const RLM_PROPERTY_TYPE_UUID: u32 = 17;

// realm_collection_type_e
const RLM_COLLECTION_TYPE_NONE: u32 = 0;
const RLM_COLLECTION_TYPE_LIST: u32 = 1;
const RLM_COLLECTION_TYPE_SET: u32 = 2;
const RLM_COLLECTION_TYPE_DICTIONARY: u32 = 4;

// realm_class_flags_e / realm_property_flags_e
const RLM_CLASS_MASK: u32 = 3;
const RLM_PROPERTY_NULLABLE: u32 = 1;
const RLM_PROPERTY_PRIMARY_KEY: u32 = 2;
const RLM_PROPERTY_INDEXED: u32 = 4;
const RLM_PROPERTY_FULLTEXT_INDEXED: u32 = 8;

/// The types that C has a number for.
const PROPERTY_TYPES: [(u32, PropertyType); 13] = [
    (RLM_PROPERTY_TYPE_INT, PropertyType::INT),
    (RLM_PROPERTY_TYPE_BOOL, PropertyType::BOOL),
    (RLM_PROPERTY_TYPE_STRING, PropertyType::STRING),
    (RLM_PROPERTY_TYPE_BINARY, PropertyType::DATA),
    (RLM_PROPERTY_TYPE_MIXED, PropertyType::MIXED),
    (RLM_PROPERTY_TYPE_TIMESTAMP, PropertyType::DATE),
    (RLM_PROPERTY_TYPE_FLOAT, PropertyType::FLOAT),
    (RLM_PROPERTY_TYPE_DOUBLE, PropertyType::DOUBLE),
    (RLM_PROPERTY_TYPE_DECIMAL128, PropertyType::DECIMAL),
    (RLM_PROPERTY_TYPE_OBJECT, PropertyType::OBJECT),
    (RLM_PROPERTY_TYPE_LINKING_OBJECTS, PropertyType::LINKING_OBJECTS),
    (RLM_PROPERTY_TYPE_OBJECT_ID, PropertyType::OBJECT_ID),
    (RLM_PROPERTY_TYPE_UUID, PropertyType::UUID),
];

/// `realm_property_info_t`.
#[repr(C)]
pub struct PropertyInfo {
    name: *const c_char,
    public_name: *const c_char,
    ty: u32,
    collection_type: u32,
    link_target: *const c_char,
    link_origin_property_name: *const c_char,
    key: i64,
    flags: u32,
}
const _: () = assert!(
    size_of::<PropertyInfo>() == 0x38
        && offset_of!(PropertyInfo, ty) == 0x10
        && offset_of!(PropertyInfo, collection_type) == 0x14
        && offset_of!(PropertyInfo, link_target) == 0x18
        && offset_of!(PropertyInfo, link_origin_property_name) == 0x20
        && offset_of!(PropertyInfo, key) == 0x28
        && offset_of!(PropertyInfo, flags) == 0x30
);

/// `realm_class_info_t`.
#[repr(C)]
pub struct ClassInfo {
    name: *const c_char,
    primary_key: *const c_char,
    num_properties: usize,
    num_computed_properties: usize,
    key: u32,
    flags: u32,
}
const _: () = assert!(
    size_of::<ClassInfo>() == 0x28
        && offset_of!(ClassInfo, num_properties) == 0x10
        && offset_of!(ClassInfo, num_computed_properties) == 0x18
        && offset_of!(ClassInfo, key) == 0x20
        && offset_of!(ClassInfo, flags) == 0x24
);

// ---------------------------------------------------------------------------
// The handle
// ---------------------------------------------------------------------------

/// The schema of a handle: its own, or that of a realm or of the caller of a callback.
enum Source {
    Owned(Schema),
    /// The user keeps the owner alive for as long as the handle.
    Borrowed(*const Schema),
}

/// `realm_schema_t`
#[repr(C)]
pub(crate) struct SchemaHandle {
    base: WrapC,
    source: Source,
}

static HANDLE_TYPE_INFO: [Slot; 3] = si_class_type_info(b"12realm_schema\0", &raw const TI_WRAPC);
static HANDLE_VTABLE: [Slot; 8] = [
    Slot::new(null()),
    Slot::new((&raw const HANDLE_TYPE_INFO).cast()),
    Slot::new(handle_drop as *const u8),
    Slot::new(handle_delete as *const u8),
    Slot::new(handle_clone as *const u8),
    Slot::new(realm_rs_h_wrapc_is_frozen as *const u8),
    Slot::new(handle_equals as *const u8),
    Slot::new(realm_rs_h_wrapc_get_tsr as *const u8),
];

impl SchemaHandle {
    fn from_source(source: Source) -> Self {
        SchemaHandle { base: WrapC { vptr: address_point(&HANDLE_VTABLE), cookie: WRAPC_COOKIE }, source }
    }

    pub(super) fn new(schema: Schema) -> Box<Self> {
        Box::new(Self::from_source(Source::Owned(schema)))
    }

    /// A handle for a schema that something else owns.
    ///
    /// # Safety
    /// The handle must not be used after the schema is gone.
    pub(super) unsafe fn borrowed(schema: *const Schema) -> Self {
        Self::from_source(Source::Borrowed(schema))
    }

    pub(super) fn schema(&self) -> &Schema {
        match &self.source {
            Source::Owned(schema) => schema,
            // SAFETY: the handle is used, so the schema still exists.
            Source::Borrowed(schema) => unsafe { &**schema },
        }
    }
}

/// The destructor that keeps the memory.
///
/// # Safety
/// `this` must be a handle, which is not used again.
unsafe extern "C-unwind" fn handle_drop(this: *mut SchemaHandle) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

extern "C-unwind" fn handle_delete(this: Box<SchemaHandle>) {
    drop(this);
}

/// The clone has its own schema.
extern "C-unwind" fn handle_clone(this: &SchemaHandle) -> Box<SchemaHandle> {
    SchemaHandle::new(this.schema().clone())
}

extern "C-unwind" fn handle_equals(this: &SchemaHandle, other: &WrapC) -> bool {
    if other.vptr != this.base.vptr {
        return false;
    }
    // SAFETY: only these handles have this vptr.
    let other = unsafe { &*(&raw const *other).cast::<SchemaHandle>() };
    this.schema() == other.schema()
}

// ---------------------------------------------------------------------------
// From C and to C
// ---------------------------------------------------------------------------

/// The bytes of a string of C. A null pointer is no string.
///
/// # Safety
/// `string` must be null, or a string that does not change during `'a`.
unsafe fn text<'a>(string: *const c_char) -> Option<&'a [u8]> {
    // SAFETY: same contract.
    (!string.is_null()).then(|| unsafe { CStr::from_ptr(string) }.to_bytes())
}

/// The elements of an array of C. The pointer may be null if there are none.
///
/// # Safety
/// `items` must have `len` elements that do not change during `'a`.
unsafe fn array<'a, T>(items: *const T, len: usize) -> &'a [T] {
    if len == 0 {
        return &[];
    }
    // SAFETY: same contract.
    unsafe { core::slice::from_raw_parts(items, len) }
}

/// `Property from_capi(const realm_property_info_t&)`
///
/// # Safety
/// The strings must be strings.
unsafe fn property_from_capi(info: &PropertyInfo) -> Property {
    let has = |flag| info.flags & flag != 0;
    let Some((_, base)) = PROPERTY_TYPES.iter().find(|(number, _)| *number == info.ty) else {
        // SAFETY: the text ends with a NUL.
        unsafe { conversion_terminate(b"Unsupported property type\0", 394) }
    };
    let collection = match info.collection_type {
        RLM_COLLECTION_TYPE_LIST => PropertyType::ARRAY,
        RLM_COLLECTION_TYPE_SET => PropertyType::SET,
        RLM_COLLECTION_TYPE_DICTIONARY => PropertyType::DICTIONARY,
        _ => 0,
    };
    let nullable = if has(RLM_PROPERTY_NULLABLE) { PropertyType::NULLABLE } else { 0 };
    // SAFETY: same contract.
    let name = |string| unsafe { text(string) }.unwrap_or_default().into();
    Property {
        name: name(info.name),
        public_name: name(info.public_name),
        property_type: PropertyType(base.0 | collection | nullable),
        object_type: name(info.link_target),
        link_origin_property_name: name(info.link_origin_property_name),
        is_primary: has(RLM_PROPERTY_PRIMARY_KEY),
        is_indexed: has(RLM_PROPERTY_INDEXED),
        is_fulltext_indexed: has(RLM_PROPERTY_FULLTEXT_INDEXED),
        ..Property::default()
    }
}

/// `realm_property_info_t to_capi(const Property&)`
fn property_to_capi(property: &Property) -> PropertyInfo {
    let ty = property.property_type;
    let Some((number, _)) = PROPERTY_TYPES.iter().find(|(_, base)| ty.is(*base)) else {
        // SAFETY: the text ends with a NUL.
        unsafe { conversion_terminate(b"Unsupported property type\0", 361) }
    };
    let flags = [
        (property.is_indexed, RLM_PROPERTY_INDEXED),
        (property.is_fulltext_indexed, RLM_PROPERTY_FULLTEXT_INDEXED),
        (property.is_primary, RLM_PROPERTY_PRIMARY_KEY),
        (ty.is_nullable(), RLM_PROPERTY_NULLABLE),
    ];
    PropertyInfo {
        name: property.name.as_ptr().cast(),
        public_name: property.public_name.as_ptr().cast(),
        ty: *number,
        collection_type: if ty.has(PropertyType::DICTIONARY) {
            RLM_COLLECTION_TYPE_DICTIONARY
        } else if ty.is_set() {
            RLM_COLLECTION_TYPE_SET
        } else if ty.is_array() {
            RLM_COLLECTION_TYPE_LIST
        } else {
            RLM_COLLECTION_TYPE_NONE
        },
        link_target: property.object_type.as_ptr().cast(),
        link_origin_property_name: property.link_origin_property_name.as_ptr().cast(),
        key: property.column_key,
        flags: flags.into_iter().filter(|(is_set, _)| *is_set).map(|(_, flag)| flag).sum(),
    }
}

/// `realm_class_info_t to_capi(const ObjectSchema&)`
fn class_to_capi(class: &ObjectSchema) -> ClassInfo {
    if class.table_type > 2 {
        let message = format!("Invalid table type: {}\0", class.table_type).leak();
        // SAFETY: the text ends with a NUL.
        unsafe { conversion_terminate(message.as_bytes(), 501) }
    }
    ClassInfo {
        name: class.name.as_ptr().cast(),
        primary_key: class.primary_key.as_ptr().cast(),
        num_properties: class.persisted_properties.len(),
        num_computed_properties: class.computed_properties.len(),
        key: class.table_key,
        flags: class.table_type.into(),
    }
}

/// Writes all `items` to `out`, if there is room for them, and their number to `out_n`.
///
/// # Safety
/// `out` must be null or have room for `max` elements.
unsafe fn put_all<T>(items: impl ExactSizeIterator<Item = T>, out: *mut T, max: usize, out_n: Option<&mut MaybeUninit<usize>>) {
    let len = items.len();
    put(out_n, len);
    if !out.is_null() && max >= len {
        for (at, item) in items.enumerate() {
            // SAFETY: same contract. There are no more items than `max`.
            unsafe { out.add(at).write(item) };
        }
    }
}

/// Writes whether there is a `found`, and what it is.
fn put_found<T, U>(found: Option<&T>, to_capi: fn(&T) -> U, out_found: Option<&mut MaybeUninit<bool>>, out: Option<&mut MaybeUninit<U>>) {
    put(out_found, found.is_some());
    if let (Some(found), Some(out)) = (found, out) {
        out.write(to_capi(found));
    }
}

/// The schema of the realm of a handle.
fn realm_schema(realm: &RealmHandle) -> &Schema {
    // SAFETY: the realm of a handle is alive. The entry points do not change its schema while they read it.
    unsafe { schema_of(realm.realm) }
}

/// The class with this key. Throws if there is none.
fn class_of(realm: &RealmHandle, key: u32) -> &ObjectSchema {
    // SAFETY: as above.
    unsafe { schema_for_table(realm.realm, key) } // Throws
}

fn all_properties(class: &ObjectSchema) -> impl ExactSizeIterator<Item = &Property> {
    let (persisted, computed) = (&class.persisted_properties, &class.computed_properties);
    (0..persisted.len() + computed.len()).map(|at| persisted.get(at).unwrap_or_else(|| &computed[at - persisted.len()]))
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

/// `realm_schema_t* realm_schema_new(const realm_class_info_t*, size_t num_classes, const realm_property_info_t** class_properties)`
///
/// # Safety
/// There must be `num_classes` classes, and as many arrays of their properties, with the computed ones last. All
/// strings must be strings.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_schema_new(
    classes: *const ClassInfo,
    num_classes: usize,
    class_properties: *const *const PropertyInfo,
) -> Option<Box<SchemaHandle>> {
    wrap_err(|| {
        // SAFETY: same contract.
        let (classes, properties) = unsafe { (array(classes, num_classes), array(class_properties, num_classes)) };
        let class = |(info, properties): (&ClassInfo, &*const PropertyInfo)| {
            // SAFETY: same contract.
            let (name, primary_key, properties) = unsafe {
                let len = info.num_properties + info.num_computed_properties;
                (text(info.name), text(info.primary_key), array(*properties, len))
            };
            // SAFETY: same contract.
            let from_capi = |property| unsafe { property_from_capi(property) };
            let (persisted, computed) = properties.split_at(info.num_properties);
            ObjectSchema {
                name: name.unwrap_or_default().into(),
                persisted_properties: persisted.iter().map(from_capi).collect(),
                computed_properties: computed.iter().map(from_capi).collect(),
                primary_key: primary_key.unwrap_or_default().into(),
                table_type: (info.flags & RLM_CLASS_MASK) as u8,
                ..ObjectSchema::default()
            }
        };
        Some(SchemaHandle::new(classes.iter().zip(properties).map(class).collect::<Vec<_>>().into()))
    })
}

/// `realm_schema_t* realm_get_schema(const realm_t*)`: the handle is valid for as long as the realm.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_schema(realm: &RealmHandle) -> Option<Box<SchemaHandle>> {
    // SAFETY: the user keeps the realm open.
    wrap_err(|| Some(Box::new(unsafe { SchemaHandle::borrowed(realm_schema(realm)) })))
}

/// `uint64_t realm_get_schema_version(const realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_schema_version(realm: &RealmHandle) -> u64 {
    // SAFETY: the realm of a handle is alive.
    unsafe { rd(realm.realm, R_SCHEMA_VERSION) }
}

/// `uint64_t realm_get_persisted_schema_version(const realm_config_t*)`: a
/// default `RealmConfig` with the path and key copied, opened through a
/// by-value copy. Not wrapped: errors propagate to the caller.
///
/// # Safety
/// `config` is a live `realm_config_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_persisted_schema_version(config: *const u8) -> u64 {
    let src = config.wrapping_add(0x10);
    let mut conf = super::realm::StackConfig::new();
    let c = conf.ptr();
    // SAFETY: `c` is a zeroed config buffer; `RealmConfig()`, whose schema
    // version is already `NotVersioned`.
    unsafe { super::realm::default_config(c) };
    conf.live = true;
    // SAFETY: both configs are live; `config` is not this config.
    unsafe {
        s_copy_assign(c.add(R::C_PATH), s_bytes(src.add(R::C_PATH)));
        let key = src.add(R::C_ENC_KEY);
        let (b, e): (*const u8, *const u8) = (rd(key, 0), rd(key, 8));
        super::realm::char_vector_assign_fresh(c.add(R::C_ENC_KEY), b, e as usize - b as usize);
    }
    let mut realm: [*mut u8; 2] = [null_mut(); 2];
    {
        let mut copy = super::realm::StackConfig::new();
        // SAFETY: `conf` is live; the copy is the by-value argument.
        unsafe { R::realm_config_copy_c1(copy.ptr(), c) };
        copy.live = true;
        // SAFETY: the copy is a live config, moved from by the callee.
        unsafe { R::get_shared_realm(&mut realm, copy.ptr()) };
    }
    let guard = OwnedRealm(realm);
    // SAFETY: the realm is open.
    schema_version(unsafe { Group::at(R::read_group(guard.0[0])) })
}

/// A `shared_ptr<Realm>` released on scope exit.
struct OwnedRealm([*mut u8; 2]);
impl Drop for OwnedRealm {
    fn drop(&mut self) {
        if !self.0[1].is_null() {
            // SAFETY: this object holds one reference.
            unsafe { crate::db::sp_release(self.0[1]) }
        }
    }
}

/// `bool realm_schema_validate(const realm_schema_t*, uint64_t validation_mode)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_schema_validate(schema: &SchemaHandle, validation_mode: u64) -> bool {
    wrap_err(|| {
        verify_valid(&schema.schema().validate(validation_mode)); // Throws
        true
    })
}

/// `bool realm_update_schema(realm_t*, const realm_schema_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_update_schema(realm: &RealmHandle, schema: &SchemaHandle) -> bool {
    wrap_err(|| {
        let (schema, none) = (schema.schema().clone(), StdFunction::empty());
        // SAFETY: the realm of a handle is alive.
        unsafe { R::update_schema(realm.realm, schema, 0, &none, &none, false) }; // Throws
        true
    })
}

/// `bool realm_schema_rename_property(realm_t*, realm_schema_t*, const char* object_type, const char* old_name, const char* new_name)`
///
/// # Safety
/// The names must be null or strings.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_schema_rename_property(
    realm: &RealmHandle,
    schema: &SchemaHandle,
    object_type: *const c_char,
    old_name: *const c_char,
    new_name: *const c_char,
) -> bool {
    wrap_err(|| {
        // SAFETY: same contract.
        let [class, old_name, new_name] = [object_type, old_name, new_name].map(|name| unsafe { text(name) }.unwrap_or_default());
        // SAFETY: the realm of a handle is alive.
        unsafe { R::rename_property(realm.realm, &mut schema.schema().clone(), class, old_name, new_name) }; // Throws
        true
    })
}

/// `size_t realm_get_num_classes(const realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_num_classes(realm: &RealmHandle) -> usize {
    realm_schema(realm).len()
}

/// `bool realm_get_class_keys(const realm_t*, realm_class_key_t* out_keys, size_t max, size_t* out_n)`
///
/// # Safety
/// `out_keys` must be null or have room for `max` keys.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_get_class_keys(
    realm: &RealmHandle,
    out_keys: *mut u32,
    max: usize,
    out_n: Option<&mut MaybeUninit<usize>>,
) -> bool {
    wrap_err(|| {
        // SAFETY: same contract.
        unsafe { put_all(realm_schema(realm).iter().map(|class| class.table_key), out_keys, max, out_n) };
        true
    })
}

/// `bool realm_find_class(const realm_t*, const char* name, bool* out_found, realm_class_info_t* out_class_info)`
///
/// # Safety
/// `name` must be null or a string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_find_class(
    realm: &RealmHandle,
    name: *const c_char,
    out_found: Option<&mut MaybeUninit<bool>>,
    out_class_info: Option<&mut MaybeUninit<ClassInfo>>,
) -> bool {
    wrap_err(|| {
        // SAFETY: same contract.
        let class = unsafe { text(name) }.and_then(|name| realm_schema(realm).find(name));
        put_found(class, class_to_capi, out_found, out_class_info);
        true
    })
}

/// `bool realm_get_class(const realm_t*, realm_class_key_t, realm_class_info_t* out_class_info)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_class(realm: &RealmHandle, key: u32, out_class_info: &mut MaybeUninit<ClassInfo>) -> bool {
    wrap_err(|| {
        out_class_info.write(class_to_capi(class_of(realm, key))); // Throws
        true
    })
}

/// `bool realm_get_class_properties(const realm_t*, realm_class_key_t, realm_property_info_t* out_properties, size_t max, size_t* out_n)`
///
/// # Safety
/// `out_properties` must be null or have room for `max` properties.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_get_class_properties(
    realm: &RealmHandle,
    key: u32,
    out_properties: *mut PropertyInfo,
    max: usize,
    out_n: Option<&mut MaybeUninit<usize>>,
) -> bool {
    wrap_err(|| {
        let properties = all_properties(class_of(realm, key)); // Throws
        // SAFETY: same contract.
        unsafe { put_all(properties.map(property_to_capi), out_properties, max, out_n) };
        true
    })
}

/// `bool realm_get_property_keys(const realm_t*, realm_class_key_t, realm_property_key_t* out_keys, size_t max, size_t* out_n)`
///
/// # Safety
/// `out_keys` must be null or have room for `max` keys.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_get_property_keys(
    realm: &RealmHandle,
    key: u32,
    out_keys: *mut i64,
    max: usize,
    out_n: Option<&mut MaybeUninit<usize>>,
) -> bool {
    wrap_err(|| {
        let properties = all_properties(class_of(realm, key)); // Throws
        // SAFETY: same contract.
        unsafe { put_all(properties.map(|property| property.column_key), out_keys, max, out_n) };
        true
    })
}

/// `bool realm_get_value_by_property_index(const realm_object_t*, size_t prop_index, realm_value_t* out_value)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_value_by_property_index(
    object: &super::object::ObjectHandle,
    prop_index: usize,
    out_value: &mut MaybeUninit<RealmValue>,
) -> bool {
    wrap_err(|| {
        out_value.write(super::object::value_by_property_index(&object.value, prop_index)); // Throws
        true
    })
}

/// `bool realm_get_property(const realm_t*, realm_class_key_t, realm_property_key_t, realm_property_info_t* out_property_info)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_property(
    realm: &RealmHandle,
    class_key: u32,
    key: i64,
    out_property_info: &mut MaybeUninit<PropertyInfo>,
) -> bool {
    wrap_err(|| {
        let class = class_of(realm, class_key); // Throws
        let Some(property) = class.properties().find(|property| property.column_key == key) else {
            // SAFETY: the realm of a handle is alive.
            let class = class_name(unsafe { Group::at(R::read_group(realm.realm)) }, class_key); // Throws
            let format = c"Invalid property for object type: %1";
            throw_format(Class::InvalidColumnKey, code::InvalidProperty, format, &[p_bytes(&class)])
        };
        out_property_info.write(property_to_capi(property));
        true
    })
}

/// `bool realm_find_property(const realm_t*, realm_class_key_t, const char* name, bool* out_found, realm_property_info_t* out_property_info)`
///
/// # Safety
/// `name` must be null or a string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_find_property(
    realm: &RealmHandle,
    class_key: u32,
    name: *const c_char,
    out_found: Option<&mut MaybeUninit<bool>>,
    out_property_info: Option<&mut MaybeUninit<PropertyInfo>>,
) -> bool {
    wrap_err(|| {
        let class = class_of(realm, class_key); // Throws
        // SAFETY: same contract.
        let property = unsafe { text(name) }.and_then(|name| class.property(name));
        put_found(property, property_to_capi, out_found, out_property_info);
        true
    })
}

/// `bool realm_find_property_by_public_name(const realm_t*, realm_class_key_t, const char* public_name, bool* out_found, realm_property_info_t* out_property_info)`
///
/// # Safety
/// `public_name` must be null or a string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_find_property_by_public_name(
    realm: &RealmHandle,
    class_key: u32,
    public_name: *const c_char,
    out_found: Option<&mut MaybeUninit<bool>>,
    out_property_info: Option<&mut MaybeUninit<PropertyInfo>>,
) -> bool {
    wrap_err(|| {
        let class = class_of(realm, class_key); // Throws
        // SAFETY: same contract.
        let property = unsafe { text(public_name) }.and_then(|name| class.public_property(name));
        put_found(property, property_to_capi, out_found, out_property_info);
        true
    })
}
