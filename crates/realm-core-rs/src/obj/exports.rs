//! The members of `Obj` under their C++ names. Those with a Rust name have callers in modules that
//! still use raw pointers. New code should use the methods.

use super::*;
use crate::array_fixed_bytes::Opt;
use crate::leaf::Real;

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

/// A value with a double or a float.
fn real_bits<T: Real>(value: Mixed) -> u64 {
    if value.is_null() { T::NULL.bits() } else { value.w[0] }
}

getters! {
    get_t_opt_int -> OptI64 = |obj, idx| {
        let value = obj.field(idx);
        if value.is_null() { OptI64::NONE } else { OptI64::some(value.int_val()) }
    };
    get_t_opt_bool -> OptBool = |obj, idx| {
        let value = obj.field(idx);
        OptBool { v: value.w[0] as u8, engaged: !value.is_null() }
    };
    get_t_string -> StringData = Obj::string_field;
    get_t_binary -> BinaryData = Obj::binary_field;
    get_t_timestamp -> Timestamp = |obj, idx| {
        let value = obj.field(idx);
        Timestamp { seconds: value.w[0] as i64, nanoseconds: value.w[1] as i32, is_null: value.is_null() }
    };
    get_t_decimal -> Decimal128 = |obj, idx| {
        let value = obj.field(idx);
        if value.is_null() { Decimal128::null() } else { Decimal128 { w: value.w } }
    };
    get_t_opt_object_id -> R2 = |obj, idx| {
        let value = obj.field(idx);
        let [lo, hi] = value.w;
        R2 { lo, hi: hi | u64::from(!value.is_null()) << 32 }
    };
    get_t_key -> i64 = Obj::link_field;
    get_t_float -> f32 = |obj, idx| f32::from_bits(real_bits::<f32>(obj.field(idx)) as u32);
    get_t_double -> f64 = |obj, idx| f64::from_bits(real_bits::<f64>(obj.field(idx)));
}

/// The value of a column for a `get<T>` that cannot return null.
fn not_null(value: Mixed) -> Mixed {
    if value.is_null() {
        // C++ has this text for `bool` too.
        throw_illegal_operation(b"Obj::get<int64_t> cannot return null") // Throws
    }
    value
}

member!(
    /// `int64_t Obj::_get<int64_t>(ColKey::Idx) const`
    get_int(obj, idx: u32) -> i64 {
        obj.int_field(idx)
    }
);
member!(
    /// `int64_t Obj::get<int64_t>(ColKey) const`
    get_t_int(obj, col: i64) -> i64 {
        obj.table().check_column(col); // Throws
        not_null(obj.field(col_idx(col))).int_val()
    }
);
member!(
    /// `bool Obj::get<bool>(ColKey) const`
    get_t_bool(obj, col: i64) -> bool {
        obj.table().check_column(col); // Throws
        not_null(obj.field(col_idx(col))).w[0] as u8 != 0
    }
);
member!(
    /// `std::optional<UUID> Obj::get<std::optional<UUID>>(ColKey) const`
    get_t_opt_uuid(obj, col: i64) => Opt<16> {
        obj.table().check_column(col); // Throws
        let value = obj.field(col_idx(col)); // Throws
        (!value.is_null()).then(|| value.payload_bytes()).into()
    }
);

member!(
    /// `Mixed Obj::get<Mixed>(ColKey) const`
    get_t_mixed(obj, col: i64) => Mixed {
        obj.table().check_column(col); // Throws
        obj.mixed_field(col_idx(col))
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
