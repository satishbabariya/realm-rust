//! libstdc++ 13 `std::_Hashtable` with unique `uint64_t`-like keys and a
//! cached hash code, as `std::unordered_set<ObjKey>`, `std::unordered_set<ColKey>`
//! and `std::unordered_map<ObjKey, ...>` instantiate it.
//!
//! `std::hash<ObjKey>` / `std::hash<ColKey>` are identities, and they are not
//! `noexcept`, so libstdc++ caches the hash code in each node (traits
//! `<true, _, true>`). They count as fast hashes, so the small-size threshold
//! is 0: lookups in an empty table see no node, and every other lookup goes
//! through the bucket of the hash code. Both paths return the same result.
//!
//! Every layout here is the C++ one: other translation units (inline copy,
//! move and destruction of `ObjectChangeSet`) operate on these tables.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::cxx::{operator_delete, operator_new};
use core::ptr::null_mut;

// `_Hashtable`: buckets, bucket count, before-begin node, element count,
// rehash policy (max load factor, next resize), single bucket.
const H_BUCKETS: usize = 0;
const H_BUCKET_COUNT: usize = 8;
const H_BEFORE_BEGIN: usize = 16;
const H_ELEMENT_COUNT: usize = 24;
const H_POLICY: usize = 32;
const H_NEXT_RESIZE: usize = 40;
const H_SINGLE_BUCKET: usize = 48;
/// `sizeof(std::unordered_set<ObjKey>)`
pub(crate) const TABLE_SIZE: usize = 56;

/// A node: `next`, the value (key first), then the cached hash code.
const N_KEY: usize = 8;

/// One `_Hashtable` instantiation: the node size and where its hash code is.
pub(crate) trait Kind {
    const NODE_SIZE: usize;
    const N_HASH: usize = Self::NODE_SIZE - 8;
    /// Whether the node caches its hash code (at `N_HASH`). libstdc++ does
    /// not for a fast, `noexcept` hash such as `std::hash<long>`; the code is
    /// then the key.
    const CACHED: bool = true;
    /// A 4-byte key (`TableKey`): only those bytes are written and compared.
    const KEY32: bool = false;
    /// Destroy the node's value beyond its key (nothing for a set).
    ///
    /// # Safety
    /// `n` points to a live node of this kind whose value is not used again.
    unsafe fn destroy_value(_n: *mut u8) {}
    /// The hash code of a node that does not cache it: the key itself for
    /// the integer keys, `Mixed::hash()` for a `Mixed` key.
    ///
    /// # Safety
    ///
    /// `n` points to a live node of this kind.
    unsafe fn uncached_hash(n: *const u8) -> u64
    where
        Self: Sized,
    {
        // SAFETY: the caller guarantees `n`.
        unsafe {
            key_of::<Self>(n)
        }
    }
}

/// `std::unordered_set<ObjKey>` / `std::unordered_set<ColKey>`: 24-byte nodes.
pub(crate) struct Set;
impl Kind for Set {
    const NODE_SIZE: usize = 24;
}

/// `std::pair<bool, std::size_t>`, returned in registers.
#[repr(C)]
struct NeedRehash {
    rehash: bool,
    n: usize,
}
const _: () = assert!(core::mem::size_of::<NeedRehash>() == 16);

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZNKSt8__detail20_Prime_rehash_policy14_M_need_rehashEmmm"]
    fn need_rehash(policy: *const u8, n_bkt: usize, n_elt: usize, n_ins: usize) -> NeedRehash;
    #[link_name = "_ZNKSt8__detail20_Prime_rehash_policy11_M_next_bktEm"]
    fn next_bkt(policy: *const u8, n: usize) -> usize;
}

/// # Safety
///
/// `p + off` is valid for the access.
#[inline]
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (p.add(off) as *const T).read()
    }
}
/// # Safety
///
/// `p + off` is valid for the access.
#[inline]
unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (p.add(off) as *mut T).write(v)
    }
}

/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
#[inline]
pub(crate) unsafe fn bucket_count(h: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(h, H_BUCKET_COUNT)
    }
}
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
#[inline]
pub(crate) unsafe fn buckets(h: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(h, H_BUCKETS)
    }
}
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
#[inline]
pub(crate) unsafe fn begin(h: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(h, H_BEFORE_BEGIN)
    }
}
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
#[inline]
unsafe fn before_begin(h: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        h.add(H_BEFORE_BEGIN)
    }
}
/// # Safety
///
/// `n` points to a live node of that table.
#[inline]
pub(crate) unsafe fn next(n: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(n, 0)
    }
}
/// # Safety
///
/// `n` points to a live node of that table.
#[inline]
pub(crate) unsafe fn key(n: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(n, N_KEY)
    }
}
/// # Safety
///
/// `n` points to a live node of that table.
#[inline]
pub(crate) unsafe fn key_of<K: Kind>(n: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if K::KEY32 {
            rd::<u32>(n, N_KEY) as u64
        } else {
            rd(n, N_KEY)
        }
    }
}
/// # Safety
///
/// `n` points to a live node of that table.
#[inline]
pub(crate) unsafe fn hash<K: Kind>(n: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if K::CACHED {
            rd(n, K::N_HASH)
        } else {
            K::uncached_hash(n)
        }
    }
}
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
#[inline]
pub(crate) unsafe fn len(h: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(h, H_ELEMENT_COUNT)
    }
}

/// The default constructor.
///
/// # Safety
///
/// `h` is writable storage for a `_Hashtable`.
pub(crate) unsafe fn init(h: *mut u8) {
    // SAFETY: the caller guarantees `h`.
    unsafe {
        wr(h, H_BUCKETS, h.add(H_SINGLE_BUCKET));
        wr(h, H_BUCKET_COUNT, 1usize);
        wr(h, H_BEFORE_BEGIN, null_mut::<u8>());
        wr(h, H_ELEMENT_COUNT, 0usize);
        wr(h, H_POLICY, 1.0f32);
        wr(h, H_POLICY + 4, 0u32);
        wr(h, H_NEXT_RESIZE, 0usize);
        wr(h, H_SINGLE_BUCKET, null_mut::<u8>());
    }
}

/// `_M_allocate_buckets(n)`: the inline single bucket, or `n` zeroed slots.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
unsafe fn allocate_buckets(h: *mut u8, n: usize) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if n == 1 {
            wr(h, H_SINGLE_BUCKET, null_mut::<u8>());
            return h.add(H_SINGLE_BUCKET).cast();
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
/// `h` points to a live `_Hashtable` of kind `K`.
unsafe fn deallocate_buckets(h: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b = buckets(h);
        if b as *mut u8 != h.add(H_SINGLE_BUCKET) {
            operator_delete(b.cast(), bucket_count(h) * 8);
        }
    }
}

/// `_M_deallocate_node(n)`: the value, then the node.
///
/// # Safety
///
/// `n` points to a live node of that table.
unsafe fn deallocate_node<K: Kind>(n: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        K::destroy_value(n);
        operator_delete(n, K::NODE_SIZE);
    }
}

/// `~_Hashtable()`: `clear()`, then the buckets.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
pub(crate) unsafe fn destroy<K: Kind>(h: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut n = begin(h);
        while !n.is_null() {
            let nx = next(n);
            deallocate_node::<K>(n);
            n = nx;
        }
        core::ptr::write_bytes(buckets(h).cast::<u8>(), 0, bucket_count(h) * 8);
        wr(h, H_ELEMENT_COUNT, 0usize);
        wr(h, H_BEFORE_BEGIN, null_mut::<u8>());
        deallocate_buckets(h);
    }
}

/// `_M_find_before_node(bkt, k, code)`
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
unsafe fn find_before<K: Kind>(h: *const u8, bkt: usize, k: u64, code: u64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut prev = *buckets(h).add(bkt);
        if prev.is_null() {
            return null_mut();
        }
        let mut p = next(prev);
        loop {
            if hash::<K>(p) == code && key_of::<K>(p) == k {
                return prev;
            }
            let nx = next(p);
            if nx.is_null() || hash::<K>(nx) as usize % bucket_count(h) != bkt {
                return null_mut();
            }
            prev = p;
            p = nx;
        }
    }
}
/// `_M_find_node(bkt, k, code)`
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
unsafe fn find_node<K: Kind>(h: *const u8, bkt: usize, k: u64, code: u64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let prev = find_before::<K>(h, bkt, k, code);
        if prev.is_null() {
            null_mut()
        } else {
            next(prev)
        }
    }
}

/// `find(k)` (and `count(k)`): with the threshold at 0, an empty table is
/// scanned (no node) and any other goes through the bucket.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
pub(crate) unsafe fn find<K: Kind>(h: *const u8, k: u64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if len(h) == 0 {
            return null_mut();
        }
        find_node::<K>(h, k as usize % bucket_count(h), k, k)
    }
}

/// `_M_rehash` restores the policy's state if the bucket allocation throws.
struct RehashGuard(*mut u8, usize);
impl Drop for RehashGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the live table being rehashed.
        unsafe { wr(self.0, H_NEXT_RESIZE, self.1) }
    }
}

/// `_M_rehash_aux(n, true_type)`
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
unsafe fn rehash_aux<K: Kind>(h: *mut u8, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let new_buckets = allocate_buckets(h, n);
        let mut p = begin(h);
        let bb = before_begin(h);
        wr(h, H_BEFORE_BEGIN, null_mut::<u8>());
        let mut bbegin_bkt = 0usize;
        while !p.is_null() {
            let nx = next(p);
            let bkt = hash::<K>(p) as usize % n;
            if (*new_buckets.add(bkt)).is_null() {
                wr(p, 0, begin(h));
                wr(h, H_BEFORE_BEGIN, p);
                *new_buckets.add(bkt) = bb;
                if !next(p).is_null() {
                    *new_buckets.add(bbegin_bkt) = p;
                }
                bbegin_bkt = bkt;
            } else {
                let prev = *new_buckets.add(bkt);
                wr(p, 0, next(prev));
                wr(prev, 0, p);
            }
            p = nx;
        }
        deallocate_buckets(h);
        wr(h, H_BUCKET_COUNT, n);
        wr(h, H_BUCKETS, new_buckets);
    }
}

/// `_M_insert_unique_node(bkt, code, node, n_elt)`
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `node` is a built node not in any table.
pub(crate) unsafe fn insert_unique_node<K: Kind>(h: *mut u8, mut bkt: usize, code: u64, node: *mut u8, n_elt: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let saved = rd::<usize>(h, H_NEXT_RESIZE);
        let r = need_rehash(h.add(H_POLICY), bucket_count(h), len(h), n_elt);
        if r.rehash {
            let guard = RehashGuard(h, saved);
            rehash_aux::<K>(h, r.n);
            core::mem::forget(guard);
            bkt = code as usize % bucket_count(h);
        }
        if K::CACHED {
            wr(node, K::N_HASH, code);
        }
        // _M_insert_bucket_begin
        let b = buckets(h);
        let slot = *b.add(bkt);
        if !slot.is_null() {
            wr(node, 0, next(slot));
            wr(slot, 0, node);
        } else {
            wr(node, 0, begin(h));
            wr(h, H_BEFORE_BEGIN, node);
            if !next(node).is_null() {
                *b.add(hash::<K>(next(node)) as usize % bucket_count(h)) = node;
            }
            *b.add(bkt) = before_begin(h);
        }
        wr(h, H_ELEMENT_COUNT, len(h) + 1);
    }
}

/// `_Scoped_node`: deallocates a built node if inserting it throws.
pub(crate) struct ScopedNode<K: Kind>(pub(crate) *mut u8, pub(crate) core::marker::PhantomData<K>);
impl<K: Kind> Drop for ScopedNode<K> {
    fn drop(&mut self) {
        // SAFETY: the guard holds a built node not linked into any table.
        unsafe { deallocate_node::<K>(self.0) }
    }
}

/// `unordered_set::insert(k)`: the node (24 bytes) is built before the
/// rehash check.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
pub(crate) unsafe fn set_insert(h: *mut u8, k: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_insert_k::<Set>(h, k)
    }
}

/// `unordered_set::insert(k)` for the set kind `K`.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
pub(crate) unsafe fn set_insert_k<K: Kind>(h: *mut u8, k: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // size() <= threshold: the scan of an empty table finds nothing.
        let code = k;
        let bkt = code as usize % bucket_count(h);
        if len(h) > 0 && !find_node::<K>(h, bkt, k, code).is_null() {
            return;
        }
        let n = operator_new(K::NODE_SIZE);
        wr(n, 0, null_mut::<u8>());
        wr(n, N_KEY, k);
        let node = ScopedNode::<K>(n, core::marker::PhantomData);
        insert_unique_node::<K>(h, bkt, code, n, 1);
        core::mem::forget(node);
    }
}

/// `clear()`: every node in order, then the buckets are zeroed (kept).
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
pub(crate) unsafe fn clear<K: Kind>(h: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut n = begin(h);
        while !n.is_null() {
            let nx = next(n);
            deallocate_node::<K>(n);
            n = nx;
        }
        core::ptr::write_bytes(buckets(h).cast::<u8>(), 0, bucket_count(h) * 8);
        wr(h, H_ELEMENT_COUNT, 0usize);
        wr(h, H_BEFORE_BEGIN, null_mut::<u8>());
    }
}

/// The move constructor into uninitialized storage `h`: buckets, count,
/// first node, element count and the whole rehash policy are taken; a
/// source using its single bucket hands over that bucket's value. `src` is
/// reset to an empty table.
///
/// # Safety
///
/// `h` is writable `_Hashtable` storage; `src` a live table of kind `K` (moved from).
pub(crate) unsafe fn move_construct<K: Kind>(h: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        core::ptr::copy_nonoverlapping(src, h, H_SINGLE_BUCKET);
        wr(h, H_SINGLE_BUCKET, null_mut::<u8>());
        if buckets(src) as *mut u8 == src.add(H_SINGLE_BUCKET) {
            wr(h, H_BUCKETS, h.add(H_SINGLE_BUCKET));
            wr(h, H_SINGLE_BUCKET, rd::<*mut u8>(src, H_SINGLE_BUCKET));
        }
        let b = begin(h);
        if !b.is_null() {
            *buckets(h).add(hash::<K>(b) as usize % bucket_count(h)) = before_begin(h);
        }
        wr(src, H_NEXT_RESIZE, 0usize);
        wr(src, H_BUCKET_COUNT, 1usize);
        wr(src, H_SINGLE_BUCKET, null_mut::<u8>());
        wr(src, H_BUCKETS, src.add(H_SINGLE_BUCKET));
        wr(src, H_BEFORE_BEGIN, null_mut::<u8>());
        wr(src, H_ELEMENT_COUNT, 0usize);
    }
}

/// `_Map_base::operator[](k)` for a map whose mapped value `init_value`
/// value-initializes in place (after the key) without throwing.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `init_value` constructs a node value in place.
pub(crate) unsafe fn map_index<K: Kind>(h: *mut u8, k: u64, init_value: unsafe fn(*mut u8)) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let code = k;
        let bkt = code as usize % bucket_count(h);
        let found = find_node::<K>(h, bkt, k, code);
        if !found.is_null() {
            return found;
        }
        let n = operator_new(K::NODE_SIZE);
        wr(n, 0, null_mut::<u8>());
        if K::KEY32 {
            wr(n, N_KEY, k as u32);
        } else {
            wr(n, N_KEY, k);
        }
        init_value(n);
        let node = ScopedNode::<K>(n, core::marker::PhantomData);
        insert_unique_node::<K>(h, bkt, code, n, 1);
        core::mem::forget(node);
        n
    }
}

/// `_M_remove_bucket_begin(bkt, next, next_bkt)`
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `nx` is null or the node after the bucket's first.
unsafe fn remove_bucket_begin(h: *mut u8, bkt: usize, nx: *mut u8, next_bkt: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b = buckets(h);
        if nx.is_null() || next_bkt != bkt {
            if !nx.is_null() {
                *b.add(next_bkt) = *b.add(bkt);
            }
            if before_begin(h) == *b.add(bkt) {
                wr(h, H_BEFORE_BEGIN, nx);
            }
            *b.add(bkt) = null_mut();
        }
    }
}

/// Unlinks `n` (after `prev`, in bucket `bkt`): the shared part of
/// `_M_erase(bkt, prev, n)` and `_M_extract_node(bkt, prev)`.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `prev` is the node before `n` in bucket `bkt`. `n` points to a live node of that table.
unsafe fn unlink<K: Kind>(h: *mut u8, bkt: usize, prev: *mut u8, n: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let nx = next(n);
        if prev == *buckets(h).add(bkt) {
            let next_bkt = if nx.is_null() { 0 } else { hash::<K>(nx) as usize % bucket_count(h) };
            remove_bucket_begin(h, bkt, nx, next_bkt);
        } else if !nx.is_null() {
            let next_bkt = hash::<K>(nx) as usize % bucket_count(h);
            if next_bkt != bkt {
                *buckets(h).add(next_bkt) = prev;
            }
        }
        wr(prev, 0, nx);
    }
}

/// `_M_erase(bkt, prev, n)`: returns the following node.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `prev` is the node before `n` in bucket `bkt`. `n` points to a live node of that table.
pub(crate) unsafe fn erase_at<K: Kind>(h: *mut u8, bkt: usize, prev: *mut u8, n: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        unlink::<K>(h, bkt, prev, n);
        let nx = next(n);
        deallocate_node::<K>(n);
        wr(h, H_ELEMENT_COUNT, len(h) - 1);
        nx
    }
}

/// `_M_erase(true_type, k)`: 1 if a node was erased.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
pub(crate) unsafe fn erase_key<K: Kind>(h: *mut u8, k: u64) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if len(h) == 0 {
            return 0;
        }
        let bkt = k as usize % bucket_count(h);
        let prev = find_before::<K>(h, bkt, k, k);
        if prev.is_null() {
            return 0;
        }
        erase_at::<K>(h, bkt, prev, next(prev));
        1
    }
}

/// `_M_get_previous_node(bkt, n)`: walks the bucket's chain until the node
/// before `n`. It assumes `n` is in this table; for a node of another table
/// it runs off the end of the chain and dereferences null, as upstream does.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `n` points to a live node of that table.
unsafe fn previous_node(h: *const u8, bkt: usize, n: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut prev = *buckets(h).add(bkt);
        while core::ptr::read_volatile(prev as *const *mut u8) != n {
            prev = core::ptr::read_volatile(prev as *const *mut u8);
        }
        prev
    }
}

/// `erase(const_iterator n)`: returns the following node.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `n` points to a live node of that table.
pub(crate) unsafe fn erase_node<K: Kind>(h: *mut u8, n: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let bkt = hash::<K>(n) as usize % bucket_count(h);
        let prev = previous_node(h, bkt, n);
        erase_at::<K>(h, bkt, prev, n)
    }
}

/// `extract(const_iterator n)`
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `n` points to a live node of that table.
unsafe fn extract<K: Kind>(h: *mut u8, n: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let bkt = hash::<K>(n) as usize % bucket_count(h);
        let prev = previous_node(h, bkt, n);
        unlink::<K>(h, bkt, prev, n);
        wr(n, 0, null_mut::<u8>());
        wr(h, H_ELEMENT_COUNT, len(h) - 1);
    }
}

/// `_M_merge_unique(src)`: each source node whose key is absent here is
/// extracted and relinked (no allocation); the rest stay in `src`.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `src` points to another live `_Hashtable` of the same kind.
pub(crate) unsafe fn merge_unique<K: Kind>(h: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut n_elt = len(src);
        let mut i = begin(src);
        while !i.is_null() {
            let pos = i;
            i = next(i);
            let k = key_of::<K>(pos);
            let code = hash::<K>(pos);
            let bkt = code as usize % bucket_count(h);
            if find_node::<K>(h, bkt, k, code).is_null() {
                extract::<K>(src, pos);
                // The node handle would deallocate the node if this threw.
                let nh = ScopedNode::<K>(pos, core::marker::PhantomData);
                insert_unique_node::<K>(h, bkt, code, pos, n_elt);
                core::mem::forget(nh);
                n_elt = 1;
            } else if n_elt != 1 {
                n_elt -= 1;
            }
        }
    }
}

/// `_M_move_assign(ht, true_type)`
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `src` points to another live `_Hashtable` of the same kind.
pub(crate) unsafe fn move_assign<K: Kind>(h: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if h == src {
            return;
        }
        // _M_deallocate_nodes(_M_begin()), then _M_deallocate_buckets()
        let mut n = begin(h);
        while !n.is_null() {
            let nx = next(n);
            deallocate_node::<K>(n);
            n = nx;
        }
        deallocate_buckets(h);
        // The rehash policy (max load factor and next resize) is copied, field by
        // field: the padding after the float is never initialized.
        wr(h, H_POLICY, rd::<f32>(src, H_POLICY));
        wr(h, H_NEXT_RESIZE, rd::<usize>(src, H_NEXT_RESIZE));
        if buckets(src) as *mut u8 != src.add(H_SINGLE_BUCKET) {
            wr(h, H_BUCKETS, buckets(src));
        } else {
            wr(h, H_BUCKETS, h.add(H_SINGLE_BUCKET));
            wr(h, H_SINGLE_BUCKET, rd::<*mut u8>(src, H_SINGLE_BUCKET));
        }
        wr(h, H_BUCKET_COUNT, bucket_count(src));
        wr(h, H_BEFORE_BEGIN, begin(src));
        wr(h, H_ELEMENT_COUNT, len(src));
        // _M_update_bbegin()
        let b = begin(h);
        if !b.is_null() {
            *buckets(h).add(hash::<K>(b) as usize % bucket_count(h)) = before_begin(h);
        }
        // __ht._M_reset()
        wr(src, H_NEXT_RESIZE, 0usize);
        wr(src, H_BUCKET_COUNT, 1usize);
        wr(src, H_SINGLE_BUCKET, null_mut::<u8>());
        wr(src, H_BUCKETS, src.add(H_SINGLE_BUCKET));
        wr(src, H_BEFORE_BEGIN, null_mut::<u8>());
        wr(src, H_ELEMENT_COUNT, 0usize);
    }
}

/// `__builtin_ceil` of a non-negative quotient (well under 2^52 here).
fn ceil_pos(x: f64) -> f64 {
    let t = x as i64 as f64;
    if t < x {
        t + 1.0
    } else {
        t
    }
}

/// `reserve(n)`: `rehash(_M_bkt_for_elements(n))`, which takes the larger
/// of that and the buckets for one more element, rounds it up to the next
/// prime and rehashes only if the bucket count changes; otherwise the
/// policy's state (moved by `_M_next_bkt`) is restored.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
pub(crate) unsafe fn reserve<K: Kind>(h: *mut u8, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mlf = rd::<f32>(h, H_POLICY) as f64;
        let want = ceil_pos(n as f64 / mlf) as usize;
        let min = ceil_pos((len(h) + 1) as f64 / mlf) as usize;
        let saved = rd::<usize>(h, H_NEXT_RESIZE);
        let nb = next_bkt(h.add(H_POLICY), want.max(min));
        if nb != bucket_count(h) {
            let guard = RehashGuard(h, saved);
            rehash_aux::<K>(h, nb);
            core::mem::forget(guard);
        } else {
            wr(h, H_NEXT_RESIZE, saved);
        }
    }
}

/// The copy constructor into uninitialized storage `h`: the bucket count,
/// element count and rehash policy are copied, the buckets allocated, then
/// `_M_assign` copies the nodes in order (`copy_value(dst, src)` builds a
/// node's value after its key), linking each bucket to the node before its
/// first. If a copy throws, the node being built is freed, then the copied
/// nodes and the buckets.
///
/// # Safety
///
/// `h` is writable `_Hashtable` storage; `src` a live table of kind `K`; `copy_value` copies a node value.
pub(crate) unsafe fn copy_construct<K: Kind>(h: *mut u8, src: *const u8, copy_value: unsafe fn(*mut u8, *const u8)) {
    // SAFETY: the caller guarantees the arguments.
    unsafe {
        wr(h, H_BUCKETS, null_mut::<u8>());
        wr(h, H_BUCKET_COUNT, bucket_count(src));
        wr(h, H_BEFORE_BEGIN, null_mut::<u8>());
        wr(h, H_ELEMENT_COUNT, len(src));
        wr(h, H_POLICY, rd::<f32>(src, H_POLICY));
        wr(h, H_NEXT_RESIZE, rd::<usize>(src, H_NEXT_RESIZE));
        wr(h, H_SINGLE_BUCKET, null_mut::<u8>());
        let b = allocate_buckets(h, bucket_count(h));
        wr(h, H_BUCKETS, b);
        let table = OnUnwindTable::<K>(h, core::marker::PhantomData);
        let mut sn = begin(src);
        let mut prev: *mut u8 = null_mut();
        while !sn.is_null() {
            let n = operator_new(K::NODE_SIZE);
            wr(n, 0, null_mut::<u8>());
            wr(n, N_KEY, rd::<u64>(sn, N_KEY));
            let node = FreeNode(n, K::NODE_SIZE);
            copy_value(n, sn);
            core::mem::forget(node);
            if K::CACHED {
                wr(n, K::N_HASH, rd::<u64>(sn, K::N_HASH));
            }
            let bkt = hash::<K>(n) as usize % bucket_count(h);
            if prev.is_null() {
                wr(h, H_BEFORE_BEGIN, n);
                *b.add(bkt) = before_begin(h);
            } else {
                wr(prev, 0, n);
                if (*b.add(bkt)).is_null() {
                    *b.add(bkt) = prev;
                }
            }
            prev = n;
            sn = next(sn);
        }
        core::mem::forget(table);
    }
}

/// Frees a node whose value was not built (`_M_assign`'s inner catch).
struct FreeNode(*mut u8, usize);
impl Drop for FreeNode {
    fn drop(&mut self) {
        // SAFETY: the guard holds a fresh node block of `self.1` bytes.
        unsafe { operator_delete(self.0, self.1) }
    }
}
/// `_M_assign`'s outer catch: `clear()`, then the buckets.
struct OnUnwindTable<K: Kind>(*mut u8, core::marker::PhantomData<K>);
impl<K: Kind> Drop for OnUnwindTable<K> {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the live table being assigned.
        unsafe {
            clear::<K>(self.0);
            deallocate_buckets(self.0);
        }
    }
}

/// `_M_find_before_node(bkt, k, code)` with the key test `eq(node)` (a key
/// that is not a plain integer, such as `Mixed`).
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
pub(crate) unsafe fn find_before_by<K: Kind>(h: *const u8, bkt: usize, mut eq: impl FnMut(*const u8) -> bool) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut prev = *buckets(h).add(bkt);
        if prev.is_null() {
            return null_mut();
        }
        let mut p = next(prev);
        loop {
            if eq(p) {
                return prev;
            }
            let nx = next(p);
            if nx.is_null() || hash::<K>(nx) as usize % bucket_count(h) != bkt {
                return null_mut();
            }
            prev = p;
            p = nx;
        }
    }
}

/// `find(k)` with the key test `eq(node)` and the key's hash `code()`: with
/// the small-size threshold at 0, an empty table is scanned (nothing is
/// hashed), any other goes through the bucket.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
pub(crate) unsafe fn find_by<K: Kind>(h: *const u8, code: impl FnOnce() -> u64, eq: impl FnMut(*const u8) -> bool) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if len(h) == 0 {
            return null_mut();
        }
        let c = code();
        let prev = find_before_by::<K>(h, c as usize % bucket_count(h), eq);
        if prev.is_null() {
            null_mut()
        } else {
            next(prev)
        }
    }
}

/// `_M_update_bbegin()`: the bucket of the first node points at the
/// before-begin node.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`.
unsafe fn update_bbegin<K: Kind>(h: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b = begin(h);
        if !b.is_null() {
            *buckets(h).add(hash::<K>(b) as usize % bucket_count(h)) = before_begin(h);
        }
    }
}

/// `swap(other)`: the policies, the buckets (a table on its single bucket
/// keeps it), the counts and the node lists; then each table's first bucket
/// is pointed at its own before-begin node.
///
/// # Safety
///
/// `h` points to a live `_Hashtable` of kind `K`. `x` points to another live `_Hashtable` of the same kind.
pub(crate) unsafe fn swap<K: Kind>(h: *mut u8, x: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = rd::<[u64; 2]>(h, H_POLICY);
        wr(h, H_POLICY, rd::<[u64; 2]>(x, H_POLICY));
        wr(x, H_POLICY, p);
        let h_single = buckets(h) as *mut u8 == h.add(H_SINGLE_BUCKET);
        let x_single = buckets(x) as *mut u8 == x.add(H_SINGLE_BUCKET);
        if h_single {
            if !x_single {
                wr(h, H_BUCKETS, buckets(x));
                wr(x, H_BUCKETS, x.add(H_SINGLE_BUCKET));
            }
        } else if x_single {
            wr(x, H_BUCKETS, buckets(h));
            wr(h, H_BUCKETS, h.add(H_SINGLE_BUCKET));
        } else {
            let b = buckets(h);
            wr(h, H_BUCKETS, buckets(x));
            wr(x, H_BUCKETS, b);
        }
        for off in [H_BUCKET_COUNT, H_BEFORE_BEGIN, H_ELEMENT_COUNT, H_SINGLE_BUCKET] {
            let a = rd::<usize>(h, off);
            wr(h, off, rd::<usize>(x, off));
            wr(x, off, a);
        }
        update_bbegin::<K>(h);
        update_bbegin::<K>(x);
    }
}

/// Runs its closure when dropped during unwinding (disarmed by `forget`).
struct AssignGuard<F: FnMut()>(Option<F>);
impl<F: FnMut()> Drop for AssignGuard<F> {
    fn drop(&mut self) {
        if let Some(mut f) = self.0.take() {
            f()
        }
    }
}

/// `operator=(const _Hashtable&)` (`_M_assign_elements`): the buckets are
/// reallocated when the counts differ (else zeroed), the element count and
/// policy copied, then `_M_assign` copies the nodes in order, reusing this
/// table's old nodes first (`_ReuseOrAllocNode`) and freeing any left over;
/// the old buckets are freed last. `copy_node(dst, src)` copies a node's key
/// and value over `dst` (both trivially copyable here).
///
/// # Safety
///
/// `h` and `src` point to live `_Hashtable`s of kind `K`; `copy_node` copies a node's key and value.
pub(crate) unsafe fn copy_assign<K: Kind>(h: *mut u8, src: *const u8, copy_node: unsafe fn(*mut u8, *const u8)) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if core::ptr::eq(h, src) {
            return;
        }
        let former_count = bucket_count(h);
        let former_next_resize = rd::<usize>(h, H_NEXT_RESIZE);
        let mut former: *mut *mut u8 = null_mut();
        if former_count != bucket_count(src) {
            former = buckets(h);
            // _M_allocate_buckets on a count other than 1 never touches the
            // single bucket; a count of 1 resets it.
            let b = allocate_buckets(h, bucket_count(src));
            wr(h, H_BUCKETS, b);
            wr(h, H_BUCKET_COUNT, bucket_count(src));
        } else {
            core::ptr::write_bytes(buckets(h).cast::<u8>(), 0, bucket_count(h) * 8);
        }
        wr(h, H_ELEMENT_COUNT, len(src));
        wr(h, H_POLICY, rd::<f32>(src, H_POLICY));
        wr(h, H_NEXT_RESIZE, rd::<usize>(src, H_NEXT_RESIZE));
        let mut reuse = begin(h);
        wr(h, H_BEFORE_BEGIN, null_mut::<u8>());
        // If a node allocation throws: `_M_assign` clears the nodes copied so
        // far, `_ReuseOrAllocNode` frees the unused old ones, then the new bucket
        // array is freed and the former one (zeroed) and its policy restored.
        let reuse_p: *mut *mut u8 = &mut reuse;
        let guard = AssignGuard(Some(move || {
            clear::<K>(h);
            let mut r = *reuse_p;
            while !r.is_null() {
                let nx = next(r);
                deallocate_node::<K>(r);
                r = nx;
            }
            if !former.is_null() {
                deallocate_buckets(h);
                wr(h, H_NEXT_RESIZE, former_next_resize);
                wr(h, H_BUCKETS, former);
                wr(h, H_BUCKET_COUNT, former_count);
            }
            core::ptr::write_bytes(buckets(h).cast::<u8>(), 0, bucket_count(h) * 8);
        }));
        let b = buckets(h);
        let mut sn = begin(src);
        let mut prev: *mut u8 = null_mut();
        while !sn.is_null() {
            let n = if !reuse.is_null() {
                let n = reuse;
                reuse = next(reuse);
                wr(n, 0, null_mut::<u8>());
                K::destroy_value(n);
                n
            } else {
                let n = operator_new(K::NODE_SIZE);
                wr(n, 0, null_mut::<u8>());
                n
            };
            copy_node(n, sn);
            if K::CACHED {
                wr(n, K::N_HASH, rd::<u64>(sn, K::N_HASH));
            }
            let bkt = hash::<K>(n) as usize % bucket_count(h);
            if prev.is_null() {
                wr(h, H_BEFORE_BEGIN, n);
                *b.add(bkt) = before_begin(h);
            } else {
                wr(prev, 0, n);
                if (*b.add(bkt)).is_null() {
                    *b.add(bkt) = prev;
                }
            }
            prev = n;
            sn = next(sn);
        }
        core::mem::forget(guard);
        if !former.is_null() && former as *mut u8 != h.add(H_SINGLE_BUCKET) {
            operator_delete(former.cast(), former_count * 8);
        }
        while !reuse.is_null() {
            let nx = next(reuse);
            deallocate_node::<K>(reuse);
            reuse = nx;
        }
    }
}
