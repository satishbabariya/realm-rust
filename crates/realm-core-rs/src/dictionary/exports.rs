//! The C++ names of the members of `Dictionary`. The thunks for its bases are in `rtti.s`.

use core::mem::{offset_of, MaybeUninit};

use super::{nested, Dictionary};
use crate::abi::layout as L;
use crate::types::StringData;
use crate::bpt::{export, Tree};
use crate::collection::base::{CollectionType, UpdateStatus};
use crate::collection_parent::elem::StrE;
use crate::collection_parent::set_t::OptBoolArg;
use crate::collection_parent::OptM;
use crate::cxx::noexcept;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::obj::{CascadeState, Obj};
use crate::path_element::{FullPath, Path, PathElement};
use crate::shared_ptr::SharedPtr;
use crate::to_string::{OStream, Ostream};
use crate::types::{FunctionRef, Mixed, ObjLink, TableRef};

/// `std::pair<Mixed, Mixed>`: a key and its value.
#[repr(C)]
struct Pair {
    key: Mixed,
    value: Mixed,
}

impl From<(Mixed, Mixed)> for Pair {
    fn from((key, value): (Mixed, Mixed)) -> Self {
        Pair { key, value }
    }
}

/// `std::pair<size_t, Mixed>`: where a key is or would be, and the key that is there.
#[repr(C)]
struct Slot {
    ndx: usize,
    key: Mixed,
}

/// `Dictionary::Iterator`. C++ reads the pair when it uses the iterator.
#[repr(C)]
pub(crate) struct Iter {
    pair: Pair,
    dictionary: *const Dictionary,
    ndx: usize,
}

/// `std::pair<Iterator, bool>`
#[repr(C)]
struct InsertResult {
    at: Iter,
    inserted: bool,
}
const _: () = {
    assert!(size_of::<Iter>() == L::DictIter_SIZE);
    assert!(offset_of!(Iter, dictionary) == L::DictIter_m_list);
    assert!(offset_of!(Iter, ndx) == L::DictIter_m_ndx);
    assert!(size_of::<InsertResult>() == L::DictionaryInsertResult_SIZE);
    assert!(offset_of!(InsertResult, inserted) == L::DictionaryInsertResult_second);
};

impl Iter {
    pub(crate) fn begin(dictionary: &Dictionary) -> Self {
        dictionary.update();
        Self::new(dictionary, 0)
    }

    pub(crate) fn end(dictionary: &Dictionary) -> Self {
        Self::new(dictionary, dictionary.len())
    }

    fn new(dictionary: &Dictionary, ndx: usize) -> Self {
        Iter { pair: Pair { key: Mixed::NULL, value: Mixed::NULL }, dictionary, ndx }
    }
}

/// `npos` for `None`.
fn or_npos(ndx: Option<usize>) -> usize {
    ndx.unwrap_or(usize::MAX)
}

/// Exports a constructor or destructor under both of its names.
macro_rules! both {
    ($sym1:literal, $sym2:literal, fn($this:ident: $T:ty $(, $arg:ident: $A:ty)*) $body:block) => {
        export!($sym1, unsafe fn($this: $T $(, $arg: $A)*) $body);
        export!($sym2, unsafe fn($this: $T $(, $arg: $A)*) $body);
    };
}
both!("_ZN5realm10DictionaryC1ENS_6ColKeyEh", "_ZN5realm10DictionaryC2ENS_6ColKeyEh",
    fn(this: *mut Dictionary, col: i64, level: u32) {
        // GCC leaves the upper bits of narrow argument registers undefined.
        // SAFETY: C++ passes memory for a dictionary.
        unsafe { Dictionary::construct(this, col, level as u8) }
    }
);
both!("_ZN5realm10DictionaryC1ERNS_9AllocatorENS_6ColKeyEm", "_ZN5realm10DictionaryC2ERNS_9AllocatorENS_6ColKeyEm",
    fn(this: *mut Dictionary, alloc: *mut u8, col: i64, r#ref: usize) {
        // SAFETY: C++ passes memory for a dictionary, an allocator, and the ref of a dictionary.
        unsafe { Dictionary::construct_with_ref(this, alloc, col, r#ref) }
    }
);
export!("_ZN5realm10DictionaryC1ERKNS_3ObjENS_6ColKeyE", unsafe fn(this: *mut Dictionary, owner: &Obj, col: i64) {
    // SAFETY: C++ passes memory for a dictionary.
    unsafe { Dictionary::construct_with_owner(this, owner, col) }
});
both!("_ZN5realm10DictionaryD1Ev", "_ZN5realm10DictionaryD2Ev", fn(this: *mut Dictionary) {
    // SAFETY: C++ destroys the dictionary once.
    unsafe { Dictionary::destroy(this) }
});
export!("_ZN5realm10DictionaryD0Ev", unsafe fn(this: *mut u8) {
    // SAFETY: C++ deletes the dictionary once, and has allocated it.
    unsafe { Dictionary::delete(this) }
});
export!("_ZN5realm10DictionaryaSERKS0_", unsafe fn(this: *mut Dictionary, other: &Dictionary) -> *mut Dictionary {
    // SAFETY: C++ passes two dictionaries.
    unsafe { Dictionary::assign(this, other) };
    this
});
export!("_ZN5realm10Dictionary9set_ownerERKNS_3ObjENS_6ColKeyE",
    unsafe fn(this: *mut Dictionary, owner: &Obj, col: i64) {
        // SAFETY: C++ passes a dictionary.
        unsafe { Dictionary::set_owner(this, owner, col) }
    }
);
export!("_ZN5realm10Dictionary9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE",
    unsafe fn(this: *mut Dictionary, parent: &mut SharedPtr, index: u64) {
        let parent = core::mem::replace(parent, SharedPtr::null());
        // SAFETY: C++ passes a dictionary, and a parent that is not null.
        unsafe { Dictionary::set_owner_parent(this, parent, index) }
    }
);
export!("_ZN5realm10Dictionary12get_key_typeEv", fn(this: &Dictionary) { this.update_key_type() });
export!("_ZNK5realm10Dictionary16clone_collectionEv",
    fn(result: &mut MaybeUninit<[*mut u8; 2]>, this: &Dictionary) -> *mut u8 {
        core::ptr::from_mut(result.write(this.clone_shared())).cast()
    }
);
export!("_ZNK5realm10Dictionary17clone_as_obj_listEv",
    fn(result: &mut MaybeUninit<*mut u8>, this: &Dictionary) -> *mut u8 {
        core::ptr::from_mut(result.write(this.clone_as_obj_list())).cast()
    }
);

// The state of the accessor.
export!("_ZNK5realm10Dictionary16init_from_parentEb", fn(this: &Dictionary, allow_create: u32) -> UpdateStatus {
    // GCC leaves the upper bits of narrow argument registers undefined.
    this.init_from_parent(allow_create as u8 != 0)
});
export!("_ZNK5realm10Dictionary19do_update_if_neededEb", fn(this: &Dictionary, allow_create: u32) -> UpdateStatus {
    // GCC leaves the upper bits of narrow argument registers undefined.
    this.update_or_create(allow_create as u8 != 0)
});
export!("_ZNK5realm10Dictionary16update_if_neededEv", fn(this: &Dictionary) -> UpdateStatus { this.update_if_needed() });
export!("_ZN5realm10Dictionary14ensure_createdEv", fn(this: &Dictionary) { this.ensure_created() });
export!("_ZNK5realm10Dictionary6verifyEv", fn(this: &Dictionary) { this.verify() });
export!("_ZN5realm10Dictionary7migrateEv", fn(this: &Dictionary) { this.migrate() });
export!("_ZNK5realm10Dictionary11get_col_keyEv", noexcept fn(this: &Dictionary) -> i64 { this.base().col_key() });
export!("_ZNK5realm10Dictionary9get_tableEv", noexcept fn(this: &Dictionary) -> TableRef { this.base().obj_table() });
export!("_ZNK5realm10Dictionary10get_objectEv", noexcept fn(this: &Dictionary) -> *const Obj { this.base().obj() });
export!("_ZNK5realm10Dictionary14parent_versionEv", noexcept fn(this: &Dictionary) -> u32 {
    this.base().parent_version()
});
export!("_ZNK5realm10Dictionary22update_content_versionEv", noexcept fn(this: &Dictionary) {
    this.base().update_content_version()
});
export!("_ZNK5realm10Dictionary17get_key_data_typeEv", noexcept fn(this: &Dictionary) -> i32 { this.key_type() });
export!("_ZNK5realm10Dictionary19get_value_data_typeEv", noexcept fn(this: &Dictionary) -> i32 { this.value_type() });

// Reading.
export!("_ZNK5realm10Dictionary4sizeEv", fn(this: &Dictionary) -> usize { this.len() });
export!("_ZNK5realm10Dictionary7is_nullEm", fn(this: &Dictionary, ndx: usize) -> bool { this.get_any(ndx).is_null() });
export!("_ZNK5realm10Dictionary7get_anyEm", fn(this: &Dictionary, ndx: usize) -> Mixed { this.get_any(ndx) });
export!("_ZNK5realm10Dictionary8get_pairEm", fn(this: &Dictionary, ndx: usize) -> Pair { this.get_pair(ndx).into() });
export!("_ZNK5realm10Dictionary7get_keyEm", fn(this: &Dictionary, ndx: usize) -> Mixed { this.get_key(ndx) });
export!("_ZNK5realm10Dictionary16get_path_elementEm",
    fn(result: &mut MaybeUninit<PathElement>, this: &Dictionary, ndx: usize) -> *mut PathElement {
        let key = this.get_key(ndx);
        // SAFETY: the key is in the dictionary, and `result` is for the result.
        unsafe { PathElement::construct_key(result.as_mut_ptr(), super::string_bytes(&key)) };
        result.as_mut_ptr()
    }
);
export!("_ZNK5realm10Dictionary6do_getEm", fn(this: &Dictionary, ndx: usize) -> Mixed { this.value(ndx) });
export!("_ZNK5realm10Dictionary10do_get_keyEm", fn(this: &Dictionary, ndx: usize) -> Mixed { this.key(ndx) });
export!("_ZNK5realm10Dictionary11do_get_pairEm", fn(this: &Dictionary, ndx: usize) -> Pair { this.pair(ndx).into() });
export!("_ZNK5realm10Dictionary8find_anyENS_5MixedE", unsafe fn(this: &Dictionary, value: Mixed) -> usize {
    // SAFETY: C++ passes a valid value.
    or_npos(unsafe { this.find_first(value) })
});
export!("_ZNK5realm10Dictionary10find_firstENS_5MixedE", unsafe fn(this: &Dictionary, value: Mixed) -> usize {
    // SAFETY: C++ passes a valid value.
    or_npos(unsafe { this.find_first(value) })
});
export!("_ZNK5realm10Dictionary12find_any_keyENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> usize {
    // SAFETY: C++ passes a valid key.
    or_npos(unsafe { this.find_key(&key) })
});
export!("_ZNK5realm10Dictionary8containsENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> bool {
    // SAFETY: C++ passes a valid key.
    unsafe { this.find_key(&key) }.is_some()
});
export!("_ZNK5realm10Dictionary10find_valueENS_5MixedE", unsafe fn(this: &Dictionary, value: Mixed) -> Mixed {
    // SAFETY: C++ passes a valid value.
    unsafe { this.key_of_value(value) }
});
export!("_ZNK5realm10Dictionary11do_find_keyENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> usize {
    // SAFETY: C++ passes a valid key, after it updated the dictionary.
    or_npos(unsafe { this.key_ndx(&key) })
});
export!("_ZNK5realm10Dictionary9find_implENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> Slot {
    // SAFETY: C++ passes a valid key, after it updated the dictionary.
    let (ndx, key) = unsafe { this.key_slot(&key) };
    Slot { ndx, key }
});
export!("_ZNK5realm10Dictionary3getENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> Mixed {
    // SAFETY: C++ passes a valid key.
    unsafe { this.get(&key) }
});
export!("_ZNK5realm10Dictionary7try_getENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> OptM {
    // SAFETY: C++ passes a valid key.
    unsafe { this.try_get(&key) }.into()
});
export!("_ZN5realm10Dictionary10get_objectENS_10StringDataE", unsafe fn(this: &Dictionary, key: StringData) -> Obj {
    // SAFETY: C++ passes a string.
    unsafe { this.get_object(&Mixed::from(key)) }
});
export!("_ZNK5realm10Dictionary5beginEv", fn(this: &Dictionary) -> Iter { Iter::begin(this) });
export!("_ZNK5realm10Dictionary3endEv", fn(this: &Dictionary) -> Iter { Iter::end(this) });
export!("_ZNK5realm10Dictionary4findENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> Iter {
    // SAFETY: C++ passes a valid key.
    let ndx = unsafe { this.find_key(&key) };
    Iter::new(this, ndx.unwrap_or_else(|| noexcept(|| this.len())))
});
export!("_ZNK5realm10Dictionary7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE",
    unsafe fn(this: &Dictionary, out: *mut Ostream, mode: i32, print_link: FunctionRef) {
        // SAFETY: C++ passes a stream, and a function for links.
        unsafe { this.to_json(OStream::from_raw(out), mode, print_link) }
    }
);

// Changes.
export!("_ZN5realm10Dictionary6insertENS_5MixedES1_",
    unsafe fn(this: &Dictionary, key: Mixed, value: Mixed) -> InsertResult {
        // SAFETY: C++ passes a valid key and value.
        let (ndx, inserted) = unsafe { this.insert(key, value) };
        InsertResult { at: Iter::new(this, ndx), inserted }
    }
);
export!("_ZN5realm10DictionaryixENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> Mixed {
    // SAFETY: C++ passes a valid key.
    unsafe { this.get_or_insert_null(key) }
});
export!("_ZN5realm10Dictionary31create_and_insert_linked_objectENS_5MixedE",
    unsafe fn(this: &Dictionary, key: Mixed) -> Obj {
        // SAFETY: C++ passes a valid key.
        unsafe { this.create_and_insert(key) }
    }
);
export!("_ZN5realm10Dictionary9try_eraseENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> bool {
    // SAFETY: C++ passes a valid key.
    unsafe { this.try_erase(key) }
});
export!("_ZN5realm10Dictionary5eraseENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) {
    // SAFETY: C++ passes a valid key.
    unsafe { this.erase(key) }
});
export!("_ZN5realm10Dictionary5eraseENS0_8IteratorE", fn(this: &Dictionary, at: Iter) -> Iter {
    Iter::new(this, this.erase_at(at.ndx))
});
export!("_ZN5realm10Dictionary8do_eraseEmNS_5MixedE", unsafe fn(this: &Dictionary, ndx: usize, key: Mixed) {
    // SAFETY: C++ passes a valid key.
    unsafe { this.do_erase(ndx, key) }
});
export!("_ZN5realm10Dictionary5clearEv", fn(this: &Dictionary) { this.clear() });
export!("_ZN5realm10Dictionary12swap_contentERNS_5ArrayES2_mm",
    unsafe fn(this: &Dictionary, fields1: *mut u8, fields2: *mut u8, ndx1: usize, ndx2: usize) {
        // SAFETY: C++ passes the arrays of two clusters, and an index in each.
        unsafe { nested::swap_content(&this.base, fields1, fields2, ndx1, ndx2) }
    }
);

// Links.
export!("_ZNK5realm10Dictionary14clear_backlinkEmRNS_12CascadeStateE",
    fn(this: &Dictionary, ndx: usize, state: &mut CascadeState) -> bool { this.clear_backlink(ndx, state) }
);
export!("_ZNK5realm10Dictionary16remove_backlinksERNS_12CascadeStateE",
    fn(this: &Dictionary, state: &mut CascadeState) -> bool { this.remove_backlinks(state) }
);
export!("_ZN5realm10Dictionary7nullifyEm", fn(this: &Dictionary, ndx: usize) { this.nullify_at(ndx) });
export!("_ZN5realm10Dictionary7nullifyENS_7ObjLinkE", fn(this: &Dictionary, link: ObjLink) -> bool {
    this.nullify(link)
});
export!("_ZN5realm10Dictionary12replace_linkENS_7ObjLinkES1_",
    fn(this: &Dictionary, old_link: ObjLink, new_link: ObjLink) -> bool { this.replace_link(old_link, new_link) }
);

// Nested collections.
export!("_ZN5realm10Dictionary17insert_collectionERKNS_11PathElementENS_14CollectionTypeE",
    fn(this: &Dictionary, element: &PathElement, collection_type: CollectionType) {
        this.insert_collection(element, collection_type)
    }
);
export!("_ZNK5realm10Dictionary14get_dictionaryERKNS_11PathElementE",
    fn(result: &mut MaybeUninit<SharedPtr>, this: &Dictionary, element: &PathElement) -> *mut u8 {
        core::ptr::from_mut(result.write(this.dictionary_at(element))).cast()
    }
);
export!("_ZNK5realm10Dictionary8get_listERKNS_11PathElementE",
    fn(result: &mut MaybeUninit<SharedPtr>, this: &Dictionary, element: &PathElement) -> *mut u8 {
        core::ptr::from_mut(result.write(this.list_at(element))).cast()
    }
);
export!("_ZNK5realm10Dictionary11build_indexENS_5MixedE", unsafe fn(this: &Dictionary, key: Mixed) -> u64 {
    // SAFETY: C++ passes a valid key.
    unsafe { this.index_of(&key) }
});
export!("_ZNK5realm10Dictionary9add_indexERSt6vectorINS_11PathElementESaIS2_EERKNS_11StableIndexE",
    fn(this: &Dictionary, path: &mut Path, index: &u64) { this.add_index(path, *index) }
);
export!("_ZNK5realm10Dictionary10find_indexERKNS_11StableIndexE", fn(this: &Dictionary, index: &u64) -> usize {
    this.find_index(*index)
});
export!("_ZNK5realm10Dictionary18get_collection_refENS_11StableIndexENS_14CollectionTypeE",
    fn(this: &Dictionary, index: u64, collection_type: CollectionType) -> usize {
        this.collection_ref(index, collection_type)
    }
);
export!("_ZNK5realm10Dictionary20check_collection_refENS_11StableIndexENS_14CollectionTypeE",
    fn(this: &Dictionary, index: u64, collection_type: CollectionType) -> bool {
        this.has_collection(index, collection_type)
    }
);
export!("_ZN5realm10Dictionary18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE",
    fn(this: &Dictionary, index: u64, r#ref: usize, collection_type: CollectionType) {
        this.set_collection_ref(index, r#ref, collection_type)
    }
);
export!("_ZNK5realm10Dictionary8get_pathEv", fn(this: &Dictionary) -> FullPath { this.base().path() });
export!("_ZNK5realm10Dictionary14get_short_pathEv", fn(this: &Dictionary) -> Path { this.base().short_path() });
export!("_ZNK5realm10Dictionary15get_stable_pathEv", fn(this: &Dictionary) -> LocalVec<u64> {
    this.base().stable_path()
});

// Aggregates and sorting. The functions without `do_` update the dictionary first.
export!("_ZNK5realm10Dictionary6do_minEPm", fn(this: &Dictionary, ndx: Option<&mut usize>) -> OptM {
    this.min_max_attached(ndx, false).into()
});
export!("_ZNK5realm10Dictionary6do_maxEPm", fn(this: &Dictionary, ndx: Option<&mut usize>) -> OptM {
    this.min_max_attached(ndx, true).into()
});
export!("_ZNK5realm10Dictionary6do_sumEPm", fn(this: &Dictionary, count: Option<&mut usize>) -> OptM {
    this.sum_attached(count).into()
});
export!("_ZNK5realm10Dictionary6do_avgEPm", fn(this: &Dictionary, count: Option<&mut usize>) -> OptM {
    this.avg_attached(count).into()
});
export!("_ZNK5realm10Dictionary3minEPm", fn(this: &Dictionary, ndx: Option<&mut usize>) -> OptM {
    this.min_max(ndx, false).into()
});
export!("_ZNK5realm10Dictionary3maxEPm", fn(this: &Dictionary, ndx: Option<&mut usize>) -> OptM {
    this.min_max(ndx, true).into()
});
export!("_ZNK5realm10Dictionary3sumEPm", fn(this: &Dictionary, count: Option<&mut usize>) -> OptM {
    this.sum(count).into()
});
export!("_ZNK5realm10Dictionary3avgEPm", fn(this: &Dictionary, count: Option<&mut usize>) -> OptM {
    this.avg(count).into()
});
export!("_ZNK5realm10Dictionary13align_indicesERSt6vectorImSaImEE",
    fn(this: &Dictionary, indices: &mut StdVec<usize>) { this.align_indices(indices) }
);
export!("_ZNK5realm10Dictionary4sortERSt6vectorImSaImEEb",
    fn(this: &Dictionary, indices: &mut StdVec<usize>, ascending: u32) {
        // GCC leaves the upper bits of narrow argument registers undefined.
        this.sort(indices, ascending as u8 != 0)
    }
);
export!("_ZNK5realm10Dictionary8distinctERSt6vectorImSaImEESt8optionalIbE",
    fn(this: &Dictionary, indices: &mut StdVec<usize>, order: OptBoolArg) { this.distinct(indices, order) }
);
export!("_ZNK5realm10Dictionary9sort_keysERSt6vectorImSaImEEb",
    fn(this: &Dictionary, indices: &mut StdVec<usize>, ascending: u32) {
        // GCC leaves the upper bits of narrow argument registers undefined.
        this.sort_keys(indices, ascending as u8 != 0)
    }
);
// The keys are distinct.
export!("_ZNK5realm10Dictionary13distinct_keysERSt6vectorImSaImEESt8optionalIbE",
    fn(this: &Dictionary, indices: &mut StdVec<usize>, _order: OptBoolArg) { this.align_indices(indices) }
);

// The tree of keys. No other object in the archive has this member.
export!("_ZNK5realm9BPlusTreeINS_10StringDataEE3getEm", fn(this: Tree<'_, StrE>, ndx: usize) -> StringData {
    this.get(ndx)
});
