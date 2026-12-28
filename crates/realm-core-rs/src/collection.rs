//! Port of `realm/collection.cpp`: the `_impl` unresolved-link index helpers,
//! `get_collection_size_from_ref`, `Collection::get_any` (path queries into
//! nested Mixed collections), `CollectionBase::do_init_from_parent`,
//! `CollectionBase::out_of_bounds`, and `Collection`'s destructor, vtable and
//! RTTI.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod base;
pub(crate) mod unresolved;

use core::ffi::{c_char, CStr};
use core::mem::offset_of;

use crate::abi::array::LocalArray;
use crate::abi::layout as L;
use crate::abi::vtable::{class_type_info, Slot};
use crate::bplustree::{base_create, base_init_from_ref, TreeRef};
use crate::bpt::{with_tree, Tree};
use crate::collection_parent::elem::{MixE, StrE};
use crate::collection_parent::ostream_path;
use crate::cxx::{operator_delete, PendingException};
use crate::exceptions::{out_of_bounds_c1, OutOfBounds};
use crate::group::handle::Group;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::key::KeyE;
use crate::obj::mixed_string;
use crate::path_element::{Path, PathElement};
use crate::table::objects::get_class_name;
use crate::table::Table;
use crate::terminate::terminate;
use crate::to_string::{string_printable, with_format};
pub use crate::types::{Mixed, TableRef};
use crate::types::{ObjLink, Printable, StringData};
use base::{CollectionBase, UpdateStatus};
use unresolved::{is_unresolved, Unresolved};

const COLLECTION_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/collection.cpp\0");

// ---------------------------------------------------------------------------
// _impl helpers
// ---------------------------------------------------------------------------

/// `size_t _impl::virtual2real(const std::vector<size_t>&, size_t) noexcept`
#[export_name = "_ZN5realm5_impl12virtual2realERKSt6vectorImSaImEEm"]
pub extern "C" fn virtual2real_vec(unresolved: &Unresolved, ndx: usize) -> usize {
    unresolved.to_real(ndx)
}

/// `size_t _impl::virtual2real(const BPlusTree<ObjKey>*, size_t) noexcept`
///
/// # Safety
/// `tree` must be an attached `BPlusTree<ObjKey>`.
#[export_name = "_ZN5realm5_impl12virtual2realEPKNS_9BPlusTreeINS_6ObjKeyEEEm"]
pub unsafe extern "C-unwind" fn virtual2real_tree(tree: *const u8, ndx: usize) -> usize {
    // SAFETY: same contract. The function only uses its argument.
    unsafe {
        if !TreeRef::from_ptr(tree.cast_mut()).context_flag() {
            return ndx;
        }
        let (mut visited, mut unresolved) = (0, 0);
        Tree::<KeyE>::from_ptr(tree).for_all(|key| {
            if visited == ndx {
                return false;
            }
            visited += 1;
            unresolved += usize::from(is_unresolved(key));
            true
        });
        ndx.wrapping_sub(unresolved)
    }
}

/// `size_t _impl::real2virtual(const std::vector<size_t>&, size_t) noexcept`
#[export_name = "_ZN5realm5_impl12real2virtualERKSt6vectorImSaImEEm"]
pub extern "C" fn real2virtual(unresolved: &Unresolved, ndx: usize) -> usize {
    unresolved.to_virtual(ndx)
}

/// `void _impl::update_unresolved(std::vector<size_t>&, const BPlusTree<ObjKey>*)`
///
/// # Safety
/// `tree` must be null or a `BPlusTree<ObjKey>`.
#[export_name = "_ZN5realm5_impl17update_unresolvedERSt6vectorImSaImEEPKNS_9BPlusTreeINS_6ObjKeyEEE"]
pub unsafe extern "C-unwind" fn update_unresolved(unresolved: &Unresolved, tree: *const u8) {
    // SAFETY: same contract.
    unsafe { unresolved.update(tree) } // Throws
}

/// `void _impl::check_for_last_unresolved(BPlusTree<ObjKey>*)`
///
/// # Safety
/// `tree` must be null or an attached `BPlusTree<ObjKey>`.
#[export_name = "_ZN5realm5_impl25check_for_last_unresolvedEPNS_9BPlusTreeINS_6ObjKeyEEE"]
pub unsafe extern "C-unwind" fn check_for_last_unresolved(tree: *mut u8) {
    if tree.is_null() {
        return;
    }
    // SAFETY: same contract.
    let (keys, tree) = unsafe { (Tree::<KeyE>::from_ptr(tree), TreeRef::from_ptr(tree)) };
    // Throws
    if !(0..keys.len()).any(|ndx| is_unresolved(keys.get(ndx))) {
        tree.set_context_flag(false);
    }
}

/// `size_t _impl::get_collection_size_from_ref(ref_type, Allocator&)`
///
/// # Safety
/// `alloc` must be a valid allocator, and the ref 0 or that of a collection in it.
#[export_name = "_ZN5realm5_impl28get_collection_size_from_refEmRNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn get_collection_size_from_ref(r#ref: usize, alloc: *const u8) -> usize {
    if r#ref == 0 {
        return 0;
    }
    // SAFETY: same contract. The first ref of a dictionary is that of the tree with the keys.
    unsafe {
        let array = LocalArray::new(alloc);
        let node = array.as_ptr();
        node.init_from_ref(r#ref);
        if node.is_inner_bptree_node() {
            // The last element of an inner node is the size of the tree, with a tag.
            array.get(array.len() - 1) as usize >> 1
        } else if node.has_refs() {
            get_collection_size_from_ref(array.get_ref(0), alloc)
        } else {
            array.len()
        }
    }
}

// ---------------------------------------------------------------------------
// Collection
// ---------------------------------------------------------------------------

/// `Collection::~Collection()`, which does nothing.
#[export_name = "_ZN5realm10CollectionD2Ev"]
pub extern "C" fn collection_d2(_this: *mut u8) {}
/// As [`collection_d2`].
#[export_name = "_ZN5realm10CollectionD1Ev"]
pub extern "C" fn collection_d1(_this: *mut u8) {}
/// `delete this`
///
/// # Safety
/// `this` must be from `new`, and is not used again.
#[export_name = "_ZN5realm10CollectionD0Ev"]
pub unsafe extern "C" fn collection_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, L::Collection_SIZE) }
}

/// `Collection::QueryCtrlBlock`: a path into nested collections, and what is found for it.
#[repr(C)]
pub struct QueryCtrlBlock {
    path: Path,
    /// The values for each time that the end of the path is reached.
    matches: StdVec<LocalVec<Mixed>>,
    path_only_unary_keys: bool,
    alloc: *const u8,
    group: *const Group,
}
const _: () = {
    assert!(size_of::<QueryCtrlBlock>() == L::QueryCtrlBlock_SIZE);
    assert!(offset_of!(QueryCtrlBlock, path) == L::QueryCtrlBlock_path);
    assert!(offset_of!(QueryCtrlBlock, matches) == L::QueryCtrlBlock_matches);
    assert!(offset_of!(QueryCtrlBlock, path_only_unary_keys) == L::QueryCtrlBlock_path_only_unary_keys);
    assert!(offset_of!(QueryCtrlBlock, alloc) == L::QueryCtrlBlock_alloc);
    assert!(offset_of!(QueryCtrlBlock, group) == L::QueryCtrlBlock_group);
};

/// The parts of a [`QueryCtrlBlock`] that a search uses.
struct Search<'a> {
    path: &'a [PathElement],
    matches: &'a mut StdVec<LocalVec<Mixed>>,
    path_only_unary_keys: &'a mut bool,
    alloc: *const u8,
    group: *const Group,
}

impl Search<'_> {
    /// Adds a value for the end of the path.
    fn push(&mut self, value: Mixed) {
        let matches = self.matches.as_mut_slice().last_mut().expect("the end of the path adds a vector");
        matches.push(value); // Throws
    }

    /// Goes on with `value` for the path after `index`.
    ///
    /// # Safety
    /// As for [`visit`](Self::visit).
    unsafe fn found(&mut self, value: Mixed, index: usize) {
        if index + 1 == self.path.len() {
            self.push(value); // Throws
        } else {
            // SAFETY: same contract.
            unsafe { self.visit(value, index + 1) } // Throws
        }
    }

    /// Adds the values in `value` for the path from `index`.
    ///
    /// # Safety
    /// The allocator and the group must be valid, and `value` must be from the group.
    unsafe fn visit(&mut self, value: Mixed, index: usize) {
        let end_of_path = index + 1 == self.path.len();
        if end_of_path {
            self.matches.push(LocalVec::new()); // Throws
        }
        let path = self.path;
        let element = &path[index];
        // SAFETY: same contract. The type says what the value has.
        unsafe {
            match (value.data_type(), element.as_key()) {
                (L::DataType_Dictionary, Some(_)) => self.visit_dictionary(value.int_val() as usize, index),
                (L::DataType_Dictionary, None) if element.is_all() => {
                    self.visit_dictionary(value.int_val() as usize, index)
                }
                (L::DataType_List, None) if element.is_all() || element.as_index().is_some() => {
                    self.visit_list(value.int_val() as usize, index)
                }
                (L::DataType_TypedLink, Some(name)) => self.visit_object(value.link(), name, index),
                _ => {}
            }
        } // Throws
    }

    /// # Safety
    /// As for [`visit`](Self::visit), and the ref must be 0 or that of a dictionary.
    unsafe fn visit_dictionary(&mut self, r#ref: usize, index: usize) {
        if r#ref == 0 {
            return;
        }
        let (alloc, path) = (self.alloc, self.path);
        // SAFETY: same contract. The dictionary has a tree with the keys and one with the values. The
        // functions for the keys use only their arguments.
        unsafe {
            let top = LocalArray::new(alloc);
            top.as_ptr().init_from_ref(r#ref);
            let attach = |tree: TreeRef<'_>, ndx| {
                tree.set_parent(top.as_array_parent(), ndx);
                tree.init_from_parent(); // Throws
            };
            let search = |keys: Tree<'_, StrE>| {
                if keys.len() == 0 {
                    return;
                }
                let range = match path[index].as_key() {
                    None => 0..keys.len(),
                    Some(key) => {
                        let found = keys.find_first(StringData { data: key.as_ptr(), size: key.len() }); // Throws
                        let Some(ndx) = found else {
                            return self.key_not_found(key, keys, index); // Throws
                        };
                        ndx..ndx + 1
                    }
                };
                let visit = |values: Tree<'_, MixE>| {
                    for ndx in range {
                        self.found(values.get(ndx), index); // Throws
                    }
                };
                with_tree(alloc, |tree| attach(tree, 1), visit) // Throws
            };
            with_tree(alloc, |tree| attach(tree, 0), search) // Throws
        }
    }

    /// The dictionary does not have `key`, which can also ask for all of its keys.
    fn key_not_found(&mut self, key: &[u8], keys: Tree<'_, StrE>, index: usize) {
        let end_of_path = index + 1 == self.path.len();
        if key == b"@keys" {
            *self.path_only_unary_keys = false;
            if !end_of_path {
                let message = c"Assertion failed: end_of_path".as_ptr().cast();
                // SAFETY: both are C strings.
                unsafe { terminate(message, COLLECTION_CPP.as_ptr(), 166, &mut [0; 2]) }
            }
            // SAFETY: the function uses only its argument.
            unsafe {
                keys.for_all(|key| {
                    self.push(mixed_string(key)); // Throws
                    true
                })
            }
        } else if end_of_path {
            self.push(Mixed::NULL); // Throws
        }
    }

    /// # Safety
    /// As for [`visit`](Self::visit), and the ref must be 0 or that of a list.
    unsafe fn visit_list(&mut self, r#ref: usize, index: usize) {
        if r#ref == 0 {
            return;
        }
        let (alloc, path) = (self.alloc, self.path);
        let visit = |list: Tree<'_, MixE>| {
            let len = list.len();
            let range = match path[index].as_index() {
                None => 0..len,
                Some(usize::MAX) => len.saturating_sub(1)..len,
                Some(ndx) if ndx < len => ndx..ndx + 1,
                Some(_) => 0..0,
            };
            for ndx in range {
                // SAFETY: same contract. The value is from the group.
                unsafe { self.found(list.get(ndx), index) } // Throws
            }
        };
        // SAFETY: same contract.
        unsafe { with_tree(alloc, |tree| base_init_from_ref(tree, r#ref), visit) } // Throws
    }

    /// # Safety
    /// As for [`visit`](Self::visit).
    unsafe fn visit_object(&mut self, link: ObjLink, name: &[u8], index: usize) {
        // SAFETY: same contract.
        let obj = unsafe { (*self.group).object(link) }; // Throws
        let table_ref = obj.table_ref();
        // SAFETY: the table lives as long as the group.
        let table = unsafe { Table::from_ref(&table_ref) }; // Throws
        let col = table.column_key(StringData { data: name.as_ptr(), size: name.len() });
        if col == L::ColKey_null_value {
            return;
        }
        let mut value = obj.value(col); // Throws
        if value.is_type(L::DataType_Link) && index + 1 != self.path.len() {
            let target = obj.target_table(col); // Throws
            // SAFETY: as above.
            let table = unsafe { Table::from_ref(&target) }.key(); // Throws
            value = Mixed::from_link(ObjLink { table, key: value.int_val(), _pad: 0 });
        }
        // SAFETY: same contract. The value is from the group.
        unsafe { self.found(value, index) } // Throws
    }
}

/// `static void Collection::get_any(QueryCtrlBlock&, Mixed, size_t)`: adds the values in `value` for
/// the path from `index`, which it must have.
///
/// # Safety
/// The allocator and the group in the block must be valid, and `value` must be from the group.
#[export_name = "_ZN5realm10Collection7get_anyERNS0_14QueryCtrlBlockENS_5MixedEm"]
pub unsafe extern "C-unwind" fn get_any(ctrl: &mut QueryCtrlBlock, value: Mixed, index: usize) {
    let mut search = Search {
        path: ctrl.path.as_slice(),
        matches: &mut ctrl.matches,
        path_only_unary_keys: &mut ctrl.path_only_unary_keys,
        alloc: ctrl.alloc,
        group: ctrl.group,
    };
    // SAFETY: same contract.
    unsafe { search.visit(value, index) } // Throws
}

// ---------------------------------------------------------------------------
// CollectionBase
// ---------------------------------------------------------------------------

/// `UpdateStatus CollectionBase::do_init_from_parent(BPlusTreeBase*, ref_type, bool)`: attaches
/// the tree to a ref, or creates it if there is none and that is allowed.
///
/// # Safety
/// `tree` must be a tree whose parent, if any, is alive. The ref must be 0 or that of a tree of
/// this class.
#[export_name = "_ZN5realm14CollectionBase19do_init_from_parentEPNS_13BPlusTreeBaseEmb"]
pub unsafe extern "C-unwind" fn do_init_from_parent(tree: TreeRef<'_>, r: usize, allow_create: u32) -> UpdateStatus {
    if r != 0 {
        // SAFETY: same contract.
        unsafe { base_init_from_ref(tree, r) }; // Throws
    } else if allow_create as u8 != 0 {
        // GCC leaves the upper bits of narrow argument registers undefined.
        base_create(tree); // Throws
    } else {
        tree.detach();
        return UpdateStatus::Detached;
    }
    UpdateStatus::Updated
}

/// `void CollectionBase::out_of_bounds(const char*, size_t, size_t) const`: throws `OutOfBounds` with
/// the place of the collection.
///
/// # Safety
/// `msg` must be a C string.
#[export_name = "_ZNK5realm14CollectionBase13out_of_boundsEPKcmm"]
pub unsafe extern "C-unwind" fn out_of_bounds(
    this: &CollectionBase,
    msg: *const c_char,
    index: usize,
    size: usize,
) -> ! {
    /// Prints the `Path` at `path`.
    ///
    /// # Safety
    /// As for [`ostream_path`].
    unsafe extern "C-unwind" fn print_path(out: *mut u8, path: *const u8) {
        // SAFETY: same contract.
        unsafe { ostream_path(out, path) }; // Throws
    }
    let mut path = this.short_path(); // Throws
    path.erase_first(); // Throws
    let pending = PendingException::new(L::OutOfBounds_SIZE); // Throws

    // C++ evaluates the arguments from right to left.
    let property = this.property_name(); // Throws
    let obj = this.obj();
    // SAFETY: the table of the object is alive.
    let class_name = get_class_name(unsafe { Table::from_ref(&obj.table_ref()) }); // Throws
    let type_name = this.collection_type().name();
    // SAFETY: same contract.
    let msg = unsafe { CStr::from_ptr(msg) };
    let args = [
        Printable::bytes(msg.to_bytes()),
        Printable::bytes(type_name),
        string_printable(class_name),
        string_printable(property),
        Printable::callback((&raw const path).cast(), print_path),
    ];
    // Throws
    with_format(c"%1 on %2 '%3.%4%5'", &args, |message| {
        // SAFETY: the storage has the size of the class.
        unsafe { out_of_bounds_c1(pending.ptr(), message.len(), message.as_ptr(), index, size) } // Throws
    });
    // SAFETY: the exception is constructed, and this is its class.
    unsafe { pending.throw(OutOfBounds::TI.as_ptr().cast(), OutOfBounds::d1) }
}

// ---------------------------------------------------------------------------
// Collection vtable and RTTI
// ---------------------------------------------------------------------------

extern "C" {
    fn __cxa_pure_virtual();
}

extern "C-unwind" {
    #[link_name = "_ZNK5realm10Collection7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
    fn collection_to_json();
    #[link_name = "_ZN5realm10Collection17insert_collectionERKNS_11PathElementENS_14CollectionTypeE"]
    fn collection_insert_collection();
    #[link_name = "_ZN5realm10Collection14set_collectionERKNS_11PathElementENS_14CollectionTypeE"]
    fn collection_set_collection();
}

#[export_name = "_ZTSN5realm10CollectionE"]
pub static TS_COLLECTION: [u8; 21] = *b"N5realm10CollectionE\0";

#[export_name = "_ZTIN5realm10CollectionE"]
pub static TI_COLLECTION: [Slot; 2] = class_type_info(&TS_COLLECTION);

const PURE_VIRTUAL: Slot = Slot(__cxa_pure_virtual as *const u8);

/// The abstract class's vtable, as the oracle emits it: the destructor slots
/// are null and the pure virtuals point at `__cxa_pure_virtual`.
#[export_name = "_ZTVN5realm10CollectionE"]
pub static VTABLE_COLLECTION: [Slot; 13] = [
    Slot(core::ptr::null()),
    Slot(TI_COLLECTION.as_ptr().cast()),
    Slot(core::ptr::null()),
    Slot(core::ptr::null()),
    PURE_VIRTUAL,
    PURE_VIRTUAL,
    Slot(collection_to_json as *const u8),
    PURE_VIRTUAL,
    Slot(collection_insert_collection as *const u8),
    Slot(collection_set_collection as *const u8),
    PURE_VIRTUAL,
    PURE_VIRTUAL,
    PURE_VIRTUAL,
];
