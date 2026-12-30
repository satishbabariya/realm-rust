//! What a collection has in common with its parent: the functions that make a collection for a
//! column, those that check the type of a column, and the keys of nested collections.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod elem;
mod key_generator;
pub(crate) mod set_t;

use std::sync::Arc;

pub(crate) use key_generator::generate_key;

use crate::abi::layout as L;
use crate::bplustree::{NodeFn, TreeRef};
use crate::collection::base::{CollectionPtr, ListBase, SetBase};
use crate::dictionary::Dictionary;
use crate::error_codes::code;
use crate::lst::lnk_lst::LnkLst;
use crate::lst::mixed::LstMixed;
use crate::lst::{Lst, LstE};
use crate::obj::Obj;
use crate::path_element::{Path, PathElement};
use crate::set::lnk_set::LnkSet;
use crate::throw::{throw, Class};
use crate::to_string::OStream;
use set_t::{Set, SetElem};
pub(crate) use crate::types::Mixed as M;

// ---------------------------------------------------------------------------
// ColKey

const COL_ATTR_LIST: i64 = 1 << 27;
const COL_ATTR_DICTIONARY: i64 = 1 << 28;
const COL_ATTR_SET: i64 = 1 << 29;
const COL_NULLABLE: i64 = 1 << 26;
const COL_NULL: i64 = L::ColKey_null_value;

const CT_INT: i64 = 0;
const CT_BOOL: i64 = 1;
const CT_STRING: i64 = 2;
const CT_BINARY: i64 = 4;
const CT_MIXED: i64 = 6;
const CT_TIMESTAMP: i64 = 8;
const CT_FLOAT: i64 = 9;
const CT_DOUBLE: i64 = 10;
const CT_DECIMAL: i64 = 11;
const CT_LINK: i64 = 12;
const CT_OBJECTID: i64 = 15;
const CT_TYPEDLINK: i64 = 16;
const CT_UUID: i64 = 17;

fn col_type(col: i64) -> i64 {
    (col >> 16) & 0x3f
}

/// `throw InvalidColumnKey()`
#[cold]
pub(crate) fn throw_invalid_column_key() -> ! {
    throw(Class::InvalidColumnKey, code::InvalidProperty, b"Invalid column key")
}

/// Throws if the column is not of this type. The null key is allowed.
fn check_column_type(col: i64, column_type: i64) {
    if col != COL_NULL && col_type(col) != column_type {
        throw_invalid_column_key();
    }
}

/// `check_column_type<Mixed>(ColKey)`
pub fn check_column_type_mixed(col: i64) {
    check_column_type(col, CT_MIXED);
}

/// `check_column_type<ObjKey>(ColKey)`
pub fn check_column_type_objkey(col: i64) {
    let is_list_or_set = col & (COL_ATTR_LIST | COL_ATTR_SET) != 0;
    if col != COL_NULL && !(is_list_or_set && col_type(col) == CT_LINK) {
        throw(Class::InvalidArgument, code::TypeMismatch, b"Property not a list or set");
    }
}

// ---------------------------------------------------------------------------
// Path and StablePath

/// `std::ostream& operator<<(std::ostream&, const PathElement&)`
///
/// # Safety
/// `os` must be a `std::ostream` that nothing else uses, and `e` a `PathElement`.
pub unsafe fn ostream_path_element(os: *mut u8, e: *const u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { (*e.cast::<PathElement>()).write_to(OStream::from_raw(os.cast())) } // Throws
    os
}

/// `std::ostream& operator<<(std::ostream&, const Path&)`
///
/// # Safety
/// `os` must be a `std::ostream` that nothing else uses, and `path` a `std::vector<PathElement>`.
pub unsafe fn ostream_path(os: *mut u8, path: *const u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { (*path.cast::<Path>()).write_to(OStream::from_raw(os.cast())) } // Throws
    os
}

// ---------------------------------------------------------------------------
// Keys of nested collections

/// The `FunctionRef` trampoline of the lambda in `BPlusTreeMixed::set_key`, which captures the key.
///
/// # Safety
/// `node` must be a leaf of a tree of `Mixed` that has this element.
pub unsafe extern "C-unwind" fn set_key_fun(key: &i64, node: *mut u8, ndx: usize) {
    // SAFETY: same contract. The array comes after the node.
    unsafe { crate::array_mixed::set_key(node.add(0x10), ndx, *key) } // Throws
}

/// `void CollectionParent::set_key(BPlusTreeMixed& tree, size_t index)`: gives the element a key
/// that no other element has.
///
/// # Safety
/// `tree` must be an attached tree of `Mixed` that has this element.
pub unsafe extern "C-unwind" fn set_key(tree: *mut u8, index: usize) {
    // SAFETY: same contract. The function gets a leaf of this tree.
    unsafe {
        let tree = TreeRef::from_ptr(tree);
        let mut key = generate_key(tree.len());
        while crate::bpt::Tree::<elem::MixE>::from_ptr(tree.as_ptr()).find_key(key).is_some() {
            key += 1;
        }
        tree.access(index, NodeFn::from_raw((&raw mut key).cast(), set_key_fun as *const u8)); // Throws
    }
}

// ---------------------------------------------------------------------------
// The collection factories

/// Which collection of the class for a column to make.
enum Make<'a> {
    /// A detached one. A list or set of links has the keys as numbers.
    Empty,
    /// That of an object.
    Of(&'a Obj, i64),
}

impl Make<'_> {
    fn list<E: LstE>(&self) -> Lst<E> {
        match self {
            Make::Empty => Lst::empty(),
            Make::Of(owner, col) => Lst::of(owner, *col), // Throws
        }
    }

    fn set<E: SetElem>(&self) -> Set<E> {
        match self {
            Make::Empty => Set::empty(),
            Make::Of(owner, col) => Set::of(owner, *col), // Throws
        }
    }
}

fn unsupported_column_type() -> ! {
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/collection_parent.cpp\0");
    let mut empty = [0usize; 2];
    // SAFETY: both are C strings, and there are no values to print.
    unsafe { crate::terminate::terminate(c"Unsupported column type.".as_ptr().cast(), FILE.as_ptr(), 127, &mut empty) }
}

/// The class of collection for the type of a column. `$make` is a [`Make`], and `$new` puts the
/// collection in its pointer.
macro_rules! for_column {
    ($col:expr, $make:expr, $kind:ident, $new:expr, $mixed:expr, $link:expr) => {{
        use elem::*;
        // Throws
        match (col_type($col), $col & COL_NULLABLE != 0) {
            (CT_INT, false) => $new($make.$kind::<I64>()),
            (CT_INT, true) => $new($make.$kind::<OptI64E>()),
            (CT_BOOL, false) => $new($make.$kind::<Bool>()),
            (CT_BOOL, true) => $new($make.$kind::<OptBoolE>()),
            (CT_FLOAT, false) => $new($make.$kind::<F32>()),
            (CT_FLOAT, true) => $new($make.$kind::<OptF32E>()),
            (CT_DOUBLE, false) => $new($make.$kind::<F64>()),
            (CT_DOUBLE, true) => $new($make.$kind::<OptF64E>()),
            (CT_STRING, _) => $new($make.$kind::<StrE>()),
            (CT_BINARY, _) => $new($make.$kind::<BinE>()),
            (CT_TIMESTAMP, _) => $new($make.$kind::<TsE>()),
            (CT_DECIMAL, _) => $new($make.$kind::<Dec>()),
            (CT_OBJECTID, false) => $new($make.$kind::<OidE>()),
            (CT_OBJECTID, true) => $new($make.$kind::<OptOidE>()),
            (CT_UUID, false) => $new($make.$kind::<UuidE>()),
            (CT_UUID, true) => $new($make.$kind::<OptUuidE>()),
            (CT_TYPEDLINK, _) if matches!($make, Make::Empty) => $new($make.$kind::<I64>()),
            (CT_TYPEDLINK, _) => $new($make.$kind::<LinkE>()),
            (CT_MIXED, _) => $mixed,
            (CT_LINK, _) => $link,
            _ => unsupported_column_type(),
        }
    }};
}

/// `get_collection_ptr(col_key)` of `owner`, for a column with collections.
#[allow(clippy::arc_with_non_send_sync)] // As in C++, one thread at a time uses a collection.
pub(crate) fn new_collection(owner: &Obj, col: i64) -> CollectionPtr {
    let make = Make::Of(owner, col);
    // Throws
    if col & COL_ATTR_LIST != 0 {
        for_column!(
            col,
            make,
            list,
            |list| -> CollectionPtr { Arc::new(list) },
            // Not `into_shared`: in C++ this list does not know its `shared_ptr`, because that was made from a pointer to
            // the base. So a collection in it gets a copy of this list as its parent, and this one can be out of date.
            Arc::new(LstMixed::of(owner, col)),
            Arc::new(LnkLst::of(owner, col))
        )
    } else if col & COL_ATTR_SET != 0 {
        for_column!(
            col,
            make,
            set,
            |set| -> CollectionPtr { Arc::new(set) },
            Arc::new(make.set::<elem::MixE>()),
            Arc::new(LnkSet::of(owner, col))
        )
    } else {
        Dictionary::of(owner, col).into_shared()
    }
}

/// The detached collection that a thread-safe reference resolves `Results` to when the object of
/// the collection was deleted, for the type of the column. `None` if the column has no collections.
#[allow(clippy::arc_with_non_send_sync)] // As in `new_collection`.
pub(crate) fn new_empty_collection(col: i64) -> Option<CollectionPtr> {
    let make = Make::Empty;
    if col & COL_ATTR_DICTIONARY != 0 {
        Some(Dictionary::empty().into_shared())
    } else if col & COL_ATTR_LIST != 0 {
        Some(for_column!(
            col,
            make,
            list,
            |list| -> CollectionPtr { Arc::new(list) },
            LstMixed::empty().into_shared(),
            Arc::new(make.list::<elem::I64>())
        ))
    } else if col & COL_ATTR_SET != 0 {
        Some(for_column!(
            col,
            make,
            set,
            |set| -> CollectionPtr { Arc::new(set) },
            Arc::new(make.set::<elem::MixE>()),
            Arc::new(make.set::<elem::I64>())
        ))
    } else {
        None
    }
}

/// `get_listbase_ptr(col_key)` of `owner`
pub(crate) fn new_list(owner: &Obj, col: i64) -> Box<dyn ListBase> {
    let make = Make::Of(owner, col);
    for_column!(
        col,
        make,
        list,
        |list| -> Box<dyn ListBase> { Box::new(list) },
        Box::new(LstMixed::of(owner, col)),
        Box::new(LnkLst::of(owner, col))
    )
}

/// `get_setbase_ptr(col_key)` of `owner`
pub(crate) fn new_set_base(owner: &Obj, col: i64) -> Box<dyn SetBase> {
    let make = Make::Of(owner, col);
    for_column!(
        col,
        make,
        set,
        |set| -> Box<dyn SetBase> { Box::new(set) },
        Box::new(make.set::<elem::MixE>()),
        Box::new(LnkSet::of(owner, col))
    )
}
