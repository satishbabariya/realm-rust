//! `LinkMap`: the links from an object of the query to the ones that an expression looks at.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;
use crate::index_string::handle::Index;

// LinkMap
pub(crate) const LM_KEYS: usize = L::LinkMap_m_link_column_keys;
pub(crate) const LM_TYPES: usize = L::LinkMap_m_link_types;
pub(crate) const LM_TABLES: usize = L::LinkMap_m_tables;
pub(crate) const LM_UNARY: usize = L::LinkMap_m_only_unary_links;
pub(crate) const LM_LEAF: usize = L::LinkMap_m_leaf;
pub(crate) const LM_LEAF_INDEX: usize = 0xc8;
pub(crate) const LM_SIZE: usize = L::LinkMap_SIZE;
const _: () = assert!(LM_KEYS == 0 && LM_TYPES == 24 && LM_TABLES == 48 && LM_UNARY == 72 && LM_LEAF == 80);
const _: () = assert!(LM_SIZE == 208);
// ExtendedColumnKey { ColKey, PathElement { union { string, int64 }, Type } }
pub(crate) const ECK_SIZE: usize = L::ExtendedColumnKey_SIZE;
pub(crate) const ECK_INDEX: usize = L::ExtendedColumnKey_m_index;
pub(crate) const PE_TYPE: usize = 32;
pub(crate) const PE_TYPE_KEY: i32 = 1;
const _: () = assert!(ECK_SIZE == 48 && ECK_INDEX == 8 && L::PathElement_SIZE == 40);

/// `index->find_all(result, value, case_insensitive)` 
///
/// # Safety
///
/// `index` points to a live `SearchIndex`; `result` to a live
/// `std::vector<ObjKey>`; a string or binary `value` points to live bytes.
pub(crate) unsafe fn search_index_find_all(index: *mut u8, result: *mut CxxVec<8>, value: Mixed, case_insensitive: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let index = Index::from_ptr(index.cast()).expect("the column has an index");
        index.find_all(&mut *result.cast(), value, case_insensitive)
    }
}

/// `LinkMap()` (defaulted): empty vectors, `m_only_unary_links = true`,
/// `m_leaf` holding `monostate`.
///
/// # Safety
///
/// `p` is uninitialized storage for a `LinkMap`.
pub(crate) unsafe fn link_map_default(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(p, 0, LM_SIZE);
        wr::<u8>(p, LM_UNARY, 1);
        wr::<u32>(p, LM_LEAF_INDEX, 0);
    }
}

/// `LinkMap(const LinkMap& other)`: default members, then copy-assign the
/// three vectors and the flag.
///
/// # Safety
///
/// `p` is uninitialized storage for a `LinkMap`; `other` points to a live one.
pub(crate) unsafe fn link_map_copy(p: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_default(p);
        let g = CtorGuard { this: p, dtor: link_map_destroy };
        // m_link_column_keys = other.m_link_column_keys (into an empty vector)
        let src = &*(other.add(LM_KEYS) as *const CxxVec<ECK_SIZE>);
        let n = src.len();
        if n != 0 {
            let dst = &mut *(p.add(LM_KEYS) as *mut CxxVec<ECK_SIZE>);
            let block = operator_new(n * ECK_SIZE);
            let mut done = 0usize;
            let bg = EckBlockGuard { block, done: &mut done as *mut usize, cap: n };
            for i in 0..n {
                eck_copy(block.add(i * ECK_SIZE), src.begin.add(i * ECK_SIZE));
                *bg.done = i + 1;
            }
            core::mem::forget(bg);
            dst.begin = block;
            dst.end = block.add(n * ECK_SIZE);
            dst.cap = dst.end;
        }
        (*(p.add(LM_TABLES) as *mut CxxVec<16>)).copy_assign(&*(other.add(LM_TABLES) as *const CxxVec<16>));
        (*(p.add(LM_TYPES) as *mut CxxVec<4>)).copy_assign(&*(other.add(LM_TYPES) as *const CxxVec<4>));
        wr::<u8>(p, LM_UNARY, rd::<u8>(other, LM_UNARY));
        g.disarm();
    }
}

/// Destroys the already-copied elements and frees the block if an element
/// copy throws (`__uninitialized_copy` + `_M_allocate_and_copy` cleanup).
struct EckBlockGuard {
    block: *mut u8,
    done: *mut usize,
    cap: usize,
}
impl Drop for EckBlockGuard {
    fn drop(&mut self) {
        // SAFETY: `done` points to the live count of keys built so far in `block`,
        // an allocation of `cap` keys.
        unsafe {
            for i in 0..*self.done {
                eck_destroy(self.block.add(i * ECK_SIZE));
            }
            operator_delete(self.block, self.cap * ECK_SIZE);
        }
    }
}

/// `ExtendedColumnKey(const ExtendedColumnKey&)`: the column key, then the
/// `PathElement` (a string for `Type::key`, else the integer).
///
/// # Safety
///
/// `dst` is uninitialized storage for an `ExtendedColumnKey`; `src` points to
/// a live one.
pub(crate) unsafe fn eck_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<i64>(dst, 0, rd(src, 0));
        let t: i32 = rd(src, ECK_INDEX + PE_TYPE);
        wr::<i32>(dst, ECK_INDEX + PE_TYPE, t);
        if t == PE_TYPE_KEY {
            std_string_from_bytes(dst.add(ECK_INDEX), s_bytes(src.add(ECK_INDEX)));
        } else {
            wr::<i64>(dst, ECK_INDEX, rd(src, ECK_INDEX));
        }
    }
}
/// # Safety
///
/// `p` points to a live `ExtendedColumnKey`, which is dead afterwards.
pub(crate) unsafe fn eck_destroy(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<i32>(p, ECK_INDEX + PE_TYPE) == PE_TYPE_KEY {
            std_string_dispose(p.add(ECK_INDEX));
        }
    }
}

/// `LinkMap::~LinkMap()`: the variant leaf, then `m_tables`, `m_link_types`
/// and `m_link_column_keys`.
///
/// # Safety
///
/// `p` points to a live `LinkMap`, which is dead afterwards.
pub(crate) unsafe fn link_map_destroy(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*(p.add(LM_TABLES) as *mut CxxVec<16>)).free_storage();
        (*(p.add(LM_TYPES) as *mut CxxVec<4>)).free_storage();
        let keys = &mut *(p.add(LM_KEYS) as *mut CxxVec<ECK_SIZE>);
        let mut e = keys.begin;
        while e != keys.end {
            eck_destroy(e);
            e = e.add(ECK_SIZE);
        }
        keys.free_storage();
    }
}

/// `delete link_map` (unique_ptr<LinkMap>)
///
/// # Safety
///
/// `p` points to a heap-allocated `LinkMap` (not null), which is destroyed and
/// freed.
pub(crate) unsafe fn link_map_delete(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_destroy(p);
        operator_delete(p, LM_SIZE);
    }
}

/// `LinkMap::get_target_table()` (inline): the last table, or the base.
///
/// # Safety
///
/// `lm` points to a live `LinkMap` with at least one table.
pub(crate) unsafe fn link_map_target_table(lm: *const u8) -> *const TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let tables = &*(lm.add(LM_TABLES) as *const CxxVec<16>);
        tables.end.sub(16).cast()
    }
}
