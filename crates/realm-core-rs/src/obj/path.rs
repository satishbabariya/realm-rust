//! The path of an object: where an embedded object is in the object that is not embedded.

use super::*;
use crate::bpt::export;
use crate::collection_parent::elem::MixE;
use crate::collection_parent::ostream_path;
use crate::collection_parent::set_t::Set;
use crate::dictionary::{string_bytes, Dictionary};
use crate::libstdcxx::{LocalVec, StdString};
use crate::link_translator::{translate, LinkVisitor};
use crate::lst::lnk_lst::LnkLst;
use crate::lst::mixed::LstMixed;
use crate::lst::{KeyE, Lst};
use crate::mixed::ostream_mixed;
use crate::path_element::{FullPath, Path};
use crate::set::lnk_set::LnkSet;
use crate::to_json::obj_to_json;
use crate::to_string::ostringstream_str_of;

/// `BacklinkTraverser`: finds the index of the link to `target`, for a collection with an index.
struct BacklinkTraverser<'a> {
    target: &'a Obj,
    index: Mixed,
}

impl LinkVisitor for BacklinkTraverser<'_> {
    fn list_of_links(&mut self, _origin: &Obj, _col: i64, list: &LnkLst) {
        self.index = Mixed::from_int(list.find_first(self.target.key) as i64); // Throws
    }
    fn list_of_mixed(&mut self, _origin: &Obj, _col: i64, _list: &LstMixed) {
        unreachable_code(965)
    }
    fn set_of_links(&mut self, _origin: &Obj, _col: i64, _set: &LnkSet) {
        unreachable_code(969)
    }
    fn set_of_mixed(&mut self, _origin: &Obj, _col: i64, _set: &Set<MixE>) {
        unreachable_code(973)
    }
    fn dictionary(&mut self, _origin: &Obj, _col: i64, dictionary: &Dictionary) {
        let target = self.target.link(); // Throws
        let mut pairs = (0..dictionary.len()).map(|ndx| dictionary.get_pair(ndx)); // Throws
        let is_target = |value: &Mixed| value.is_type(data_type::TYPED_LINK) && value.link() == target;
        if let Some((key, _)) = pairs.find(|(_, value)| is_target(value)) {
            self.index = key;
        }
    }
    fn link_property(&mut self, _origin: &Obj, _col: i64) {}
    fn mixed_property(&mut self, _origin: &Obj, _col: i64) {}
}

/// What [`Obj::traverse`] calls for each object above, with the column and the index of the link.
type Visit<'a> = &'a mut dyn FnMut(&Obj, i64, Mixed);

/// The bytes of a name. A null name is empty.
///
/// # Safety
/// The name must be readable during `'a`.
unsafe fn name_bytes<'a>(name: StringData) -> &'a [u8] {
    // SAFETY: same contract.
    unsafe { name.as_bytes() }.unwrap_or(&[])
}

impl Obj {
    /// The link to an embedded object: the object that has it, and its column there. `None` if there
    /// is no column with exactly one link.
    ///
    /// The keys stay allocated until `f` returns, as in C++.
    fn with_owner_link<R>(&self, f: impl FnOnce(Obj, i64) -> R) -> Option<R> {
        let table = self.table(); // Throws
        for col in table.backlink_columns_by_leaf() {
            let backlinks = self.all_backlinks(col); // Throws
            if let [key] = backlinks[..] {
                let origin = table_get_opposite_table(table, col); // Throws
                // SAFETY: the table is one of the group.
                let owner = unsafe { Table::from_ref(&origin) }.clusters.get(key); // Throws
                return Some(f(owner, table_get_opposite_column(table, col))); // Throws
            }
        }
        None
    }

    /// `traverse_path(visit, set_len, len)`: for an embedded object, `visit` gets each object above
    /// it, from the top object down. Before that, `set_len` gets `len` plus their number.
    fn traverse(&self, visit: Visit<'_>, set_len: &mut dyn FnMut(usize), len: usize) {
        if !self.table().is_embedded() {
            return set_len(len); // Throws
        }
        self.with_owner_link(|owner, col| {
            let mut traverser = BacklinkTraverser { target: self, index: Mixed::NULL };
            translate(&owner, col, &mut traverser); // Throws
            owner.traverse(visit, set_len, len + 1); // Throws
            visit(&owner, col, traverser.index); // Throws
        }); // Throws
    }

    /// `traverse_path(visit, [](auto) {})`: as [`traverse`](Self::traverse), without the length.
    pub(crate) fn traverse_parents(&self, mut visit: impl FnMut(&Obj, i64, Mixed)) {
        self.traverse(&mut visit, &mut |_| {}, 0) // Throws
    }

    /// `get_path()`
    pub(crate) fn path(&self) -> FullPath {
        let table = self.table(); // Throws
        if !table.is_embedded() {
            return FullPath { top_table: table.key(), top_objkey: self.key, path_from_top: Path::EMPTY };
        }
        let path = self.with_owner_link(|owner, col| self.path_in(&owner, col)); // Throws
        path.unwrap_or(FullPath::EMPTY)
    }

    /// The path of this embedded object, which `owner` has in a column.
    fn path_in(&self, owner: &Obj, col: i64) -> FullPath {
        if col_has(col, ATTR_LIST) {
            // Throws
            return Lst::<KeyE>::with_owner(owner, col, |list| {
                // SAFETY: a key has no data to read.
                let ndx = unsafe { list.find_first(self.key) }; // Throws
                let mut path = list.path(); // Throws
                path.path_from_top.push_index(ndx); // Throws
                path
            });
        }
        if col_has(col, ATTR_DICTIONARY) {
            // Throws
            return Dictionary::with_owner(owner, col, |dictionary| {
                // SAFETY: a link has no data to read.
                let ndx = unsafe { dictionary.find_first(Mixed::from_link(self.link())) }; // Throws
                let mut path = dictionary.base().path(); // Throws
                let key = dictionary.get_key(ndx.unwrap_or(usize::MAX)); // Throws
                // SAFETY: the key is a string in the dictionary, which does not change.
                path.path_from_top.push_back_key(unsafe { string_bytes(&key) }); // Throws
                path
            });
        }
        let mut path = owner.path(); // Throws
        if path.path_from_top.as_slice().is_empty() {
            path.path_from_top.push_column(col); // Throws
        } else {
            // SAFETY: the name is in the table, which does not change.
            let name = unsafe { name_bytes(owner.table().column_name(col)) }; // Throws
            path.path_from_top.push_back_key(name); // Throws
        }
        path
    }

    /// `add_index(path, index)`: adds the property that the index is of. The first element is the
    /// column, and the others are names.
    pub(crate) fn add_index(&self, path: &mut Path, index: u64) {
        let table = self.table(); // Throws
        let col = table.leaf_ndx2colkey(si_index(index) as usize);
        if path.as_slice().is_empty() {
            path.push_column(col); // Throws
        } else {
            // SAFETY: the name is in the table, which does not change.
            path.push_key(unsafe { name_bytes(table.column_name(col)) }); // Throws
        }
    }
}

/// `util::FunctionRef<Sig>`: the callable and the function that calls it.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FnRef<F> {
    object: *mut u8,
    call: F,
}
type VisitRef = FnRef<unsafe extern "C-unwind" fn(*mut u8, *const Obj, i64, Mixed)>;
type SetLenRef = FnRef<unsafe extern "C-unwind" fn(*mut u8, usize)>;
const _: () = assert!(size_of::<VisitRef>() == 16 && size_of::<SetLenRef>() == 16);

export!("_ZNK5realm3Obj13traverse_pathENS_4util11FunctionRefIFvRKS0_NS_6ColKeyENS_5MixedEEEENS2_IFvmEEEm",
    fn(this: &Obj, visit: VisitRef, set_len: SetLenRef, len: usize) {
        // SAFETY: C++ passes functions for these arguments.
        let mut visit = |obj: &Obj, col: i64, index: Mixed| unsafe { (visit.call)(visit.object, obj, col, index) };
        // SAFETY: as above.
        let mut set_len = |len: usize| unsafe { (set_len.call)(set_len.object, len) };
        this.traverse(&mut visit, &mut set_len, len) // Throws
    }
);
export!("_ZNK5realm3Obj8get_pathEv", fn(this: &Obj) -> FullPath { this.path() });
export!("_ZNK5realm3Obj14get_short_pathEv", noexcept fn(_this: &Obj) -> Path { Path::EMPTY });
export!("_ZNK5realm3Obj11get_col_keyEv", noexcept fn(_this: &Obj) -> i64 { COL_NULL });
export!("_ZNK5realm3Obj15get_stable_pathEv", noexcept fn(_this: &Obj) -> LocalVec<u64> { LocalVec::new() });
export!("_ZNK5realm3Obj9add_indexERSt6vectorINS_11PathElementESaIS2_EERKNS_11StableIndexE",
    fn(this: &Obj, path: &mut Path, index: &u64) { this.add_index(path, *index) }
);

/// `std::string Obj::get_id() const`: the class and the key of the top object, then the path.
///
/// # Safety
/// The object must be as [`Obj`] says. `ret` must be writable for a string, which stays in place.
#[export_name = "_ZNK5realm3Obj6get_idB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_id(ret: *mut u8, this: *const Obj) -> *mut u8 {
    // SAFETY: same contract. The names are in tables that do not change. The stream is constructed,
    // and a `Path` is a vector.
    unsafe {
        let this = &*this;
        // Throws
        ostringstream_str_of(ret.cast::<StdString>(), |out| {
            let mut path = this.path(); // Throws
            let top_table = this.group_table(path.top_table); // Throws
            let top_table = Table::from_ref(&top_table); // Throws
            out.string_data(table_get_class_name(top_table).as_bytes()).put(b'['); // Throws
            if top_table.primary_key_col() != COL_NULL {
                let primary_key = table_get_primary_key(top_table, path.top_objkey); // Throws
                ostream_mixed(out.as_mut_ptr().cast(), &primary_key); // Throws
            } else {
                out.write(b"ObjKey(").long(path.top_objkey).write(b")"); // Throws
            }
            out.put(b']'); // Throws
            if let Some(first) = path.path_from_top.as_slice().first() {
                let col = first.as_column().expect("a path starts with a column");
                path.path_from_top.set_first_key(name_bytes(top_table.column_name(col))); // Throws
                ostream_path(out.as_mut_ptr().cast(), core::ptr::from_ref(&path.path_from_top).cast()); // Throws
            }
            path
        });
    }
    ret
}

/// `std::string Obj::to_string() const`: the object as JSON.
///
/// # Safety
/// As for [`get_id`].
#[export_name = "_ZNK5realm3Obj9to_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn to_string(ret: *mut u8, this: *const Obj) -> *mut u8 {
    // SAFETY: same contract. The stream is constructed.
    unsafe {
        ostringstream_str_of(ret.cast::<StdString>(), |out| obj_to_json(this.cast(), out.as_mut_ptr(), 0)); // Throws
    }
    ret
}
