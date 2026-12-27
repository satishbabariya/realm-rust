//! The members of `Set<T>` (set.hpp) for the element types of `elem.rs`, as
//! generic functions, and the `set_fn!` / `sp_fn!` macros that export one
//! instantiation under its C++ name (the table is `exports.rs`).
//!
//! Every body follows the header template's calls one for one: `size()` and
//! `get()` go through `update_if_needed()` each time they are called (they
//! are out of line in the C++), `find_impl` is libstdc++'s `lower_bound` over
//! the set's iterators, and the tree is changed with the same out-of-line
//! B+-tree members and lambdas. The leaf cache that the inlined `get()` reads
//! first is bypassed: `get_uncached` returns the same value and re-caches the
//! same leaf.

use super::{rd, wr, vfn, OptM, M};
use crate::abi::layout as L;
use crate::bpt::{construct_tree, Bpt, Tree};
use crate::lst::agg as lst_agg;
use crate::cxx::{operator_delete, operator_new};
use core::mem::MaybeUninit;
use crate::collection::out_of_bounds;

// `Set<T>` layout (all instantiations are 0xc0 bytes).
pub(crate) const SET_SIZE: usize = 0xc0;
pub(crate) const TREE: usize = L::SetBase_m_tree;
pub(crate) const AP: usize = 0x10;
pub(crate) const OCP: usize = 0x18;
pub(crate) const COL_PARENT: usize = 0x78;
pub(crate) const INDEX: usize = 0x88;
pub(crate) const COL_KEY: usize = L::SetImpl_m_col_key;
pub(crate) const CONTENT_VERSION: usize = 0x98;
pub(crate) const PARENT_VERSION: usize = 0xa8;
pub(crate) const NULLABLE: usize = 0xac;
pub(crate) const PARENT: usize = L::SetImpl_m_parent;
pub(crate) const ALLOC: usize = 0xb8;
const _: () = assert!(TREE == 8 && COL_KEY == 0x90 && PARENT == 0xb0 && L::SetImpl_m_obj_mem == OCP);
const _: () = assert!(L::BPlusTreeBase_m_root == 8 && L::BPlusTreeBase_m_size == 0x28);
const _: () = assert!(L::BPlusTreeBase_erase_VSLOT == 0x10);

pub(crate) const DETACHED: i32 = L::UpdateStatus_Detached;
pub(crate) const UPDATED: i32 = L::UpdateStatus_Updated;
pub(crate) const NO_CHANGE: i32 = 2;
const _: () = assert!(DETACHED == 0 && UPDATED == 1);

const TREE_CLEAR_VSLOT: usize = 0x18;
const TREE_D0_VSLOT: usize = 8;
const NODE_SET_PARENT_VSLOT: usize = 0x30;
const CP_GET_COLLECTION_REF_VSLOT: usize = L::CollectionParent_get_collection_ref_VSLOT;
const COLLECTION_TYPE_SET: u32 = 2;
const _: () = assert!(CP_GET_COLLECTION_REF_VSLOT == 0x60);

/// `std::pair<size_t, bool>`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Pair {
    pub ndx: usize,
    pub ok: bool,
}
/// `CollectionIterator<Set<T>>`
#[repr(C)]
pub(crate) struct Iter<V> {
    pub val: MaybeUninit<V>,
    pub list: *const u8,
    pub ndx: usize,
}
/// `util::Optional<bool>` by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptBoolArg {
    pub v: u8,
    pub e: bool,
}
const _: () = assert!(core::mem::size_of::<Pair>() == 16 && core::mem::align_of::<Pair>() == 8);
const _: () = assert!(core::mem::size_of::<OptBoolArg>() == 2);
const _: () = assert!(core::mem::size_of::<Iter<i64>>() == 24 && core::mem::size_of::<Iter<[u64; 2]>>() == 32);

const GET_MSG: &[u8] = b"get()\0";
const SET_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/set.hpp\0");

extern "C-unwind" {
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    fn alloc_content_version(a: *mut u8) -> u64;
    #[link_name = "_ZNK5realm18CollectionBaseImplINS_7SetBaseEE15get_replicationEv"]
    fn get_replication(this: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm18CollectionBaseImplINS_7SetBaseEE20bump_content_versionEv"]
    fn bump_content_version(this: *mut u8);
    #[link_name = "_ZN5realm18CollectionBaseImplINS_7SetBaseEED2Ev"]
    pub(crate) fn cbi_set_d2(this: *mut u8);
    #[link_name = "_ZN5realm7SetBase18throw_invalid_nullEv"]
    fn throw_invalid_null(this: *mut u8);
}

core::arch::global_asm!(
    ".weak _ZNK5realm18CollectionBaseImplINS_7SetBaseEE15get_replicationEv",
    ".weak _ZN5realm18CollectionBaseImplINS_7SetBaseEED2Ev",
    options(att_syntax)
);

#[inline]
unsafe fn tree(this: *const u8) -> *mut u8 {
    rd(this, TREE)
}
#[inline]
unsafe fn tree_size(t: *const u8) -> usize {
    rd(t, L::BPlusTreeBase_m_size)
}
#[inline]
unsafe fn tree_root(t: *const u8) -> usize {
    rd(t, L::BPlusTreeBase_m_root)
}
unsafe fn tree_delete(t: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(t, TREE_D0_VSLOT));
    f(t)
}
/// `m_tree.reset(p)`
unsafe fn tree_reset(this: *mut u8, p: *mut u8) {
    let old = tree(this);
    wr(this, TREE, p);
    if !old.is_null() {
        tree_delete(old);
    }
}

#[cold]
unsafe fn unreachable(line: i64) -> ! {
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unreachable code\0".as_ptr(), SET_HPP.as_ptr(), line, &mut empty)
}

// ---------------------------------------------------------------------------
// Accessor state

/// `UpdateStatus Set<T>::update_if_needed() const`
pub(crate) unsafe fn update_if_needed<E: Bpt>(this: *mut u8) -> i32 {
    match super::cbi_get_update_status(this) {
        DETACHED => {
            tree_reset(this, core::ptr::null_mut());
            DETACHED
        }
        NO_CHANGE => {
            let t = tree(this);
            if !t.is_null() && tree_root(t) != 0 {
                return NO_CHANGE;
            }
            init_from_parent::<E>(this, false)
        }
        UPDATED => init_from_parent::<E>(this, false),
        _ => unreachable(513),
    }
}

/// `Set<T>::ensure_created()`
unsafe fn ensure_created<E: Bpt>(this: *mut u8) {
    if super::cbi_should_update(this) || {
        let t = tree(this);
        t.is_null() || tree_root(t) == 0
    } {
        init_from_parent::<E>(this, true);
    }
}

/// `new BPlusTree<T>(alloc)`: the inline constructor's stores (the leaf
/// array's members not listed are zero, as `Array(alloc)` leaves them).
unsafe fn new_tree<E: Bpt>(alloc: *mut u8) -> *mut u8 {
    let p = operator_new(E::TREE_SIZE);
    // get_alloc()'s check_alloc() runs after the allocation; the storage is
    // freed if it throws.
    struct Free(*mut u8, usize);
    impl Drop for Free {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, self.1) }
        }
    }
    let g = Free(p, E::TREE_SIZE);
    super::check_alloc(alloc);
    core::mem::forget(g);
    construct_tree::<E>(p, alloc);
    p
}

/// `UpdateStatus Set<T>::init_from_parent(bool allow_create) const`
pub(crate) unsafe fn init_from_parent<E: Bpt>(this: *mut u8, allow_create: bool) -> i32 {
    // Base::update_content_version()
    wr(this, CONTENT_VERSION, alloc_content_version(rd(this, ALLOC)));
    if tree(this).is_null() {
        let t = new_tree::<E>(rd(this, ALLOC));
        tree_reset(this, t);
        // m_tree->set_parent(this, 0)
        let t = tree(this);
        wr::<*mut u8>(t, L::BPlusTreeBase_m_parent, this.add(AP));
        wr::<usize>(t, L::BPlusTreeBase_m_ndx_in_parent, 0);
        let root: *mut u8 = rd(t, L::BPlusTreeBase_m_root);
        if !root.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) =
                core::mem::transmute(vfn(root, NODE_SET_PARENT_VSLOT));
            f(root, this.add(AP), 0);
        }
    }
    // Base::get_collection_ref()
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*const u8, u64, u32) -> usize =
        core::mem::transmute(vfn(p, CP_GET_COLLECTION_REF_VSLOT));
    let r = f(p, rd(this, INDEX), COLLECTION_TYPE_SET);
    crate::collection::do_init_from_parent(tree(this), r, (allow_create) as u32)
}

/// `size_t Set<T>::size() const`
pub(crate) unsafe fn size<E: Bpt>(this: *mut u8) -> usize {
    if update_if_needed::<E>(this) != DETACHED {
        tree_size(tree(this))
    } else {
        0
    }
}

/// The inline `Set<T>::get(ndx)`.
pub(crate) unsafe fn get<E: Bpt>(this: *mut u8, ndx: usize) -> E::V {
    let sz = size::<E>(this);
    if ndx >= sz {
        out_of_bounds(this, GET_MSG.as_ptr(), ndx, sz);
    }
    Tree::<E>::from_ptr(tree(this)).get_uncached(ndx)
}

/// `bool Set<T>::is_null(size_t ndx) const`
pub(crate) unsafe fn is_null<E: Bpt>(this: *mut u8, ndx: usize) -> bool {
    if rd::<u8>(this, NULLABLE) == 0 {
        return false;
    }
    let v = get::<E>(this, ndx);
    E::is_null(&v)
}

/// `Mixed Set<T>::get_any(size_t ndx) const`
pub(crate) unsafe fn get_any<E: Bpt>(ret: *mut M, this: *mut u8, ndx: usize) -> *mut M {
    ret.write(E::to_mixed(get::<E>(this, ndx)));
    ret
}

// ---------------------------------------------------------------------------
// Lookup

/// `iterator Set<T>::find_impl(const T& value) const`: `std::lower_bound`.
unsafe fn lower_bound<E: Bpt>(this: *mut u8, value: &E::V) -> usize {
    let mut len = size::<E>(this) as isize;
    let mut first = 0usize;
    while len > 0 {
        let half = len >> 1;
        let mid = first + half as usize;
        let v = get::<E>(this, mid);
        if E::lt(&v, value) {
            first = mid + 1;
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    first
}

pub(crate) unsafe fn find_impl<E: Bpt>(ret: *mut Iter<E::V>, this: *mut u8, value: *const E::V) -> *mut Iter<E::V> {
    let ndx = lower_bound::<E>(this, &*value);
    ret.write(Iter { val: MaybeUninit::zeroed(), list: this, ndx });
    ret
}

/// `size_t Set<T>::find(T value) const`
pub(crate) unsafe fn find<E: Bpt>(this: *mut u8, value: E::V) -> usize {
    let ndx = lower_bound::<E>(this, &value);
    if ndx != size::<E>(this) && E::eq(&get::<E>(this, ndx), &value) {
        ndx
    } else {
        usize::MAX
    }
}

/// `size_t Set<T>::find_any(Mixed value) const`
pub(crate) unsafe fn find_any<E: Bpt>(this: *mut u8, value: M) -> usize {
    if E::MIXED {
        return find::<E>(this, E::from_mixed(&value));
    }
    if value.m_type == 0 {
        if rd::<u8>(this, NULLABLE) == 0 {
            return usize::MAX;
        }
        return find::<E>(this, E::default_value(true));
    }
    find::<E>(this, E::from_mixed(&value))
}

// ---------------------------------------------------------------------------
// Modification

/// `Set<T>::do_insert(ndx, value)`
unsafe fn do_insert<E: Bpt>(this: *mut u8, ndx: usize, value: E::V) {
    if E::MIXED {
        crate::set::mixed_do_insert(this, ndx, core::mem::transmute_copy(&value));
        return;
    }
    if E::LINK {
        let v: super::elem::Link = core::mem::transmute_copy(&value);
        crate::set::objlink_do_insert(this, ndx, core::mem::transmute(v));
        return;
    }
    Tree::<E>::from_ptr(tree(this)).insert(ndx, value);
}

/// `Set<T>::do_erase(ndx)`
unsafe fn do_erase<E: Bpt>(this: *mut u8, ndx: usize) {
    if E::MIXED {
        crate::set::mixed_do_erase(this, ndx);
        return;
    }
    if E::LINK {
        crate::set::objlink_do_erase(this, ndx);
        return;
    }
    let t = tree(this);
    let f: unsafe extern "C-unwind" fn(*mut u8, usize) = core::mem::transmute(vfn(t, L::BPlusTreeBase_erase_VSLOT));
    f(t, ndx)
}

/// `std::pair<size_t, bool> Set<T>::insert(T value)`
pub(crate) unsafe fn insert<E: Bpt>(this: *mut u8, value: E::V) -> Pair {
    ensure_created::<E>(this);
    if rd::<u8>(this, NULLABLE) == 0 && E::is_null(&value) {
        throw_invalid_null(this);
    }
    let ndx = lower_bound::<E>(this, &value);
    if ndx != size::<E>(this) && E::eq(&get::<E>(this, ndx), &value) {
        return Pair { ndx, ok: false };
    }
    let repl = get_replication(this);
    if !repl.is_null() {
        crate::set::insert_repl(this, repl, ndx, core::mem::transmute(E::to_mixed(value)));
    }
    do_insert::<E>(this, ndx, value);
    bump_content_version(this);
    Pair { ndx, ok: true }
}

/// `std::pair<size_t, bool> Set<T>::erase(T value)`
pub(crate) unsafe fn erase<E: Bpt>(this: *mut u8, value: E::V) -> Pair {
    let ndx = lower_bound::<E>(this, &value);
    if ndx == size::<E>(this) || !E::eq(&get::<E>(this, ndx), &value) {
        return Pair { ndx: usize::MAX, ok: false };
    }
    let repl = get_replication(this);
    if !repl.is_null() {
        crate::set::erase_repl(this, repl, ndx, core::mem::transmute(E::to_mixed(value)));
    }
    do_erase::<E>(this, ndx);
    bump_content_version(this);
    Pair { ndx, ok: true }
}

pub(crate) unsafe fn insert_null<E: Bpt>(this: *mut u8) -> Pair {
    insert::<E>(this, E::default_value(rd::<u8>(this, NULLABLE) != 0))
}
pub(crate) unsafe fn erase_null<E: Bpt>(this: *mut u8) -> Pair {
    erase::<E>(this, E::default_value(rd::<u8>(this, NULLABLE) != 0))
}
pub(crate) unsafe fn insert_any<E: Bpt>(this: *mut u8, value: M) -> Pair {
    if E::MIXED {
        return insert::<E>(this, E::from_mixed(&value));
    }
    if value.m_type == 0 {
        insert_null::<E>(this)
    } else {
        insert::<E>(this, E::from_mixed(&value))
    }
}
pub(crate) unsafe fn erase_any<E: Bpt>(this: *mut u8, value: M) -> Pair {
    if E::MIXED {
        return erase::<E>(this, E::from_mixed(&value));
    }
    if value.m_type == 0 {
        erase_null::<E>(this)
    } else {
        erase::<E>(this, E::from_mixed(&value))
    }
}

/// `void Set<T>::clear()`
pub(crate) unsafe fn clear<E: Bpt>(this: *mut u8) {
    if size::<E>(this) > 0 {
        let repl = get_replication(this);
        if !repl.is_null() {
            crate::set::clear_repl(this, repl);
        }
        if E::MIXED {
            crate::set::mixed_do_clear(this);
        } else {
            let t = tree(this);
            let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(t, TREE_CLEAR_VSLOT));
            f(t);
        }
        bump_content_version(this);
    }
}

// ---------------------------------------------------------------------------
// Aggregates (MinHelper / MaxHelper / SumHelper / AverageHelper)

pub(crate) unsafe fn min<E: Bpt>(ret: *mut OptM, this: *mut u8, ret_ndx: *mut usize) -> *mut OptM {
    agg_min_max::<E>(ret, this, ret_ndx, false)
}
pub(crate) unsafe fn max<E: Bpt>(ret: *mut OptM, this: *mut u8, ret_ndx: *mut usize) -> *mut OptM {
    agg_min_max::<E>(ret, this, ret_ndx, true)
}
unsafe fn agg_min_max<E: Bpt>(ret: *mut OptM, this: *mut u8, ret_ndx: *mut usize, is_max: bool) -> *mut OptM {
    let tree = attached_tree::<E>(this);
    ret.write(lst_agg::min_max::<E>(tree, ret_ndx.as_mut(), is_max));
    ret
}

/// `m_tree`, or null if the set is detached.
unsafe fn attached_tree<E: Bpt>(this: *mut u8) -> *mut u8 {
    if update_if_needed::<E>(this) != DETACHED {
        tree(this)
    } else {
        core::ptr::null_mut()
    }
}

pub(crate) unsafe fn sum<E: Bpt>(ret: *mut OptM, this: *mut u8, ret_cnt: *mut usize) -> *mut OptM {
    let tree = attached_tree::<E>(this);
    ret.write(lst_agg::sum::<E>(tree, ret_cnt.as_mut()));
    ret
}

pub(crate) unsafe fn avg<E: Bpt>(ret: *mut OptM, this: *mut u8, ret_cnt: *mut usize) -> *mut OptM {
    let tree = attached_tree::<E>(this);
    ret.write(lst_agg::avg::<E>(tree, ret_cnt.as_mut()));
    ret
}

// ---------------------------------------------------------------------------
// Sorting, copies, destruction

pub(crate) unsafe fn sort<E: Bpt>(this: *mut u8, indices: *mut u8, ascending: bool) {
    let sz = size::<E>(this);
    crate::set::set_sorted_indices(sz, indices, (ascending) as u32);
}

pub(crate) unsafe fn distinct<E: Bpt>(this: *mut u8, indices: *mut u8, order: OptBoolArg) {
    let ascending = !order.e || order.v != 0;
    let sz = size::<E>(this);
    crate::set::set_sorted_indices(sz, indices, (ascending) as u32);
}

/// `Set(const Set& other)` into fresh storage: the base copy, this class's
/// vptrs, then `reset_content_version()`.
pub(crate) unsafe fn copy_construct(p: *mut u8, other: *const u8, vtable: *const u8) {
    super::cbi_set_copy_c2(p, other);
    wr(p, 0, vtable.add(0x10));
    wr(p, AP, vtable.add(0x168));
    wr::<u64>(p, CONTENT_VERSION, 0);
}

/// `SetBasePtr Set<T>::clone() const`: `std::make_unique<Set<T>>(*this)`.
pub(crate) unsafe fn clone(ret: *mut *mut u8, this: *const u8, vtable: *const u8) -> *mut *mut u8 {
    let p = operator_new(SET_SIZE);
    copy_construct(p, this, vtable);
    *ret = p;
    ret
}

/// `CollectionBasePtr Set<T>::clone_collection() const`: the `unique_ptr`
/// turned into a `shared_ptr` with a `_Sp_counted_deleter`.
pub(crate) unsafe fn clone_collection(ret: *mut [*mut u8; 2], this: *const u8, vtable: *const u8, sp_vtable: *const u8) -> *mut [*mut u8; 2] {
    let p = operator_new(SET_SIZE);
    copy_construct(p, this, vtable);
    (*ret)[0] = p;
    (*ret)[1] = core::ptr::null_mut();
    // If the control block cannot be allocated, the Set is destroyed.
    struct G(*mut u8, *const u8);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe {
                d1_at(self.0, self.1);
                operator_delete(self.0, SET_SIZE);
            }
        }
    }
    let g = G(p, vtable);
    let cb = super::new_sp_deleter(sp_vtable, p);
    core::mem::forget(g);
    (*ret)[1] = cb;
    ret
}

/// `Set<T>::~Set()` at `this`, with this class's vtable.
pub(crate) unsafe fn d1_at(this: *mut u8, vtable: *const u8) {
    wr(this, 0, vtable.add(0x10));
    wr(this, AP, vtable.add(0x168));
    cbi_set_d2(this);
}

/// Exports one `Set<T>` member under its C++ name.
macro_rules! set_fn {
    ($e:ident, d1, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                set_t::d1_at(this, <$e as Vt>::vt())
            }
        };
    };
    ($e:ident, d0, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                set_t::d1_at(this, <$e as Vt>::vt());
                super::operator_delete_sized(this, set_t::SET_SIZE)
            }
        };
    };
    ($e:ident, thunk_d1, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                set_t::d1_at(this.sub(set_t::AP), <$e as Vt>::vt())
            }
        };
    };
    ($e:ident, thunk_d0, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                let p = this.sub(set_t::AP);
                set_t::d1_at(p, <$e as Vt>::vt());
                super::operator_delete_sized(p, set_t::SET_SIZE)
            }
        };
    };
    ($e:ident, update_if_needed, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) -> i32 {
                set_t::update_if_needed::<$e>(this)
            }
        };
    };
    ($e:ident, init_from_parent, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, allow_create: u32) -> i32 {
                // GCC leaves the upper bits of narrow argument registers undefined.
                let allow_create: bool = allow_create as u8 != 0;
                set_t::init_from_parent::<$e>(this, allow_create)
            }
        };
    };
    ($e:ident, size, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) -> usize {
                set_t::size::<$e>(this)
            }
        };
    };
    ($e:ident, is_null, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize) -> bool {
                set_t::is_null::<$e>(this, ndx)
            }
        };
    };
    ($e:ident, get_any, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut M, this: *mut u8, ndx: usize) -> *mut M {
                set_t::get_any::<$e>(ret, this, ndx)
            }
        };
    };
    ($e:ident, find_any, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, v: M) -> usize {
                set_t::find_any::<$e>(this, v)
            }
        };
    };
    ($e:ident, find, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, v: <<$e as Elem>::V as crate::abi_narrow::Narrow>::Reg) -> usize {
                let v = <<$e as Elem>::V as crate::abi_narrow::Narrow>::from_reg(v);
                set_t::find::<$e>(this, v)
            }
        };
    };
    ($e:ident, find_impl, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(
                ret: *mut set_t::Iter<<$e as Elem>::V>,
                this: *mut u8,
                v: *const <$e as Elem>::V,
            ) -> *mut set_t::Iter<<$e as Elem>::V> {
                set_t::find_impl::<$e>(ret, this, v)
            }
        };
    };
    ($e:ident, insert, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, v: <<$e as Elem>::V as crate::abi_narrow::Narrow>::Reg) -> set_t::Pair {
                let v = <<$e as Elem>::V as crate::abi_narrow::Narrow>::from_reg(v);
                set_t::insert::<$e>(this, v)
            }
        };
    };
    ($e:ident, erase, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, v: <<$e as Elem>::V as crate::abi_narrow::Narrow>::Reg) -> set_t::Pair {
                let v = <<$e as Elem>::V as crate::abi_narrow::Narrow>::from_reg(v);
                set_t::erase::<$e>(this, v)
            }
        };
    };
    ($e:ident, insert_any, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, v: M) -> set_t::Pair {
                set_t::insert_any::<$e>(this, v)
            }
        };
    };
    ($e:ident, erase_any, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, v: M) -> set_t::Pair {
                set_t::erase_any::<$e>(this, v)
            }
        };
    };
    ($e:ident, insert_null, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) -> set_t::Pair {
                set_t::insert_null::<$e>(this)
            }
        };
    };
    ($e:ident, erase_null, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) -> set_t::Pair {
                set_t::erase_null::<$e>(this)
            }
        };
    };
    ($e:ident, clear, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                set_t::clear::<$e>(this)
            }
        };
    };
    ($e:ident, $agg:ident, $sym:literal) => {
        set_fn!(@agg $e, $agg, $sym);
    };
    (@agg $e:ident, min, $sym:literal) => { set_fn!(@aggf $e, min, $sym); };
    (@agg $e:ident, max, $sym:literal) => { set_fn!(@aggf $e, max, $sym); };
    (@agg $e:ident, sum, $sym:literal) => { set_fn!(@aggf $e, sum, $sym); };
    (@agg $e:ident, avg, $sym:literal) => { set_fn!(@aggf $e, avg, $sym); };
    (@agg $e:ident, sort, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, indices: *mut u8, ascending: u32) {
                // GCC leaves the upper bits of narrow argument registers undefined.
                let ascending: bool = ascending as u8 != 0;
                set_t::sort::<$e>(this, indices, ascending)
            }
        };
    };
    (@agg $e:ident, distinct, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, indices: *mut u8, order: set_t::OptBoolArg) {
                set_t::distinct::<$e>(this, indices, order)
            }
        };
    };
    (@agg $e:ident, clone, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
                set_t::clone(ret, this, <$e as Vt>::vt())
            }
        };
    };
    (@agg $e:ident, clone_collection, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut [*mut u8; 2], this: *const u8) -> *mut [*mut u8; 2] {
                set_t::clone_collection(ret, this, <$e as Vt>::vt(), <$e as Vt>::sp_vt())
            }
        };
    };
    (@aggf $e:ident, $f:ident, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut OptM, this: *mut u8, p: *mut usize) -> *mut OptM {
                set_t::$f::<$e>(ret, this, p)
            }
        };
    };
}

/// Exports one member of `_Sp_counted_deleter<Set<T>*, default_delete<...>>`.
macro_rules! sp_fn {
    ($e:ident, dispose, $sym:literal, $dd:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                let p: *mut u8 = super::rd(this, 0x10);
                if !p.is_null() {
                    set_t::d1_at(p, <$e as Vt>::vt());
                    super::operator_delete_sized(p, set_t::SET_SIZE)
                }
            }
        };
    };
    ($e:ident, destroy, $sym:literal, $dd:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                super::operator_delete_sized(this, super::SP_DELETER_SIZE)
            }
        };
    };
    ($e:ident, d1, $sym:literal, $dd:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(_this: *mut u8) {}
        };
    };
    ($e:ident, d0, $sym:literal, $dd:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                super::operator_delete_sized(this, super::SP_DELETER_SIZE)
            }
        };
    };
    ($e:ident, get_deleter, $sym:literal, $dd:literal) => {
        const _: () = {
            extern "C" {
                #[link_name = $dd]
                static DD_NAME: [u8; 0];
            }
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ti: *const u8) -> *mut u8 {
                super::sp_get_deleter(this, ti, (&raw const DD_NAME).cast())
            }
        };
    };
}

pub(crate) use set_fn;
pub(crate) use sp_fn;

/// This class's vtable and its deleter's (both defined in rtti.s).
pub(crate) trait Vt {
    fn vt() -> *const u8;
    fn sp_vt() -> *const u8;
}

macro_rules! vt_impl {
    ($e:ident, $vt:literal, $sp:literal) => {
        impl Vt for $e {
            fn vt() -> *const u8 {
                extern "C" {
                    #[link_name = $vt]
                    static VT: [*const u8; 0];
                }
                (&raw const VT).cast()
            }
            fn sp_vt() -> *const u8 {
                extern "C" {
                    #[link_name = $sp]
                    static SPVT: [*const u8; 0];
                }
                (&raw const SPVT).cast()
            }
        }
    };
}
pub(crate) use vt_impl;
