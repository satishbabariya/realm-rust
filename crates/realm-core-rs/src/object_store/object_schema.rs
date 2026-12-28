//! Port of `object-store/object_schema.cpp`: `realm::ObjectSchema`
//! construction (from property lists and from an existing table), its
//! destructor, the property lookups, `validate`, `operator==`, and
//! `operator<<(ostream&, ObjectType)`.
//!
//! The layouts and the libstdc++ container helpers are schema.rs's (see its
//! header). Three header-inline members that object_schema.o is the first
//! archive member to emit are mirrored here instead of called:
//! `Property::~Property`, `Property::type_string` and
//! `vector<StringData>::~vector`. With object_schema.o gone, an undefined
//! reference to one of them could pull that member back in.
//!
//! `ObjectSchemaValidationException` is one `std::string`. Every
//! `exceptions.emplace_back(fmt, args...)` builds its message straight into
//! the vector's slot, after any reallocation, while
//! `emplace_back(util::format(...))` formats first and moves the message in.
//! The two orders put the allocations in a different sequence, so both are
//! kept.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use super::schema::*;
use crate::db::{format_into, p_bytes, p_string, Printable};
use crate::serializer::{s_append, s_bytes, s_copy_assign, s_len, string_reserve};
use crate::string_data::StringData;
use crate::table_ref::{const_table_ref_arrow, const_table_ref_unsafe_create, TableRefRepr};
use crate::to_string::{ostream_insert, ostream_put, Ostream};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ptr::null;
use crate::group::{do_get_table as group_do_get_table, group_key2ndx_checked};
use crate::spec::get_key as spec_get_key;
use crate::table::index::search_index_type as table_search_index_type;
use crate::table::objects::get_primary_key_column as table_get_primary_key_column;
use crate::terminate::terminate as util_terminate;
use crate::table::columns::get_link_target as table_get_link_target;
use crate::table::objects::get_name as table_get_name;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}


const OBJECT_SCHEMA_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/object_schema.cpp\0");

// PropertyType values used here (property.hpp).
const PT_INT: u16 = 0;
const PT_STRING: u16 = 2;
const PT_LINKING_OBJECTS: u16 = 8;
const PT_MIXED: u16 = 9;
const PT_OBJECT_ID: u16 = 10;
const PT_UUID: u16 = 12;

// ObjectSchema::ObjectType
const TOP_LEVEL_ASYMMETRIC: u8 = 2;

// SchemaValidationMode bits
const SYNC_PBS: i32 = 1;
const SYNC_FLX: i32 = 4;

// ColKey: index in the low 16 bits, ColumnType in the next 6, attributes
// from bit 22 (keys.hpp).
const COL_TYPE_SHIFT: u32 = 16;
const COL_TYPE_MASK: i64 = 0x3f;
const COL_ATTR_NULLABLE: i64 = 16 << 22;
const COL_ATTR_LIST: i64 = 32 << 22;
const COL_ATTR_DICTIONARY: i64 = 64 << 22;
const COL_ATTR_SET: i64 = 128 << 22;
const NULL_COL_KEY: i64 = i64::MAX;

const SD_SIZE: usize = 16;

/// A `std::initializer_list<Property>` passed by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PropertyList {
    first: *const u8,
    len: usize,
}
const _: () = assert!(core::mem::size_of::<PropertyList>() == 16);
const _: () = assert!(core::mem::size_of::<StringData>() == SD_SIZE);
const _: () = assert!(core::mem::size_of::<TableRefRepr>() == 16);

// ---------------------------------------------------------------------------
// Property / ObjectSchema destruction
// ---------------------------------------------------------------------------

/// `Property::~Property()`: the strings in reverse member order.
///
/// # Safety
///
/// `p` points to a live `Property`. It is not used again.
pub(crate) unsafe fn property_destroy(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_dispose(p.add(P_LINK_ORIGIN));
        std_string_dispose(p.add(P_OBJECT_TYPE));
        std_string_dispose(p.add(P_PUBLIC_NAME));
        std_string_dispose(p.add(P_NAME));
    }
}

/// `ObjectSchema::~ObjectSchema()`: members in reverse order.
///
/// # Safety
///
/// `this` points to a live `ObjectSchema`. It is not used again.
unsafe fn object_schema_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_dispose(this.add(OS_ALIAS));
        std_string_dispose(this.add(OS_PRIMARY_KEY));
        vector_destroy::<PropertyElem>(this.add(OS_COMPUTED));
        vector_destroy::<PropertyElem>(this.add(OS_PERSISTED));
        std_string_dispose(this.add(OS_NAME));
    }
}

/// # Safety
///
/// `this` points to a live `ObjectSchema`. It is not used again.
#[export_name = "_ZN5realm12ObjectSchemaD2Ev"]
pub unsafe extern "C-unwind" fn object_schema_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `ObjectSchema`. It is not used again.
#[export_name = "_ZN5realm12ObjectSchemaD1Ev"]
pub unsafe extern "C-unwind" fn object_schema_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_destroy(this)
    }
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

/// An empty local `std::string`.
///
/// # Safety
///
/// `s` points to a live `std::string` (or storage for one, in `str_init`).
unsafe fn str_init(s: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_from_bytes(s, &[]);
    }
}

/// The bytes of a `StringData` (a null one reads as empty).
///
/// # Safety
///
/// `data` points to `size` readable bytes.
unsafe fn sd_bytes<'a>(data: *const u8, size: usize) -> &'a [u8] {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if size == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(data, size)
        }
    }
}

/// The default member initializers: every member empty, `table_key` null,
/// `table_type` TopLevel.
///
/// # Safety
///
/// `this` is `ObjectSchema` storage.
unsafe fn object_schema_init(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        str_init(this.add(OS_NAME));
        vinit(this.add(OS_PERSISTED));
        vinit(this.add(OS_COMPUTED));
        str_init(this.add(OS_PRIMARY_KEY));
        wr::<u32>(this, OS_TABLE_KEY, NULL_TABLE_KEY);
        wr::<u8>(this, OS_TABLE_TYPE, 0);
        str_init(this.add(OS_ALIAS));
    }
}

/// # Safety
///
/// `this` is `ObjectSchema` storage.
#[export_name = "_ZN5realm12ObjectSchemaC2Ev"]
pub unsafe extern "C-unwind" fn object_schema_c2_default(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_init(this)
    }
}
/// # Safety
///
/// `this` is `ObjectSchema` storage.
#[export_name = "_ZN5realm12ObjectSchemaC1Ev"]
pub unsafe extern "C-unwind" fn object_schema_c1_default(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_init(this)
    }
}

/// `vector<Property>(std::initializer_list<Property>)` into `v`: exactly
/// `size()` elements, copied in order.
///
/// # Safety
///
/// `v` points to a live `std::vector` of the element type the function names.
unsafe fn vector_from_list(v: *mut u8, list: PropertyList) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if list.len > usize::MAX / 2 / PROPERTY_SIZE {
            throw_length_error(c"cannot create std::vector larger than max_size()".as_ptr().cast());
        }
        let last = list.first.add(list.len * PROPERTY_SIZE);
        let p = allocate_and_copy::<PropertyElem>(list.len, list.first, last);
        let e = p.add(list.len * PROPERTY_SIZE);
        vset(v, p, e, e);
    }
}

/// `ObjectSchema(std::string name, ObjectType table_type,
/// std::initializer_list<Property> persisted_properties,
/// std::initializer_list<Property> computed_properties, std::string name_alias)`:
/// `name` is moved in, the lists and the alias are copied, and the first
/// persisted property marked primary names the primary key.
///
/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`. `name_alias` points to a live `std::string`.
unsafe fn object_schema_full(
    this: *mut u8,
    name: *mut u8,
    table_type: u8,
    persisted: PropertyList,
    computed: PropertyList,
    name_alias: *const u8,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::serializer::s_move_construct(this.add(OS_NAME), name);
        let g_name = OnUnwind(|| std_string_dispose(this.add(OS_NAME)));
        vector_from_list(this.add(OS_PERSISTED), persisted);
        let g_persisted = OnUnwind(|| vector_destroy::<PropertyElem>(this.add(OS_PERSISTED)));
        vector_from_list(this.add(OS_COMPUTED), computed);
        let g_computed = OnUnwind(|| vector_destroy::<PropertyElem>(this.add(OS_COMPUTED)));
        str_init(this.add(OS_PRIMARY_KEY));
        let g_pk = OnUnwind(|| std_string_dispose(this.add(OS_PRIMARY_KEY)));
        wr::<u32>(this, OS_TABLE_KEY, NULL_TABLE_KEY);
        wr::<u8>(this, OS_TABLE_TYPE, table_type);
        str_copy(this.add(OS_ALIAS), name_alias);
        let g_alias = OnUnwind(|| std_string_dispose(this.add(OS_ALIAS)));

        for i in 0..persisted.len {
            let prop = persisted.first.add(i * PROPERTY_SIZE);
            if rd::<u8>(prop, P_IS_PRIMARY) != 0 {
                s_copy_assign(this.add(OS_PRIMARY_KEY), s_bytes(prop.add(P_NAME)));
                break;
            }
        }
        core::mem::forget(g_alias);
        core::mem::forget(g_pk);
        core::mem::forget(g_computed);
        core::mem::forget(g_persisted);
        core::mem::forget(g_name);
    }
}

/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`. `name_alias` points to a live `std::string`.
#[export_name = "_ZN5realm12ObjectSchemaC2ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS0_10ObjectTypeESt16initializer_listINS_8PropertyEESA_S6_"]
pub unsafe extern "C-unwind" fn object_schema_c2_full(
    this: *mut u8,
    name: *mut u8,
    table_type: u32,
    persisted: PropertyList,
    computed: PropertyList,
    name_alias: *const u8,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_full(this, name, table_type as u8, persisted, computed, name_alias)
    }
}
/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`. `name_alias` points to a live `std::string`.
#[export_name = "_ZN5realm12ObjectSchemaC1ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS0_10ObjectTypeESt16initializer_listINS_8PropertyEESA_S6_"]
pub unsafe extern "C-unwind" fn object_schema_c1_full(
    this: *mut u8,
    name: *mut u8,
    table_type: u32,
    persisted: PropertyList,
    computed: PropertyList,
    name_alias: *const u8,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_full(this, name, table_type as u8, persisted, computed, name_alias)
    }
}

/// A delegating constructor: `name` is moved into a by-value temporary, the
/// alias is copied into another, and both temporaries are destroyed after
/// the target constructor returns (or throws).
///
/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`.
unsafe fn object_schema_delegate(
    this: *mut u8,
    name: *mut u8,
    table_type: u8,
    persisted: PropertyList,
    computed: PropertyList,
    name_alias: &[u8],
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut alias_tmp = [0u64; 4];
        let a = alias_tmp.as_mut_ptr() as *mut u8;
        std_string_from_bytes(a, name_alias);
        let g_alias = OnUnwind(|| std_string_dispose(a));
        let mut name_tmp = [0u64; 4];
        let n = name_tmp.as_mut_ptr() as *mut u8;
        crate::serializer::s_move_construct(n, name);
        let g_name = OnUnwind(|| std_string_dispose(n));
        object_schema_full(this, n, table_type, persisted, computed, a);
        drop(g_name);
        drop(g_alias);
    }
}

const EMPTY_LIST: PropertyList = PropertyList { first: null(), len: 0 };

/// `ObjectSchema(std::string name, std::initializer_list<Property> persisted_properties,
/// std::initializer_list<Property> computed_properties, std::string name_alias)`
///
/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`. `name_alias` points to a live `std::string`.
#[export_name = "_ZN5realm12ObjectSchemaC2ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEESt16initializer_listINS_8PropertyEES9_S6_"]
pub unsafe extern "C-unwind" fn object_schema_c2_lists(
    this: *mut u8,
    name: *mut u8,
    persisted: PropertyList,
    computed: PropertyList,
    name_alias: *const u8,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_delegate(this, name, 0, persisted, computed, s_bytes(name_alias))
    }
}
/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`. `name_alias` points to a live `std::string`.
#[export_name = "_ZN5realm12ObjectSchemaC1ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEESt16initializer_listINS_8PropertyEES9_S6_"]
pub unsafe extern "C-unwind" fn object_schema_c1_lists(
    this: *mut u8,
    name: *mut u8,
    persisted: PropertyList,
    computed: PropertyList,
    name_alias: *const u8,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_delegate(this, name, 0, persisted, computed, s_bytes(name_alias))
    }
}

/// `ObjectSchema(std::string name, std::initializer_list<Property> persisted_properties)`
///
/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`.
#[export_name = "_ZN5realm12ObjectSchemaC2ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEESt16initializer_listINS_8PropertyEE"]
pub unsafe extern "C-unwind" fn object_schema_c2_persisted(this: *mut u8, name: *mut u8, persisted: PropertyList) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_delegate(this, name, 0, persisted, EMPTY_LIST, b"")
    }
}
/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`.
#[export_name = "_ZN5realm12ObjectSchemaC1ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEESt16initializer_listINS_8PropertyEE"]
pub unsafe extern "C-unwind" fn object_schema_c1_persisted(this: *mut u8, name: *mut u8, persisted: PropertyList) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_delegate(this, name, 0, persisted, EMPTY_LIST, b"")
    }
}

/// `ObjectSchema(std::string name, ObjectType table_type,
/// std::initializer_list<Property> persisted_properties)`
///
/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`.
#[export_name = "_ZN5realm12ObjectSchemaC2ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS0_10ObjectTypeESt16initializer_listINS_8PropertyEE"]
pub unsafe extern "C-unwind" fn object_schema_c2_typed(this: *mut u8, name: *mut u8, table_type: u32, persisted: PropertyList) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_delegate(this, name, table_type as u8, persisted, EMPTY_LIST, b"")
    }
}
/// # Safety
///
/// `this` is `ObjectSchema` storage. `name` points to a live `std::string`.
#[export_name = "_ZN5realm12ObjectSchemaC1ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS0_10ObjectTypeESt16initializer_listINS_8PropertyEE"]
pub unsafe extern "C-unwind" fn object_schema_c1_typed(this: *mut u8, name: *mut u8, table_type: u32, persisted: PropertyList) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_delegate(this, name, table_type as u8, persisted, EMPTY_LIST, b"")
    }
}

// ---------------------------------------------------------------------------
// from_core_type
// ---------------------------------------------------------------------------

#[cold]
fn unreachable_code(line: i64) -> ! {
    let mut empty = [0usize; 2];
    // SAFETY: both strings are NUL-terminated statics; `empty` is an empty
    // argument list.
    unsafe { util_terminate(c"Unreachable code".as_ptr().cast(), OBJECT_SCHEMA_CPP.as_ptr(), line, &mut empty) }
}

/// `static PropertyType ObjectSchema::from_core_type(ColumnType)`
#[export_name = "_ZN5realm12ObjectSchema14from_core_typeENS_10ColumnTypeE"]
pub extern "C-unwind" fn from_core_type(ty: i32) -> u16 {
    match ty {
        0 => 0,        // Int
        9 => 5,        // Float
        10 => 6,       // Double
        1 => 1,        // Bool
        2 => 2,        // String
        4 => 3,        // Binary -> Data
        8 => 4,        // Timestamp -> Date
        6 => 9,        // Mixed
        15 => 10,      // ObjectId
        11 => 11,      // Decimal
        17 => 12,      // UUID
        12 | 16 => 7,  // Link, TypedLink -> Object
        _ => unreachable_code(103),
    }
}

/// `static PropertyType ObjectSchema::from_core_type(ColKey)`
#[export_name = "_ZN5realm12ObjectSchema14from_core_typeENS_6ColKeyE"]
pub extern "C-unwind" fn from_core_type_col(col: i64) -> u16 {
    let mut t = from_core_type(((col >> COL_TYPE_SHIFT) & COL_TYPE_MASK) as i32);
    if col & COL_ATTR_NULLABLE != 0 {
        t |= PT_NULLABLE;
    }
    if col & COL_ATTR_LIST != 0 {
        t |= PT_ARRAY;
    } else if col & COL_ATTR_SET != 0 {
        t |= PT_SET;
    } else if col & COL_ATTR_DICTIONARY != 0 {
        t |= PT_DICTIONARY;
    }
    t
}

// ---------------------------------------------------------------------------
// ObjectSchema(Group const&, StringData, TableKey)
// ---------------------------------------------------------------------------

/// `ConstTableRef Group::get_table(TableKey) const` (inline).
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn group_get_table(g: *const u8, key: u32) -> TableRefRepr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !rd::<bool>(g, crate::abi::layout::Group_m_attached) {
            crate::serializer::throw_stale_accessor();
        }
        let ndx = group_key2ndx_checked(g, key);
        let t = group_do_get_table(g as *mut u8, ndx);
        const_table_ref_unsafe_create(t)
    }
}

/// `Table::get_column_name(ColKey)` (inline):
/// `m_spec.get_column_name(m_leaf_ndx2spec_ndx[col_key.get_index().val])`.
///
/// # Safety
///
/// `t` points to a live `Table`.
unsafe fn table_get_column_name(t: *const u8, col: i64) -> StringData {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::abi::layout as L;
        let leaf_ndx = (col as u64 & 0xFFFF) as usize;
        let map: *const usize = rd(t, L::Table_m_leaf_ndx2spec_ndx);
        let spec_ndx = *map.add(leaf_ndx);
        let s = crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), spec_ndx);
        StringData { data: s.data, size: s.size }
    }
}

/// `Table::get_column_count()`
///
/// # Safety
///
/// `t` points to a live `Table`.
unsafe fn table_get_column_count(t: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::abi::layout as L;
        rd(t, L::Table_m_spec + L::Spec_m_num_public_columns)
    }
}

/// # Safety
///
/// `this` is `ObjectSchema` storage. `group` points to a live `Group`. `data` points to `size` readable bytes.
unsafe fn object_schema_from_group(this: *mut u8, group: *const u8, data: *const u8, size: usize, key: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::abi::layout as L;
        // : name(name), every other member default-initialized.
        std_string_from_bytes(this.add(OS_NAME), sd_bytes(data, size));
        vinit(this.add(OS_PERSISTED));
        vinit(this.add(OS_COMPUTED));
        str_init(this.add(OS_PRIMARY_KEY));
        wr::<u32>(this, OS_TABLE_KEY, NULL_TABLE_KEY);
        wr::<u8>(this, OS_TABLE_TYPE, 0);
        str_init(this.add(OS_ALIAS));
        let guard = OnUnwind(|| object_schema_destroy(this));

        let table = if key != NULL_TABLE_KEY {
            group_get_table(group, key)
        } else {
            crate::object_store::object_store::table_for_object_type_const(group, crate::types::StringData { data, size })
        };
        let table: *const TableRefRepr = &table;
        wr::<u32>(this, OS_TABLE_KEY, rd(const_table_ref_arrow(table), L::Table_m_key));
        wr::<u8>(this, OS_TABLE_TYPE, rd(const_table_ref_arrow(table), L::Table_m_table_type));

        let count = table_get_column_count(const_table_ref_arrow(table));
        let pk_col = table_get_primary_key_column(Table::from_ptr(const_table_ref_arrow(table)));
        // persisted_properties.reserve(count)
        if count > usize::MAX / 2 / PROPERTY_SIZE {
            throw_length_error(c"vector::reserve".as_ptr().cast());
        }
        if count > 0 {
            let p = vallocate(count, PROPERTY_SIZE);
            vset(this.add(OS_PERSISTED), p, p, p.add(count * PROPERTY_SIZE));
        }

        // for (auto col_key : table->get_column_keys())
        let keys = const_table_ref_unsafe_create(const_table_ref_arrow(table));
        let keys: *const TableRefRepr = &keys;
        let end = table_get_column_count(const_table_ref_arrow(keys));
        let mut pos = 0usize;
        while pos != end {
            let col_key = if pos < table_get_column_count(const_table_ref_arrow(keys)) {
                spec_get_key(crate::spec::spec_of(const_table_ref_arrow(keys)), pos)
            } else {
                NULL_COL_KEY
            };
            let column_name = table_get_column_name(const_table_ref_arrow(table), col_key);

            // Property property;
            let mut prop_buf = [0u64; PROPERTY_SIZE / 8];
            let prop = prop_buf.as_mut_ptr() as *mut u8;
            for off in PROPERTY_STRINGS {
                str_init(prop.add(off));
            }
            wr::<u16>(prop, P_TYPE, PT_INT);
            wr::<u8>(prop, P_IS_PRIMARY, 0);
            wr::<u8>(prop, P_IS_INDEXED, 0);
            wr::<u8>(prop, P_IS_FULLTEXT, 0);
            wr::<i64>(prop, P_COLUMN_KEY, NULL_COL_KEY);
            let owned = core::cell::Cell::new(true);
            let g_prop = OnUnwind(|| {
                if owned.get() {
                    property_destroy(prop)
                }
            });

            // property.name = column_name (a temporary moved into the empty name)
            std_string_from_bytes(prop.add(P_NAME), sd_bytes(column_name.data, column_name.size));
            let ty = from_core_type_col(col_key);
            wr::<u16>(prop, P_TYPE, ty);
            let indexed = table_search_index_type(Table::from_ptr(const_table_ref_arrow(table)), col_key) == INDEX_GENERAL as i32;
            wr::<u8>(prop, P_IS_INDEXED, indexed as u8);
            let fulltext = table_search_index_type(Table::from_ptr(const_table_ref_arrow(table)), col_key) == INDEX_FULLTEXT as i32;
            wr::<u8>(prop, P_IS_FULLTEXT, fulltext as u8);
            wr::<i64>(prop, P_COLUMN_KEY, col_key);

            if pt_eq(ty, PT_OBJECT) {
                let link_table = table_get_link_target(Table::from_ptr(const_table_ref_arrow(table) as *mut u8), col_key);
                let name = table_get_name(Table::from_ptr(const_table_ref_arrow(&link_table)));
                // StringData(const char*)
                let len = if name.data.is_null() { 0 } else { core::ffi::CStr::from_ptr(name.data.cast()).count_bytes() };
                let ot = crate::object_store::object_store::object_type_for_table_name(crate::types::StringData { data: name.data, size: len });
                std_string_dispose(prop.add(P_OBJECT_TYPE));
                std_string_from_bytes(prop.add(P_OBJECT_TYPE), sd_bytes(ot.data, ot.size));
            }

            // persisted_properties.push_back(std::move(property)): the moved-from
            // local frees nothing.
            vector_push(
                this.add(OS_PERSISTED),
                PROPERTY_SIZE,
                &PROPERTY_STRINGS,
                usize::MAX / 2 / PROPERTY_SIZE,
                c"vector::_M_realloc_insert",
                &mut |d| {
                    relocate(d, prop, PROPERTY_SIZE, &PROPERTY_STRINGS);
                    owned.set(false);
                },
            );
            drop(g_prop);
            pos += 1;
        }

        if pk_col != NULL_COL_KEY {
            let pk = table_get_column_name(const_table_ref_arrow(table), pk_col);
            std_string_dispose(this.add(OS_PRIMARY_KEY));
            std_string_from_bytes(this.add(OS_PRIMARY_KEY), sd_bytes(pk.data, pk.size));
        }
        set_primary_key_property(this);
        core::mem::forget(guard);
    }
}

/// # Safety
///
/// `this` is `ObjectSchema` storage. `group` points to a live `Group`. `data` points to `size` readable bytes.
#[export_name = "_ZN5realm12ObjectSchemaC2ERKNS_5GroupENS_10StringDataENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn object_schema_c2_group(this: *mut u8, group: *const u8, data: *const u8, size: usize, key: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_from_group(this, group, data, size, key)
    }
}
/// # Safety
///
/// `this` is `ObjectSchema` storage. `group` points to a live `Group`. `data` points to `size` readable bytes.
#[export_name = "_ZN5realm12ObjectSchemaC1ERKNS_5GroupENS_10StringDataENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn object_schema_c1_group(this: *mut u8, group: *const u8, data: *const u8, size: usize, key: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_from_group(this, group, data, size, key)
    }
}

// ---------------------------------------------------------------------------
// Property lookups
// ---------------------------------------------------------------------------

/// `StringData(s) == sd` for a `std::string` `s` (never null): a null
/// `StringData` equals no string, not even an empty one.
///
/// # Safety
///
/// `s` points to a live `std::string` (or storage for one, in `str_init`). `data` points to `size` readable bytes.
unsafe fn str_eq_sd(s: *const u8, data: *const u8, size: usize) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        !data.is_null() && s_bytes(s) == sd_bytes(data, size)
    }
}

/// # Safety
///
/// `this` points to a live `ObjectSchema`. `data` points to `size` readable bytes.
unsafe fn property_for_name_impl(this: *const u8, data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        for v in [OS_PERSISTED, OS_COMPUTED] {
            let v = this.add(v);
            let mut p = vbegin(v);
            while p != vend(v) {
                if str_eq_sd(p.add(P_NAME), data, size) {
                    return p;
                }
                p = p.add(PROPERTY_SIZE);
            }
        }
        core::ptr::null_mut()
    }
}

/// # Safety
///
/// `this` points to a live `ObjectSchema`. `data` points to `size` readable bytes.
unsafe fn property_for_public_name_impl(this: *const u8, data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = this.add(OS_PERSISTED);
        let mut p = vbegin(v);
        while p != vend(v) {
            let public_name = p.add(P_PUBLIC_NAME);
            if str_eq_sd(public_name, data, size) || (s_len(public_name) == 0 && str_eq_sd(p.add(P_NAME), data, size)) {
                return p;
            }
            p = p.add(PROPERTY_SIZE);
        }
        let v = this.add(OS_COMPUTED);
        let mut p = vbegin(v);
        while p != vend(v) {
            let public_name = p.add(P_PUBLIC_NAME);
            let s = if s_len(public_name) == 0 { p.add(P_NAME) } else { public_name };
            if str_eq_sd(s, data, size) {
                return p;
            }
            p = p.add(PROPERTY_SIZE);
        }
        core::ptr::null_mut()
    }
}

/// # Safety
///
/// `this` points to a live `ObjectSchema`. `data` points to `size` readable bytes.
#[export_name = "_ZN5realm12ObjectSchema17property_for_nameENS_10StringDataE"]
pub unsafe extern "C-unwind" fn property_for_name(this: *mut u8, data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        property_for_name_impl(this, data, size)
    }
}
/// # Safety
///
/// `this` points to a live `ObjectSchema`. `data` points to `size` readable bytes.
#[export_name = "_ZNK5realm12ObjectSchema17property_for_nameENS_10StringDataE"]
pub unsafe extern "C-unwind" fn property_for_name_const(this: *const u8, data: *const u8, size: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        property_for_name_impl(this, data, size)
    }
}
/// # Safety
///
/// `this` points to a live `ObjectSchema`. `data` points to `size` readable bytes.
#[export_name = "_ZN5realm12ObjectSchema24property_for_public_nameENS_10StringDataE"]
pub unsafe extern "C-unwind" fn property_for_public_name(this: *mut u8, data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        property_for_public_name_impl(this, data, size)
    }
}
/// # Safety
///
/// `this` points to a live `ObjectSchema`. `data` points to `size` readable bytes.
#[export_name = "_ZNK5realm12ObjectSchema24property_for_public_nameENS_10StringDataE"]
pub unsafe extern "C-unwind" fn property_for_public_name_const(this: *const u8, data: *const u8, size: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        property_for_public_name_impl(this, data, size)
    }
}

/// `bool operator==(Property const&, Property const&)` (property.hpp): the
/// raw type (flags included), then the cheap fields, then the strings;
/// `public_name` and `column_key` are not compared.
///
/// # Safety
///
/// `a` points to a live object of the type compared. `b` points to a live object of the type compared.
pub(super) unsafe fn property_eq(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u16>(a, P_TYPE) == rd::<u16>(b, P_TYPE)
            && rd::<u8>(a, P_IS_PRIMARY) == rd::<u8>(b, P_IS_PRIMARY)
            && requires_index(a) == requires_index(b)
            && requires_fulltext_index(a) == requires_fulltext_index(b)
            && str_eq(a.add(P_NAME), b.add(P_NAME))
            && str_eq(a.add(P_OBJECT_TYPE), b.add(P_OBJECT_TYPE))
            && str_eq(a.add(P_LINK_ORIGIN), b.add(P_LINK_ORIGIN))
    }
}

/// `bool ObjectSchema::property_is_computed(Property const&) const noexcept`
///
/// # Safety
///
/// `this` points to a live `ObjectSchema`. `property` points to a live `Property`.
#[export_name = "_ZNK5realm12ObjectSchema20property_is_computedERKNS_8PropertyE"]
pub unsafe extern "C-unwind" fn property_is_computed(this: *const u8, property: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = this.add(OS_COMPUTED);
        let mut p = vbegin(v);
        while p != vend(v) {
            if property_eq(p, property) {
                return true;
            }
            p = p.add(PROPERTY_SIZE);
        }
        false
    }
}

/// `void ObjectSchema::set_primary_key_property() noexcept`
///
/// # Safety
///
/// `this` points to a live `ObjectSchema`.
unsafe fn set_primary_key_property(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let pk = this.add(OS_PRIMARY_KEY);
        if s_len(pk) != 0 {
            let b = s_bytes(pk);
            let p = property_for_name_impl(this, b.as_ptr(), b.len());
            if !p.is_null() {
                wr::<u8>(p, P_IS_PRIMARY, 1);
            }
        }
    }
}

/// # Safety
///
/// `this` points to a live `ObjectSchema`.
#[export_name = "_ZN5realm12ObjectSchema24set_primary_key_propertyEv"]
pub unsafe extern "C-unwind" fn object_schema_set_primary_key_property(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_primary_key_property(this)
    }
}

// ---------------------------------------------------------------------------
// validate
// ---------------------------------------------------------------------------

/// `exceptions.emplace_back(fmt, args...)`: the message is formatted
/// straight into the new element, after any reallocation.
///
/// # Safety
///
/// `v` points to a live `std::vector` of the element type the function names.
unsafe fn emplace_exception(v: *mut u8, fmt: &core::ffi::CStr, values: &[Printable]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_push(v, STR, &[0], usize::MAX / 2 / STR, c"vector::_M_realloc_insert", &mut |p| format_into(p, fmt, values));
    }
}

/// `Property::type_is_nullable()`
fn type_is_nullable(t: u16) -> bool {
    !((is_array(t) || is_set(t)) && pt_eq(t, PT_OBJECT)) && !pt_eq(t, PT_LINKING_OBJECTS)
}

/// `Property::type_is_indexable()`
fn type_is_indexable(t: u16) -> bool {
    let collection = t & (PT_ARRAY | PT_SET | PT_DICTIONARY) != 0;
    (!collection || (is_array(t) && pt_eq(t, PT_STRING)))
        && (pt_eq(t, PT_INT)
            || pt_eq(t, 1)
            || pt_eq(t, 4)
            || pt_eq(t, PT_STRING)
            || pt_eq(t, PT_OBJECT_ID)
            || pt_eq(t, PT_UUID)
            || pt_eq(t, PT_MIXED))
}

/// `std::string Property::type_string() const` into the uninitialized `out`,
/// with libstdc++ 13's concatenation steps: `const char* + const string&`
/// reserves the total and appends both parts; `string&& + const char*`
/// appends in place.
///
/// # Safety
///
/// `out` is storage for a `std::string`. `p` points to a live `Property`.
pub(super) unsafe fn type_string(out: *mut u8, p: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = prop_type(p);
        let object_type = s_bytes(p.add(P_OBJECT_TYPE));
        // "prefix" + object_type + ">"
        let wrap_object = |prefix: &[u8]| {
            std_string_from_bytes(out, &[]);
            let g = OnUnwind(|| std_string_dispose(out));
            string_reserve(out, prefix.len() + object_type.len());
            s_append(out, prefix);
            s_append(out, object_type);
            s_append(out, b">");
            core::mem::forget(g);
        };
        // std::string("prefix") + string_for_property_type(base) + ">"
        let wrap_base = |prefix: &[u8]| {
            std_string_from_bytes(out, prefix);
            let g = OnUnwind(|| std_string_dispose(out));
            s_append(out, string_for_property_type(t & !PT_FLAGS));
            s_append(out, b">");
            core::mem::forget(g);
        };
        if is_array(t) {
            if pt_eq(t, PT_OBJECT) {
                return wrap_object(b"array<");
            }
            if pt_eq(t, PT_LINKING_OBJECTS) {
                return wrap_object(b"linking objects<");
            }
            return wrap_base(b"array<");
        }
        if is_set(t) {
            if pt_eq(t, PT_OBJECT) {
                return wrap_object(b"set<");
            }
            return wrap_base(b"set<");
        }
        if is_dictionary(t) {
            if pt_eq(t, PT_OBJECT) {
                return wrap_object(b"dictionary<string, ");
            }
            return wrap_base(b"dictionary<string, ");
        }
        match t & !PT_FLAGS {
            PT_OBJECT => wrap_object(b"<"),
            PT_LINKING_OBJECTS => wrap_object(b"linking objects<"),
            base => std_string_from_bytes(out, string_for_property_type(base)),
        }
    }
}

fn p_cstr(s: &'static [u8]) -> Printable {
    p_bytes(s)
}

/// `static void validate_property(...)`
///
/// # Safety
///
/// `schema` points to a live `Schema`. `parent` points to a live `ObjectSchema`. `prop` points to a live `Property`. `exceptions` points to a live `std::vector<ObjectSchemaValidationException>`.
unsafe fn validate_property(schema: *const u8, parent: *const u8, prop: *const u8, primary: &mut *const u8, exceptions: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let object_name = p_string(parent.add(OS_NAME));
        let prop_name = p_string(prop.add(P_NAME));
        let t = prop_type(prop);
        let tname = || p_cstr(string_for_property_type(t));

        if pt_eq(t, PT_LINKING_OBJECTS) && !is_array(t) {
            emplace_exception(exceptions, c"Linking Objects property '%1.%2' must be an array.", &[object_name, prop_name]);
        }

        // check nullablity
        if is_nullable(t) && !type_is_nullable(t) {
            emplace_exception(exceptions, c"Property '%1.%2' of type '%3' cannot be nullable.", &[object_name, prop_name, tname()]);
        } else if pt_eq(t, PT_OBJECT) && !is_nullable(t) && !(is_array(t) || is_set(t)) {
            emplace_exception(exceptions, c"Property '%1.%2' of type 'object' must be nullable.", &[object_name, prop_name]);
        } else if pt_eq(t, PT_MIXED) && !is_nullable(t) {
            emplace_exception(exceptions, c"Property '%1.%2' of type 'Mixed' must be nullable.", &[object_name, prop_name]);
        }

        // check primary keys
        if rd::<u8>(prop, P_IS_PRIMARY) != 0 {
            if !pt_eq(t, PT_INT) && !pt_eq(t, PT_STRING) && !pt_eq(t, PT_OBJECT_ID) && !pt_eq(t, PT_UUID) {
                emplace_exception(
                    exceptions,
                    c"Property '%1.%2' of type '%3' cannot be made the primary key.",
                    &[object_name, prop_name, tname()],
                );
            }
            if !primary.is_null() {
                emplace_exception(
                    exceptions,
                    c"Properties '%1' and '%2' are both marked as the primary key of '%3'.",
                    &[prop_name, p_string(primary.add(P_NAME)), object_name],
                );
            }
            *primary = prop;
        }

        // check indexable
        if rd::<u8>(prop, P_IS_INDEXED) != 0 && !type_is_indexable(t) {
            emplace_exception(exceptions, c"Property '%1.%2' of type '%3' cannot be indexed.", &[object_name, prop_name, tname()]);
        }

        // check that only link properties have object types
        let link_origin = prop.add(P_LINK_ORIGIN);
        if !pt_eq(t, PT_LINKING_OBJECTS) && s_len(link_origin) != 0 {
            emplace_exception(
                exceptions,
                c"Property '%1.%2' of type '%3' cannot have an origin property name.",
                &[object_name, prop_name, tname()],
            );
        } else if pt_eq(t, PT_LINKING_OBJECTS) && s_len(link_origin) == 0 {
            emplace_exception(
                exceptions,
                c"Property '%1.%2' of type '%3' must have an origin property name.",
                &[object_name, prop_name, tname()],
            );
        }

        let object_type = prop.add(P_OBJECT_TYPE);
        if !pt_eq(t, PT_OBJECT) && !pt_eq(t, PT_LINKING_OBJECTS) {
            if s_len(object_type) != 0 {
                // The `type_string()` temporary is built before the emplace and
                // destroyed after it.
                let mut ts = [0u64; 4];
                let ts = ts.as_mut_ptr() as *mut u8;
                type_string(ts, prop);
                let g = OnUnwind(|| std_string_dispose(ts));
                emplace_exception(
                    exceptions,
                    c"Property '%1.%2' of type '%3' cannot have an object type.",
                    &[object_name, prop_name, p_string(ts)],
                );
                drop(g);
            }
            return;
        }

        // check that the object_type is valid for link properties
        let ot = s_bytes(object_type);
        let it = schema_find_name_const(schema, ot.as_ptr(), ot.len());
        if core::ptr::eq(it, vend(schema) as *const u8) {
            emplace_exception(
                exceptions,
                c"Property '%1.%2' of type '%3' has unknown object type '%4'",
                &[object_name, prop_name, tname(), p_string(object_type)],
            );
            return;
        }
        let target_type = os_table_type(it);
        if is_set(t) && target_type == EMBEDDED {
            emplace_exception(
                exceptions,
                c"Set property '%1.%2' cannot contain embedded object type '%3'. Set semantics are not applicable to embedded objects.",
                &[object_name, prop_name, p_string(object_type)],
            );
            return;
        }
        if target_type == TOP_LEVEL_ASYMMETRIC {
            emplace_exception(
                exceptions,
                c"Property '%1.%2' of type '%3' cannot be a link to an asymmetric object.",
                &[object_name, prop_name, tname()],
            );
            return;
        }
        if !pt_eq(t, PT_LINKING_OBJECTS) {
            return;
        }

        let lo = s_bytes(link_origin);
        let origin = property_for_name_impl(it, lo.as_ptr(), lo.len());
        if origin.is_null() {
            emplace_exception(
                exceptions,
                c"Property '%1.%2' declared as origin of linking objects property '%3.%4' does not exist",
                &[p_string(object_type), p_string(link_origin), object_name, prop_name],
            );
        } else if !pt_eq(prop_type(origin), PT_OBJECT) {
            emplace_exception(
                exceptions,
                c"Property '%1.%2' declared as origin of linking objects property '%3.%4' is not a link",
                &[p_string(object_type), p_string(link_origin), object_name, prop_name],
            );
        } else if !str_eq(origin.add(P_OBJECT_TYPE), parent.add(OS_NAME)) {
            emplace_exception(
                exceptions,
                c"Property '%1.%2' declared as origin of linking objects property '%3.%4' links to type '%5'",
                &[
                    p_string(object_type),
                    p_string(link_origin),
                    object_name,
                    prop_name,
                    p_string(origin.add(P_OBJECT_TYPE)),
                ],
            );
        }
    }
}

/// `vector<StringData>::push_back(sd)`
///
/// # Safety
///
/// `v` points to a live `std::vector` of the element type the function names. `s` points to a live `std::string` (or storage for one, in `str_init`).
unsafe fn push_sd(v: *mut u8, s: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (data, size) = (crate::serializer::s_ptr(s) as *const u8, s_len(s));
        vector_push(v, SD_SIZE, &[], usize::MAX / 2 / SD_SIZE, c"vector::_M_realloc_insert", &mut |d| {
            wr(d, 0, data);
            wr(d, 8, size);
        });
    }
}

/// The `StringData` at `p` as bytes (never null here: every one comes from
/// a `std::string`).
///
/// # Safety
///
/// `p` points to a live `Property`.
unsafe fn sd_at<'a>(p: *const u8) -> &'a [u8] {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sd_bytes(rd(p, 0), rd(p, 8))
    }
}

/// `std::sort(begin, end)` of a `vector<StringData>` with `operator<`
/// (unsigned `memcmp` of the common prefix, then the shorter first).
///
/// # Safety
///
/// `v` points to a live `std::vector` of the element type the function names.
unsafe fn sort_sd(v: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::set::cxx_sort(vbegin(v) as *mut [usize; 2], vend(v) as *mut [usize; 2], &mut |a: &[usize; 2], b: &[usize; 2]| {
            sd_bytes(a[0] as *const u8, a[1]) < sd_bytes(b[0] as *const u8, b[1])
        });
    }
}

/// `for_each_duplicate`: `adjacent_find` from the start, then from `it + 2`
/// after each hit.
///
/// # Safety
///
/// `v` points to a live `std::vector` of the element type the function names.
unsafe fn for_each_duplicate(v: *const u8, f: &mut dyn FnMut(*const u8)) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (b, e) = (vbegin(v) as *const u8, vend(v) as *const u8);
        let adjacent_find = |mut first: *const u8| -> *const u8 {
            if first == e {
                return e;
            }
            let mut next = first.add(SD_SIZE);
            while next != e {
                if sd_at(first) == sd_at(next) {
                    return first;
                }
                first = next;
                next = next.add(SD_SIZE);
            }
            e
        };
        let mut it = adjacent_find(b);
        while it != e {
            f(it);
            it = adjacent_find(it.add(2 * SD_SIZE));
        }
    }
}

/// `std::vector<StringData>::~vector()`
///
/// # Safety
///
/// `v` points to a live `std::vector` of the element type the function names. It is not used again.
unsafe fn sd_vector_destroy(v: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vdeallocate(v);
    }
}

/// # Safety
///
/// `this` points to a live `ObjectSchema`. `schema` points to a live `Schema`. `exceptions` points to a live `std::vector<ObjectSchemaValidationException>`.
unsafe fn object_schema_validate(this: *const u8, schema: *const u8, exceptions: *mut u8, mode: i32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let name = p_string(this.add(OS_NAME));
        let mut public_v = [0u64; 3];
        let public_names = public_v.as_mut_ptr() as *mut u8;
        vinit(public_names);
        let g_public = OnUnwind(|| sd_vector_destroy(public_names));
        let mut internal_v = [0u64; 3];
        let internal_names = internal_v.as_mut_ptr() as *mut u8;
        vinit(internal_names);
        let g_internal = OnUnwind(|| sd_vector_destroy(internal_names));

        // internal_property_names.reserve(persisted + computed)
        let n = vlen(this.add(OS_PERSISTED), PROPERTY_SIZE) + vlen(this.add(OS_COMPUTED), PROPERTY_SIZE);
        if n > usize::MAX / 2 / SD_SIZE {
            throw_length_error(c"vector::reserve".as_ptr().cast());
        }
        if n > 0 {
            let p = vallocate(n, SD_SIZE);
            vset(internal_names, p, p, p.add(n * SD_SIZE));
        }
        for v in [OS_PERSISTED, OS_COMPUTED] {
            let v = this.add(v);
            let mut p = vbegin(v);
            while p != vend(v) {
                push_sd(internal_names, p.add(P_NAME));
                if s_len(p.add(P_PUBLIC_NAME)) != 0 {
                    push_sd(public_names, p.add(P_PUBLIC_NAME));
                }
                p = p.add(PROPERTY_SIZE);
            }
        }
        sort_sd(public_names);
        sort_sd(internal_names);

        // Check that property names and aliases are unique
        for_each_duplicate(public_names, &mut |it| {
            let s = sd_at(it);
            emplace_exception(exceptions, c"Alias '%1' appears more than once in the schema for type '%2'.", &[p_bytes(s), name]);
        });
        for_each_duplicate(internal_names, &mut |it| {
            let s = sd_at(it);
            emplace_exception(exceptions, c"Property '%1' appears more than once in the schema for type '%2'.", &[p_bytes(s), name]);
        });

        // Check that no aliases conflict with property names:
        // std::set_intersection(public..., internal..., ErrorWriter)
        {
            let (mut a, ae) = (vbegin(public_names) as *const u8, vend(public_names) as *const u8);
            let (mut b, be) = (vbegin(internal_names) as *const u8, vend(internal_names) as *const u8);
            while a != ae && b != be {
                if sd_at(a) < sd_at(b) {
                    a = a.add(SD_SIZE);
                } else if sd_at(b) < sd_at(a) {
                    b = b.add(SD_SIZE);
                } else {
                    let s = sd_at(a);
                    let p = property_for_public_name_impl(this, s.as_ptr(), s.len());
                    emplace_exception(
                        exceptions,
                        c"Property '%1.%2' has an alias '%3' that conflicts with a property of the same name.",
                        &[name, p_string(p.add(P_NAME)), p_bytes(s)],
                    );
                    a = a.add(SD_SIZE);
                    b = b.add(SD_SIZE);
                }
            }
        }

        // Validate all properties
        let mut primary: *const u8 = null();
        for v in [OS_PERSISTED, OS_COMPUTED] {
            let v = this.add(v);
            let mut p = vbegin(v) as *const u8;
            while !core::ptr::eq(p, vend(v) as *const u8) {
                validate_property(schema, this, p, &mut primary, exceptions);
                p = p.add(PROPERTY_SIZE);
            }
        }

        let primary_key = this.add(OS_PRIMARY_KEY);
        let table_type = os_table_type(this);
        if s_len(primary_key) != 0 && table_type == EMBEDDED {
            emplace_exception(exceptions, c"Embedded object type '%1' cannot have a primary key.", &[name]);
        }
        if s_len(primary_key) != 0 && primary.is_null() && {
            let b = s_bytes(primary_key);
            property_for_name_impl(this, b.as_ptr(), b.len()).is_null()
        } {
            emplace_exception(exceptions, c"Specified primary key '%1.%2' does not exist.", &[name, p_string(primary_key)]);
        }

        let for_sync = mode & SYNC_PBS != 0 || mode & SYNC_FLX != 0;
        if for_sync && table_type != EMBEDDED {
            if s_len(primary_key) == 0 {
                push_exception(
                    exceptions,
                    c"There must be a primary key property named '_id' on a synchronized Realm but none was found for type '%1'",
                    &[name],
                );
            } else if s_bytes(primary_key) != b"_id" {
                push_exception(
                    exceptions,
                    c"The primary key property on a synchronized Realm must be named '_id' but found '%1' for type '%2'",
                    &[p_string(primary_key), name],
                );
            }
        }

        if !for_sync && table_type == TOP_LEVEL_ASYMMETRIC {
            push_exception(exceptions, c"Asymmetric table '%1' not allowed in a local Realm", &[name]);
        }

        let pbs_sync = mode & SYNC_PBS != 0 && mode & SYNC_FLX == 0;
        if pbs_sync && table_type == TOP_LEVEL_ASYMMETRIC {
            push_exception(exceptions, c"Asymmetric table '%1' not allowed in partition based sync", &[name]);
        }

        // ~internal_property_names, then ~public_property_names
        drop(g_internal);
        drop(g_public);
    }
}

/// # Safety
///
/// `this` points to a live `ObjectSchema`. `schema` points to a live `Schema`. `exceptions` points to a live `std::vector<ObjectSchemaValidationException>`.
#[export_name = "_ZNK5realm12ObjectSchema8validateERKNS_6SchemaERSt6vectorINS_31ObjectSchemaValidationExceptionESaIS5_EENS_20SchemaValidationModeE"]
pub unsafe extern "C-unwind" fn object_schema_validate_export(this: *const u8, schema: *const u8, exceptions: *mut u8, mode: i32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_schema_validate(this, schema, exceptions, mode)
    }
}

// ---------------------------------------------------------------------------
// operator== / operator<<
// ---------------------------------------------------------------------------

/// `vector<Property> == vector<Property>`
///
/// # Safety
///
/// `a` points to a live object of the type compared. `b` points to a live object of the type compared.
unsafe fn property_vectors_eq(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = vlen(a, PROPERTY_SIZE);
        if n != vlen(b, PROPERTY_SIZE) {
            return false;
        }
        (0..n).all(|i| property_eq(vbegin(a).add(i * PROPERTY_SIZE), vbegin(b).add(i * PROPERTY_SIZE)))
    }
}

/// `std::tie(name, table_type, primary_key, persisted_properties,
/// computed_properties)` compared element by element.
///
/// # Safety
///
/// `a` points to a live object of the type compared. `b` points to a live object of the type compared.
#[export_name = "_ZN5realmeqERKNS_12ObjectSchemaES2_"]
pub unsafe extern "C-unwind" fn object_schema_eq(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        str_eq(a.add(OS_NAME), b.add(OS_NAME))
            && os_table_type(a) == os_table_type(b)
            && str_eq(a.add(OS_PRIMARY_KEY), b.add(OS_PRIMARY_KEY))
            && property_vectors_eq(a.add(OS_PERSISTED), b.add(OS_PERSISTED))
            && property_vectors_eq(a.add(OS_COMPUTED), b.add(OS_COMPUTED))
    }
}

/// `std::ostream& operator<<(std::ostream&, ObjectSchema::ObjectType)`
///
/// # Safety
///
/// `o` points to a live `std::ostream`.
#[export_name = "_ZN5realmlsERSoNS_12ObjectSchema10ObjectTypeE"]
pub unsafe extern "C-unwind" fn object_type_print(o: *mut Ostream, table_type: u32) -> *mut Ostream {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC passes a uint8_t enum with the upper bits of the register
        // undefined, while Rust would assume them zero: take the register and
        // truncate it.
        let table_type = table_type as u8;
        let put = |s: &[u8]| ostream_insert(o, s.as_ptr(), s.len() as isize);
        match table_type {
            0 => put(b"TopLevel"),
            1 => put(b"Embedded"),
            2 => put(b"TopLevelAsymmetric"),
            _ => {
                put(b"Invalid table type: ");
                // operator<<(ostream&, unsigned char) -> operator<<(ostream&, char):
                // put() unless a field width is set.
                let vptr = rd::<*const u8>(o as *const u8, 0);
                let ios = (o as *const u8).offset((vptr.offset(-24) as *const isize).read());
                if rd::<isize>(ios, 0x10) != 0 {
                    let c = table_type;
                    ostream_insert(o, &c, 1);
                } else {
                    ostream_put(o, table_type as i8 as i32);
                }
                o
            }
        }
    }
}
