//! `object-store/c_api/schema.cpp`: building a `realm_schema_t` from the C
//! class and property descriptions, and reading the schema of an open realm.
//!
//! A `realm_schema` is a `WrapC` (vptr, cookie), an owning
//! `unique_ptr<Schema>` and the `const Schema*` it reads through; its handle
//! class lives in `handles.rs`. The `Property` and `ObjectSchema` layouts and
//! the vector helpers are those of `object_store/schema.rs`.
//!
//! `realm_schema_new` builds every `Property` on the stack and moves it into
//! a vector reserved to its exact size, so no vector ever grows; the strings
//! are assigned with `assign(const char*)` in declaration order. The
//! schema-changed callback's `UniqueFunction` implementation lives in
//! `realm.rs` with the other callback lambdas.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::conversion::{conversion_terminate, schema_for_table, RealmValue};
use super::handles::{schema_handle_init, schema_handle_ptr, SchemaHandle};
use super::list::{NewGuard, WrapC};
use super::wrap_err;
use crate::cxx::{operator_new, PendingException};
use crate::query_engine::throw_length_error;
use crate::db::{p_uint, LocalString, Printable};
use crate::object_store::object_schema::{object_schema_c1_default, object_schema_d1, property_destroy};
use crate::object_store::object_schema::{property_for_name_const, property_for_public_name_const};
use crate::object_store::schema::{
    rd, relocate, schema_copy_c1, schema_d1, schema_find_name_const, schema_from_vector, schema_validate, vallocate,
    vbegin, vector_destroy, vector_push, vend, vinit, vlen, vset, wr, ObjectSchemaElem, OS_COMPUTED, OS_NAME,
    OS_PERSISTED, OS_PRIMARY_KEY, OS_SIZE, OS_STRINGS, OS_TABLE_KEY, OS_TABLE_TYPE, PROPERTY_SIZE, PROPERTY_STRINGS,
    PT_ARRAY, PT_DICTIONARY, PT_FLAGS, PT_NULLABLE, PT_SET, P_COLUMN_KEY, P_IS_FULLTEXT, P_IS_INDEXED, P_IS_PRIMARY,
    P_LINK_ORIGIN, P_NAME, P_OBJECT_TYPE, P_PUBLIC_NAME, P_TYPE,
};
use crate::object_store::shared_realm::{self as R, StdFunction, R_SCHEMA, R_SCHEMA_VERSION};
use crate::serializer::{s_assign, s_bytes, s_copy_assign, s_init_empty, s_ptr};
use core::ffi::{c_char, CStr};
use core::mem::{offset_of, size_of};
use core::ptr::null_mut;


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

// PropertyType without its flags
const PT_INT: u16 = 0;
const PT_BOOL: u16 = 1;
const PT_STRING: u16 = 2;
const PT_DATA: u16 = 3;
const PT_DATE: u16 = 4;
const PT_FLOAT: u16 = 5;
const PT_DOUBLE: u16 = 6;
const PT_OBJECT: u16 = 7;
const PT_LINKING_OBJECTS: u16 = 8;
const PT_MIXED: u16 = 9;
const PT_OBJECT_ID: u16 = 10;
const PT_DECIMAL: u16 = 11;
const PT_UUID: u16 = 12;

/// The null `ColKey`.
const NULL_COL_KEY: i64 = i64::MAX;
/// `vector<Property>::max_size()` / `vector<ObjectSchema>::max_size()`.
const PROPERTY_MAX: usize = isize::MAX as usize / PROPERTY_SIZE;
const OS_MAX: usize = isize::MAX as usize / OS_SIZE;
/// `sizeof(Schema)` (a `vector<ObjectSchema>`).
const SCHEMA_SIZE: usize = 0x18;
/// `ErrorCodes::InvalidProperty`.
const INVALID_PROPERTY: i32 = crate::error_codes::code::InvalidProperty;

/// `realm_property_info_t`.
#[repr(C)]
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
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

/// `realm_t`: `WrapC`, then the `shared_ptr<Realm>`.
#[repr(C)]
struct RealmT {
    base: WrapC,
    realm: *mut u8,
    ctrl: *mut u8,
}
const _: () = assert!(size_of::<RealmT>() == 0x20 && offset_of!(RealmT, realm) == 0x10);

/// `realm->get()`.
///
/// # Safety
/// `realm` is a live `realm_t`.
unsafe fn realm_of(realm: *const u8) -> *mut u8 {
    // SAFETY: caller contract.
    unsafe { (*realm.cast::<RealmT>()).realm }
}

/// `Realm::schema()`.
fn schema_of(r: *mut u8) -> *mut u8 {
    r.wrapping_add(R_SCHEMA)
}

/// `StringData(const char*)`: a null pointer gives the null string.
///
/// # Safety
/// `s` is null or NUL-terminated.
unsafe fn sd(s: *const c_char) -> (*const u8, usize) {
    if s.is_null() {
        (s.cast(), 0)
    } else {
        // SAFETY: caller contract.
        (s.cast(), unsafe { CStr::from_ptr(s) }.count_bytes())
    }
}

/// `std::string::assign(const char*)` (`_M_replace(0, size(), s, strlen(s))`).
///
/// # Safety
/// `dst` is a live `std::string`; `s` is NUL-terminated.
unsafe fn assign_cstr(dst: *mut u8, s: *const c_char) {
    // SAFETY: caller contract.
    unsafe { s_assign(dst, CStr::from_ptr(s).to_bytes()) }
}

/// `std::vector<T>::reserve(n)` on an empty vector without storage: exactly
/// `n` elements, nothing for zero.
///
/// # Safety
/// `v` is an empty vector without storage of `elem`-byte elements.
unsafe fn reserve_fresh(v: *mut u8, n: usize, elem: usize, max: usize) {
    if n > max {
        // SAFETY: throws std::length_error.
        unsafe { throw_length_error(c"vector::reserve".as_ptr().cast()) }
    }
    if n == 0 {
        return;
    }
    // SAFETY: `operator new` may throw; the vector is untouched then.
    unsafe {
        let p = vallocate(n, elem);
        vset(v, p, p, p.add(n * elem));
    }
}

/// A `Property` or `ObjectSchema` on the stack, destroyed on scope exit
/// unless it was moved from.
#[repr(C, align(8))]
struct StackObj<const N: usize> {
    buf: [u64; N],
    live: Option<unsafe fn(*mut u8)>,
}
impl<const N: usize> StackObj<N> {
    fn new() -> Self {
        StackObj { buf: [0; N], live: None }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl<const N: usize> Drop for StackObj<N> {
    fn drop(&mut self) {
        if let Some(d) = self.live {
            // SAFETY: the object was constructed in place and not moved.
            unsafe { d(self.buf.as_mut_ptr().cast()) }
        }
    }
}
type StackProperty = StackObj<{ PROPERTY_SIZE / 8 }>;
type StackObjectSchema = StackObj<{ OS_SIZE / 8 }>;

/// `property_destroy` as a plain fn pointer.
///
/// # Safety
/// `p` is a live `Property`.
unsafe fn destroy_property(p: *mut u8) {
    // SAFETY: caller contract.
    unsafe { property_destroy(p) }
}

/// `~ObjectSchema()` as a plain fn pointer.
///
/// # Safety
/// `p` is a live `ObjectSchema`.
unsafe fn destroy_object_schema(p: *mut u8) {
    // SAFETY: caller contract.
    unsafe { object_schema_d1(p) }
}

/// `PropertyType from_capi(realm_property_type_e)`.
///
/// # Safety
/// Terminates the process on an unknown type.
unsafe fn property_type_from_capi(t: u32) -> u16 {
    match t {
        RLM_PROPERTY_TYPE_INT => PT_INT,
        RLM_PROPERTY_TYPE_BOOL => PT_BOOL,
        RLM_PROPERTY_TYPE_STRING => PT_STRING,
        RLM_PROPERTY_TYPE_BINARY => PT_DATA,
        RLM_PROPERTY_TYPE_MIXED => PT_MIXED,
        RLM_PROPERTY_TYPE_TIMESTAMP => PT_DATE,
        RLM_PROPERTY_TYPE_FLOAT => PT_FLOAT,
        RLM_PROPERTY_TYPE_DOUBLE => PT_DOUBLE,
        RLM_PROPERTY_TYPE_DECIMAL128 => PT_DECIMAL,
        RLM_PROPERTY_TYPE_OBJECT => PT_OBJECT,
        RLM_PROPERTY_TYPE_LINKING_OBJECTS => PT_LINKING_OBJECTS,
        RLM_PROPERTY_TYPE_OBJECT_ID => PT_OBJECT_ID,
        RLM_PROPERTY_TYPE_UUID => PT_UUID,
        // SAFETY: REALM_TERMINATE.
        _ => unsafe { conversion_terminate(b"Unsupported property type\0", 394) },
    }
}

/// `Property from_capi(const realm_property_info_t&)` into the stack
/// `Property` `p`: default-constructed, then the four strings and the type in
/// declaration order.
///
/// # Safety
/// `info`'s four strings are NUL-terminated.
unsafe fn property_from_capi(p: &mut StackProperty, info: &PropertyInfo) {
    // Upstream's `from_capi(const realm_property_info_t&)` is `noexcept`: an
    // exception escaping it (from a string assignment) terminates.
    crate::cxx::noexcept(|| {
        let d = p.ptr();
        // SAFETY: `d` is the zeroed buffer; `Property()` is four empty strings,
        // `Int`, three false flags and the null column key.
        unsafe {
            for off in PROPERTY_STRINGS {
                s_init_empty(d.add(off));
            }
            wr::<i64>(d, P_COLUMN_KEY, NULL_COL_KEY);
        }
        p.live = Some(destroy_property);
        // SAFETY: caller contract; the strings are live.
        unsafe {
            assign_cstr(d.add(P_NAME), info.name);
            assign_cstr(d.add(P_PUBLIC_NAME), info.public_name);
        }
        // SAFETY: may terminate.
        let mut ty = unsafe { property_type_from_capi(info.ty) };
        // SAFETY: as above.
        unsafe {
            wr::<u16>(d, P_TYPE, ty);
            assign_cstr(d.add(P_OBJECT_TYPE), info.link_target);
            assign_cstr(d.add(P_LINK_ORIGIN), info.link_origin_property_name);
            wr::<u8>(d, P_IS_PRIMARY, (info.flags & RLM_PROPERTY_PRIMARY_KEY != 0) as u8);
            wr::<u8>(d, P_IS_INDEXED, (info.flags & RLM_PROPERTY_INDEXED != 0) as u8);
            wr::<u8>(d, P_IS_FULLTEXT, (info.flags & RLM_PROPERTY_FULLTEXT_INDEXED != 0) as u8);
        }
        if info.flags & RLM_PROPERTY_NULLABLE != 0 {
            ty |= PT_NULLABLE;
        }
        match info.collection_type {
            RLM_COLLECTION_TYPE_LIST => ty |= PT_ARRAY,
            RLM_COLLECTION_TYPE_SET => ty |= PT_SET,
            RLM_COLLECTION_TYPE_DICTIONARY => ty |= PT_DICTIONARY,
            _ => {}
        }
        // SAFETY: as above.
        unsafe { wr::<u16>(d, P_TYPE, ty) };
    })
}

/// `push_back(std::move(prop))` into a vector with room for it; `prop` is
/// left moved from (owning nothing).
///
/// # Safety
/// `v` is a live `vector<Property>`; `prop` a live `Property`.
unsafe fn push_property(v: *mut u8, prop: &mut StackProperty) {
    let src = prop.ptr();
    // SAFETY: caller contract; the relocation leaves `src` owning nothing.
    unsafe {
        vector_push(v, PROPERTY_SIZE, &PROPERTY_STRINGS, PROPERTY_MAX, c"vector::_M_realloc_insert", &mut |dst| {
            relocate(dst, src, PROPERTY_SIZE, &PROPERTY_STRINGS)
        })
    };
    prop.live = None;
}

/// `realm_property_type_e to_capi(PropertyType)` for a type without flags.
///
/// # Safety
/// Terminates the process on a type with no C counterpart.
unsafe fn property_type_to_capi(t: u16) -> u32 {
    match t {
        PT_INT => RLM_PROPERTY_TYPE_INT,
        PT_BOOL => RLM_PROPERTY_TYPE_BOOL,
        PT_STRING => RLM_PROPERTY_TYPE_STRING,
        PT_DATA => RLM_PROPERTY_TYPE_BINARY,
        PT_DATE => RLM_PROPERTY_TYPE_TIMESTAMP,
        PT_FLOAT => RLM_PROPERTY_TYPE_FLOAT,
        PT_DOUBLE => RLM_PROPERTY_TYPE_DOUBLE,
        PT_OBJECT => RLM_PROPERTY_TYPE_OBJECT,
        PT_LINKING_OBJECTS => RLM_PROPERTY_TYPE_LINKING_OBJECTS,
        PT_MIXED => RLM_PROPERTY_TYPE_MIXED,
        PT_OBJECT_ID => RLM_PROPERTY_TYPE_OBJECT_ID,
        PT_DECIMAL => RLM_PROPERTY_TYPE_DECIMAL128,
        PT_UUID => RLM_PROPERTY_TYPE_UUID,
        // SAFETY: REALM_UNREACHABLE() for the flag enumerators.
        PT_NULLABLE => unsafe { conversion_terminate(b"Unreachable code\0", 358) },
        // SAFETY: REALM_TERMINATE.
        _ => unsafe { conversion_terminate(b"Unsupported property type\0", 361) },
    }
}

/// `realm_property_info_t to_capi(const Property&)`.
///
/// # Safety
/// `p` is a live `Property`; the result points into its strings.
unsafe fn property_to_capi(p: *const u8) -> PropertyInfo {
    // SAFETY: caller contract.
    unsafe {
        let ty: u16 = rd(p, P_TYPE);
        let t = property_type_to_capi(ty & !PT_FLAGS);
        let mut flags = 0;
        if rd::<u8>(p, P_IS_INDEXED) != 0 {
            flags |= RLM_PROPERTY_INDEXED;
        }
        if rd::<u8>(p, P_IS_FULLTEXT) != 0 {
            flags |= RLM_PROPERTY_FULLTEXT_INDEXED;
        }
        if rd::<u8>(p, P_IS_PRIMARY) != 0 {
            flags |= RLM_PROPERTY_PRIMARY_KEY;
        }
        if ty & PT_NULLABLE != 0 {
            flags |= RLM_PROPERTY_NULLABLE;
        }
        let collection_type = if ty & PT_DICTIONARY != 0 {
            RLM_COLLECTION_TYPE_DICTIONARY
        } else if ty & PT_SET != 0 {
            RLM_COLLECTION_TYPE_SET
        } else if ty & PT_ARRAY != 0 {
            RLM_COLLECTION_TYPE_LIST
        } else {
            RLM_COLLECTION_TYPE_NONE
        };
        PropertyInfo {
            name: s_ptr(p.add(P_NAME)).cast(),
            public_name: s_ptr(p.add(P_PUBLIC_NAME)).cast(),
            ty: t,
            collection_type,
            link_target: s_ptr(p.add(P_OBJECT_TYPE)).cast(),
            link_origin_property_name: s_ptr(p.add(P_LINK_ORIGIN)).cast(),
            key: rd(p, P_COLUMN_KEY),
            flags,
        }
    }
}

/// `realm_class_info_t to_capi(const ObjectSchema&)`.
///
/// # Safety
/// `os` is a live `ObjectSchema`; the result points into its strings.
unsafe fn class_to_capi(os: *const u8) -> ClassInfo {
    // SAFETY: caller contract.
    let table_type: u8 = unsafe { rd(os, OS_TABLE_TYPE) };
    let flags = match table_type {
        0..=2 => table_type as u32,
        _ => {
            // REALM_TERMINATE(util::format("Invalid table type: %1", uint8_t(o.table_type)).c_str())
            let args = [p_uint(table_type as u64)];
            // SAFETY: the message lives until the process terminates.
            unsafe {
                let mut msg = LocalString::format(c"Invalid table type: %1", &args);
                conversion_terminate_ptr(s_ptr(msg.ptr()), 501)
            }
        }
    };
    // SAFETY: caller contract.
    unsafe {
        ClassInfo {
            name: s_ptr(os.add(OS_NAME)).cast(),
            primary_key: s_ptr(os.add(OS_PRIMARY_KEY)).cast(),
            num_properties: vlen(os.add(OS_PERSISTED), PROPERTY_SIZE),
            num_computed_properties: vlen(os.add(OS_COMPUTED), PROPERTY_SIZE),
            key: rd(os, OS_TABLE_KEY),
            flags,
        }
    }
}

/// `REALM_TERMINATE(msg)` at `conversion.hpp:line` for a runtime message.
///
/// # Safety
/// `msg` is NUL-terminated.
#[cold]
unsafe fn conversion_terminate_ptr(msg: *const u8, line: i64) -> ! {
    // SAFETY: `msg` outlives the call, which never returns.
    unsafe { conversion_terminate(core::slice::from_raw_parts(msg, 1), line) }
}

/// The persisted and then the computed properties of `os`.
///
/// # Safety
/// `os` is a live `ObjectSchema`; the iterator must not outlive it.
unsafe fn all_properties(os: *const u8) -> impl Iterator<Item = *const u8> {
    // SAFETY: caller contract.
    let (p, c) = unsafe { (props(os.add(OS_PERSISTED)), props(os.add(OS_COMPUTED))) };
    p.chain(c)
}

/// The elements of a `vector<Property>`.
///
/// # Safety
/// `v` is a live vector that outlives the iterator.
unsafe fn props(v: *const u8) -> impl Iterator<Item = *const u8> {
    // SAFETY: caller contract.
    let (b, n) = unsafe { (vbegin(v), vlen(v, PROPERTY_SIZE)) };
    (0..n).map(move |i| b.wrapping_add(i * PROPERTY_SIZE).cast_const())
}

/// `set_out_param(p, v)`.
///
/// # Safety
/// `p` is null or writable.
unsafe fn set_out<T>(p: *mut T, v: T) {
    if !p.is_null() {
        // SAFETY: caller contract.
        unsafe { p.write(v) }
    }
}

/// A raw pointer with `{}` = null, for `wrap_err`.
struct Ptr(*mut u8);
impl Default for Ptr {
    fn default() -> Self {
        Ptr(null_mut())
    }
}

/// `realm_schema_t* realm_schema_new(const realm_class_info_t*, size_t num_classes, const realm_property_info_t** class_properties)`
///
/// # Safety
/// `classes` holds `num_classes` entries and `class_properties` as many
/// arrays, each with the persisted then the computed properties of its class;
/// every string is NUL-terminated.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_schema_new(
    classes: *const ClassInfo,
    num_classes: usize,
    class_properties: *const *const PropertyInfo,
) -> *mut u8 {
    wrap_err(|| {
        let mut schemas = StackObj::<3>::new();
        let v = schemas.ptr();
        // SAFETY: an empty vector; destroyed at scope end.
        unsafe { vinit(v) };
        schemas.live = Some(destroy_object_schemas);
        // SAFETY: `v` is empty and has no storage.
        unsafe { reserve_fresh(v, num_classes, OS_SIZE, OS_MAX) };
        for i in 0..num_classes {
            // SAFETY: caller contract.
            let (info, props_ptr) = unsafe { (&*classes.add(i), *class_properties.add(i)) };
            let mut os = StackObjectSchema::new();
            let o = os.ptr();
            // SAFETY: `o` is a fresh buffer; `ObjectSchema()`.
            unsafe { object_schema_c1_default(o) };
            os.live = Some(destroy_object_schema);
            // SAFETY: the strings are live; caller contract for the sources.
            unsafe {
                assign_cstr(o.add(OS_NAME), info.name);
                assign_cstr(o.add(OS_PRIMARY_KEY), info.primary_key);
                wr::<u8>(o, OS_TABLE_TYPE, (info.flags & RLM_CLASS_MASK) as u8);
                reserve_fresh(o.add(OS_PERSISTED), info.num_properties, PROPERTY_SIZE, PROPERTY_MAX);
                reserve_fresh(o.add(OS_COMPUTED), info.num_computed_properties, PROPERTY_SIZE, PROPERTY_MAX);
            }
            let n = info.num_properties;
            for (j, dst) in (0..n).map(|j| (j, OS_PERSISTED)).chain((0..info.num_computed_properties).map(|j| (n + j, OS_COMPUTED))) {
                let mut prop = StackProperty::new();
                // SAFETY: caller contract.
                unsafe { property_from_capi(&mut prop, &*props_ptr.add(j)) };
                // SAFETY: the vector was reserved for it.
                unsafe { push_property(o.add(dst), &mut prop) };
            }
            // SAFETY: `v` was reserved for every class; the relocation leaves
            // `o` owning nothing.
            unsafe {
                vector_push(v, OS_SIZE, &OS_STRINGS, OS_MAX, c"vector::_M_realloc_insert", &mut |d| {
                    relocate(d, o, OS_SIZE, &OS_STRINGS)
                })
            };
            os.live = None;
        }
        let h = NewGuard::alloc(size_of::<SchemaHandle>());
        // SAFETY: plain allocation (`make_unique<Schema>`).
        let s = unsafe { operator_new(SCHEMA_SIZE) };
        let mut tmp = [0u64; 3];
        let t = tmp.as_mut_ptr().cast::<u8>();
        // SAFETY: `v` is live; the by-value argument takes its storage and
        // `Schema(vector)` (noexcept) takes it over in turn.
        unsafe {
            vset(t, vbegin(v), vend(v), crate::object_store::schema::vcap(v));
            vinit(v);
            schema_from_vector(s, t);
            vector_destroy::<ObjectSchemaElem>(t);
        }
        let p = h.release();
        // SAFETY: `p` is a fresh handle block owning `s`.
        unsafe { schema_handle_init(p, s, s) };
        Ptr(p)
    })
    .0
}

/// `~vector<ObjectSchema>()` as a plain fn pointer.
///
/// # Safety
/// `v` is a live `vector<ObjectSchema>`.
unsafe fn destroy_object_schemas(v: *mut u8) {
    // SAFETY: caller contract.
    unsafe { vector_destroy::<ObjectSchemaElem>(v) }
}

/// `realm_schema_t* realm_get_schema(const realm_t*)`: a non-owning handle
/// on the realm's schema.
///
/// # Safety
/// `realm` is a live `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_schema(realm: *const u8) -> *mut u8 {
    wrap_err(|| {
        let h = NewGuard::alloc(size_of::<SchemaHandle>());
        let p = h.release();
        // SAFETY: `p` is a fresh handle block; the schema outlives it while
        // the realm does.
        unsafe { schema_handle_init(p, null_mut(), schema_of(realm_of(realm))) };
        Ptr(p)
    })
    .0
}

/// `uint64_t realm_get_schema_version(const realm_t*)`
///
/// # Safety
/// `realm` is a live `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_schema_version(realm: *const u8) -> u64 {
    // SAFETY: caller contract.
    unsafe { rd(realm_of(realm), R_SCHEMA_VERSION) }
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
        let (b, e) = (vbegin(key), vend(key));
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
    let version = unsafe { crate::object_store::object_store::get_schema_version(R::read_group(guard.0[0])) };
    drop(guard);
    version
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
///
/// # Safety
/// `schema` is a live `realm_schema_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_schema_validate(schema: *const u8, validation_mode: u64) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        unsafe { schema_validate(schema_handle_ptr(schema), validation_mode as i32) };
        true
    })
}

/// A `Schema` copy (a by-value argument) destroyed on scope exit.
struct SchemaCopy([u64; 3]);
impl SchemaCopy {
    /// # Safety
    /// `src` is a live `Schema`.
    unsafe fn new(src: *const u8) -> Self {
        let mut s = SchemaCopy([0; 3]);
        // SAFETY: caller contract; the copy owns its storage once built.
        unsafe { schema_copy_c1(s.ptr(), src) };
        s
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for SchemaCopy {
    fn drop(&mut self) {
        // SAFETY: the copy is live (vectors hold no self-references).
        unsafe { schema_d1(self.ptr()) }
    }
}

/// `bool realm_update_schema(realm_t*, const realm_schema_t*)`:
/// `update_schema(Schema(*schema->ptr))` with the default arguments.
///
/// # Safety
/// `realm` is a live `realm_t`, `schema` a live `realm_schema_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_update_schema(realm: *mut u8, schema: *const u8) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        let mut copy = unsafe { SchemaCopy::new(schema_handle_ptr(schema)) };
        let mut migration = StdFunction::empty();
        let mut init = StdFunction::empty();
        // SAFETY: the realm is live; the empty functions own nothing.
        unsafe { R::update_schema(realm_of(realm), copy.ptr(), 0, &mut migration, &mut init, 0) };
        true
    })
}

/// `bool realm_schema_rename_property(realm_t*, realm_schema_t*, const char* object_type, const char* old_name, const char* new_name)`
///
/// # Safety
/// `realm` is a live `realm_t`, `schema` a live `realm_schema_t`; each name
/// is null or NUL-terminated.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_schema_rename_property(
    realm: *mut u8,
    schema: *const u8,
    object_type: *const c_char,
    old_name: *const c_char,
    new_name: *const c_char,
) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        let (nn, on, ot) = unsafe { (sd(new_name), sd(old_name), sd(object_type)) };
        // SAFETY: caller contract.
        let mut copy = unsafe { SchemaCopy::new(schema_handle_ptr(schema)) };
        let s = |x: (*const u8, usize)| R::StringData { data: x.0, size: x.1 };
        // SAFETY: the realm is live.
        unsafe { R::rename_property(realm_of(realm), copy.ptr(), s(ot), s(on), s(nn)) };
        true
    })
}

/// `size_t realm_get_num_classes(const realm_t*)`
///
/// # Safety
/// `realm` is a live `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_num_classes(realm: *const u8) -> usize {
    let mut n = 0;
    // SAFETY: caller contract; `n` is writable. REALM_ASSERT(success) is compiled out.
    unsafe { realm_get_class_keys(realm, null_mut(), usize::MAX, &mut n) };
    n
}

/// `bool realm_get_class_keys(const realm_t*, realm_class_key_t* out_keys, size_t max, size_t* out_n)`
///
/// # Safety
/// `realm` is a live `realm_t`; `out_keys` is null or has room for `max`
/// keys; `out_n` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_class_keys(realm: *const u8, out_keys: *mut u32, max: usize, out_n: *mut usize) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        let s = unsafe { schema_of(realm_of(realm)) };
        // SAFETY: the schema is live.
        let (b, n) = unsafe { (vbegin(s), vlen(s, OS_SIZE)) };
        // SAFETY: caller contract.
        unsafe { set_out(out_n, n) };
        if !out_keys.is_null() && max >= n {
            for i in 0..n {
                // SAFETY: `i < n <= max`; the element is live.
                unsafe { *out_keys.add(i) = rd(b.add(i * OS_SIZE), OS_TABLE_KEY) };
            }
        }
        true
    })
}

/// `bool realm_find_class(const realm_t*, const char* name, bool* out_found, realm_class_info_t* out_class_info)`
///
/// # Safety
/// `realm` is a live `realm_t`; `name` is null or NUL-terminated; the out
/// pointers are null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_find_class(
    realm: *const u8,
    name: *const c_char,
    out_found: *mut bool,
    out_class_info: *mut ClassInfo,
) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        let s = unsafe { schema_of(realm_of(realm)) };
        // SAFETY: caller contract.
        let (data, size) = unsafe { sd(name) };
        // SAFETY: the schema is live.
        let it = unsafe { schema_find_name_const(s, data, size) };
        // SAFETY: as above.
        if it != unsafe { vend(s) }.cast_const() {
            // SAFETY: caller contract; `it` is a live element.
            unsafe {
                set_out(out_found, true);
                if !out_class_info.is_null() {
                    *out_class_info = class_to_capi(it);
                }
            }
        } else {
            // SAFETY: caller contract.
            unsafe { set_out(out_found, false) };
        }
        true
    })
}

/// `bool realm_get_class(const realm_t*, realm_class_key_t, realm_class_info_t* out_class_info)`
///
/// # Safety
/// `realm` is a live `realm_t`; `out_class_info` is writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_class(realm: *const u8, key: u32, out_class_info: *mut ClassInfo) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        unsafe {
            let os = schema_for_table(realm_of(realm), key);
            *out_class_info = class_to_capi(os);
        }
        true
    })
}

/// `bool realm_get_class_properties(const realm_t*, realm_class_key_t, realm_property_info_t* out_properties, size_t max, size_t* out_n)`
///
/// # Safety
/// `realm` is a live `realm_t`; `out_properties` is null or has room for
/// `max` entries; `out_n` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_class_properties(
    realm: *const u8,
    key: u32,
    out_properties: *mut PropertyInfo,
    max: usize,
    out_n: *mut usize,
) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        let os = unsafe { schema_for_table(realm_of(realm), key) };
        // SAFETY: `os` is live.
        let n = unsafe { vlen(os.add(OS_PERSISTED), PROPERTY_SIZE) + vlen(os.add(OS_COMPUTED), PROPERTY_SIZE) };
        // SAFETY: caller contract.
        unsafe { set_out(out_n, n) };
        if !out_properties.is_null() && max >= n {
            // SAFETY: `os` is live.
            for (i, p) in unsafe { all_properties(os) }.enumerate() {
                // SAFETY: `i < n <= max`; `p` is live.
                unsafe { *out_properties.add(i) = property_to_capi(p) };
            }
        }
        true
    })
}

/// `bool realm_get_property_keys(const realm_t*, realm_class_key_t, realm_property_key_t* out_keys, size_t max, size_t* out_n)`
///
/// # Safety
/// `realm` is a live `realm_t`; `out_keys` is null or has room for `max`
/// keys; `out_n` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_property_keys(
    realm: *const u8,
    key: u32,
    out_keys: *mut i64,
    max: usize,
    out_n: *mut usize,
) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        let os = unsafe { schema_for_table(realm_of(realm), key) };
        // SAFETY: `os` is live.
        let n = unsafe { vlen(os.add(OS_PERSISTED), PROPERTY_SIZE) + vlen(os.add(OS_COMPUTED), PROPERTY_SIZE) };
        // SAFETY: caller contract.
        unsafe { set_out(out_n, n) };
        if !out_keys.is_null() && max >= n {
            // SAFETY: `os` is live.
            for (i, p) in unsafe { all_properties(os) }.enumerate() {
                // SAFETY: `i < n <= max`; `p` is live.
                unsafe { *out_keys.add(i) = rd(p, P_COLUMN_KEY) };
            }
        }
        true
    })
}

/// `bool realm_get_value_by_property_index(const realm_object_t*, size_t prop_index, realm_value_t* out_value)`
///
/// # Safety
/// `object` is a live `realm_object_t` with more than `prop_index`
/// persisted properties; `out_value` is writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_value_by_property_index(
    object: *const u8,
    prop_index: usize,
    out_value: *mut RealmValue,
) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        unsafe { *out_value = super::object::value_by_property_index(object, prop_index) };
        true
    })
}

/// `bool realm_get_property(const realm_t*, realm_class_key_t, realm_property_key_t, realm_property_info_t* out_property_info)`
///
/// # Safety
/// `realm` is a live `realm_t`; `out_property_info` is writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_property(
    realm: *const u8,
    class_key: u32,
    key: i64,
    out_property_info: *mut PropertyInfo,
) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        let os = unsafe { schema_for_table(realm_of(realm), class_key) };
        // SAFETY: `os` is live.
        for p in unsafe { all_properties(os) } {
            // SAFETY: `p` is live; caller contract for the output.
            unsafe {
                if rd::<i64>(p, P_COLUMN_KEY) == key {
                    *out_property_info = property_to_capi(p);
                    return true;
                }
            }
        }
        // SAFETY: caller contract.
        unsafe { throw_invalid_column_key(realm_of(realm), class_key) }
    })
}

/// `throw InvalidColumnKey{realm->read_group().get_class_name(key)}`: the
/// exception is allocated before the group is read.
///
/// # Safety
/// `r` is a live `Realm`.
#[cold]
unsafe fn throw_invalid_column_key(r: *mut u8, key: u32) -> ! {
    use crate::exceptions::InvalidColumnKey as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: `p` is the thrown exception.
        unsafe { T::d1(p) }
    }
    // SAFETY: plain exception allocation.
    let pe = unsafe { PendingException::new(crate::abi::layout::Exception_SIZE) };
    // SAFETY: the realm is live.
    let name = unsafe { get_class_name(R::read_group(r), key) };
    // SAFETY: `Printable` is plain data; filled by its constructor.
    let mut args = [unsafe { core::mem::zeroed::<Printable>() }];
    // SAFETY: `args[0]` is writable.
    unsafe { crate::to_string::printable_ctor_c1((&raw mut args[0]).cast(), name.data, name.size) };
    {
        // SAFETY: the format arguments are live.
        let mut msg = unsafe { LocalString::format(c"Invalid property for object type: %1", &args) };
        // SAFETY: `msg` is live; the exception block is fresh.
        unsafe {
            let m = msg.bytes();
            crate::exceptions::invalid_argument_c1(pe.ptr(), INVALID_PROPERTY, m.len(), m.as_ptr());
            *pe.ptr().cast::<*const u8>() = T::VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
        }
    }
    // SAFETY: `pe` holds a constructed InvalidColumnKey.
    unsafe { pe.throw(T::TI.as_ptr().cast(), d1) }
}

/// `StringData Group::get_class_name(TableKey) const`: the table name without
/// its `class_` prefix.
///
/// # Safety
/// `g` is a live `Group`.
unsafe fn get_class_name(g: *const u8, key: u32) -> crate::array_string_short::StringData {
    // SAFETY: caller contract.
    let mut n = unsafe { crate::group::get_table_name(g, key) };
    const PREFIX: &[u8] = b"class_";
    // SAFETY: the name's bytes are live while the group is.
    if n.size >= PREFIX.len() && unsafe { core::slice::from_raw_parts(n.data, PREFIX.len()) } == PREFIX {
        n.data = n.data.wrapping_add(PREFIX.len());
        n.size -= PREFIX.len();
    }
    n
}

/// The body of `realm_find_property` / `realm_find_property_by_public_name`.
///
/// # Safety
/// As for those functions.
unsafe fn find_property_with(
    realm: *const u8,
    class_key: u32,
    name: *const c_char,
    out_found: *mut bool,
    out_property_info: *mut PropertyInfo,
    find: unsafe extern "C-unwind" fn(*const u8, *const u8, usize) -> *const u8,
) -> bool {
    wrap_err(|| {
        // SAFETY: caller contract.
        let os = unsafe { schema_for_table(realm_of(realm), class_key) };
        // SAFETY: caller contract.
        let (data, size) = unsafe { sd(name) };
        // SAFETY: `os` is live.
        let prop = unsafe { find(os, data, size) };
        if !prop.is_null() {
            // SAFETY: caller contract; `prop` is live.
            unsafe {
                set_out(out_found, true);
                if !out_property_info.is_null() {
                    *out_property_info = property_to_capi(prop);
                }
            }
        } else {
            // SAFETY: caller contract.
            unsafe { set_out(out_found, false) };
        }
        true
    })
}

/// `bool realm_find_property(const realm_t*, realm_class_key_t, const char* name, bool* out_found, realm_property_info_t* out_property_info)`
///
/// # Safety
/// `realm` is a live `realm_t`; `name` is null or NUL-terminated; the out
/// pointers are null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_find_property(
    realm: *const u8,
    class_key: u32,
    name: *const c_char,
    out_found: *mut bool,
    out_property_info: *mut PropertyInfo,
) -> bool {
    // SAFETY: caller contract.
    unsafe { find_property_with(realm, class_key, name, out_found, out_property_info, property_for_name_const) }
}

/// `bool realm_find_property_by_public_name(const realm_t*, realm_class_key_t, const char* public_name, bool* out_found, realm_property_info_t* out_property_info)`
///
/// # Safety
/// As for `realm_find_property`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_find_property_by_public_name(
    realm: *const u8,
    class_key: u32,
    public_name: *const c_char,
    out_found: *mut bool,
    out_property_info: *mut PropertyInfo,
) -> bool {
    // SAFETY: caller contract.
    unsafe {
        find_property_with(realm, class_key, public_name, out_found, out_property_info, property_for_public_name_const)
    }
}
