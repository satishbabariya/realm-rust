//! `StringNodeEqualBase`, `StringNode<Equal>`, `StringNode<EqualIns>` and
//! `StringNodeFulltext`, with the libstdc++ `unordered_set<StringData>` the
//! IN-list node keeps its needles in, the `LinkMap` copy/destruction the
//! fulltext node needs, and the `std::set<ObjKey>` of fulltext backlinks.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use super::*;
use crate::cxx::operator_new_array;
use crate::unicode::StringDataV;
use crate::node::array_payload_d2;
use crate::query::strings::string_node_base_describe as string_node_base_describe_ext;
use crate::query_expression::link_map::link_map_get_origin_objkeys;
pub(crate) use crate::table::index::is_enumerated as table_is_enumerated;
use crate::table::index::get_string_index as table_get_string_index;
use crate::query_expression::link_map::link_map_set_base_table;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

// StringNodeBase
pub(crate) const SB_VALUE: usize = L::StringNodeBase_m_value; // optional<std::string>
pub(crate) const SB_LEAF: usize = L::StringNodeBase_m_leaf; // optional<ArrayString>
pub(crate) const SB_STRING_VALUE: usize = L::StringNodeBase_m_string_value;
pub(crate) const SB_IS_STRING_ENUM: usize = L::StringNodeBase_m_is_string_enum;
pub(crate) const SB_END_S: usize = L::StringNodeBase_m_end_s;
pub(crate) const SB_LEAF_START: usize = L::StringNodeBase_m_leaf_start;
pub(crate) const SB_LEAF_END: usize = L::StringNodeBase_m_leaf_end;
pub(crate) const SB_VALUE_ENGAGED: usize = SB_VALUE + L::StdString_SIZE;
pub(crate) const SB_LEAF_ENGAGED: usize = SB_LEAF + L::ArrayString_SIZE;
const _: () = assert!(SB_VALUE == 112 && SB_LEAF == 152 && SB_STRING_VALUE == 672 && SB_IS_STRING_ENUM == 688);
const _: () = assert!(SB_END_S == 696 && SB_LEAF_START == 704 && SB_LEAF_END == 712 && L::StringNodeBase_SIZE == 720);
const _: () = assert!(SB_VALUE_ENGAGED == 144 && SB_LEAF_ENGAGED == 0x298 && L::OptArrayString_SIZE == 520);

// StringNodeEqualBase
const EB_IE: usize = L::StringNodeEqualBase_m_index_evaluator;
const _: () = assert!(EB_IE == 720 && L::StringNodeEqualBase_SIZE == 792);

// StringNode<Equal>
const EQ_NEEDLES: usize = L::StringNodeEqual_m_needles;
const EQ_STORAGE: usize = L::StringNodeEqual_m_needle_storage;
const EQ_SIZE: usize = L::StringNodeEqual_SIZE;
const _: () = assert!(EQ_NEEDLES == 792 && EQ_STORAGE == 848 && EQ_SIZE == 872 && L::StringDataSet_SIZE == 56);

// StringNode<EqualIns>
const EI_INDEX_MATCHES: usize = L::StringNodeEqualIns_m_index_matches;
const EI_UCASE: usize = L::StringNodeEqualIns_m_ucase;
const EI_LCASE: usize = L::StringNodeEqualIns_m_lcase;
const EI_STORAGE: usize = L::StringNodeEqualIns_storage;
const EI_SIZE: usize = L::StringNodeEqualIns_SIZE;
const _: () = assert!(EI_INDEX_MATCHES == 792 && EI_UCASE == 816 && EI_LCASE == 848 && EI_STORAGE == 880);
const _: () = assert!(EI_SIZE == 904);

// StringNodeFulltext
const FT_INDEX_MATCHES: usize = L::StringNodeFulltext_m_index_matches;
const FT_LINK_MAP: usize = L::StringNodeFulltext_m_link_map;
const FT_SIZE: usize = L::StringNodeFulltext_SIZE;
const _: () = assert!(FT_INDEX_MATCHES == 792 && FT_LINK_MAP == 816 && FT_SIZE == 824);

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

const _: () = assert!(L::SearchIndex_find_all_VSLOT == 0x28);

extern "C-unwind" {
    #[link_name = "_ZNKSt8__detail20_Prime_rehash_policy14_M_need_rehashEmmm"]
    fn prime_rehash_policy_need_rehash(this: *const u8, n_bkt: usize, n_elt: usize, n_ins: usize) -> NeedRehash;
}
extern "C" {
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_tree_insert_and_rebalance(left: bool, x: *mut u8, p: *mut u8, header: *mut u8);
    #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
    fn rb_tree_decrement(x: *mut u8) -> *mut u8;
    #[link_name = "_ZSt18_Rb_tree_incrementPKSt18_Rb_tree_node_base"]
    fn rb_tree_increment(x: *const u8) -> *mut u8;
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
}

#[inline]
fn sdv(s: StringData) -> StringDataV {
    StringDataV { data: s.data, size: s.size }
}
#[inline]
fn sd_null() -> StringData {
    StringData { data: core::ptr::null(), size: 0 }
}

/// `StringData operator==`: same size, same nullness, same bytes.
///
/// # Safety
///
/// `a` and `b` are each a `StringData` that is null with size 0 or points to `size` readable bytes.
pub(crate) unsafe fn sd_eq(a: StringData, b: StringData) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        a.size == b.size
            && a.data.is_null() == b.data.is_null()
            && (a.size == 0 || core::slice::from_raw_parts(a.data, a.size) == core::slice::from_raw_parts(b.data, b.size))
    }
}

/// `std::hash<StringData>`: 0 for null, else `murmur2_or_cityhash`.
///
/// # Safety
///
/// `s` is a `StringData` that is null with size 0 or points to `size` readable bytes.
pub(crate) unsafe fn sd_hash(s: StringData) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if s.data.is_null() {
            0
        } else {
            crate::string_data::murmur2_or_cityhash(s.data, s.size)
        }
    }
}

// ---------------------------------------------------------------------------
// std::unordered_set<StringData> (libstdc++ 13 _Hashtable, hash not cached)
// ---------------------------------------------------------------------------

/// `_Hashtable` members: buckets, bucket count, before-begin node, element
/// count, rehash policy (`float` max load factor, next resize), single bucket.
const HT_BUCKETS: usize = 0;
const HT_BUCKET_COUNT: usize = 8;
const HT_BEFORE_BEGIN: usize = 16;
const HT_ELEMENT_COUNT: usize = 24;
const HT_REHASH_POLICY: usize = 32;
const HT_NEXT_RESIZE: usize = 40;
const HT_SINGLE_BUCKET: usize = 48;
/// `_Hash_node<StringData, false>`: next pointer, value.
const NODE_SIZE: usize = 24;

#[repr(C)]
struct NeedRehash {
    first: bool,
    second: usize,
}

/// Raw access to an `unordered_set<StringData>` at `ht`.
#[derive(Clone, Copy)]
pub(crate) struct Needles(pub(crate) *mut u8);

impl Needles {
    /// Default construction.
    ///
    /// # Safety
    ///
    /// `self` points to uninitialized storage for an `unordered_set<StringData>`;
    /// it must not move once built (the single bucket points into it).
    unsafe fn construct(self) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let ht = self.0;
            wr::<*mut u8>(ht, HT_BUCKETS, ht.add(HT_SINGLE_BUCKET));
            wr::<usize>(ht, HT_BUCKET_COUNT, 1);
            wr::<usize>(ht, HT_BEFORE_BEGIN, 0);
            wr::<usize>(ht, HT_ELEMENT_COUNT, 0);
            wr::<f32>(ht, HT_REHASH_POLICY, 1.0);
            wr::<u32>(ht, HT_REHASH_POLICY + 4, 0);
            wr::<usize>(ht, HT_NEXT_RESIZE, 0);
            wr::<usize>(ht, HT_SINGLE_BUCKET, 0);
        }
    }
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`.
    pub(crate) unsafe fn len(self) -> usize {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            rd(self.0, HT_ELEMENT_COUNT)
        }
    }
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`.
    unsafe fn bucket_count(self) -> usize {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            rd(self.0, HT_BUCKET_COUNT)
        }
    }
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`.
    unsafe fn buckets(self) -> *mut *mut u8 {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            rd(self.0, HT_BUCKETS)
        }
    }
    fn before_begin(self) -> *mut u8 {
        self.0.wrapping_add(HT_BEFORE_BEGIN)
    }
    /// First node (`_M_begin()`).
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`.
    pub(crate) unsafe fn first(self) -> *mut u8 {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            rd(self.0, HT_BEFORE_BEGIN)
        }
    }
    /// # Safety
    ///
    /// `node` points to a live node of a set.
    #[inline]
    pub(crate) unsafe fn next(node: *const u8) -> *mut u8 {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            rd(node, 0)
        }
    }
    /// # Safety
    ///
    /// `node` points to a live node of a set.
    #[inline]
    pub(crate) unsafe fn value(node: *const u8) -> StringData {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            rd(node, 8)
        }
    }
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>` and `node` to a live node of it.
    unsafe fn bucket_of(self, node: *const u8) -> usize {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            sd_hash(Self::value(node)) % self.bucket_count()
        }
    }

    /// `_M_find_before_node(bkt, k, code)` → the matching node or null.
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`, `bkt` is one of its buckets, and `k` is
    /// a `StringData` that is null with size 0 or points to `size` readable bytes.
    unsafe fn find_node(self, bkt: usize, k: StringData) -> *mut u8 {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let prev = *self.buckets().add(bkt);
            if prev.is_null() {
                return core::ptr::null_mut();
            }
            let mut p = Self::next(prev);
            loop {
                if sd_eq(k, Self::value(p)) {
                    return p;
                }
                let nx = Self::next(p);
                if nx.is_null() || self.bucket_of(nx) != bkt {
                    return core::ptr::null_mut();
                }
                p = nx;
            }
        }
    }

    /// `count(k)` (`find(k) != end()`). The small-size linear path only
    /// applies to an empty set (`__small_size_threshold()` is 0 for a hash
    /// that is not marked slow).
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`; `k` is a `StringData` that is null with size 0 or points to `size` readable bytes.
    pub(crate) unsafe fn contains(self, k: StringData) -> bool {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if self.len() == 0 {
                return false;
            }
            let bkt = sd_hash(k) % self.bucket_count();
            !self.find_node(bkt, k).is_null()
        }
    }

    /// `_M_allocate_buckets(n)`
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`.
    unsafe fn allocate_buckets(self, n: usize) -> *mut *mut u8 {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if n == 1 {
                wr::<usize>(self.0, HT_SINGLE_BUCKET, 0);
                return self.0.add(HT_SINGLE_BUCKET).cast();
            }
            if n > usize::MAX / 16 {
                if n > usize::MAX / 8 {
                    throw_bad_array_new_length();
                }
                throw_bad_alloc();
            }
            let p = operator_new(n * 8);
            core::ptr::write_bytes(p, 0, n * 8);
            p.cast()
        }
    }
    /// `_M_deallocate_buckets()`
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>` whose buckets are not its single bucket
    /// or are freed here.
    unsafe fn deallocate_buckets(self) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let b = self.buckets();
            if b as *mut u8 != self.0.add(HT_SINGLE_BUCKET) {
                operator_delete(b.cast(), self.bucket_count() * 8);
            }
        }
    }

    /// `_M_rehash_aux(n, true_type)`: hashes are recomputed (not cached).
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`; `n` is non-zero.
    unsafe fn rehash(self, n: usize) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let new_buckets = self.allocate_buckets(n);
            let mut p = self.first();
            wr::<usize>(self.0, HT_BEFORE_BEGIN, 0);
            let bb = self.before_begin();
            let mut bbegin_bkt = 0usize;
            while !p.is_null() {
                let next = Self::next(p);
                let bkt = sd_hash(Self::value(p)) % n;
                let slot = new_buckets.add(bkt);
                if (*slot).is_null() {
                    wr::<*mut u8>(p, 0, Self::next(bb));
                    wr::<*mut u8>(bb, 0, p);
                    *slot = bb;
                    if !Self::next(p).is_null() {
                        *new_buckets.add(bbegin_bkt) = p;
                    }
                    bbegin_bkt = bkt;
                } else {
                    wr::<*mut u8>(p, 0, Self::next(*slot));
                    wr::<*mut u8>(*slot, 0, p);
                }
                p = next;
            }
            self.deallocate_buckets();
            wr::<usize>(self.0, HT_BUCKET_COUNT, n);
            wr::<*mut *mut u8>(self.0, HT_BUCKETS, new_buckets);
        }
    }

    /// `_M_insert_unique_node(bkt, code, node)`
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`, `bkt` is the bucket of `code`, and `node` is a
    /// fresh node not yet linked.
    unsafe fn insert_unique_node(self, mut bkt: usize, code: usize, node: *mut u8) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let need = prime_rehash_policy_need_rehash(self.0.add(HT_REHASH_POLICY), self.bucket_count(), self.len(), 1);
            if need.first {
                self.rehash(need.second);
                bkt = code % self.bucket_count();
            }
            // _M_insert_bucket_begin(bkt, node)
            let buckets = self.buckets();
            let slot = buckets.add(bkt);
            if !(*slot).is_null() {
                wr::<*mut u8>(node, 0, Self::next(*slot));
                wr::<*mut u8>(*slot, 0, node);
            } else {
                let bb = self.before_begin();
                wr::<*mut u8>(node, 0, Self::next(bb));
                wr::<*mut u8>(bb, 0, node);
                let nx = Self::next(node);
                if !nx.is_null() {
                    *buckets.add(self.bucket_of(nx)) = node;
                }
                *slot = bb;
            }
            wr::<usize>(self.0, HT_ELEMENT_COUNT, self.len() + 1);
        }
    }

    /// # Safety
    ///
    /// `v` is a `StringData` that outlives the node.
    unsafe fn new_node(v: StringData) -> *mut u8 {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let n = operator_new(NODE_SIZE);
            wr::<usize>(n, 0, 0);
            wr::<StringData>(n, 8, v);
            n
        }
    }

    /// `insert(v)` (`_M_insert_unique`): look up first, allocate only for a
    /// new key.
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`; `v` is a `StringData` that is null with size 0 or points to `size` readable bytes that outlives the set.
    pub(crate) unsafe fn insert(self, v: StringData) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let code = sd_hash(v);
            let bkt = code % self.bucket_count();
            if self.len() > 0 && !self.find_node(bkt, v).is_null() {
                return;
            }
            let node = Self::new_node(v);
            let g = HeapGuard(node, NODE_SIZE);
            self.insert_unique_node(bkt, code, node);
            core::mem::forget(g);
        }
    }

    /// `emplace()` (a value-initialized, i.e. null, `StringData`):
    /// `_M_emplace` builds the node before the lookup and frees it again
    /// when the key is already present.
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`.
    pub(crate) unsafe fn emplace_null(self) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let v = sd_null();
            let node = Self::new_node(v);
            let g = HeapGuard(node, NODE_SIZE);
            let code = sd_hash(v);
            let bkt = code % self.bucket_count();
            if self.len() > 0 && !self.find_node(bkt, v).is_null() {
                return; // `g` frees the node
            }
            self.insert_unique_node(bkt, code, node);
            core::mem::forget(g);
        }
    }

    /// `~_Hashtable()`: `clear()` then `_M_deallocate_buckets()`.
    ///
    /// # Safety
    ///
    /// `self` points to a live `unordered_set<StringData>`, which is dead afterwards.
    pub(crate) unsafe fn destroy(self) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let mut p = self.first();
            while !p.is_null() {
                let next = Self::next(p);
                operator_delete(p, NODE_SIZE);
                p = next;
            }
            core::ptr::write_bytes(self.buckets().cast::<u8>(), 0, self.bucket_count() * 8);
            wr::<usize>(self.0, HT_ELEMENT_COUNT, 0);
            wr::<usize>(self.0, HT_BEFORE_BEGIN, 0);
            self.deallocate_buckets();
        }
    }
}

// ---------------------------------------------------------------------------
// std::vector<std::unique_ptr<char[]>>
// ---------------------------------------------------------------------------

/// `storage.push_back(std::make_unique<char[]>(n))`: the zero-filled array
/// is allocated first, then the vector grows if it must. Returns the array.
///
/// # Safety
///
/// `storage` points to a live `std::vector<std::unique_ptr<char[]>>`.
unsafe fn storage_push(storage: *mut CxxVec<8>, n: usize) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if n > isize::MAX as usize {
            throw_bad_array_new_length();
        }
        let arr = operator_new_array(n);
        core::ptr::write_bytes(arr, 0, n);
        let g = ArrayGuard(arr);
        (*storage).push(&(arr as usize).to_ne_bytes());
        core::mem::forget(g);
        arr
    }
}
struct ArrayGuard(*mut u8);
impl Drop for ArrayGuard {
    fn drop(&mut self) {
        // SAFETY: an `ArrayGuard` is made only over a fresh `operator new[]` block.
        unsafe { operator_delete_array(self.0) }
    }
}

/// `~vector<unique_ptr<char[]>>()`
///
/// # Safety
///
/// `storage` points to a live `std::vector<std::unique_ptr<char[]>>`, which is
/// dead afterwards.
unsafe fn storage_destroy(storage: *mut CxxVec<8>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = &mut *storage;
        let mut p = v.begin;
        while p != v.end {
            let a: *mut u8 = rd(p, 0);
            if !a.is_null() {
                operator_delete_array(a);
            }
            p = p.add(8);
        }
        v.free_storage();
    }
}

/// Copy the bytes of `s` into a fresh `make_unique<char[]>(n)` element of
/// `storage` and return the `StringData` the set stores.
///
/// # Safety
///
/// `storage` points to a live `std::vector<std::unique_ptr<char[]>>`; `s` is
/// a `StringData` that is null with size 0 or points to `size` readable bytes, and `n >= s.size`.
unsafe fn store_copy(storage: *mut CxxVec<8>, s: StringData, n: usize) -> StringData {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let arr = storage_push(storage, n);
        if s.size != 0 {
            core::ptr::copy_nonoverlapping(s.data, arr, s.size);
        }
        StringData { data: arr, size: s.size }
    }
}

// ---------------------------------------------------------------------------
// StringNodeBase / StringNodeEqualBase (inline parts)
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `StringNodeBase`.
#[inline]
unsafe fn string_value(this: *const u8) -> StringData {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, SB_STRING_VALUE)
    }
}
#[inline]
fn leaf(this: *mut u8) -> *mut u8 {
    this.wrapping_add(SB_LEAF)
}
#[inline]
pub(crate) fn ie(this: *mut u8) -> *mut u8 {
    this.wrapping_add(EB_IE)
}

/// `StringData(m_value)` for an `optional<std::string>`.
///
/// # Safety
///
/// `this` points to a live `StringNodeBase`.
pub(crate) unsafe fn sd_of_opt_string(this: *const u8) -> StringData {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<u8>(this, SB_VALUE_ENGAGED) != 0 {
            let s = this.add(SB_VALUE);
            StringData { data: crate::serializer::s_ptr(s), size: crate::serializer::s_len(s) }
        } else {
            sd_null()
        }
    }
}

/// `StringNodeBase(StringData v, ColKey column)` followed by
/// `StringNodeEqualBase`'s (empty) member initialization.
///
/// # Safety
///
/// `this` is uninitialized storage for a `StringNodeEqualBase`; `v` is
/// a `StringData` that is null with size 0 or points to `size` readable bytes.
unsafe fn equal_base_construct(this: *mut u8, v: StringData, column: i64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        wr::<u8>(this, SB_VALUE_ENGAGED, 0);
        wr::<u8>(this, SB_LEAF_ENGAGED, 0);
        if !v.data.is_null() {
            // make_optional(std::string(v)): a temporary, moved into the optional.
            let mut tmp = LocalString::new();
            std_string_from_bytes(tmp.ptr(), core::slice::from_raw_parts(v.data, v.size));
            crate::serializer::s_move_construct(this.add(SB_VALUE), tmp.ptr());
            std_string_dispose(tmp.ptr());
            wr::<u8>(this, SB_VALUE_ENGAGED, 1);
        }
        wr(this, SB_STRING_VALUE, sd_of_opt_string(this));
        wr::<u8>(this, SB_IS_STRING_ENUM, 0);
        wr::<usize>(this, SB_END_S, 0);
        wr::<usize>(this, SB_LEAF_START, 0);
        wr::<usize>(this, SB_LEAF_END, 0);
        wr::<i64>(this, PN_COL, column);
        wr(this, PN_DT, 10.0f64);
        wr::<u8>(ie(this), IE_SIZE, 0);
        wr(this, 0, string_node_equal_base_vptr());
    }
}

/// `StringNodeEqualBase(const StringNodeEqualBase&)` (and the
/// `StringNodeBase` copy constructor it starts with).
///
/// # Safety
///
/// `this` is uninitialized storage for a `StringNodeEqualBase`; `from` points
/// to a live one.
unsafe fn equal_base_copy_construct(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parent_copy_construct(this, from);
        let g = CtorGuard { this, dtor: parent_destroy };
        wr::<u8>(this, SB_VALUE_ENGAGED, 0);
        if rd::<u8>(from, SB_VALUE_ENGAGED) != 0 {
            std_string_from_bytes(this.add(SB_VALUE), s_bytes(from.add(SB_VALUE)));
            wr::<u8>(this, SB_VALUE_ENGAGED, 1);
        }
        g.disarm();
        wr::<u8>(this, SB_LEAF_ENGAGED, 0);
        wr(this, SB_STRING_VALUE, sd_of_opt_string(this));
        wr::<u8>(this, SB_IS_STRING_ENUM, rd::<u8>(from, SB_IS_STRING_ENUM));
        wr::<usize>(this, SB_END_S, 0);
        wr::<usize>(this, SB_LEAF_START, 0);
        wr::<usize>(this, SB_LEAF_END, 0);
        opt_ie_copy_construct(ie(this), ie(from.cast_mut()));
        wr(this, 0, string_node_equal_base_vptr());
    }
}

/// `m_leaf.reset()` (and the leaf part of `~StringNodeBase`).
///
/// # Safety
///
/// `this` points to a live `StringNodeBase`.
pub(crate) unsafe fn leaf_reset(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<u8>(this, SB_LEAF_ENGAGED) != 0 {
            wr::<u8>(this, SB_LEAF_ENGAGED, 0);
            crate::array_string::rtti::dtor_d1(leaf(this));
        }
    }
}

/// `~StringNodeEqualBase()` / `~StringNodeBase()` / `~ParentNode()`.
///
/// # Safety
///
/// `this` points to a live `StringNodeEqualBase`, which is dead afterwards.
unsafe fn equal_base_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        opt_ie_destroy(ie(this));
        leaf_reset(this);
        if rd::<u8>(this, SB_VALUE_ENGAGED) != 0 {
            wr::<u8>(this, SB_VALUE_ENGAGED, 0);
            std_string_dispose(this.add(SB_VALUE));
        }
        parent_destroy(this);
    }
}

/// `StringNodeBase::cluster_changed()` (inline)
///
/// # Safety
///
/// `this` points to a live `StringNodeBase` whose cluster is set.
pub(crate) unsafe fn string_base_cluster_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let alloc = table_alloc(table_ptr(this));
        leaf_reset(this);
        crate::array_string::ctor_c1(leaf(this), alloc);
        wr::<u8>(this, SB_LEAF_ENGAGED, 1);
        crate::cluster::Cluster::from_ptr(cluster_of(this)).init_leaf(cond_col(this), leaf(this));
    }
}

/// `void StringNodeEqualBase::init(bool)`
///
/// # Safety
///
/// `this` points to a live `StringNodeEqualBase` whose table is set.
#[export_name = "_ZN5realm19StringNodeEqualBase4initEb"]
pub unsafe extern "C-unwind" fn string_node_equal_base_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        // StringNodeBase::init
        parent_init(this, will_query_ranges);
        wr::<usize>(this, PN_PROBES, 0);
        wr::<usize>(this, PN_MATCHES, 0);
        wr::<usize>(this, SB_END_S, 0);
        wr::<usize>(this, SB_LEAF_START, 0);
        wr::<usize>(this, SB_LEAF_END, 0);

        let uses_index = v_has_search_index(this);
        let dt = if rd::<u8>(this, SB_IS_STRING_ENUM) != 0 {
            1.0
        } else if uses_index {
            0.0
        } else {
            10.0
        };
        wr::<f64>(this, PN_DT, dt);
        if uses_index {
            opt_ie_assign_default(ie(this));
            let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(this, VS_SEARCH_INDEX_INIT));
            f(this);
        }
    }
}

/// `size_t StringNodeEqualBase::find_first_local(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `StringNodeEqualBase` whose cluster is set, and
/// `start <= end` lie within the cluster.
#[export_name = "_ZN5realm19StringNodeEqualBase16find_first_localEmm"]
pub unsafe extern "C-unwind" fn string_node_equal_base_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if opt_ie_engaged(ie(this)) {
            return index_evaluator_do_search_index(ie(this), cluster_of(this), start, end);
        }
        let f: unsafe extern "C-unwind" fn(*mut u8, usize, usize) -> usize =
            core::mem::transmute(vfn(this, VS_FIND_FIRST_LOCAL_IMPL));
        f(this, start, end)
    }
}

/// `bool StringNodeEqualBase::has_search_index() const`
///
/// # Safety
///
/// `this` points to a live `StringNodeEqualBase`.
#[export_name = "_ZNK5realm19StringNodeEqualBase16has_search_indexEv"]
pub unsafe extern "C-unwind" fn string_node_equal_base_has_search_index(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        table_search_index_type(Table::from_ptr(table_ptr(this)), cond_col(this)) == INDEX_TYPE_GENERAL
    }
}

/// `void StringNodeEqualBase::cluster_changed()`
///
/// # Safety
///
/// `this` points to a live `StringNodeEqualBase` whose cluster is set.
#[export_name = "_ZN5realm19StringNodeEqualBase15cluster_changedEv"]
pub unsafe extern "C-unwind" fn string_node_equal_base_cluster_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if !opt_ie_engaged(ie(this)) {
            string_base_cluster_changed(this);
        }
    }
}

/// `const IndexEvaluator* StringNodeEqualBase::index_based_keys()`
///
/// # Safety
///
/// `this` points to a live `StringNodeEqualBase`.
#[export_name = "_ZN5realm19StringNodeEqualBase16index_based_keysEv"]
pub unsafe extern "C" fn string_node_equal_base_index_based_keys(this: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        opt_ie_ptr(ie(this))
    }
}

/// `std::string StringNodeEqualBase::describe_condition() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`.
#[export_name = "_ZNK5realm19StringNodeEqualBase18describe_conditionB5cxx11Ev"]
pub unsafe extern "C-unwind" fn string_node_equal_base_describe_condition(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"==");
        ret
    }
}

// ---------------------------------------------------------------------------
// StringNode<Equal>
// ---------------------------------------------------------------------------

#[inline]
fn needles(this: *mut u8) -> Needles {
    Needles(this.wrapping_add(EQ_NEEDLES))
}
#[inline]
fn needle_storage(this: *mut u8) -> *mut CxxVec<8> {
    this.wrapping_add(EQ_STORAGE).cast()
}

/// Member destruction of `StringNode<Equal>` (everything but the base).
///
/// # Safety
///
/// `this` points to a live `StringNode<Equal>`, whose own members are dead
/// afterwards.
unsafe fn equal_members_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        storage_destroy(needle_storage(this));
        needles(this).destroy();
    }
}
/// # Safety
///
/// `this` points to a live `StringNode<Equal>`, which is dead afterwards.
unsafe fn equal_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, string_node_equal_vptr());
        equal_members_destroy(this);
        equal_base_destroy(this);
    }
}
/// # Safety
///
/// `this` points to a `StringNode<Equal>` whose members and base are built,
/// which is dead afterwards.
unsafe fn equal_destroy_partial(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_members_destroy(this);
        equal_base_destroy(this);
    }
}

/// `StringNode<Equal>::StringNode(ColKey col, const Mixed* begin, const Mixed* end)`
///
/// # Safety
///
/// `this` is uninitialized storage for a `StringNode<Equal>`; `[begin, end)` is
/// a range of live `Mixed` values.
unsafe fn equal_construct_list(this: *mut u8, col: i64, begin: *const Mixed, end: *const Mixed) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_base_construct(this, sd_null(), col);
        needles(this).construct();
        *needle_storage(this) = CxxVec::new();
        wr(this, 0, string_node_equal_vptr());
        let g = CtorGuard { this, dtor: equal_destroy_partial };

        opt_ie_reset(ie(this));
        let mut it = begin;
        while it != end {
            let m = &*it;
            if m.m_type == 0 {
                needles(this).emplace_null();
            } else if m.m_type == L::DataType_String as u32 + 1 {
                let s = StringData { data: m.w[0] as *const u8, size: m.w[1] as usize };
                let arr = storage_push(needle_storage(this), s.size + 1);
                if s.size != 0 {
                    core::ptr::copy_nonoverlapping(s.data, arr, s.size);
                }
                *arr.add(s.size) = 0;
                needles(this).insert(StringData { data: arr, size: s.size });
            }
            it = it.add(1);
        }
        if needles(this).len() == 0 {
            let msg = b"No string arguments in query";
            let pe = crate::cxx::PendingException::new(L::Exception_SIZE);
            crate::exceptions::invalid_argument_msg_c1(pe.ptr(), msg.len(), msg.as_ptr());
            pe.throw(crate::exceptions::InvalidArgument::TI.as_ptr().cast(), crate::exceptions::InvalidArgument::d1);
        }
        g.disarm();
    }
}

/// # Safety
///
/// As for `equal_construct_list`.
#[export_name = "_ZN5realm10StringNodeINS_5EqualEEC2ENS_6ColKeyEPKNS_5MixedES6_"]
pub unsafe extern "C-unwind" fn string_node_equal_c2(this: *mut u8, col: i64, begin: *const Mixed, end: *const Mixed) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_construct_list(this, col, begin, end)
    }
}
/// # Safety
///
/// As for `equal_construct_list`.
#[export_name = "_ZN5realm10StringNodeINS_5EqualEEC1ENS_6ColKeyEPKNS_5MixedES6_"]
pub unsafe extern "C-unwind" fn string_node_equal_c1(this: *mut u8, col: i64, begin: *const Mixed, end: *const Mixed) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_construct_list(this, col, begin, end)
    }
}

/// `StringNode<Equal>(const StringNode& from)` (header inline): every needle
/// gets its own copy (no terminating zero this time).
///
/// # Safety
///
/// `this` is uninitialized storage for a `StringNode<Equal>`; `from` points to
/// a live one.
unsafe fn equal_copy_construct(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_base_copy_construct(this, from);
        needles(this).construct();
        *needle_storage(this) = CxxVec::new();
        wr(this, 0, string_node_equal_vptr());
        let g = CtorGuard { this, dtor: equal_destroy_partial };
        let src = needles(from.cast_mut());
        let mut n = src.first();
        while !n.is_null() {
            let needle = Needles::value(n);
            if needle.data.is_null() {
                needles(this).emplace_null();
            } else {
                let copy = store_copy(needle_storage(this), needle, needle.size);
                needles(this).insert(copy);
            }
            n = Needles::next(n);
        }
        g.disarm();
    }
}

/// `std::unique_ptr<ParentNode> StringNode<Equal>::clone() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<ParentNode>`; `this` points
/// to a live `StringNode<Equal>`.
#[export_name = "_ZNK5realm10StringNodeINS_5EqualEE5cloneEv"]
pub unsafe extern "C-unwind" fn string_node_equal_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(EQ_SIZE);
        let hg = HeapGuard(p, EQ_SIZE);
        equal_copy_construct(p, this);
        core::mem::forget(hg);
        *ret = p;
        ret
    }
}

/// `void StringNode<Equal>::_search_index_init()`
///
/// # Safety
///
/// `this` points to a live `StringNode<Equal>` whose table is set.
#[export_name = "_ZN5realm10StringNodeINS_5EqualEE18_search_index_initEv"]
pub unsafe extern "C-unwind" fn string_node_equal_search_index_init(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if needles(this).len() != 0 {
            opt_ie_reset(ie(this));
            return;
        }
        let index = table_get_search_index(Table::from_ptr(table_ptr(this)), cond_col(this));
        index_evaluator_init(ie(this), index, mixed_from_string(string_value(this)));
    }
}

/// `Mixed(StringData)`: null for a null string.
pub(crate) fn mixed_from_string(s: StringData) -> Mixed {
    if s.data.is_null() {
        Mixed { m_type: 0, _pad: 0, w: [0; 2] }
    } else {
        Mixed { m_type: L::DataType_String as u32 + 1, _pad: 0, w: [s.data as u64, s.size as u64] }
    }
}

/// `bool StringNode<Equal>::do_consume_condition(ParentNode& node)`
///
/// # Safety
///
/// `this` and `other` point to live `StringNode<Equal>`s (the caller checks
/// the condition type first).
#[export_name = "_ZN5realm10StringNodeINS_5EqualEE20do_consume_conditionERNS_10ParentNodeE"]
pub unsafe extern "C-unwind" fn string_node_equal_do_consume_condition(this: *mut u8, other: *mut u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        opt_ie_reset(ie(this));
        let set = needles(this);
        if set.len() == 0 {
            set.insert(string_value(this));
        }
        let add_string = |s: StringData| {
            if !set.contains(s) {
                if s.size != 0 {
                    let copy = store_copy(needle_storage(this), s, s.size);
                    set.insert(copy);
                } else {
                    set.insert(s);
                }
            }
        };
        let theirs = needles(other);
        if theirs.len() != 0 {
            let mut n = theirs.first();
            while !n.is_null() {
                add_string(Needles::value(n));
                n = Needles::next(n);
            }
        } else {
            add_string(string_value(other));
        }
        true
    }
}

/// `size_t StringNode<Equal>::_find_first_local(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `StringNode<Equal>` whose cluster is set, and
/// `start <= end` lie within the cluster.
#[export_name = "_ZN5realm10StringNodeINS_5EqualEE17_find_first_localEmm"]
pub unsafe extern "C-unwind" fn string_node_equal_find_first_local_impl(this: *mut u8, start: usize, mut end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let lf = leaf(this);
        let set = needles(this);
        if set.len() == 0 {
            return crate::array_string::find_first(lf, string_value(this), start, end);
        }
        if end == NPOS {
            end = crate::array_string::size(lf);
        }
        // find_first_haystack<20>
        if set.len() < 20 {
            for i in start..end {
                let element = crate::array_string::get(lf, i);
                let mut n = set.first();
                while !n.is_null() {
                    if sd_eq(Needles::value(n), element) {
                        return i;
                    }
                    n = Needles::next(n);
                }
            }
        } else {
            for i in start..end {
                let element = crate::array_string::get(lf, i);
                if set.contains(element) {
                    return i;
                }
            }
        }
        NPOS
    }
}

pub(crate) use crate::types::Printable;
impl Printable {
    /// # Safety
    ///
    /// `s` points to a live `std::string` that outlives the `Printable`.
    pub(crate) unsafe fn std_string(s: *const u8) -> Self {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            Self::str(crate::serializer::s_ptr(s), crate::serializer::s_len(s))
        }
    }
}

/// `util::format(fmt, {args...})` into the uninitialized `ret`.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `fmt` is a format
/// string whose `%N` all name entries of `args`, and every payload an entry
/// borrows stays valid for the call.
pub(crate) unsafe fn util_format(ret: *mut u8, fmt: &core::ffi::CStr, args: &[Printable]) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        crate::to_string::format(ret, fmt.as_ptr().cast(), args.as_ptr().cast(), args.len());
    }
}

/// `std::string StringNode<Equal>::describe(SerialisationState&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to a live
/// `StringNode<Equal>`; `state` to a live `SerialisationState`.
#[export_name = "_ZNK5realm10StringNodeINS_5EqualEE8describeB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn string_node_equal_describe(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let set = needles(this.cast_mut());
        if set.len() == 0 {
            // StringNodeEqualBase::describe == StringNodeBase::describe
            return string_node_base_describe(ret, this, state);
        }
        let mut list_contents = LocalString::new();
        crate::serializer::s_init_empty(list_contents.ptr());
        let _lg = StringGuard(list_contents.ptr());
        let mut is_first = true;
        let mut n = set.first();
        while !n.is_null() {
            let it = Needles::value(n);
            let mut pv = LocalString::new();
            crate::serializer::print_value_string(pv.ptr(), it.data, it.size);
            let pg = StringGuard(pv.ptr());
            let sep: &[u8] = if is_first { b"" } else { b", " };
            let args = [Printable::str(sep.as_ptr(), sep.len()), Printable::std_string(pv.ptr())];
            let mut f = LocalString::new();
            util_format(f.ptr(), c"%1%2", &args);
            let fg = StringGuard(f.ptr());
            s_append(list_contents.ptr(), s_bytes(f.ptr()));
            drop(fg);
            drop(pg);
            is_first = false;
            n = Needles::next(n);
        }
        let mut col_descr = LocalString::new();
        crate::serializer::describe_column(col_descr.ptr(), state, rd(this, PN_TABLE), cond_col(this));
        let _cg = StringGuard(col_descr.ptr());
        let args = [Printable::std_string(col_descr.ptr()), Printable::std_string(list_contents.ptr())];
        util_format(ret, c"%1 IN {%2}", &args);
        ret
    }
}

/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to a live
/// `StringNodeBase`; `state` to a live `SerialisationState`.
unsafe fn string_node_base_describe(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        string_node_base_describe_ext(ret, this, state)
    }
}

/// # Safety
///
/// `this` points to a live `StringNode<Equal>`, which is dead afterwards.
#[export_name = "_ZN5realm10StringNodeINS_5EqualEED2Ev"]
pub unsafe extern "C" fn string_node_equal_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `StringNode<Equal>`, which is dead afterwards.
#[export_name = "_ZN5realm10StringNodeINS_5EqualEED1Ev"]
pub unsafe extern "C" fn string_node_equal_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `StringNode<Equal>`, which is destroyed and freed.
#[export_name = "_ZN5realm10StringNodeINS_5EqualEED0Ev"]
pub unsafe extern "C" fn string_node_equal_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_destroy(this);
        operator_delete(this, EQ_SIZE);
    }
}

// ---------------------------------------------------------------------------
// StringNode<EqualIns>
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `StringNode<EqualIns>`, whose own members are dead
/// afterwards.
unsafe fn ins_members_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*(this.add(EI_STORAGE) as *mut CxxVec<8>)).free_storage();
        std_string_dispose(this.add(EI_LCASE));
        std_string_dispose(this.add(EI_UCASE));
        (*(this.add(EI_INDEX_MATCHES) as *mut CxxVec<8>)).free_storage();
    }
}
/// # Safety
///
/// `this` points to a live `StringNode<EqualIns>`, which is dead afterwards.
unsafe fn ins_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, string_node_equal_ins_vptr());
        ins_members_destroy(this);
        equal_base_destroy(this);
    }
}

/// `StringNode<EqualIns>(const StringNode& from)` (header inline)
///
/// # Safety
///
/// `this` is uninitialized storage for a `StringNode<EqualIns>`; `from` points
/// to a live one.
unsafe fn ins_copy_construct(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_base_copy_construct(this, from);
        let g = CtorGuard { this, dtor: equal_base_destroy };
        *(this.add(EI_INDEX_MATCHES) as *mut CxxVec<8>) = CxxVec::new();
        std_string_from_bytes(this.add(EI_UCASE), s_bytes(from.add(EI_UCASE)));
        let g2 = StringGuard(this.add(EI_UCASE));
        std_string_from_bytes(this.add(EI_LCASE), s_bytes(from.add(EI_LCASE)));
        core::mem::forget(g2);
        g.disarm();
        *(this.add(EI_STORAGE) as *mut CxxVec<8>) = CxxVec::new();
        wr(this, 0, string_node_equal_ins_vptr());
    }
}

/// `std::unique_ptr<ParentNode> StringNode<EqualIns>::clone() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<ParentNode>`; `this` points
/// to a live `StringNode<EqualIns>`.
#[export_name = "_ZNK5realm10StringNodeINS_8EqualInsEE5cloneEv"]
pub unsafe extern "C-unwind" fn string_node_equal_ins_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(EI_SIZE);
        let hg = HeapGuard(p, EI_SIZE);
        ins_copy_construct(p, this);
        core::mem::forget(hg);
        *ret = p;
        ret
    }
}

/// `std::string StringNode<EqualIns>::describe_condition() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`.
#[export_name = "_ZNK5realm10StringNodeINS_8EqualInsEE18describe_conditionB5cxx11Ev"]
pub unsafe extern "C-unwind" fn string_node_equal_ins_describe_condition(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"==[c]");
        ret
    }
}

/// `index->find_all(result, value, case_insensitive)` (virtual)
///
/// # Safety
///
/// `index` points to a live `SearchIndex`; `result` to a live
/// `std::vector<ObjKey>`; a string or binary `value` points to live bytes.
pub(crate) unsafe fn search_index_find_all(index: *mut u8, result: *mut CxxVec<8>, value: Mixed, case_insensitive: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*const u8, *mut CxxVec<8>, Mixed, bool) =
            core::mem::transmute(vfn(index, L::SearchIndex_find_all_VSLOT));
        f(index, result, value, case_insensitive)
    }
}

/// `void StringNode<EqualIns>::_search_index_init()`
///
/// # Safety
///
/// `this` points to a live `StringNode<EqualIns>` whose table is set.
#[export_name = "_ZN5realm10StringNodeINS_8EqualInsEE18_search_index_initEv"]
pub unsafe extern "C-unwind" fn string_node_equal_ins_search_index_init(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = const_table_ref_arrow(this.add(PN_TABLE).cast());
        let index = table_get_search_index(Table::from_ptr(t), cond_col(this));
        let matches = this.add(EI_INDEX_MATCHES) as *mut CxxVec<8>;
        (*matches).end = (*matches).begin;
        search_index_find_all(index, matches, mixed_from_string(string_value(this)), true);
        index_evaluator_init_storage(ie(this), matches.cast());
    }
}

/// `EqualIns()(v1, v1_upper, v1_lower, v2)`
///
/// # Safety
///
/// `v1` and `v2` are each a `StringData` that is null with size 0 or points to `size` readable bytes; `upper` and `lower` point to
/// `v1.size` readable bytes each.
pub(crate) unsafe fn equal_ins(v1: StringData, upper: *const u8, lower: *const u8, v2: StringData) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if v1.data.is_null() != v2.data.is_null() {
            return false;
        }
        v1.size == v2.size && crate::unicode::equal_case_fold(sdv(v2), upper, lower)
    }
}

/// `size_t StringNode<EqualIns>::_find_first_local(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `StringNode<EqualIns>` whose cluster is set, and
/// `start <= end` lie within the cluster.
#[export_name = "_ZN5realm10StringNodeINS_8EqualInsEE17_find_first_localEmm"]
pub unsafe extern "C-unwind" fn string_node_equal_ins_find_first_local_impl(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = string_value(this);
        let upper = crate::serializer::s_ptr(this.add(EI_UCASE));
        let lower = crate::serializer::s_ptr(this.add(EI_LCASE));
        for s in start..end {
            let t = crate::array_string::get(leaf(this), s);
            if equal_ins(v, upper, lower, t) {
                return s;
            }
        }
        NPOS
    }
}

/// # Safety
///
/// `this` points to a live `StringNode<EqualIns>`, which is dead afterwards.
#[export_name = "_ZN5realm10StringNodeINS_8EqualInsEED2Ev"]
pub unsafe extern "C" fn string_node_equal_ins_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ins_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `StringNode<EqualIns>`, which is dead afterwards.
#[export_name = "_ZN5realm10StringNodeINS_8EqualInsEED1Ev"]
pub unsafe extern "C" fn string_node_equal_ins_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ins_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `StringNode<EqualIns>`, which is destroyed and freed.
#[export_name = "_ZN5realm10StringNodeINS_8EqualInsEED0Ev"]
pub unsafe extern "C" fn string_node_equal_ins_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ins_destroy(this);
        operator_delete(this, EI_SIZE);
    }
}

// ---------------------------------------------------------------------------
// LinkMap (default/copy construction, destruction)
// ---------------------------------------------------------------------------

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
        link_map_leaf_destroy(p);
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

// ---------------------------------------------------------------------------
// StringNodeFulltext
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `StringNodeFulltext`.
#[inline]
unsafe fn link_map(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, FT_LINK_MAP)
    }
}

/// # Safety
///
/// `this` points to a live `StringNodeFulltext`, whose own members are dead
/// afterwards.
unsafe fn fulltext_members_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let lm = link_map(this);
        if !lm.is_null() {
            link_map_delete(lm);
        }
        (*(this.add(FT_INDEX_MATCHES) as *mut CxxVec<8>)).free_storage();
    }
}
/// # Safety
///
/// `this` points to a live `StringNodeFulltext`, which is dead afterwards.
unsafe fn fulltext_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, string_node_fulltext_vptr());
        fulltext_members_destroy(this);
        equal_base_destroy(this);
    }
}
/// # Safety
///
/// `this` points to a `StringNodeFulltext` whose members and base are built,
/// which is dead afterwards.
unsafe fn fulltext_destroy_partial(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        fulltext_members_destroy(this);
        equal_base_destroy(this);
    }
}

/// `StringNodeFulltext(StringData v, ColKey column, std::unique_ptr<LinkMap> lm)`
///
/// # Safety
///
/// `this` is uninitialized storage for a `StringNodeFulltext`; `v` is
/// a `StringData` that is null with size 0 or points to `size` readable bytes; `lm` points to an owned `LinkMap` pointer (or null), which
/// it takes over.
unsafe fn fulltext_construct(this: *mut u8, v: StringData, column: i64, lm: *mut *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_base_construct(this, v, column);
        *(this.add(FT_INDEX_MATCHES) as *mut CxxVec<8>) = CxxVec::new();
        wr::<*mut u8>(this, FT_LINK_MAP, *lm);
        *lm = core::ptr::null_mut();
        wr(this, 0, string_node_fulltext_vptr());
        if link_map(this).is_null() {
            let g = CtorGuard { this, dtor: fulltext_destroy_partial };
            let p = operator_new(LM_SIZE);
            link_map_default(p);
            wr::<*mut u8>(this, FT_LINK_MAP, p);
            g.disarm();
        }
    }
}

/// # Safety
///
/// As for `fulltext_construct`.
#[export_name = "_ZN5realm18StringNodeFulltextC2ENS_10StringDataENS_6ColKeyESt10unique_ptrINS_7LinkMapESt14default_deleteIS4_EE"]
pub unsafe extern "C-unwind" fn string_node_fulltext_c2(this: *mut u8, v: StringData, column: i64, lm: *mut *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        fulltext_construct(this, v, column, lm)
    }
}
/// # Safety
///
/// As for `fulltext_construct`.
#[export_name = "_ZN5realm18StringNodeFulltextC1ENS_10StringDataENS_6ColKeyESt10unique_ptrINS_7LinkMapESt14default_deleteIS4_EE"]
pub unsafe extern "C-unwind" fn string_node_fulltext_c1(this: *mut u8, v: StringData, column: i64, lm: *mut *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        fulltext_construct(this, v, column, lm)
    }
}

/// `StringNodeFulltext(const StringNodeFulltext& other)`
///
/// # Safety
///
/// `this` is uninitialized storage for a `StringNodeFulltext`; `other` points
/// to a live one.
unsafe fn fulltext_copy_construct(this: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_base_copy_construct(this, other);
        *(this.add(FT_INDEX_MATCHES) as *mut CxxVec<8>) = CxxVec::new();
        wr::<*mut u8>(this, FT_LINK_MAP, core::ptr::null_mut());
        wr(this, 0, string_node_fulltext_vptr());
        let g = CtorGuard { this, dtor: fulltext_destroy_partial };
        let p = operator_new(LM_SIZE);
        let hg = HeapGuard(p, LM_SIZE);
        link_map_copy(p, link_map(other));
        core::mem::forget(hg);
        // m_link_map = std::move(tmp): the previous (null) map is deleted.
        let old = link_map(this);
        wr::<*mut u8>(this, FT_LINK_MAP, p);
        if !old.is_null() {
            link_map_delete(old);
        }
        g.disarm();
    }
}

/// # Safety
///
/// As for `fulltext_copy_construct`.
#[export_name = "_ZN5realm18StringNodeFulltextC2ERKS0_"]
pub unsafe extern "C-unwind" fn string_node_fulltext_copy_c2(this: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        fulltext_copy_construct(this, other)
    }
}
/// # Safety
///
/// As for `fulltext_copy_construct`.
#[export_name = "_ZN5realm18StringNodeFulltextC1ERKS0_"]
pub unsafe extern "C-unwind" fn string_node_fulltext_copy_c1(this: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        fulltext_copy_construct(this, other)
    }
}

/// `std::unique_ptr<ParentNode> StringNodeFulltext::clone() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<ParentNode>`; `this`
/// points to a live `StringNodeFulltext`.
#[export_name = "_ZNK5realm18StringNodeFulltext5cloneEv"]
pub unsafe extern "C-unwind" fn string_node_fulltext_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(FT_SIZE);
        let hg = HeapGuard(p, FT_SIZE);
        fulltext_copy_construct(p, this);
        core::mem::forget(hg);
        *ret = p;
        ret
    }
}

/// `void StringNodeFulltext::table_changed()`
///
/// # Safety
///
/// `this` points to a live `StringNodeFulltext` whose table is set.
#[export_name = "_ZN5realm18StringNodeFulltext13table_changedEv"]
pub unsafe extern "C-unwind" fn string_node_fulltext_table_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // StringNodeBase::table_changed
        wr::<u8>(this, SB_IS_STRING_ENUM, table_is_enumerated(Table::from_ptr(table_ptr(this)), cond_col(this)) as u8);
        link_map_set_base_table(link_map(this), table_ref(this));
    }
}

/// `bool StringNodeFulltext::has_search_index() const`
#[export_name = "_ZNK5realm18StringNodeFulltext16has_search_indexEv"]
pub extern "C" fn string_node_fulltext_has_search_index(_this: *const u8) -> bool {
    true
}

/// `std::string StringNodeFulltext::describe_condition() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`.
#[export_name = "_ZNK5realm18StringNodeFulltext18describe_conditionB5cxx11Ev"]
pub unsafe extern "C-unwind" fn string_node_fulltext_describe_condition(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"FULLTEXT");
        ret
    }
}

/// `size_t StringNodeFulltext::_find_first_local(size_t, size_t)`:
/// `REALM_UNREACHABLE()` (query_engine.hpp:2108).
#[export_name = "_ZN5realm18StringNodeFulltext17_find_first_localEmm"]
pub extern "C-unwind" fn string_node_fulltext_find_first_local_impl(_this: *mut u8, _s: usize, _e: usize) -> usize {
    static HPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/query_engine.hpp\0").as_bytes();
    let mut list = [0usize, 0usize];
    // SAFETY: the message and file name are NUL-terminated; `list` is an
    // empty argument list.
    unsafe { util_terminate(c"Unreachable code".as_ptr().cast(), HPP.as_ptr(), 2108, &mut list) }
}

/// `void StringNodeFulltext::_search_index_init()`
///
/// # Safety
///
/// `this` points to a live `StringNodeFulltext` whose table is set.
#[export_name = "_ZN5realm18StringNodeFulltext18_search_index_initEv"]
pub unsafe extern "C-unwind" fn string_node_fulltext_search_index_init(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let lm = link_map(this);
        let target = const_table_ref_arrow(link_map_target_table(lm).cast());
        let index = table_get_string_index(Table::from_ptr(target), cond_col(this));
        let matches = this.add(FT_INDEX_MATCHES) as *mut CxxVec<8>;
        (*matches).end = (*matches).begin;
        crate::index_string::fulltext::find_all_fulltext(index.cast(), matches.cast(), string_value(this));

        if (*(lm.add(LM_KEYS) as *const CxxVec<ECK_SIZE>)).len() != 0 {
            let mut tmp = KeySet::new();
            tmp.init();
            let n = (*matches).len();
            for i in 0..n {
                let k: i64 = rd((*matches).begin, i * 8);
                let mut keys = OwnedVec(CxxVec::new());
                link_map_get_origin_objkeys(&mut keys.0, lm, k, 0);
                for j in 0..keys.0.len() {
                    tmp.insert_hint_end(rd(keys.0.begin, j * 8));
                }
            }
            let mut node = tmp.leftmost();
            (*matches).assign_from(tmp.count, |dst| {
                wr::<i64>(dst, 0, rd(node, RB_VALUE));
                node = rb_tree_increment(node);
            });
        }
        opt_ie_assign_default(ie(this));
        index_evaluator_init_storage(ie(this), matches.cast());
    }
}

/// A `std::vector<ObjKey>` local (freed on scope exit).
struct OwnedVec(CxxVec<8>);
impl Drop for OwnedVec {
    fn drop(&mut self) {
        // SAFETY: the vector's buffer, if any, came from `operator new`.
        unsafe { self.0.free_storage() }
    }
}

/// `std::set<ObjKey>` local: header node (color, parent, left, right), count.
const RB_PARENT: usize = 8;
const RB_LEFT: usize = 16;
const RB_RIGHT: usize = 24;
const RB_VALUE: usize = 32;
const RB_NODE_SIZE: usize = 40;

struct KeySet {
    header: [u64; 4],
    count: usize,
}
impl KeySet {
    /// An empty set. Call `init` once the value is at its final place on
    /// the stack: the header's left/right point at the header itself, so it
    /// must not move after that (the upstream set is a stack local too).
    fn new() -> KeySet {
        KeySet { header: [0; 4], count: 0 }
    }
    fn init(&mut self) {
        let h = self.header.as_mut_ptr() as u64;
        self.header[2] = h;
        self.header[3] = h;
    }
    fn hdr(&mut self) -> *mut u8 {
        self.header.as_mut_ptr().cast()
    }
    fn leftmost(&mut self) -> *mut u8 {
        // SAFETY: `RB_LEFT` lies inside the set's own header.
        unsafe { rd(self.hdr(), RB_LEFT) }
    }
    /// `_M_insert_unique_(end(), k)` (what `insert(first, last)` does per
    /// element): try after the rightmost node, else a full descent.
    ///
    /// # Safety
    ///
    /// `init` has been called and the set has not moved since.
    unsafe fn insert_hint_end(&mut self, k: i64) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let h = self.hdr();
            let (x, p): (*mut u8, *mut u8);
            let rightmost: *mut u8 = rd(h, RB_RIGHT);
            if self.count > 0 && rd::<i64>(rightmost, RB_VALUE) < k {
                x = core::ptr::null_mut();
                p = rightmost;
            } else {
                // _M_get_insert_unique_pos(k)
                let mut xx: *mut u8 = rd(h, RB_PARENT);
                let mut y = h;
                let mut comp = true;
                while !xx.is_null() {
                    y = xx;
                    comp = k < rd::<i64>(xx, RB_VALUE);
                    xx = if comp { rd(xx, RB_LEFT) } else { rd(xx, RB_RIGHT) };
                }
                let mut j = y;
                if comp {
                    if j == rd::<*mut u8>(h, RB_LEFT) {
                        self.insert_node(core::ptr::null_mut(), y, k);
                        return;
                    }
                    j = rb_tree_decrement(j);
                }
                if rd::<i64>(j, RB_VALUE) < k {
                    x = core::ptr::null_mut();
                    p = y;
                } else {
                    return; // already present
                }
            }
            self.insert_node(x, p, k);
        }
    }
    /// `_M_insert_(x, p, v)`
    ///
    /// # Safety
    ///
    /// `init` has been called and the set has not moved since; `p` is the
    /// parent `x` (null or not) was found under.
    unsafe fn insert_node(&mut self, x: *mut u8, p: *mut u8, k: i64) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let h = self.hdr();
            let insert_left = !x.is_null() || p == h || k < rd::<i64>(p, RB_VALUE);
            let z = operator_new(RB_NODE_SIZE);
            wr::<i64>(z, RB_VALUE, k);
            rb_tree_insert_and_rebalance(insert_left, z, p, h);
            self.count += 1;
        }
    }
}
impl Drop for KeySet {
    fn drop(&mut self) {
        // _M_erase(root): post-order free.
        /// # Safety
        ///
        /// `x` is null or the root of a subtree of nodes this set allocated.
        unsafe fn erase(mut x: *mut u8) {
            // SAFETY: the caller's contract (see `# Safety`).
            unsafe {
                while !x.is_null() {
                    erase(rd(x, RB_RIGHT));
                    let y: *mut u8 = rd(x, RB_LEFT);
                    operator_delete(x, RB_NODE_SIZE);
                    x = y;
                }
            }
        }
        // SAFETY: the root is null or a subtree of nodes this set allocated.
        unsafe { erase(rd(self.hdr(), RB_PARENT)) }
    }
}

/// # Safety
///
/// `this` points to a live `StringNodeFulltext`, which is dead afterwards.
#[export_name = "_ZN5realm18StringNodeFulltextD2Ev"]
pub unsafe extern "C" fn string_node_fulltext_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        fulltext_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `StringNodeFulltext`, which is dead afterwards.
#[export_name = "_ZN5realm18StringNodeFulltextD1Ev"]
pub unsafe extern "C" fn string_node_fulltext_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        fulltext_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `StringNodeFulltext`, which is destroyed and freed.
#[export_name = "_ZN5realm18StringNodeFulltextD0Ev"]
pub unsafe extern "C" fn string_node_fulltext_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        fulltext_destroy(this);
        operator_delete(this, FT_SIZE);
    }
}

/// `util::format(fmt, {printables...})` from raw `Printable` storage.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `values` points to `n`
/// `Printable`s that every `%N` of `fmt` names, and every payload they borrow
/// stays valid for the call.
pub(crate) unsafe fn util_format_printables(ret: *mut u8, fmt: &core::ffi::CStr, values: *const u8, n: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        crate::to_string::format(ret, fmt.as_ptr().cast(), values.cast(), n);
    }
}

/// Destroys `LinkMap::m_leaf`'s engaged alternative.
///
/// # Safety
///
/// `p` points to a live `LinkMap`.
pub(crate) unsafe fn link_map_leaf_destroy(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        match rd::<u32>(p, LM_LEAF_INDEX) {
            // ArrayKey, ArrayList, ArrayBacklink: ArrayPayload first.
            1 | 3 | 4 => array_payload_d2(p.add(LM_LEAF)),
            // ArrayInteger: ArrayPayload after the Array base.
            2 => array_payload_d2(p.add(LM_LEAF + L::Array_SIZE)),
            _ => {}
        }
    }
}

/// `new StringNode<Equal>(StringData v, ColKey column)` (header inline).
///
/// # Safety
///
/// `v` is a `StringData` that is null with size 0 or points to `size` readable bytes.
pub(crate) unsafe fn new_string_node_equal(v: StringData, column: i64) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(EQ_SIZE);
        let hg = HeapGuard(p, EQ_SIZE);
        equal_base_construct(p, v, column);
        needles(p).construct();
        *needle_storage(p) = CxxVec::new();
        wr(p, 0, string_node_equal_vptr());
        core::mem::forget(hg);
        p
    }
}

/// `new StringNode<EqualIns>(StringData v, ColKey column)` (header inline):
/// the case-mapped needles, or `InvalidQueryError("Malformed UTF-8: ...")`.
///
/// # Safety
///
/// `v` is a `StringData` that is null with size 0 or points to `size` readable bytes.
pub(crate) unsafe fn new_string_node_equal_ins(v: StringData, column: i64) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(EI_SIZE);
        let hg = HeapGuard(p, EI_SIZE);
        equal_base_construct(p, v, column);
        *(p.add(EI_INDEX_MATCHES) as *mut CxxVec<8>) = CxxVec::new();
        crate::serializer::s_init_empty(p.add(EI_UCASE));
        crate::serializer::s_init_empty(p.add(EI_LCASE));
        *(p.add(EI_STORAGE) as *mut CxxVec<8>) = CxxVec::new();
        wr(p, 0, string_node_equal_ins_vptr());
        let g = CtorGuard { this: p, dtor: |q| {
            ins_members_destroy(q);
            equal_base_destroy(q);
        } };
        crate::query::strings::take_case_maps(p, v, EI_UCASE, EI_LCASE, super::mixed::throw_malformed_utf8);
        g.disarm();
        core::mem::forget(hg);
        p
    }
}
pub(crate) const STRING_NODE_EQUAL_SIZE: usize = EQ_SIZE;
