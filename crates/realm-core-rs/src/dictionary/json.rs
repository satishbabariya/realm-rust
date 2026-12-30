//! `Dictionary::to_json`. Nested collections are printed through a local `DummyParent` that hands out the ref.

use core::mem::transmute;
use core::ptr::null_mut;

use super::nested::print_mixed;
use super::Dictionary;
use crate::abi::layout as L;
use crate::collection::base::{CollectionParent, CollectionType, UpdateStatus};
use crate::libstdcxx::LocalVec;
use crate::lst::mixed::LstMixed;
use crate::obj::{ctor_c1 as obj_c1, Obj};
use crate::path_element::{FullPath, Path};
use crate::to_json::mixed_to_json;
use crate::to_string::OStream;
use crate::transact_log::StableIndex;
pub use crate::types::FunctionRef;
use crate::types::{data_type, Mixed, TableRef};

/// `DummyParent`: an object without a key, for its table, as the parent of one collection.
pub(crate) struct DummyParent {
    obj: Obj,
    r#ref: usize,
}

impl DummyParent {
    /// `DummyParent(table, ref)`
    ///
    /// # Safety
    /// `table` must be null or have an accessor, which may be detached.
    pub(crate) unsafe fn new(table: TableRef, r#ref: usize) -> Self {
        let mut obj = Obj::null();
        // SAFETY: same contract.
        unsafe { obj_c1(&mut obj, table.table, table.version, null_mut(), 0, -1, 0) }; // Throws
        DummyParent { obj, r#ref }
    }
}

impl CollectionParent for DummyParent {
    fn path(&self) -> FullPath {
        FullPath::EMPTY
    }
    fn short_path(&self) -> Path {
        Path::EMPTY
    }
    fn stable_path(&self) -> LocalVec<StableIndex> {
        LocalVec::new()
    }
    fn add_index(&self, _path: &mut Path, _index: u64) {}
    fn col_key(&self) -> i64 {
        L::ColKey_null_value
    }
    fn table(&self) -> TableRef {
        self.obj.table_ref()
    }
    fn object(&self) -> &Obj {
        &self.obj
    }
    fn update_if_needed(&self) -> UpdateStatus {
        UpdateStatus::Updated
    }
    fn parent_version(&self) -> u32 {
        0
    }
    fn update_content_version(&self) {}
    fn collection_ref(&self, _index: u64, _collection_type: CollectionType) -> usize {
        self.r#ref
    }
    fn has_collection(&self, _index: u64, _collection_type: CollectionType) -> bool {
        true
    }
    fn set_collection_ref(&self, _index: u64, _ref: usize, _collection_type: CollectionType) {}
}

/// Calls a function that takes a `const Mixed&`.
///
/// # Safety
/// `f` must be such a function, and `value` what it needs.
pub(crate) unsafe fn call_with_mixed(f: FunctionRef, value: &Mixed) {
    type Call = unsafe extern "C-unwind" fn(*mut u8, *const Mixed);
    // SAFETY: same contract.
    unsafe { transmute::<*const u8, Call>(f.call)(f.obj, value) } // Throws
}

/// Writes the collection in `value`, which is a dictionary or a list. `index` is its stable
/// index in its parent.
///
/// # Safety
/// The ref in `value` must be that of a collection of `table`, and `print_link` a function as
/// for [`call_with_mixed`].
pub(crate) unsafe fn nested_to_json(
    table: TableRef,
    index: u64,
    value: &Mixed,
    out: &mut OStream,
    mode: i32,
    print_link: FunctionRef,
) {
    // SAFETY: same contract.
    unsafe {
        let parent = DummyParent::new(table, value.w[0] as usize); // Throws
        if value.is_type(data_type::DICTIONARY) {
            Dictionary::with_parent(&parent, index, |dict| dict.to_json(out, mode, print_link)); // Throws
        } else {
            LstMixed::with_parent(&parent, index, |list| list.to_json(out, mode, print_link)); // Throws
        }
    }
}

/// An element of a dictionary or a list.
///
/// # Safety
/// As for [`nested_to_json`].
pub(crate) unsafe fn element_to_json(
    table: TableRef,
    index: u64,
    value: &Mixed,
    out: &mut OStream,
    mode: i32,
    print_link: FunctionRef,
) {
    // SAFETY: same contract.
    unsafe {
        match value.data_type() {
            data_type::TYPED_LINK => call_with_mixed(print_link, value), // Throws
            data_type::DICTIONARY | data_type::LIST => {
                nested_to_json(table, index, value, out, mode, print_link); // Throws
            }
            _ => mixed_to_json(value, out.as_mut_ptr(), mode),
        }
    }
}

impl Dictionary {
    /// `to_json(out, mode, fn)`. `print_link` writes the links.
    ///
    /// # Safety
    /// `print_link` must be a function that takes a `const Mixed&`.
    pub(crate) unsafe fn to_json(&self, out: &mut OStream, mode: i32, print_link: FunctionRef) {
        if mode == L::JSONOutputMode_xjson_plus {
            out.write(b"{ \"$dictionary\": "); // Throws
        }
        out.write(b"{"); // Throws
        for ndx in 0..self.len() {
            if ndx > 0 {
                out.write(b","); // Throws
            }
            let key = self.key(ndx); // Throws
            // SAFETY: the key is in the dictionary.
            unsafe { print_mixed(out.as_mut_ptr(), (&raw const key).cast()) }; // Throws
            out.write(b":"); // Throws
            let value = self.value(ndx); // Throws
            // SAFETY: same contract. The value is from the dictionary, and the table is that of the
            // owner.
            unsafe { element_to_json(self.base().obj_table(), 0, &value, out, mode, print_link) }; // Throws
        }
        out.write(b"}"); // Throws
        if mode == L::JSONOutputMode_xjson_plus {
            out.write(b"}"); // Throws
        }
    }
}
