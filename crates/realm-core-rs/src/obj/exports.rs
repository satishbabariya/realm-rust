//! The members of `Obj` under their C++ names. Those with a Rust name have callers in modules that
//! still use raw pointers. New code should use the methods.

use crate::cxx::OnUnwind;
use super::get::OptObjectId;
use super::*;
use crate::array_fixed_bytes::Opt;
use crate::table_view::TableView;
use crate::to_string::string_printable;
use crate::uuid::UuidV;

/// `std::optional<ObjectId>` or a `UUID`, which C++ returns in two registers.
pub use crate::array_fixed_bytes::R2;

/// An exported member with a Rust name, which takes a raw pointer.
macro_rules! member {
    ($(#[$doc:meta])* $name:ident($o:ident $(, $arg:ident: $T:ty)*) $(-> $R:ty)? $body:block) => {
        $(#[$doc])*
        ///
        /// # Safety
        /// The object must be as [`Obj`] says. A column must be one of its table, or null where the C++
        /// function takes that, and have values of the type that the function returns.
        pub unsafe fn $name(this: *const Obj $(, $arg: $T)*) $(-> $R)? {
            // SAFETY: same contract. Nothing but the cells of the object changes during the call.
            let $o = unsafe { &*this };
            $body // Throws
        }
    };
    // One that returns a value in memory.
    ($(#[$doc:meta])* $name:ident($o:ident $(, $arg:ident: $T:ty)*) => $R:ty $body:block) => {
        $(#[$doc])*
        ///
        /// # Safety
        /// As for [`get_any`], and `ret` must be writable. It can be the object itself.
        pub unsafe fn $name(ret: *mut $R, this: *const Obj $(, $arg: $T)*) -> *mut $R {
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

member!(
    /// `Allocator& Obj::get_alloc() const`: the table, which has the allocator at its start.
    get_alloc(obj) -> *mut u8 { obj.table().as_ptr() }
);

member!(
    /// `void Obj::checked_update_if_needed() const`
    checked_update_if_needed(obj) { obj.checked_refresh() }
);
member!(
    /// `bool Obj::is_valid() const noexcept`
    is_valid(obj) -> bool { obj.is_valid() }
);

member!(
    /// `TableRef Obj::get_target_table(ColKey) const`
    get_target_table(obj, col: i64) -> TableRef {
        obj.target_table(col)
    }
);
member!(
    /// `StableIndex Obj::build_index(ColKey) const`
    build_index(obj, col: i64) -> u64 {
        // SAFETY: the contract of this function.
        unsafe { obj.build_index(col) }
    }
);

/// `get<T>(ColKey)`
macro_rules! getters {
    ($($name:ident -> $R:ty = $read:expr;)*) => {$(
        /// `get<T>(ColKey)`
        ///
        /// # Safety
        /// As for [`get_any`]. The values in the column must be of the type that this returns.
        pub unsafe fn $name(this: *const Obj, col: i64) -> $R {
            let read: unsafe fn(&Obj, u32) -> $R = $read;
            // SAFETY: same contract. The table has the column.
            unsafe {
                (*this).table().check_column(col); // Throws
                read(&*this, col_idx(col)) // Throws
            }
        }
    )*};
}

getters! {
        get_t_opt_int -> OptI64 = |obj, idx| {
            // SAFETY: the callers know the type of the column.
            let value: Option<i64> = unsafe { obj.field(idx) };
            value.map_or(OptI64::NONE, OptI64::some)
        };
        get_t_opt_bool -> OptBool = |obj, idx| {
            // SAFETY: as above.
            let value: Option<bool> = unsafe { obj.field(idx) };
            OptBool { v: value.unwrap_or_default().into(), engaged: value.is_some() }
        };
        get_t_string -> StringData = Obj::string_field;
        get_t_binary -> BinaryData = Obj::binary_field;
        get_t_timestamp -> Timestamp = Obj::field;
        get_t_decimal -> Decimal128 = Obj::field;
        get_t_opt_object_id -> R2 = |obj, idx| {
            // SAFETY: as above.
            let OptObjectId(value) = unsafe { obj.field(idx) };
            value
        };
        get_t_key -> i64 = Obj::link_field;
}
getters! { get_t_float -> f32 = Obj::field; }
getters! { get_t_double -> f64 = Obj::field; }

/// The value of a nullable column for a `get<T>` that cannot return null.
fn not_null<T>(value: Option<T>) -> T {
    // C++ has this text for `bool` too.
    value.unwrap_or_else(|| throw_illegal_operation(b"Obj::get<int64_t> cannot return null")) // Throws
}

member!(
    /// `int64_t Obj::_get<int64_t>(ColKey::Idx) const`
    get_int(obj, idx: u32) -> i64 {
        // SAFETY: the contract of this function.
        unsafe { obj.int_field(idx) }
    }
);
member!(
    /// `int64_t Obj::get<int64_t>(ColKey) const`
    get_t_int(obj, col: i64) -> i64 {
        obj.table().check_column(col); // Throws
        // SAFETY: the contract of this function. The table has the column.
        unsafe {
            if col_has(col, ATTR_NULLABLE) { not_null(obj.field(col_idx(col))) } else { obj.int_field(col_idx(col)) }
        }
    }
);
member!(
    /// `bool Obj::get<bool>(ColKey) const`
    get_t_bool(obj, col: i64) -> bool {
        obj.table().check_column(col); // Throws
        // SAFETY: the contract of this function. The table has the column.
        unsafe {
            if col_has(col, ATTR_NULLABLE) { not_null(obj.field(col_idx(col))) } else { obj.field(col_idx(col)) }
        }
    }
);
member!(
    /// `std::optional<UUID> Obj::get<std::optional<UUID>>(ColKey) const`
    get_t_opt_uuid(obj, col: i64) => Opt<16> {
        obj.table().check_column(col); // Throws
        // SAFETY: the contract of this function. The table has the column.
        let value: Option<UuidV> = unsafe { obj.field(col_idx(col)) }; // Throws
        value.map(|value| value.bytes).into()
    }
);

member!(
    /// `Mixed Obj::get<Mixed>(ColKey) const`
    get_t_mixed(obj, col: i64) => Mixed {
        obj.table().check_column(col); // Throws
        // SAFETY: the contract of this function. The table has the column.
        unsafe { obj.mixed_field(col_idx(col)) }
    }
);

member!(
    /// `Mixed Obj::get_any(ColKey) const`
    get_any(obj, col: i64) => Mixed { obj.value(col) }
);
member!(
    /// `Mixed Obj::get_primary_key() const`
    get_primary_key(obj) => Mixed { obj.primary_key() }
);
member!(
    /// `bool Obj::is_null(ColKey) const`
    is_null(obj, col: i64) -> bool { obj.is_null(col) }
);

/// `TableView Obj::get_backlink_view(TableRef src_table, ColKey src_col_key) const`
///
/// # Safety
/// `ret` must be writable for a `TableView`. The object and the table must be as [`Obj`] says, and the table
/// must have the column.
pub unsafe fn get_backlink_view(
    ret: *mut TableView,
    this: *const Obj,
    table: *mut u8,
    version: u64,
    col: i64,
) -> *mut TableView {
    let table = TableRef { table, version };
    // SAFETY: same contract. The view is destroyed if the function does not return it.
    unsafe {
        let tables = [table, (*this).table_ref()];
        let tables = if tref_bool(&table) { &tables[..] } else { &[] };
        TableView::construct(ret, table, col, (*this).clone(), None, tables); // Throws
        let constructed = OnUnwind::new(ret, TableView::destroy);
        (*ret).do_sync(); // Throws
        constructed.disarm();
    }
    ret
}

/// `template <> NotNullable::NotNullable(const StringData&, const StringData&)`
///
/// # Safety
/// `this` must be writable for a `NotNullable`. The names must be readable.
pub unsafe fn not_nullable_c1(this: *mut u8, object_type: &StringData, property: &StringData) {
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
