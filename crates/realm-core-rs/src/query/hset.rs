//! libstdc++ 13 `std::unordered_set<K>` (`_Hashtable`, hash not cached) for
//! the needle sets of query.cpp's nodes: `int64_t`, `optional<int64_t>`,
//! `optional<ObjectId>` and `optional<UUID>`.
//!
//! Every hash used here is a "fast" hash (`__is_fast_hash` is true and the
//! call is `noexcept`), so nodes do not cache the hash code and the
//! small-size linear lookup only ever applies to an empty set. Node
//! allocation, bucket allocation and the rehash policy (the out-of-line
//! `_Prime_rehash_policy::_M_need_rehash`) follow the library, so heap
//! traffic and iteration order match the oracle.

use super::cond::Fixed;
use crate::cxx::{operator_delete, operator_new};

extern "C" {
    #[link_name = "_ZNKSt8__detail20_Prime_rehash_policy14_M_need_rehashEmmm"]
    fn prime_rehash_policy_need_rehash(this: *const u8, n_bkt: usize, n_elt: usize, n_ins: usize) -> NeedRehash;
}
extern "C-unwind" {
    #[link_name = "_ZSt28__throw_bad_array_new_lengthv"]
    fn throw_bad_array_new_length() -> !;
    #[link_name = "_ZSt17__throw_bad_allocv"]
    fn throw_bad_alloc() -> !;
}

#[repr(C)]
struct NeedRehash {
    first: bool,
    second: usize,
}

const HT_BUCKETS: usize = 0;
const HT_BUCKET_COUNT: usize = 8;
const HT_BEFORE_BEGIN: usize = 16;
const HT_ELEMENT_COUNT: usize = 24;
const HT_REHASH_POLICY: usize = 32;
const HT_NEXT_RESIZE: usize = 40;
const HT_SINGLE_BUCKET: usize = 48;
pub(crate) const HT_SIZE: usize = 56;
const _: () = assert!(HT_SIZE == crate::abi::layout::SetInt_SIZE && HT_SIZE == crate::abi::layout::SetOptOid_SIZE);

/// A key type: its node size and `std::hash` / `operator==`.
pub(crate) trait HKey: Copy {
    /// `sizeof(_Hash_node<K, false>)`: next pointer, then the value.
    const NODE: usize;
    fn hash(&self) -> usize;
    fn eq(&self, o: &Self) -> bool;
}
impl HKey for i64 {
    const NODE: usize = 16;
    fn hash(&self) -> usize {
        *self as usize
    }
    fn eq(&self, o: &Self) -> bool {
        self == o
    }
}
/// `std::hash<optional<T>>`: `hash<T>` of the value, or `-3333` when empty.
const NULLOPT_HASH: usize = (-3333i64) as usize;

pub(crate) use crate::types::OptI64;
impl HKey for OptI64 {
    const NODE: usize = 24;
    fn hash(&self) -> usize {
        if self.engaged {
            self.v as usize
        } else {
            NULLOPT_HASH
        }
    }
    fn eq(&self, o: &Self) -> bool {
        self.engaged == o.engaged && (!self.engaged || self.v == o.v)
    }
}

/// `std::optional<ObjectId>` / `std::optional<UUID>` (bytes, engaged flag;
/// alignment 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptFixed<const N: usize> {
    pub(crate) value: Fixed<N>,
    pub(crate) engaged: bool,
}
impl<const N: usize> OptFixed<N> {
    pub(crate) fn some(v: Fixed<N>) -> Self {
        OptFixed { value: v, engaged: true }
    }
    pub(crate) fn none() -> Self {
        OptFixed { value: Fixed([0; N]), engaged: false }
    }
}
impl<const N: usize> HKey for OptFixed<N> {
    /// 8 + 13 → 24 (`ObjectId`), 8 + 17 → 32 (`UUID`).
    const NODE: usize = (8 + N + 1).div_ceil(8) * 8;
    fn hash(&self) -> usize {
        if self.engaged {
            // ObjectId::hash() and UUID::hash() are both murmur2_or_cityhash
            // over the raw bytes.
            // SAFETY: the `N` bytes of `self.value` are readable.
            unsafe { crate::string_data::murmur2_or_cityhash(self.value.0.as_ptr(), N) }
        } else {
            NULLOPT_HASH
        }
    }
    fn eq(&self, o: &Self) -> bool {
        self.engaged == o.engaged && (!self.engaged || self.value.0 == o.value.0)
    }
}
const _: () = assert!(core::mem::size_of::<OptFixed<12>>() == 13 && core::mem::size_of::<OptFixed<16>>() == 17);
const _: () = assert!(<OptFixed<12> as HKey>::NODE == 24 && <OptFixed<16> as HKey>::NODE == 32);
const _: () = assert!(core::mem::size_of::<OptI64>() == 16);

/// Raw access to an `unordered_set<K>` at `self.0`.
pub(crate) struct HSet<K: HKey>(pub(crate) *mut u8, core::marker::PhantomData<K>);
impl<K: HKey> Clone for HSet<K> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<K: HKey> Copy for HSet<K> {}

/// # Safety
///
/// `p + off` holds a readable (maybe unaligned) `T`.
#[inline]
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::read_unaligned(p.add(off) as *const T)
    }
}
/// # Safety
///
/// `p + off` holds a writable (maybe unaligned) `T`.
#[inline]
unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::write_unaligned(p.add(off) as *mut T, v)
    }
}

impl<K: HKey> HSet<K> {
    pub(crate) fn at(p: *mut u8) -> Self {
        HSet(p, core::marker::PhantomData)
    }
    /// Default construction.
    ///
    /// # Safety
    ///
    /// `self` points to storage for an `unordered_set<K>`.
    pub(crate) unsafe fn construct(self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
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
    /// `self` points to a valid `unordered_set<K>`.
    pub(crate) unsafe fn len(self) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd(self.0, HT_ELEMENT_COUNT)
        }
    }
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`.
    unsafe fn bucket_count(self) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd(self.0, HT_BUCKET_COUNT)
        }
    }
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`.
    unsafe fn buckets(self) -> *mut *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd(self.0, HT_BUCKETS)
        }
    }
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`.
    unsafe fn before_begin(self) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            self.0.add(HT_BEFORE_BEGIN)
        }
    }
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`.
    pub(crate) unsafe fn first(self) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd(self.0, HT_BEFORE_BEGIN)
        }
    }
    /// # Safety
    ///
    /// `node` points to a live node of a set of `K`.
    #[inline]
    pub(crate) unsafe fn next(node: *const u8) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd(node, 0)
        }
    }
    /// # Safety
    ///
    /// `node` points to a live node of a set of `K`.
    #[inline]
    pub(crate) unsafe fn value(node: *const u8) -> K {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            rd(node, 8)
        }
    }
    /// The values in iteration order.
    ///
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`.
    pub(crate) unsafe fn for_each(self, mut f: impl FnMut(K)) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let mut p = self.first();
            while !p.is_null() {
                f(Self::value(p));
                p = Self::next(p);
            }
        }
    }
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`. `node` is one of its nodes.
    unsafe fn bucket_of(self, node: *const u8) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            Self::value(node).hash() % self.bucket_count()
        }
    }
    /// `_M_find_before_node(bkt, k, code)` → the matching node or null.
    ///
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`. `bkt` is less than its bucket count.
    unsafe fn find_node(self, bkt: usize, k: &K) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let prev = *self.buckets().add(bkt);
            if prev.is_null() {
                return core::ptr::null_mut();
            }
            let mut p = Self::next(prev);
            loop {
                if k.eq(&Self::value(p)) {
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
    /// `count(k)` / `find(k) != end()`.
    ///
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`.
    pub(crate) unsafe fn contains(self, k: &K) -> bool {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if self.len() == 0 {
                return false;
            }
            let bkt = k.hash() % self.bucket_count();
            !self.find_node(bkt, k).is_null()
        }
    }
    /// `_M_allocate_buckets(n)`
    ///
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`.
    unsafe fn allocate_buckets(self, n: usize) -> *mut *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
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
    /// `self` points to a valid `unordered_set<K>`. Its buckets are not used again.
    unsafe fn deallocate_buckets(self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let b = self.buckets();
            if b as *mut u8 != self.0.add(HT_SINGLE_BUCKET) {
                operator_delete(b.cast(), self.bucket_count() * 8);
            }
        }
    }
    /// `_M_rehash_aux(n, true_type)`
    ///
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`. `n` is nonzero.
    unsafe fn rehash(self, n: usize) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let new_buckets = self.allocate_buckets(n);
            let mut p = self.first();
            wr::<usize>(self.0, HT_BEFORE_BEGIN, 0);
            let bb = self.before_begin();
            let mut bbegin_bkt = 0usize;
            while !p.is_null() {
                let next = Self::next(p);
                let bkt = Self::value(p).hash() % n;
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
    /// `self` points to a valid `unordered_set<K>`. `node` is a new node holding a key not in the set, `code` its hash, `bkt` its bucket.
    unsafe fn insert_unique_node(self, mut bkt: usize, code: usize, node: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let need = prime_rehash_policy_need_rehash(self.0.add(HT_REHASH_POLICY), self.bucket_count(), self.len(), 1);
            if need.first {
                self.rehash(need.second);
                bkt = code % self.bucket_count();
            }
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
    /// A new unlinked node holding `v` (`operator new` may throw).
    fn new_node(v: K) -> *mut u8 {
        // SAFETY: `operator new` has no preconditions and returns a
        // node-sized block, which is initialized here.
        unsafe {
            let n = operator_new(K::NODE);
            wr::<usize>(n, 0, 0);
            wr::<K>(n, 8, v);
            n
        }
    }
    /// `insert(v)` (`_M_insert_unique`): look up first, allocate only for a
    /// new key.
    ///
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`.
    pub(crate) unsafe fn insert(self, v: K) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let code = v.hash();
            let bkt = code % self.bucket_count();
            if self.len() > 0 && !self.find_node(bkt, &v).is_null() {
                return;
            }
            let node = Self::new_node(v);
            let g = NodeGuard(node, K::NODE);
            self.insert_unique_node(bkt, code, node);
            core::mem::forget(g);
        }
    }
    /// The copy constructor (`_M_assign` with a node allocator): buckets
    /// first, then the nodes in iteration order.
    ///
    /// # Safety
    ///
    /// `self` points to storage for an `unordered_set<K>`; `from` points to a valid one.
    pub(crate) unsafe fn copy_construct(self, from: HSet<K>) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let ht = self.0;
            let n = from.bucket_count();
            wr::<usize>(ht, HT_BUCKETS, 0);
            wr::<usize>(ht, HT_BUCKET_COUNT, n);
            wr::<usize>(ht, HT_BEFORE_BEGIN, 0);
            wr::<usize>(ht, HT_ELEMENT_COUNT, from.len());
            wr::<[u64; 2]>(ht, HT_REHASH_POLICY, rd::<[u64; 2]>(from.0, HT_REHASH_POLICY));
            wr::<usize>(ht, HT_SINGLE_BUCKET, 0);
            let buckets = self.allocate_buckets(n);
            wr::<*mut *mut u8>(ht, HT_BUCKETS, buckets);
            let g = AssignGuard(self);
            let mut src = from.first();
            if !src.is_null() {
                let mut this_n = Self::new_node(Self::value(src));
                wr::<*mut u8>(ht, HT_BEFORE_BEGIN, this_n);
                *buckets.add(self.bucket_of(this_n)) = self.before_begin();
                let mut prev = this_n;
                src = Self::next(src);
                while !src.is_null() {
                    this_n = Self::new_node(Self::value(src));
                    wr::<*mut u8>(prev, 0, this_n);
                    let bkt = self.bucket_of(this_n);
                    if (*buckets.add(bkt)).is_null() {
                        *buckets.add(bkt) = prev;
                    }
                    prev = this_n;
                    src = Self::next(src);
                }
            }
            core::mem::forget(g);
        }
    }
    /// `clear()`
    ///
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`.
    unsafe fn clear(self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let mut p = self.first();
            while !p.is_null() {
                let next = Self::next(p);
                operator_delete(p, K::NODE);
                p = next;
            }
            core::ptr::write_bytes(self.buckets().cast::<u8>(), 0, self.bucket_count() * 8);
            wr::<usize>(self.0, HT_ELEMENT_COUNT, 0);
            wr::<usize>(self.0, HT_BEFORE_BEGIN, 0);
        }
    }
    /// `~_Hashtable()`
    ///
    /// # Safety
    ///
    /// `self` points to a valid `unordered_set<K>`. It is not used again.
    pub(crate) unsafe fn destroy(self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            self.clear();
            self.deallocate_buckets();
        }
    }
}

struct NodeGuard(*mut u8, usize);
impl Drop for NodeGuard {
    fn drop(&mut self) {
        // SAFETY: the guard holds a node from `new_node`; `insert` forgets it once linked.
        unsafe { operator_delete(self.0, self.1) }
    }
}
/// `_M_assign`'s catch: `clear()`, and free the buckets it allocated.
struct AssignGuard<K: HKey>(HSet<K>);
impl<K: HKey> Drop for AssignGuard<K> {
    fn drop(&mut self) {
        // SAFETY: the set is valid while `copy_construct` builds it; it forgets the guard on success.
        unsafe {
            self.0.clear();
            self.0.deallocate_buckets();
        }
    }
}
