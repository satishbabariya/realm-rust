//! `Dictionary::to_json`. Nested collections are printed through a local `DummyParent` that hands out the ref.

use core::ptr::null_mut;

use super::Dictionary;
use crate::abi::layout as L;
use crate::collection::base::{CollectionParent, CollectionType, UpdateStatus};
use crate::libstdcxx::LocalVec;
use crate::lst::mixed::LstMixed;
use crate::obj::{ctor_c1 as obj_c1, Obj};
use crate::path_element::{FullPath, Path};
use crate::to_json::mixed_to_json;
use crate::printable::Print;
use crate::to_string::OStream;
use crate::transact_log::StableIndex;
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

/// Writes a link. It gets the stream from the caller, which is writing to it too.
pub(crate) type LinkPrinter<'a> = &'a dyn Fn(&mut OStream, &Mixed);

/// Writes the collection in `value`, which is a dictionary or a list. `index` is its stable
/// index in its parent.
///
/// # Safety
/// The ref in `value` must be that of a collection of `table`.
pub(crate) unsafe fn nested_to_json(
    table: TableRef,
    index: u64,
    value: &Mixed,
    out: &mut OStream,
    mode: i32,
    print_link: LinkPrinter<'_>,
) {
    // SAFETY: same contract.
    unsafe {
        let parent = DummyParent::new(table, value.payload()[0] as usize); // Throws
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
    print_link: LinkPrinter<'_>,
) {
    // SAFETY: same contract.
    unsafe {
        match value.data_type() {
            data_type::TYPED_LINK => print_link(out, value), // Throws
            data_type::DICTIONARY | data_type::LIST => {
                nested_to_json(table, index, value, out, mode, print_link); // Throws
            }
            _ => mixed_to_json(value, out, mode),
        }
    }
}

impl Dictionary {
    /// `to_json(out, mode, fn)`. `print_link` writes the links.
    pub(crate) fn to_json(&self, out: &mut OStream, mode: i32, print_link: LinkPrinter<'_>) {
        if mode == L::JSONOutputMode_xjson_plus {
            out.write(b"{ \"$dictionary\": "); // Throws
        }
        out.write(b"{"); // Throws
        for ndx in 0..self.len() {
            if ndx > 0 {
                out.write(b","); // Throws
            }
            let key = self.key(ndx); // Throws
            key.print(out); // Throws
            out.write(b":"); // Throws
            let value = self.value(ndx); // Throws
            // SAFETY: the value is from the dictionary, and the table is that of the owner.
            unsafe { element_to_json(self.base().obj_table(), 0, &value, out, mode, print_link) }; // Throws
        }
        out.write(b"}"); // Throws
        if mode == L::JSONOutputMode_xjson_plus {
            out.write(b"}"); // Throws
        }
    }
}
