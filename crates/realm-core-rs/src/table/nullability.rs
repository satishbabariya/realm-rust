//! `Table::set_nullability` and `Table::convert_column`, which copies a column to one that is
//! nullable, or no longer is.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::columns::{do_insert_root_column, erase_root_column, generate_col_key, remove_column};
use super::index::{do_add_search_index, search_index_type, INDEX_NONE};
use super::leaf::{with_leaf, Leaf, LeafClass};
use super::misc::text;
use super::objects::{do_set_primary_key_column, get_name};
use super::tree::{with_new_tree, with_tree_at};
use super::*;
use crate::abi::decimal::Decimal128;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::cluster::leaf::Kind;
use crate::cluster::Cluster;
use crate::bpt::Bpt;
use crate::collection_parent::elem::{self as el};
use crate::throw::{throw_format, Class};
use crate::types::{data_type, BinaryData, Mixed, Timestamp};

const NULL_FLOAT_BITS: u32 = 0x7fc0_00aa;
const NULL_DOUBLE_BITS: u64 = 0x7ff8_0000_0000_00aa;

/// `throw RuntimeError(BrokenInvariant, ...)`: the new column cannot have the nulls.
#[cold]
fn throw_has_nulls(t: &Table, col_key: i64) -> ! {
    let fmt = if col_attrs(col_key) & ATTR_LIST != 0 {
        c"Objects in '%1' has null value(s) in list property '%2'"
    } else {
        c"Objects in '%1' has null value(s) in property '%2'"
    };
    let names = [text(get_name(t)), text(t.column_name(col_key))];
    throw_format(Class::RuntimeError, crate::error_codes::code::BrokenInvariant, fmt, &names)
}

// ---------------------------------------------------------------------------
// Columns of values
// ---------------------------------------------------------------------------

impl Leaf<'_> {
    /// Element `ndx`, and whether it is null.
    ///
    /// # Safety
    /// The array must be attached and have this element.
    unsafe fn get(&self, ndx: usize) -> (Mixed, bool) {
        // SAFETY: same contract. The numbers are copied as they are, also when they are null.
        unsafe {
            match self.class {
                LeafClass::Cluster(Kind::Float) => {
                    let bits = *self.elements::<u32>().add(ndx);
                    (Mixed::new(data_type::FLOAT, [bits.into(), 0]), bits == NULL_FLOAT_BITS)
                }
                LeafClass::Cluster(Kind::Double) => {
                    let bits = *self.elements::<u64>().add(ndx);
                    (Mixed::new(data_type::DOUBLE, [bits, 0]), bits == NULL_DOUBLE_BITS)
                }
                _ => {
                    let value = self.value(ndx); // Throws
                    (value, value.is_null())
                }
            }
        }
    }

    /// `set(ndx, value)`
    ///
    /// # Safety
    /// As for [`Self::get`]. The value must be of the type of the array.
    unsafe fn set(&self, ndx: usize, value: &Mixed) {
        let [w0, w1] = value.w;
        let bytes: *const u8 = value.w.as_ptr().cast();
        // SAFETY: same contract.
        unsafe {
            let kind = match self.class {
                LeafClass::Cluster(kind) => kind,
                LeafClass::Bool => Kind::BoolNull,
                LeafClass::ObjectId => Kind::ObjectIdNull,
                LeafClass::Uuid => Kind::UuidNull,
            };
            match kind {
                Kind::Int => self.array.set(ndx, value.int_val()), // Throws
                Kind::IntNull => {
                    crate::array_integer::avoid_null_collision(self.object, value.int_val()); // Throws
                    self.array.set(ndx + 1, value.int_val()); // Throws
                }
                Kind::BoolNull => self.array.set(ndx, (w0 as u8 != 0).into()), // Throws
                Kind::Float => {
                    self.array.as_ptr().copy_on_write(); // Throws
                    *self.elements::<u32>().add(ndx) = w0 as u32;
                }
                Kind::Double => {
                    self.array.as_ptr().copy_on_write(); // Throws
                    *self.elements::<u64>().add(ndx) = w0;
                }
                Kind::String => crate::array_string::set(self.object, ndx, value.get_string()), // Throws
                Kind::Binary => {
                    let binary = BinaryData { data: w0 as *const u8, size: w1 as usize };
                    crate::array_binary::set(self.object, ndx, binary); // Throws
                }
                Kind::Timestamp => {
                    let time = Timestamp { seconds: w0 as i64, nanoseconds: w1 as i32, is_null: false };
                    crate::array_timestamp::set(self.object, ndx, time); // Throws
                }
                Kind::Decimal => crate::array_decimal128::set(self.object, ndx, Decimal128 { w: value.w }), // Throws
                Kind::ObjectIdNull => object_id::set(self.object, ndx, bytes.cast()), // Throws
                Kind::UuidNull => uuid::set(self.object, ndx, bytes.cast()),          // Throws
                _ => unreachable!("not the type of a value"),
            }
        }
    }

    /// `default_value(false)`
    fn default_value(&self) -> Mixed {
        match self.class {
            LeafClass::Cluster(Kind::String | Kind::Binary) => Mixed::from_text(c"".to_bytes()),
            LeafClass::Cluster(Kind::Decimal) => Mixed::new(data_type::DECIMAL, Decimal128::from_int(0).w),
            // The other values are zero.
            _ => Mixed::from_int(0),
        }
    }
}

/// `void Table::change_nullability<F, T>(ColKey, ColKey, bool)`
///
/// # Safety
/// The columns must be in the table and have arrays of these classes.
unsafe fn change_nullability(
    t: &Table,
    from: LeafClass,
    to: LeafClass,
    key_from: i64,
    key_to: i64,
    throw_on_null: bool,
) {
    let from_nullable = col_attrs(key_from) & ATTR_NULLABLE != 0;
    let copy = |cluster: &Cluster, from: &Leaf, to: &Leaf| {
        // SAFETY: same contract. Both arrays have an element for each object.
        unsafe {
            cluster.init_leaf(key_from, from.payload); // Throws
            cluster.init_leaf(key_to, to.payload); // Throws
            for ndx in 0..cluster.len() {
                let (value, is_null) = from.get(ndx); // Throws
                if !(from_nullable && is_null) {
                    to.set(ndx, &value); // Throws
                } else if throw_on_null {
                    throw_has_nulls(t, key_from);
                } else {
                    to.set(ndx, &to.default_value()); // Throws
                }
            }
        }
    };
    // SAFETY: the allocator is that of the table.
    t.clusters.update(|cluster| unsafe {
        with_leaf(from, t.allocator(), |from| with_leaf(to, t.allocator(), |to| copy(cluster, from, to))) // Throws
    })
}

// ---------------------------------------------------------------------------
// Columns of lists
// ---------------------------------------------------------------------------

/// `aggregate_operations::valid_for_agg(value)` for the types of the lists: an old list that is
/// nullable has a default value in the new one where this is false.
trait Valid: Bpt {
    fn valid(value: &Self::V) -> bool {
        !Self::is_null(value)
    }
}
impl Valid for el::I64 {}
impl Valid for el::OptI64E {}
impl Valid for el::OptBoolE {}
impl Valid for el::StrE {}
impl Valid for el::BinE {}
impl Valid for el::TsE {}
impl Valid for el::OidE {}
impl Valid for el::OptOidE {}
impl Valid for el::UuidE {}
impl Valid for el::OptUuidE {}
// Null is one of the values that are not a number.
impl Valid for el::F32 {
    fn valid(value: &f32) -> bool {
        !value.is_nan()
    }
}
impl Valid for el::F64 {
    fn valid(value: &f64) -> bool {
        !value.is_nan()
    }
}
impl Valid for el::Dec {
    fn valid(value: &Decimal128) -> bool {
        !value.is_nan()
    }
}

/// `void Table::change_nullability_list<F, T>(ColKey, ColKey, bool)`
///
/// This is for sets too. C++ copies those as if they were single values, so that two columns have the
/// same tree and the file is damaged.
///
/// # Safety
/// The columns must be in the table and have lists or sets of these types.
unsafe fn change_nullability_list<From: Valid, To: Bpt>(
    t: &Table,
    key_from: i64,
    key_to: i64,
    throw_on_null: bool,
    convert: fn(From::V) -> To::V,
) {
    let from_nullable = col_attrs(key_from) & ATTR_NULLABLE != 0;
    let is_set = col_attrs(key_from) & ATTR_SET != 0;
    let convert = |value| {
        if !from_nullable || From::valid(&value) {
            return Some(convert(value));
        }
        if throw_on_null {
            throw_has_nulls(t, key_from);
        }
        // A set can have the default value already, so it only loses the null.
        (!is_set).then(|| To::default_value(false))
    };
    // The arrays have the refs of the lists.
    let copy = |cluster: &Cluster, from: &Leaf, to: &Leaf| {
        // SAFETY: same contract.
        unsafe {
            cluster.init_leaf(key_from, from.payload); // Throws
            cluster.init_leaf(key_to, to.payload); // Throws
        }
        for ndx in 0..cluster.len() {
            let list_ref = from.array.get_ref(ndx);
            if list_ref == 0 {
                continue;
            }
            // SAFETY: same contract. A value points into the old list, which does not change.
            unsafe {
                with_tree_at::<From, _>(t, list_ref, |from_list| {
                    with_new_tree::<To, _>(t, |to_list| {
                        for ndx in 0..from_list.len() {
                            if let Some(value) = convert(from_list.get(ndx)) {
                                to_list.push(value); // Throws
                            }
                        }
                        to.array.set(ndx, to_list.node_ref() as i64); // Throws
                    })
                })
            } // Throws
        }
    };
    let refs = LeafClass::Cluster(Kind::Int);
    // SAFETY: the allocator is that of the table.
    t.clusters.update(|cluster| unsafe {
        with_leaf(refs, t.allocator(), |from| with_leaf(refs, t.allocator(), |to| copy(cluster, from, to))) // Throws
    })
}

/// Moves the dictionaries to the new column: their values are `Mixed`, whether they can be null or not.
/// C++ does with these what it does with sets.
fn move_dictionaries(t: &Table, key_from: i64, key_to: i64) {
    let move_refs = |cluster: &Cluster, from: &Leaf, to: &Leaf| {
        // SAFETY: a column of dictionaries has an array of refs, with an element for each object.
        unsafe {
            cluster.init_leaf(key_from, from.payload); // Throws
            cluster.init_leaf(key_to, to.payload); // Throws
        }
        for ndx in 0..cluster.len() {
            let dictionary = from.array.get(ndx);
            if dictionary != 0 {
                from.array.set(ndx, 0); // Throws
                to.array.set(ndx, dictionary); // Throws
            }
        }
    };
    let refs = LeafClass::Cluster(Kind::Int);
    // SAFETY: the allocator is that of the table.
    t.clusters.update(|cluster| unsafe {
        with_leaf(refs, t.allocator(), |from| with_leaf(refs, t.allocator(), |to| move_refs(cluster, from, to))) // Throws
    })
}

fn same<T>(value: T) -> T {
    value
}

// ---------------------------------------------------------------------------
// convert_column, set_nullability
// ---------------------------------------------------------------------------

/// `void Table::convert_column(ColKey, ColKey, bool)`
///
/// # Safety
/// The columns must be in the table. They must have the same type, and `to` be nullable if `from`
/// is not.
pub unsafe fn convert_column(t: &Table, from: i64, to: i64, throw_on_null: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let throw = throw_on_null as u8 != 0;
    let nullable = col_attrs(from) & ATTR_NULLABLE != 0;
    if col_attrs(from) & ATTR_DICTIONARY != 0 {
        return move_dictionaries(t, from, to); // Throws
    }
    if col_attrs(from) & (ATTR_LIST | ATTR_SET) != 0 {
        // SAFETY: same contract. The lists and sets are of the type of the column.
        unsafe {
            match col_type(from) {
                COL_TYPE_INT if nullable => {
                    change_nullability_list::<el::OptI64E, el::I64>(t, from, to, throw, |opt| opt.v)
                }
                COL_TYPE_INT => change_nullability_list::<el::I64, el::OptI64E>(t, from, to, throw, |v| {
                    el::OptI64 { v, engaged: true }
                }),
                COL_TYPE_FLOAT => change_nullability_list::<el::F32, el::F32>(t, from, to, throw, same),
                COL_TYPE_DOUBLE => change_nullability_list::<el::F64, el::F64>(t, from, to, throw, same),
                COL_TYPE_BOOL => change_nullability_list::<el::OptBoolE, el::OptBoolE>(t, from, to, throw, same),
                COL_TYPE_STRING => change_nullability_list::<el::StrE, el::StrE>(t, from, to, throw, same),
                COL_TYPE_BINARY => change_nullability_list::<el::BinE, el::BinE>(t, from, to, throw, same),
                COL_TYPE_TIMESTAMP => change_nullability_list::<el::TsE, el::TsE>(t, from, to, throw, same),
                COL_TYPE_OBJECTID if nullable => {
                    change_nullability_list::<el::OptOidE, el::OidE>(t, from, to, throw, |opt| opt.v)
                }
                COL_TYPE_OBJECTID => change_nullability_list::<el::OidE, el::OptOidE>(t, from, to, throw, |v| {
                    el::OptOid { v, engaged: true }
                }),
                COL_TYPE_DECIMAL => change_nullability_list::<el::Dec, el::Dec>(t, from, to, throw, same),
                COL_TYPE_UUID if nullable => {
                    change_nullability_list::<el::OptUuidE, el::UuidE>(t, from, to, throw, |opt| opt.v)
                }
                COL_TYPE_UUID => change_nullability_list::<el::UuidE, el::OptUuidE>(t, from, to, throw, |v| {
                    el::OptUuid { v, engaged: true }
                }),
                COL_TYPE_LINK | COL_TYPE_TYPEDLINK | COL_TYPE_MIXED => unreachable_code(3133),
                _ => {}
            }
        }
        return; // Throws
    }

    let same = |kind| (LeafClass::Cluster(kind), LeafClass::Cluster(kind));
    // The arrays of a column that is not nullable, and of one that is.
    let (required, optional) = match col_type(from) {
        COL_TYPE_INT => (LeafClass::Cluster(Kind::Int), LeafClass::Cluster(Kind::IntNull)),
        COL_TYPE_FLOAT => same(Kind::Float),
        COL_TYPE_DOUBLE => same(Kind::Double),
        COL_TYPE_BOOL => same(Kind::BoolNull),
        COL_TYPE_STRING => same(Kind::String),
        COL_TYPE_BINARY => same(Kind::Binary),
        COL_TYPE_TIMESTAMP => same(Kind::Timestamp),
        COL_TYPE_OBJECTID => (LeafClass::ObjectId, LeafClass::Cluster(Kind::ObjectIdNull)),
        COL_TYPE_DECIMAL => same(Kind::Decimal),
        COL_TYPE_UUID => (LeafClass::Uuid, LeafClass::Cluster(Kind::UuidNull)),
        COL_TYPE_LINK | COL_TYPE_TYPEDLINK | COL_TYPE_MIXED => unreachable_code(3196),
        _ => return,
    };
    let (from_class, to_class) = if nullable { (optional, required) } else { (required, optional) };
    // SAFETY: same contract.
    unsafe { change_nullability(t, from_class, to_class, from, to, throw) } // Throws
}

/// `ColKey Table::set_nullability(ColKey, bool, bool)`
#[export_name = "_ZN5realm5Table15set_nullabilityENS_6ColKeyEbb"]
pub extern "C-unwind" fn set_nullability(t: &Table, col_key: i64, nullable: u32, throw_on_null: u32) -> i64 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let nullable = nullable as u8 != 0;
    let mut attr = col_attrs(col_key);
    if (attr & ATTR_NULLABLE != 0) == nullable {
        return col_key;
    }
    t.check_column(col_key); // Throws
    let index_type = search_index_type(t, col_key);
    // SAFETY: the spec has the name.
    crate::cxx::with_string(unsafe { t.column_name(col_key).as_bytes().unwrap_or_default() }, |column_name| {
        let column_type = col_type(col_key);
        let is_primary_key = col_key == t.primary_key_col();
        attr ^= ATTR_NULLABLE;
        let new_col = generate_col_key(t, column_type, attr);
        const TEMPORARY: &[u8] = b"__temporary";
        let name = StringData { data: TEMPORARY.as_ptr(), size: TEMPORARY.len() };
        do_insert_root_column(t, new_col, column_type, name, t.dictionary_key_type(col_key)); // Throws

        /// Removes the new column if the conversion throws.
        struct RemoveColumn<'a>(&'a Table, i64);
        impl Drop for RemoveColumn<'_> {
            fn drop(&mut self) {
                remove_column(self.0, self.1);
            }
        }
        let undo = RemoveColumn(t, new_col);
        // SAFETY: the new column is like the old one, except that one of them is nullable.
        unsafe { convert_column(t, col_key, new_col, throw_on_null) }; // Throws
        core::mem::forget(undo);

        if is_primary_key {
            // The values stay the same if the column becomes nullable. If it no longer is, there can be
            // duplicates.
            do_set_primary_key_column(t, if nullable { new_col } else { COLKEY_NULL }); // Throws
        }
        erase_root_column(t, col_key); // Throws
        let spec_ndx = t.colkey2spec_ndx(new_col);
        let column_name = column_name.as_bytes();
        let column_name = StringData { data: column_name.as_ptr(), size: column_name.len() };
        t.with_spec(|spec| spec.rename_column(spec_ndx, column_name)); // Throws
        if index_type != INDEX_NONE {
            do_add_search_index(t, new_col, index_type); // Throws
        }
        new_col
    })
}
