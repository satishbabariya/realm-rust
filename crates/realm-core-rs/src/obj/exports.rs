//! The members of `Obj` under their C++ names. Those with a Rust name have callers in modules that
//! still use raw pointers. New code should use the methods.

use core::mem::MaybeUninit;

use super::collections::Guard;
use super::get::{LinkKey, OptObjectId};
use super::*;
use crate::array_fixed_bytes::Opt;
use crate::bpt::export;
use crate::collection::base::CollectionType;
use crate::collection_parent::elem::MixE;
use crate::collection_parent::set_t::Set;
use crate::lst::sorted_view::construct_table_view;
use crate::query::inline::table_view_d1;
use crate::table_view::table_view_do_sync;
use crate::to_string::string_printable;
use crate::uuid::UuidV;

/// `std::optional<ObjectId>` or a `UUID`, which C++ returns in two registers.
pub use crate::array_fixed_bytes::R2;

/// An exported member with a Rust name, which takes a raw pointer.
macro_rules! member {
    ($(#[$doc:meta])* $sym:literal, $name:ident($o:ident $(, $arg:ident: $T:ty)*) $(-> $R:ty)? $body:block) => {
        $(#[$doc])*
        ///
        /// # Safety
        /// The object must be as [`Obj`] says. A column must be one of its table, or null where the C++
        /// function takes that, and have values of the type that the function returns.
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(this: *const Obj $(, $arg: $T)*) $(-> $R)? {
            // SAFETY: same contract. Nothing but the cells of the object changes during the call.
            let $o = unsafe { &*this };
            $body // Throws
        }
    };
    // One that returns a value in memory.
    ($(#[$doc:meta])* $sym:literal, $name:ident($o:ident $(, $arg:ident: $T:ty)*) => $R:ty $body:block) => {
        $(#[$doc])*
        ///
        /// # Safety
        /// As for [`get_any`], and `ret` must be writable. It can be the object itself.
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(ret: *mut $R, this: *const Obj $(, $arg: $T)*) -> *mut $R {
            // SAFETY: same contract. Nothing but the cells of the object changes during the call.
            let $o = unsafe { &*this };
            let value: $R = $body; // Throws
            // SAFETY: same contract.
            unsafe { ret.write(value) };
            ret
        }
    };
}

/// `Obj::Obj(TableRef table, MemRef mem, ObjKey key, size_t row_ndx)`
///
/// # Safety
/// `this` must be writable, and the rest as for [`Obj::new`].
#[export_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
pub unsafe extern "C-unwind" fn ctor_c1(
    this: *mut Obj,
    table: *mut u8,
    version: u64,
    mem_addr: *mut u8,
    mem_ref: usize,
    key: i64,
    row: usize,
) {
    // SAFETY: same contract.
    unsafe {
        let mem = MemRef { addr: mem_addr, r#ref: mem_ref };
        this.write(Obj::new(TableRef { table, version }, mem, key, row)) // Throws
    }
}
export!("_ZN5realm3ObjC2ENS_8TableRefENS_6MemRefENS_6ObjKeyEm",
    unsafe fn(this: *mut Obj, table: *mut u8, version: u64, addr: *mut u8, r#ref: usize, key: i64, row: usize) {
        // SAFETY: C++ passes the memory for the object, and what belongs together.
        unsafe { ctor_c1(this, table, version, addr, r#ref, key, row) } // Throws
    }
);

member!(
    /// `Allocator& Obj::get_alloc() const`: the table, which has the allocator at its start.
    "_ZNK5realm3Obj9get_allocEv", get_alloc(obj) -> *mut u8 { obj.table().as_ptr() }
);
export!("_ZNK5realm3Obj10_get_allocEv", noexcept fn(this: &Obj) -> *mut u8 { this.table_ref().table });
export!("_ZNK5realm3Obj8get_specEv", noexcept fn(this: &Obj) -> *mut u8 {
    this.unchecked_table().spec_ptr()
});
export!("_ZNK5realm3Obj12get_tree_topEv", noexcept fn(this: &Obj) -> *mut u8 { this.tree().as_ptr() });
member!(
    /// `Replication* Obj::get_replication() const`: null if there is none.
    "_ZNK5realm3Obj15get_replicationEv", get_replication(obj) -> *mut u8 {
        obj.table().repl().map_or(core::ptr::null_mut(), |repl| repl.as_ptr())
    }
);

export!("_ZNK5realm3Obj6updateEv", fn(this: &Obj) -> bool { this.update() });
member!(
    /// `UpdateStatus Obj::update_if_needed() const`
    "_ZNK5realm3Obj16update_if_neededEv", update_if_needed(obj) -> UpdateStatus { obj.try_refresh() }
);
member!(
    /// `void Obj::checked_update_if_needed() const`
    "_ZNK5realm3Obj24checked_update_if_neededEv", checked_update_if_needed(obj) { obj.checked_refresh() }
);
member!(
    /// `bool Obj::is_valid() const noexcept`
    "_ZNK5realm3Obj8is_validEv", is_valid(obj) -> bool { obj.is_valid() }
);
export!("_ZN5realm3Obj16ensure_writeableEv", fn(this: &Obj) -> bool { this.ensure_writeable() });

/// `void Obj::remove()`
///
/// # Safety
/// The object must be as [`Obj`] says.
#[export_name = "_ZN5realm3Obj6removeEv"]
pub unsafe extern "C-unwind" fn remove(this: *mut Obj) {
    // SAFETY: same contract.
    unsafe { (*this).remove() } // Throws
}
export!("_ZN5realm3Obj10invalidateEv", fn(this: &mut Obj) { this.invalidate() });

member!(
    /// `ColKey Obj::get_column_key(StringData) const`: null if there is no such column.
    "_ZNK5realm3Obj14get_column_keyENS_10StringDataE", get_column_key(obj, name: StringData) -> i64 {
        obj.table().column_key(name)
    }
);
export!("_ZNK5realm3Obj13get_table_keyEv", fn(this: &Obj) -> u32 { this.table().key() });
export!("_ZNK5realm3Obj8get_linkEv", fn(this: &Obj) -> ObjLink { this.link() });
member!(
    /// `TableRef Obj::get_target_table(ColKey) const`
    "_ZNK5realm3Obj16get_target_tableENS_6ColKeyE", get_target_table(obj, col: i64) -> TableRef {
        obj.target_table(col)
    }
);
export!("_ZNK5realm3Obj16get_target_tableENS_7ObjLinkE", fn(this: &Obj, link: ObjLink) -> TableRef {
    this.target_table_of(link)
});
export!("_ZNK5realm3Obj22get_primary_key_columnEv", fn(this: &Obj) -> i64 { this.table().primary_key_col() });
export!("_ZN5realm3Obj15spec_ndx2colkeyEm", fn(this: &Obj, spec_ndx: usize) -> i64 {
    this.table().spec_ndx2colkey(spec_ndx)
});
export!("_ZN5realm3Obj15colkey2spec_ndxENS_6ColKeyE", fn(this: &Obj, col: i64) -> usize {
    this.table().colkey2spec_ndx(col)
});
member!(
    /// `StableIndex Obj::build_index(ColKey) const`
    "_ZNK5realm3Obj11build_indexENS_6ColKeyE", build_index(obj, col: i64) -> u64 {
        // SAFETY: the contract of this function.
        unsafe { obj.build_index(col) }
    }
);
member!(
    /// `bool Obj::check_index(StableIndex) const`
    "_ZNK5realm3Obj11check_indexENS_11StableIndexE", check_index(obj, index: u64) -> bool {
        // SAFETY: the contract of this function.
        unsafe { obj.check_index(index) }
    }
);
member!(
    /// `ref_type Obj::Internal::get_ref(const Obj&, ColKey)`
    "_ZN5realm3Obj8Internal7get_refERKS0_NS_6ColKeyE", internal_get_ref(obj, col: i64) -> usize {
        // SAFETY: the contract of this function.
        unsafe { obj.int_field(col_idx(col)) as usize }
    }
);

/// `_get<T>(ColKey::Idx)` and `get<T>(ColKey)`, which are the same but for a check of the column.
macro_rules! getters {
    ($($by_idx:literal, $by_col:literal, $name:ident -> $R:ty = $read:expr;)*) => {$(
        export!($by_idx, unsafe fn(this: &Obj, idx: u32) -> $R {
            let read: unsafe fn(&Obj, u32) -> $R = $read;
            // SAFETY: C++ passes the index of a column of the type.
            unsafe { read(this, idx) } // Throws
        });
        getters!(@by_col $by_col, $name -> $R = $read);
    )*};
    (@by_col $by_col:literal, $name:ident -> $R:ty = $read:expr) => {
        /// `get<T>(ColKey)`
        ///
        /// # Safety
        /// As for [`get_any`]. The values in the column must be of the type that this returns.
        #[export_name = $by_col]
        pub unsafe extern "C-unwind" fn $name(this: *const Obj, col: i64) -> $R {
            let read: unsafe fn(&Obj, u32) -> $R = $read;
            // SAFETY: same contract. The table has the column.
            unsafe {
                (*this).table().check_column(col); // Throws
                read(&*this, col_idx(col)) // Throws
            }
        }
    };
}

getters! {
    "_ZNK5realm3Obj4_getISt8optionalIlEEET_NS_6ColKey3IdxE", "_ZNK5realm3Obj3getISt8optionalIlEEET_NS_6ColKeyE",
        get_t_opt_int -> OptI64 = |obj, idx| {
            // SAFETY: the callers know the type of the column.
            let value: Option<i64> = unsafe { obj.field(idx) };
            value.map_or(OptI64::NONE, OptI64::some)
        };
    "_ZNK5realm3Obj4_getISt8optionalIbEEET_NS_6ColKey3IdxE", "_ZNK5realm3Obj3getISt8optionalIbEEET_NS_6ColKeyE",
        get_t_opt_bool -> OptBool = |obj, idx| {
            // SAFETY: as above.
            let value: Option<bool> = unsafe { obj.field(idx) };
            OptBool { v: value.unwrap_or_default().into(), engaged: value.is_some() }
        };
    "_ZNK5realm3Obj4_getISt8optionalIfEEET_NS_6ColKey3IdxE", "_ZNK5realm3Obj3getISt8optionalIfEEET_NS_6ColKeyE",
        get_t_opt_float -> OptF32 = |obj, idx| {
            // SAFETY: as above.
            let value: Option<f32> = unsafe { obj.field(idx) };
            OptF32 { v: value.unwrap_or_default(), engaged: value.is_some() }
        };
    "_ZNK5realm3Obj4_getISt8optionalIdEEET_NS_6ColKey3IdxE", "_ZNK5realm3Obj3getISt8optionalIdEEET_NS_6ColKeyE",
        get_t_opt_double -> OptF64 = |obj, idx| {
            // SAFETY: as above.
            let value: Option<f64> = unsafe { obj.field(idx) };
            OptF64 { v: value.unwrap_or_default(), engaged: value.is_some() }
        };
    "_ZNK5realm3Obj4_getINS_10StringDataEEET_NS_6ColKey3IdxE", "_ZNK5realm3Obj3getINS_10StringDataEEET_NS_6ColKeyE",
        get_t_string -> StringData = Obj::string_field;
    "_ZNK5realm3Obj4_getINS_10BinaryDataEEET_NS_6ColKey3IdxE", "_ZNK5realm3Obj3getINS_10BinaryDataEEET_NS_6ColKeyE",
        get_t_binary -> BinaryData = Obj::binary_field;
    "_ZNK5realm3Obj4_getINS_9TimestampEEET_NS_6ColKey3IdxE", "_ZNK5realm3Obj3getINS_9TimestampEEET_NS_6ColKeyE",
        get_t_timestamp -> Timestamp = Obj::field;
    "_ZNK5realm3Obj4_getINS_10Decimal128EEET_NS_6ColKey3IdxE", "_ZNK5realm3Obj3getINS_10Decimal128EEET_NS_6ColKeyE",
        get_t_decimal -> Decimal128 = Obj::field;
    "_ZNK5realm3Obj4_getISt8optionalINS_8ObjectIdEEEET_NS_6ColKey3IdxE",
        "_ZNK5realm3Obj3getISt8optionalINS_8ObjectIdEEEET_NS_6ColKeyE",
        get_t_opt_object_id -> R2 = |obj, idx| {
            // SAFETY: as above.
            let OptObjectId(value) = unsafe { obj.field(idx) };
            value
        };
    "_ZNK5realm3Obj4_getINS_6ObjKeyEEET_NS_6ColKey3IdxE", "_ZNK5realm3Obj3getINS_6ObjKeyEEET_NS_6ColKeyE",
        get_t_key -> i64 = Obj::link_field;
}
getters!(@by_col "_ZNK5realm3Obj3getIfEET_NS_6ColKeyE", get_t_float -> f32 = Obj::field);
getters!(@by_col "_ZNK5realm3Obj3getIdEET_NS_6ColKeyE", get_t_double -> f64 = Obj::field);
getters!(@by_col "_ZNK5realm3Obj3getINS_7ObjLinkEEET_NS_6ColKeyE", get_t_obj_link -> ObjLink = Obj::field);

/// The value of a nullable column for a `get<T>` that cannot return null.
fn not_null<T>(value: Option<T>) -> T {
    // C++ has this text for `bool` too.
    value.unwrap_or_else(|| throw_illegal_operation(b"Obj::get<int64_t> cannot return null")) // Throws
}

member!(
    /// `int64_t Obj::_get<int64_t>(ColKey::Idx) const`
    "_ZNK5realm3Obj4_getIlEET_NS_6ColKey3IdxE", get_int(obj, idx: u32) -> i64 {
        // SAFETY: the contract of this function.
        unsafe { obj.int_field(idx) }
    }
);
export!("_ZNK5realm3Obj4_getIbEET_NS_6ColKey3IdxE", unsafe fn(this: &Obj, idx: u32) -> bool {
    // SAFETY: C++ passes the index of a column of this type.
    unsafe { this.field(idx) } // Throws
});
member!(
    /// `int64_t Obj::get<int64_t>(ColKey) const`
    "_ZNK5realm3Obj3getIlEET_NS_6ColKeyE", get_t_int(obj, col: i64) -> i64 {
        obj.table().check_column(col); // Throws
        // SAFETY: the contract of this function. The table has the column.
        unsafe {
            if col_has(col, ATTR_NULLABLE) { not_null(obj.field(col_idx(col))) } else { obj.int_field(col_idx(col)) }
        }
    }
);
member!(
    /// `bool Obj::get<bool>(ColKey) const`
    "_ZNK5realm3Obj3getIbEET_NS_6ColKeyE", get_t_bool(obj, col: i64) -> bool {
        obj.table().check_column(col); // Throws
        // SAFETY: the contract of this function. The table has the column.
        unsafe {
            if col_has(col, ATTR_NULLABLE) { not_null(obj.field(col_idx(col))) } else { obj.field(col_idx(col)) }
        }
    }
);
export!("_ZNK5realm3Obj3getINS_8ObjectIdEEET_NS_6ColKeyE", unsafe fn(this: &Obj, col: i64) -> R2 {
    this.table().check_column(col); // Throws
    // SAFETY: C++ passes a column of this type, and the table has it.
    unsafe { this.field::<OptObjectId>(col_idx(col)) }.value() // Throws
});
export!("_ZNK5realm3Obj3getINS_4UUIDEEET_NS_6ColKeyE", unsafe fn(this: &Obj, col: i64) -> R2 {
    this.table().check_column(col); // Throws
    // SAFETY: C++ passes a column of this type, and the table has it.
    let value: Option<UuidV> = unsafe { this.field(col_idx(col)) }; // Throws
    let [lo, hi] = get::words(value.map_or([0; 16], |value| value.bytes));
    R2 { lo, hi }
});
export!("_ZNK5realm3Obj4_getISt8optionalINS_4UUIDEEEET_NS_6ColKey3IdxE",
    unsafe fn(ret: *mut Opt<16>, this: &Obj, idx: u32) -> *mut Opt<16> {
        // SAFETY: C++ passes the index of a column of this type, and memory for the result.
        unsafe {
            let value: Option<UuidV> = this.field(idx); // Throws
            ret.write(value.map(|value| value.bytes).into());
        }
        ret
    }
);
member!(
    /// `std::optional<UUID> Obj::get<std::optional<UUID>>(ColKey) const`
    "_ZNK5realm3Obj3getISt8optionalINS_4UUIDEEEET_NS_6ColKeyE", get_t_opt_uuid(obj, col: i64) => Opt<16> {
        obj.table().check_column(col); // Throws
        // SAFETY: the contract of this function. The table has the column.
        let value: Option<UuidV> = unsafe { obj.field(col_idx(col)) }; // Throws
        value.map(|value| value.bytes).into()
    }
);

export!("_ZNK5realm3Obj20get_unfiltered_mixedENS_6ColKey3IdxE",
    unsafe fn(ret: *mut Mixed, this: &Obj, idx: u32) -> *mut Mixed {
        this.table(); // Throws
        // SAFETY: C++ passes the index of a column of this type for an accessor that is up to date, and
        // memory for the result.
        unsafe { ret.write(this.current_field(idx)) }; // Throws
        ret
    }
);
export!("_ZNK5realm3Obj4_getINS_5MixedEEET_NS_6ColKey3IdxE",
    unsafe fn(ret: *mut Mixed, this: &Obj, idx: u32) -> *mut Mixed {
        // SAFETY: C++ passes the index of a column of this type, and memory for the result.
        unsafe { ret.write(this.mixed_field(idx)) }; // Throws
        ret
    }
);
member!(
    /// `Mixed Obj::get<Mixed>(ColKey) const`
    "_ZNK5realm3Obj3getINS_5MixedEEET_NS_6ColKeyE", get_t_mixed(obj, col: i64) => Mixed {
        obj.table().check_column(col); // Throws
        // SAFETY: the contract of this function. The table has the column.
        unsafe { obj.mixed_field(col_idx(col)) }
    }
);
member!(
    /// `ObjKey Obj::get_unfiltered_link(ColKey) const`: the key can be that of a tombstone.
    /// The accessor must be up to date.
    "_ZNK5realm3Obj19get_unfiltered_linkENS_6ColKeyE", get_unfiltered_link(obj, col: i64) -> i64 {
        obj.table(); // Throws
        // SAFETY: the contract of this function.
        let LinkKey(key) = unsafe { obj.current_field(col_idx(col)) };
        key
    }
);
export!("_ZNK5realm3Obj13is_unresolvedENS_6ColKeyE", unsafe fn(this: &Obj, col: i64) -> bool {
    this.table().check_column(col); // Throws
    // SAFETY: C++ passes a column of links, and the table has it.
    let LinkKey(key) = unsafe { this.field(col_idx(col)) }; // Throws
    key_unresolved(key)
});

member!(
    /// `Mixed Obj::get_any(ColKey) const`
    "_ZNK5realm3Obj7get_anyENS_6ColKeyE", get_any(obj, col: i64) => Mixed { obj.value(col) }
);
member!(
    /// `Mixed Obj::get_primary_key() const`
    "_ZNK5realm3Obj15get_primary_keyEv", get_primary_key(obj) => Mixed { obj.primary_key() }
);
member!(
    /// `Obj Obj::_get_linked_object(ColKey, Mixed) const`
    "_ZNK5realm3Obj18_get_linked_objectENS_6ColKeyENS_5MixedE", _get_linked_object(obj, col: i64, link: Mixed) => Obj {
        obj.linked_by(col, &link)
    }
);
member!(
    /// `Obj Obj::get_parent_object() const`
    "_ZNK5realm3Obj17get_parent_objectEv", get_parent_object(obj) => Obj { obj.parent_object() }
);
member!(
    /// `bool Obj::is_null(ColKey) const`
    "_ZNK5realm3Obj7is_nullENS_6ColKeyE", is_null(obj, col: i64) -> bool { obj.is_null(col) }
);

/// `do_is_null<T>(ColKey::Idx)`, which `is_null` calls for a column of the type.
macro_rules! do_is_null {
    ($($sym:literal, $kind:ident;)*) => {$(
        export!($sym, unsafe fn(this: &Obj, idx: u32) -> bool {
            this.table(); // Throws
            // SAFETY: C++ passes the index of a column of this type for an accessor that is up to date.
            unsafe { this.field_is_null(Kind::$kind, idx) } // Throws
        });
    )*};
}
do_is_null! {
    "_ZNK5realm3Obj10do_is_nullINS_10ArrayMixedEEEbNS_6ColKey3IdxE", Mixed;
    "_ZNK5realm3Obj10do_is_nullINS_11ArrayBinaryEEEbNS_6ColKey3IdxE", Binary;
    "_ZNK5realm3Obj10do_is_nullINS_11ArrayStringEEEbNS_6ColKey3IdxE", String;
    "_ZNK5realm3Obj10do_is_nullINS_14ArrayTimestampEEEbNS_6ColKey3IdxE", Timestamp;
}

/// `Obj& set<T>(ColKey, T, bool)`. The `bool` is a `u32`, because the callers leave the upper bits of its
/// register undefined.
macro_rules! setters {
    ($($sym:literal, $method:ident($(@$column_type:ident)? $value:ident: $T:ty => $converted:expr);)*) => {$(
        export!($sym, fn(this: &Obj, col: i64, $value: $T, is_default: u32) -> &Obj {
            this.$method(col, $($column_type,)? $converted, is_default as u8 != 0); // Throws
            this
        });
    )*};
}
setters! {
    "_ZN5realm3Obj3setIlEERS0_NS_6ColKeyET_b", set_field(@CT_INT value: i64 => Mixed::from_int(value));
    "_ZN5realm3Obj3setIbEERS0_NS_6ColKeyET_b", set_field(@CT_BOOL value: u32 => Mixed::from_bool(value as u8 != 0));
    "_ZN5realm3Obj3setIfEERS0_NS_6ColKeyET_b", set_field(@CT_FLOAT value: f32 =>
        get::mixed_float((!is_null_float_bits(value.to_bits())).then_some(value)));
    "_ZN5realm3Obj3setIdEERS0_NS_6ColKeyET_b", set_field(@CT_DOUBLE value: f64 =>
        get::mixed_double((!is_null_double_bits(value.to_bits())).then_some(value)));
    "_ZN5realm3Obj3setINS_10StringDataEEERS0_NS_6ColKeyET_b", set_field(@CT_STRING value: StringData => value.into());
    "_ZN5realm3Obj3setINS_10BinaryDataEEERS0_NS_6ColKeyET_b", set_field(@CT_BINARY value: BinaryData =>
        get::mixed_binary(value));
    "_ZN5realm3Obj3setINS_9TimestampEEERS0_NS_6ColKeyET_b", set_field(@CT_TIMESTAMP value: Timestamp =>
        mixed_timestamp(value));
    "_ZN5realm3Obj3setINS_10Decimal128EEERS0_NS_6ColKeyET_b", set_field(@CT_DECIMAL value: Decimal128 =>
        mixed_decimal(value));
    "_ZN5realm3Obj3setINS_8ObjectIdEEERS0_NS_6ColKeyET_b", set_field(@CT_OBJECTID value: R2 =>
        Mixed::new(data_type::OBJECT_ID, [value.lo, value.hi & 0xffff_ffff]));
    "_ZN5realm3Obj3setINS_4UUIDEEERS0_NS_6ColKeyET_b", set_field(@CT_UUID value: R2 =>
        Mixed::new(data_type::UUID, [value.lo, value.hi]));
    "_ZN5realm3Obj3setINS_5MixedEEERS0_NS_6ColKeyET_b", set_mixed(value: Mixed => value);
    "_ZN5realm3Obj7set_anyENS_6ColKeyENS_5MixedEb", set_value(value: Mixed => value);
    "_ZN5realm3Obj3setINS_6ObjKeyEEERS0_NS_6ColKeyET_b", set_link_key(key: i64 => key);
    "_ZN5realm3Obj3setINS_7ObjLinkEEERS0_NS_6ColKeyET_b", set_typed_link(link: ObjLink => link);
}
export!("_ZN5realm3Obj8set_nullENS_6ColKeyEb", fn(this: &Obj, col: i64, is_default: u32) -> &Obj {
    this.set_null(col, is_default as u8 != 0); // Throws
    this
});
export!("_ZN5realm3Obj7add_intENS_6ColKeyEl", fn(this: &Obj, col: i64, value: i64) -> &Obj {
    this.add_int(col, value); // Throws
    this
});
export!("_ZN5realm3Obj14set_collectionENS_6ColKeyENS_14CollectionTypeE",
    fn(this: &Obj, col: i64, collection_type: CollectionType) -> &Obj {
        this.set_collection(col, collection_type); // Throws
        this
    }
);
export!("_ZN5realm3Obj28create_and_set_linked_objectENS_6ColKeyEb",
    fn(ret: &mut MaybeUninit<Obj>, this: &Obj, col: i64, is_default: u32) -> *mut Obj {
        ret.write(this.create_and_set_linked(col, is_default as u8 != 0)) // Throws
    }
);
export!("_ZN5realm3Obj7set_intENS_6ColKey3IdxEl", unsafe fn(this: &Obj, idx: u32, value: i64) {
    // SAFETY: C++ passes the index of a column with integers, and a value that is good for it.
    unsafe { this.set_int(idx, value) } // Throws
});
export!("_ZN5realm3Obj7set_refENS_6ColKey3IdxEmNS_14CollectionTypeE",
    unsafe fn(this: &Obj, idx: u32, r#ref: usize, collection_type: CollectionType) {
        // SAFETY: C++ passes the index of a column of `Mixed`, and the ref of such a collection.
        unsafe { this.set_ref(idx, r#ref, collection_type) } // Throws
    }
);

/// `do_set_null<T>(ColKey)`, which `set_null` calls for a column of the type.
macro_rules! do_set_null {
    ($($sym:literal, $kind:ident;)*) => {$(
        export!($sym, fn(this: &Obj, col: i64) { this.write_null(col, Kind::$kind) }); // Throws
    )*};
}
do_set_null! {
    "_ZN5realm3Obj11do_set_nullINS_12ArrayIntNullEEEvNS_6ColKeyE", IntNull;
    "_ZN5realm3Obj11do_set_nullINS_13ArrayBoolNullEEEvNS_6ColKeyE", BoolNull;
    "_ZN5realm3Obj11do_set_nullINS_14ArrayTimestampEEEvNS_6ColKeyE", Timestamp;
    "_ZN5realm3Obj11do_set_nullINS_14BasicArrayNullIdEEEEvNS_6ColKeyE", Double;
    "_ZN5realm3Obj11do_set_nullINS_14BasicArrayNullIfEEEEvNS_6ColKeyE", Float;
    "_ZN5realm3Obj11do_set_nullINS_15ArrayDecimal128EEEvNS_6ColKeyE", Decimal;
}

export!("_ZNK5realm3Obj18get_collection_refENS_11StableIndexENS_14CollectionTypeE",
    unsafe fn(this: &Obj, index: u64, collection_type: CollectionType) -> usize {
        // SAFETY: C++ passes an index from `build_index` for this object.
        unsafe { this.collection_ref(index, collection_type) } // Throws
    }
);
export!("_ZNK5realm3Obj20check_collection_refENS_11StableIndexENS_14CollectionTypeE",
    unsafe fn(this: &Obj, index: u64, collection_type: CollectionType) -> bool {
        // SAFETY: as for `get_collection_ref`.
        unsafe { this.has_collection(index, collection_type) } // Throws
    }
);
export!("_ZN5realm3Obj18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE",
    unsafe fn(this: &Obj, index: u64, r#ref: usize, collection_type: CollectionType) {
        // SAFETY: as for `get_collection_ref`, and the ref is that of such a collection.
        unsafe { this.set_collection_ref(index, r#ref, collection_type) } // Throws
    }
);

export!("_ZNK5realm3Obj16get_backlink_cntENS_6ColKeyE", fn(this: &Obj, col: i64) -> usize {
    this.backlink_count_in(col) // Throws
});
export!("_ZNK5realm3Obj12get_backlinkENS_6ColKeyEm", fn(this: &Obj, col: i64, ndx: usize) -> i64 {
    this.backlink(col, ndx) // Throws
});
export!("_ZNK5realm3Obj12get_backlinkERKNS_5TableENS_6ColKeyEm",
    fn(this: &Obj, origin: &Table, origin_col: i64, ndx: usize) -> i64 {
        this.backlink(this.backlink_column_of(origin, origin_col), ndx) // Throws
    }
);
export!("_ZNK5realm3Obj18get_backlink_countEv", fn(this: &Obj) -> usize { this.backlink_count() });
export!("_ZNK5realm3Obj18get_backlink_countERKNS_5TableENS_6ColKeyE",
    fn(this: &Obj, origin: &Table, origin_col: i64) -> usize {
        this.backlink_count_from(origin, origin_col) // Throws
    }
);
export!("_ZNK5realm3Obj17get_all_backlinksENS_6ColKeyE",
    fn(ret: &mut MaybeUninit<StdVec<i64>>, this: &Obj, col: i64) -> *mut StdVec<i64> {
        ret.write(this.all_backlinks(col).into_inner()) // Throws
    }
);
export!("_ZNK5realm3Obj13has_backlinksEb", fn(this: &Obj, only_strong: u32) -> bool {
    this.has_backlinks(only_strong as u8 != 0) // Throws
});
export!("_ZN5realm3Obj12add_backlinkENS_6ColKeyENS_6ObjKeyE", fn(this: &Obj, col: i64, origin_key: i64) {
    this.add_backlink(col, origin_key) // Throws
});
export!("_ZN5realm3Obj19remove_one_backlinkENS_6ColKeyENS_6ObjKeyE",
    fn(this: &Obj, col: i64, origin_key: i64) -> bool {
        this.remove_one_backlink(col, origin_key) // Throws
    }
);
export!("_ZNK5realm3Obj12set_backlinkENS_6ColKeyENS_7ObjLinkE", fn(this: &Obj, col: i64, link: ObjLink) {
    this.set_backlink(col, link) // Throws
});
export!("_ZNK5realm3Obj16replace_backlinkENS_6ColKeyENS_7ObjLinkES2_RNS_12CascadeStateE",
    fn(this: &Obj, col: i64, old: ObjLink, new: ObjLink, state: &mut CascadeState) -> bool {
        this.replace_backlink(col, old, new, state) // Throws
    }
);
export!("_ZNK5realm3Obj15remove_backlinkENS_6ColKeyENS_7ObjLinkERNS_12CascadeStateE",
    fn(this: &Obj, col: i64, link: ObjLink, state: &mut CascadeState) -> bool {
        this.remove_backlink(col, link, state) // Throws
    }
);
/// `TableView Obj::get_backlink_view(TableRef src_table, ColKey src_col_key) const`
///
/// # Safety
/// `ret` must be writable for a `TableView`. The object and the table must be as [`Obj`] says, and the table
/// must have the column.
#[export_name = "_ZNK5realm3Obj17get_backlink_viewENS_8TableRefENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_backlink_view(
    ret: *mut u8,
    this: *const Obj,
    table: *mut u8,
    version: u64,
    col: i64,
) -> *mut u8 {
    let table = TableRef { table, version };
    // SAFETY: same contract. The view is destroyed if the function does not return it.
    unsafe {
        let tables = [table, (*this).table_ref()];
        let tables = if tref_bool(&table) { &tables[..] } else { &[] };
        construct_table_view(ret, table, col, (*this).clone(), core::ptr::null_mut(), tables); // Throws
        let destroy_view = Guard(Some(|| table_view_d1(ret)));
        table_view_do_sync(ret); // Throws
        destroy_view.disarm();
    }
    ret
}
export!("_ZN5realm3Obj19nullify_single_linkINS_5MixedEEEvNS_6ColKeyET_",
    unsafe fn(this: &Obj, col: i64, target: Mixed) {
        // SAFETY: C++ passes a column of `Mixed`, and the link that it has.
        unsafe { this.nullify_mixed(col, target.link()) } // Throws
    }
);
export!("_ZNO5realm3Obj12nullify_linkENS_6ColKeyENS_7ObjLinkE", fn(this: &Obj, col: i64, link: ObjLink) {
    this.nullify_link(col, link) // Throws
});
export!("_ZN5realm3Obj23assign_pk_and_backlinksERS0_", fn(this: &Obj, other: &Obj) {
    this.assign_pk_and_backlinks(other) // Throws
});
export!("_ZN5realm3Obj49handle_multiple_backlinks_during_schema_migrationEv", fn(this: &Obj) {
    this.handle_multiple_backlinks_during_schema_migration() // Throws
});

// obj.cpp is where C++ defines this member.
export!("_ZNK5realm3SetINS_5MixedEE4findES1_", unsafe fn(this: &Set<MixE>, value: Mixed) -> usize {
    // SAFETY: C++ passes a valid value.
    unsafe { this.find(value) } // Throws
});

// obj.cpp is where C++ first uses this member.
export!("_ZNK5realm11ClusterTree19get_fields_accessorERNS_5ArrayENS_6MemRefE",
    unsafe fn(this: &ClusterTree, fallback: *mut u8, addr: *mut u8, r#ref: usize) -> *mut u8 {
        // SAFETY: C++ passes an array that is not attached, and the memory of a cluster of the tree.
        unsafe { this.fields_accessor(crate::abi::array::ArrayPtr(fallback), MemRef { addr, r#ref }) }
    }
);

/// `template <> NotNullable::NotNullable(const StringData&, const StringData&)`
///
/// # Safety
/// `this` must be writable for a `NotNullable`. The names must be readable.
#[export_name = "_ZN5realm11NotNullableC1INS_10StringDataES2_EERKT_RKT0_"]
pub unsafe extern "C-unwind" fn not_nullable_c1(this: *mut u8, object_type: &StringData, property: &StringData) {
    let args = [string_printable(*object_type), string_printable(*property)];
    // SAFETY: same contract. The string stays in place. Its bytes are not used after it is destroyed.
    unsafe {
        let mut message = LocalString::format(c"Invalid null value for non-nullable property '%1.%2'.", &args); // Throws
        let bytes = message.bytes();
        crate::exceptions::invalid_argument_c2(this, code::PropertyNotNullable, bytes.len(), bytes.as_ptr()); // Throws
        let vptr = crate::abi::vtable::address_point(&crate::exceptions::NotNullable::VTABLE);
        this.cast::<*const u8>().write(vptr);
        message.destroy();
    }
}
