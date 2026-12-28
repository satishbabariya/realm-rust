//! The members of `Obj` under their C++ names. Those with a Rust name have callers in modules that
//! still use raw pointers. New code should use the methods.

use super::get::{LinkKey, OptObjectId};
use super::*;
use crate::array_fixed_bytes::Opt;
use crate::bpt::export;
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
    let name = |name: &StringData| {
        let mut printable = Printable::EMPTY;
        // SAFETY: the storage is that of the `Printable`.
        unsafe { crate::to_string::printable_ctor_c1(&mut printable, name.data, name.size) };
        printable
    };
    let args = [name(object_type), name(property)];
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
