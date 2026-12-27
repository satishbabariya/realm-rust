//! `object-store/object_changeset.cpp`: `ObjectChangeSet`.
//!
//! `{ unordered_set<ObjKey> m_deletions; unordered_set<ObjKey> m_insertions;
//! unordered_map<ObjKey, unordered_set<ColKey>> m_modifications; }`. Copies,
//! moves and destruction are inline in other translation units, so the
//! tables keep libstdc++'s exact layout (see `hashtable.rs`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::hashtable::{self as ht, Kind, Set, TABLE_SIZE};

const M_DELETIONS: usize = 0;
const M_INSERTIONS: usize = TABLE_SIZE;
const M_MODIFICATIONS: usize = 2 * TABLE_SIZE;
/// `sizeof(ObjectChangeSet)`
const CHANGESET_SIZE: usize = 3 * TABLE_SIZE;

/// `unordered_map<ObjKey, unordered_set<ColKey>>`: 80-byte nodes (`next`,
/// the key, the column set, the hash code).
struct Map;
/// Where a map node's column set is.
const N_COLUMNS: usize = 16;
impl Kind for Map {
    const NODE_SIZE: usize = 80;
    /// # Safety
    ///
    /// `n` points to a live map node that is not used again.
    unsafe fn destroy_value(n: *mut u8) {
        // SAFETY: the caller guarantees a live node; its column set is at +16.
        unsafe {
            ht::destroy::<Set>(n.add(N_COLUMNS));
        }
    }
}
const _: () = assert!(N_COLUMNS + TABLE_SIZE + 8 == Map::NODE_SIZE);
const _: () = assert!(CHANGESET_SIZE == 168);

/// # Safety
///
/// `n` points to a fresh map node.
unsafe fn init_columns(n: *mut u8) {
    // SAFETY: the node's column-set slot at +16 is writable table storage.
    unsafe {
        ht::init(n.add(N_COLUMNS));
    }
}

#[inline]
fn deletions(this: *mut u8) -> *mut u8 {
    this.wrapping_add(M_DELETIONS)
}
#[inline]
fn insertions(this: *mut u8) -> *mut u8 {
    this.wrapping_add(M_INSERTIONS)
}
#[inline]
fn modifications(this: *mut u8) -> *mut u8 {
    this.wrapping_add(M_MODIFICATIONS)
}

/// `void insertions_add(ObjKey)`
///
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
#[export_name = "_ZN5realm15ObjectChangeSet14insertions_addENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn insertions_add(this: *mut u8, obj: u64) {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        ht::set_insert(insertions(this), obj);
    }
}

/// `void modifications_add(ObjKey, ColKey)`: not for new objects.
///
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
#[export_name = "_ZN5realm15ObjectChangeSet17modifications_addENS_6ObjKeyENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn modifications_add(this: *mut u8, obj: u64, col: u64) {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        if ht::find::<Set>(insertions(this), obj).is_null() {
            let n = ht::map_index::<Map>(modifications(this), obj, init_columns);
            ht::set_insert(n.add(N_COLUMNS), col);
        }
    }
}

/// `void deletions_add(ObjKey)`
///
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
#[export_name = "_ZN5realm15ObjectChangeSet13deletions_addENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn deletions_add(this: *mut u8, obj: u64) {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        ht::erase_key::<Map>(modifications(this), obj);
        if ht::erase_key::<Set>(insertions(this), obj) == 0 {
            ht::set_insert(deletions(this), obj);
        }
    }
}

/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
#[export_name = "_ZN5realm15ObjectChangeSet17insertions_removeENS_6ObjKeyE"]
pub unsafe extern "C" fn insertions_remove(this: *mut u8, obj: u64) -> bool {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        ht::erase_key::<Set>(insertions(this), obj) > 0
    }
}
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
#[export_name = "_ZN5realm15ObjectChangeSet20modifications_removeENS_6ObjKeyE"]
pub unsafe extern "C" fn modifications_remove(this: *mut u8, obj: u64) -> bool {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        ht::erase_key::<Map>(modifications(this), obj) > 0
    }
}
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
#[export_name = "_ZN5realm15ObjectChangeSet16deletions_removeENS_6ObjKeyE"]
pub unsafe extern "C" fn deletions_remove(this: *mut u8, obj: u64) -> bool {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        ht::erase_key::<Set>(deletions(this), obj) > 0
    }
}

/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
#[export_name = "_ZNK5realm15ObjectChangeSet18deletions_containsENS_6ObjKeyE"]
pub unsafe extern "C" fn deletions_contains(this: *mut u8, obj: u64) -> bool {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        !ht::find::<Set>(deletions(this), obj).is_null()
    }
}
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
#[export_name = "_ZNK5realm15ObjectChangeSet19insertions_containsENS_6ObjKeyE"]
pub unsafe extern "C" fn insertions_contains(this: *mut u8, obj: u64) -> bool {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        !ht::find::<Set>(insertions(this), obj).is_null()
    }
}

/// `std::vector<ColKey>`: begin, end, capacity.
#[repr(C)]
pub struct VecColKey {
    b: *const u64,
    e: *const u64,
    c: *const u64,
}
const _: () = assert!(core::mem::size_of::<VecColKey>() == 24);

/// `bool modifications_contains(ObjKey, const std::vector<ColKey>&) const`:
/// with no filter, whether the object was modified; otherwise whether any
/// filtered column was (`m_modifications.at(obj)` cannot miss after the count).
///
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`; `filter` points to a live `std::vector<ColKey>`.
#[export_name = "_ZNK5realm15ObjectChangeSet22modifications_containsENS_6ObjKeyERKSt6vectorINS_6ColKeyESaIS3_EE"]
pub unsafe extern "C" fn modifications_contains(this: *mut u8, obj: u64, filter: *const VecColKey) -> bool {
    // SAFETY: the caller guarantees both pointers; `b..e` are initialised keys.
    unsafe {
        let n = ht::find::<Map>(modifications(this), obj);
        if (*filter).b == (*filter).e {
            return !n.is_null();
        }
        if n.is_null() {
            return false;
        }
        let cols = n.add(N_COLUMNS);
        let mut p = (*filter).b;
        while p != (*filter).e {
            if !ht::find::<Set>(cols, *p).is_null() {
                return true;
            }
            p = p.add(1);
        }
        false
    }
}

/// `const ColumnSet* get_columns_modified(ObjKey) const`
///
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
#[export_name = "_ZNK5realm15ObjectChangeSet20get_columns_modifiedENS_6ObjKeyE"]
pub unsafe extern "C" fn get_columns_modified(this: *mut u8, obj: u64) -> *const u8 {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        let n = ht::find::<Map>(modifications(this), obj);
        if n.is_null() {
            core::ptr::null()
        } else {
            n.add(N_COLUMNS)
        }
    }
}

/// `void verify()`: empty without `REALM_DEBUG`.
#[export_name = "_ZN5realm15ObjectChangeSet6verifyEv"]
pub extern "C" fn verify(_this: *mut u8) {}

/// # Safety
///
/// `this` points to a live `ObjectChangeSet`.
pub(crate) unsafe fn empty(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        ht::len(deletions(this)) == 0 && ht::len(insertions(this)) == 0 && ht::len(modifications(this)) == 0
    }
}

/// `~ObjectChangeSet()`: the members in reverse order.
///
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`; it is not used again.
#[export_name = "_ZN5realm15ObjectChangeSetD2Ev"]
pub unsafe extern "C" fn destroy(this: *mut u8) {
    // SAFETY: the caller guarantees a live change set destroyed once.
    unsafe {
        ht::destroy::<Map>(modifications(this));
        ht::destroy::<Set>(insertions(this));
        ht::destroy::<Set>(deletions(this));
    }
}
/// `~ObjectChangeSet()` (complete-object destructor)
///
/// # Safety
///
/// As [`destroy`].
#[export_name = "_ZN5realm15ObjectChangeSetD1Ev"]
pub unsafe extern "C" fn destroy_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        destroy(this)
    }
}

/// The defaulted `ObjectChangeSet& operator=(ObjectChangeSet&&)`: the three
/// tables in declaration order.
///
/// # Safety
///
/// `this` and `other` point to distinct live `ObjectChangeSet`s.
unsafe fn move_assign(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees both change sets.
    unsafe {
        ht::move_assign::<Set>(deletions(this), deletions(other));
        ht::move_assign::<Set>(insertions(this), insertions(other));
        ht::move_assign::<Map>(modifications(this), modifications(other));
    }
}

/// `void merge(ObjectChangeSet&&)`
///
/// # Safety
///
/// `this` points to a live `ObjectChangeSet`; `other` points to a distinct live one, left empty.
/// No key that `this` inserted may be in `other`'s deletions: upstream then
/// erases a node of `other.m_deletions` from `this->m_deletions`, which
/// walks a bucket that never holds it (mirrored, see `migration/JOURNAL.md`).
#[export_name = "_ZN5realm15ObjectChangeSet5mergeEOS0_"]
pub unsafe extern "C-unwind" fn merge(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees both change sets; `tmp` is local change-set storage.
    unsafe {
        if empty(other) {
            return;
        }
        if empty(this) {
            move_assign(this, other);
            return;
        }
        // Drop any inserted-then-deleted rows. Upstream erases `it` (a node of
        // `other.m_deletions`) from *this* `m_deletions`; that walks this table's
        // bucket for a node it never holds, exactly as the C++ does.
        let mut it = ht::begin(deletions(other));
        while !it.is_null() {
            let k = ht::key(it);
            ht::erase_key::<Map>(modifications(this), k);
            if ht::erase_key::<Set>(insertions(this), k) != 0 {
                it = ht::erase_node::<Set>(deletions(this), it);
            } else {
                it = ht::next(it);
            }
        }
        ht::merge_unique::<Set>(insertions(this), insertions(other));
        ht::merge_unique::<Set>(deletions(this), deletions(other));
        let mut n = ht::begin(modifications(other));
        while !n.is_null() {
            let dst = ht::map_index::<Map>(modifications(this), ht::key(n), init_columns);
            ht::merge_unique::<Set>(dst.add(N_COLUMNS), n.add(N_COLUMNS));
            n = ht::next(n);
        }
        // other = {}: a value-initialized temporary is move-assigned, then
        // destroyed.
        let mut tmp = [0u64; CHANGESET_SIZE / 8];
        let t = tmp.as_mut_ptr().cast::<u8>();
        ht::init(deletions(t));
        ht::init(insertions(t));
        ht::init(modifications(t));
        move_assign(other, t);
        ht::destroy::<Map>(modifications(t));
        ht::destroy::<Set>(insertions(t));
        ht::destroy::<Set>(deletions(t));
    }
}
