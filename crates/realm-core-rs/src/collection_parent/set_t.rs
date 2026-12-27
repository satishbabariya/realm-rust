//! `Set<T>` (set.hpp) for the element types of `elem.rs`, and the `set_fn!` / `sp_fn!` macros that
//! export one instantiation under its C++ name (the table is `exports.rs`).
//!
//! `size()` and `get()` go through `update_if_needed()` each time, as in C++. `find_impl` is
//! libstdc++'s `lower_bound` over the set's iterators.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{offset_of, MaybeUninit};
use core::ptr::{addr_of_mut, null_mut};

use super::elem::{BinE, Bool, Dec, LinkE, MixE, OptBoolE, OptF32E, OptF64E, OptI64E, OptOidE, OptUuidE};
use super::elem::{OidE, StrE, TsE, UuidE, F32, F64, I64};
use super::{new_sp_deleter, OptM, M};
use crate::abi::layout as L;
use crate::bpt::{construct_tree, Bpt, Tree};
use crate::bplustree::TreeRef;
use crate::collection::base::{CollectionBaseImpl, CollectionType, UpdateStatus};
use crate::collection::{do_init_from_parent, out_of_bounds};
use crate::cxx::{operator_delete, operator_new};
use crate::libstdcxx::CxxBox;
use crate::lst::agg as lst_agg;
use crate::set;

/// Where the vtable of a `Set<T>` has the address points of the class and its `ArrayParent`.
const VPTR: usize = 0x10;
const ARRAY_PARENT_VPTR: usize = 0x168;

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
    val: MaybeUninit<V>,
    list: *const u8,
    ndx: usize,
}
/// `util::Optional<bool>` by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptBoolArg {
    pub v: u8,
    pub e: bool,
}
const _: () = {
    assert!(size_of::<Pair>() == 16 && align_of::<Pair>() == 8);
    assert!(size_of::<OptBoolArg>() == 2);
    assert!(size_of::<Iter<i64>>() == 24 && size_of::<Iter<[u64; 2]>>() == 32);
};

extern "C-unwind" {
    #[link_name = "_ZN5realm18CollectionBaseImplINS_7SetBaseEED2Ev"]
    pub(crate) fn cbi_set_d2(this: *mut u8);
    #[link_name = "_ZN5realm7SetBase18throw_invalid_nullEv"]
    fn throw_invalid_null(this: *mut u8);
}

core::arch::global_asm!(".weak _ZN5realm18CollectionBaseImplINS_7SetBaseEED2Ev", options(att_syntax));

/// An element type of sets. The defaults are for a type without links.
pub(crate) trait SetElem: Bpt {
    /// `do_insert(ndx, value)`
    ///
    /// # Safety
    /// As for [`Tree::insert`]. The set must have been created.
    unsafe fn do_insert(set: &Set<Self>, ndx: usize, value: Self::V) {
        // SAFETY: same contract.
        unsafe { set.tree().insert(ndx, value) } // Throws
    }

    /// `do_erase(ndx)`
    fn do_erase(set: &Set<Self>, ndx: usize) {
        set.tree().erase(ndx); // Throws
    }

    /// `do_clear()`
    fn do_clear(set: &Set<Self>) {
        set.tree().clear(); // Throws
    }
}

macro_rules! without_links {
    ($($E:ty),*) => { $(impl SetElem for $E {})* };
}
without_links!(I64, Bool, F32, F64, StrE, BinE, TsE, OidE, Dec, UuidE);
without_links!(OptI64E, OptBoolE, OptF32E, OptF64E, OptOidE, OptUuidE);

impl SetElem for LinkE {
    unsafe fn do_insert(set: &Set<Self>, ndx: usize, value: Self::V) {
        // SAFETY: this is a set of links.
        unsafe { set::objlink_do_insert(set.as_ptr(), ndx, value) } // Throws
    }
    fn do_erase(set: &Set<Self>, ndx: usize) {
        // SAFETY: this is a set of links.
        unsafe { set::objlink_do_erase(set.as_ptr(), ndx) } // Throws
    }
}

impl SetElem for MixE {
    unsafe fn do_insert(set: &Set<Self>, ndx: usize, value: M) {
        // SAFETY: this is a set of `Mixed`, and the contract is the same.
        unsafe { set::mixed_do_insert(set.as_ptr(), ndx, value) } // Throws
    }
    fn do_erase(set: &Set<Self>, ndx: usize) {
        // SAFETY: this is a set of `Mixed`.
        unsafe { set::mixed_do_erase(set.as_ptr(), ndx) } // Throws
    }
    fn do_clear(set: &Set<Self>) {
        // SAFETY: this is a set of `Mixed`.
        unsafe { set::mixed_do_clear(set.as_ptr()) } // Throws
    }
}

/// A C++ `Set<T>`. A reference to one is a promise that it is constructed, and that its owner is
/// alive if it has one.
///
/// A string or binary value from the set points into the file, so its data is readable until the
/// set changes.
#[repr(C)]
pub(crate) struct Set<E> {
    vptr: Cell<*const u8>,
    /// Null, or a `BPlusTree<T>` that the set owns.
    tree: Cell<*mut u8>,
    base: CollectionBaseImpl,
    element: PhantomData<E>,
}
const BASE: usize = offset_of!(Set<I64>, base);
const _: () = {
    assert!(size_of::<Set<I64>>() == 0xc0);
    assert!(offset_of!(Set<I64>, tree) == L::SetBase_m_tree);
    assert!(BASE + 8 == L::SetImpl_m_obj_mem);
};

/// Construction, destruction and the state of the accessor.
impl<E: SetElem> Set<E> {
    /// # Safety
    /// `this` must point to a `Set<E>` as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    fn as_ptr(&self) -> *mut u8 {
        core::ptr::from_ref(self).cast_mut().cast()
    }

    /// `Set(col_key)`, without the checks of the column.
    ///
    /// # Safety
    /// As for [`copy_construct`](Self::copy_construct).
    pub(crate) unsafe fn construct(this: *mut Self, vtable: *const u8, col: i64) {
        // SAFETY: same contract. The vtable has these address points.
        unsafe {
            this.write(Set {
                vptr: Cell::new(vtable.add(VPTR)),
                tree: Cell::new(null_mut()),
                base: CollectionBaseImpl::new(vtable.add(ARRAY_PARENT_VPTR), col),
                element: PhantomData,
            });
        }
    }

    /// `Set(const Set& other)`
    ///
    /// # Safety
    /// `this` must be writable, and the set must stay there. `vtable` must be that of the class.
    unsafe fn copy_construct(this: *mut Self, other: &Self, vtable: *const u8) {
        // SAFETY: same contract. The vtable has these address points.
        unsafe {
            CollectionBaseImpl::copy_construct(addr_of_mut!((*this).base), &other.base, vtable.add(ARRAY_PARENT_VPTR));
            addr_of_mut!((*this).vptr).write(Cell::new(vtable.add(VPTR)));
            addr_of_mut!((*this).tree).write(Cell::new(null_mut()));
        }
    }

    /// `clone()`, as a pointer that owns the new set.
    fn boxed_clone(&self, vtable: *const u8) -> *mut Self {
        // SAFETY: this constructs a set. The box has nothing to drop but the block, and that is
        // for the caller.
        unsafe { CxxBox::construct(|this| Self::copy_construct(this, self, vtable)).into_raw() } // Throws
    }

    /// `~Set()`
    ///
    /// # Safety
    /// `this` must point to a set of the class with this vtable, that is not used again.
    pub(crate) unsafe fn destroy(this: *mut u8, vtable: *const u8) {
        // SAFETY: same contract.
        unsafe {
            let set = Self::from_ptr(this);
            set.vptr.set(vtable.add(VPTR));
            set.base.set_vptr(vtable.add(ARRAY_PARENT_VPTR));
            cbi_set_d2(this);
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// As for [`destroy`](Self::destroy). The set must be from `operator new`.
    pub(crate) unsafe fn delete(this: *mut u8, vtable: *const u8) {
        // SAFETY: same contract.
        unsafe {
            Self::destroy(this, vtable);
            operator_delete(this, size_of::<Self>());
        }
    }

    fn try_tree(&self) -> Option<Tree<'_, E>> {
        let tree = self.tree.get();
        // SAFETY: if the tree is not null, it is one of this type.
        (!tree.is_null()).then(|| unsafe { Tree::from_ptr(tree) })
    }

    /// `*m_tree`
    fn tree(&self) -> Tree<'_, E> {
        self.try_tree().expect("the set has a tree")
    }

    fn has_attached_tree(&self) -> bool {
        self.try_tree().is_some_and(|tree| tree.is_attached())
    }

    /// `m_tree.reset(tree)`
    fn reset_tree(&self, tree: *mut u8) {
        let old = self.tree.replace(tree);
        if !old.is_null() {
            // SAFETY: the set owned the tree, and does not have it any more.
            unsafe { TreeRef::from_ptr(old).delete() }
        }
    }

    /// `update_if_needed()`
    pub(crate) fn update_if_needed(&self) -> UpdateStatus {
        // Throws
        match self.base.update_status() {
            UpdateStatus::Detached => {
                self.reset_tree(null_mut());
                UpdateStatus::Detached
            }
            UpdateStatus::NoChange if self.has_attached_tree() => UpdateStatus::NoChange,
            _ => self.init_from_parent(false), // Throws
        }
    }

    /// `ensure_created()`
    fn ensure_created(&self) {
        if self.base.should_update() || !self.has_attached_tree() {
            self.init_from_parent(true); // Throws
        }
    }

    /// `init_from_parent(allow_create)`
    pub(crate) fn init_from_parent(&self, allow_create: bool) -> UpdateStatus {
        self.base.update_content_version();
        if self.tree.get().is_null() {
            // SAFETY: the tree gets the allocator and the `ArrayParent` of this set, which owns it.
            unsafe {
                self.tree.set(new_tree::<E>(&self.base)); // Throws
                TreeRef::from_ptr(self.tree.get()).set_parent(self.base.array_parent(), 0);
            }
        }
        let r#ref = self.base.collection_ref(CollectionType::Set); // Throws
        // SAFETY: the ref is 0 or that of a tree of this type.
        unsafe { do_init_from_parent(TreeRef::from_ptr(self.tree.get()), r#ref, allow_create.into()) } // Throws
    }

    /// The tree, or `None` if the set is detached.
    fn updated_tree(&self) -> Option<Tree<'_, E>> {
        // Throws
        (self.update_if_needed() != UpdateStatus::Detached).then(|| self.tree())
    }
}

/// `new BPlusTree<T>(get_alloc())`. The allocator is checked after the allocation.
///
/// # Safety
/// The collection must outlive the tree.
unsafe fn new_tree<E: Bpt>(base: &CollectionBaseImpl) -> *mut u8 {
    struct Block(*mut u8, usize);
    impl Drop for Block {
        fn drop(&mut self) {
            // SAFETY: the block is from `operator new`, and has this size.
            unsafe { operator_delete(self.0, self.1) }
        }
    }
    // SAFETY: the block has the size of the tree, which stays there.
    unsafe {
        let block = Block(operator_new(E::TREE_SIZE), E::TREE_SIZE); // Throws
        let alloc = base.allocator(); // Throws
        construct_tree::<E>(block.0, alloc);
        core::mem::ManuallyDrop::new(block).0
    }
}

/// The elements.
impl<E: SetElem> Set<E> {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.updated_tree().map_or(0, Tree::len) // Throws
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> E::V {
        let len = self.len(); // Throws
        if ndx >= len {
            // SAFETY: this is a collection.
            unsafe { out_of_bounds(self.as_ptr(), c"get()".as_ptr().cast(), ndx, len) }
        }
        self.tree().get(ndx) // Throws
    }

    /// `is_null(ndx)`
    pub(crate) fn is_null(&self, ndx: usize) -> bool {
        self.base.is_nullable() && E::is_null(&self.get(ndx)) // Throws
    }

    /// `find_impl(value)`: the index of the first element that is not less than `value`.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    unsafe fn lower_bound(&self, value: &E::V) -> usize {
        let mut first = 0;
        let mut len = self.len(); // Throws
        while len > 0 {
            let half = len / 2;
            let mid = first + half;
            // SAFETY: the data of both is readable.
            if unsafe { E::lt(&self.get(mid), value) } {
                first = mid + 1;
                len -= half + 1;
            } else {
                len = half;
            }
        }
        first
    }

    /// The index of `value`, or where it goes.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    unsafe fn search(&self, value: &E::V) -> Result<usize, usize> {
        // SAFETY: same contract.
        let ndx = unsafe { self.lower_bound(value) }; // Throws
        // SAFETY: the data of both is readable.
        if ndx != self.len() && unsafe { E::eq(&self.get(ndx), value) } {
            Ok(ndx)
        } else {
            Err(ndx)
        }
    }

    /// `find_impl(value)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find_impl(&self, value: &E::V) -> Iter<E::V> {
        // SAFETY: same contract.
        let ndx = unsafe { self.lower_bound(value) }; // Throws
        Iter { val: MaybeUninit::zeroed(), list: self.as_ptr(), ndx }
    }

    /// `find(value)`: `npos` if the set does not have it.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find(&self, value: E::V) -> usize {
        // SAFETY: same contract.
        unsafe { self.search(&value) }.unwrap_or(usize::MAX) // Throws
    }

    /// `find_any(value)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable. If it is not null, it must have the
    /// type of the elements.
    pub(crate) unsafe fn find_any(&self, value: M) -> usize {
        if !E::MIXED && value.m_type == 0 && !self.base.is_nullable() {
            return usize::MAX;
        }
        // SAFETY: same contract.
        unsafe { self.find(self.value_of(&value)) } // Throws
    }

    /// `insert(value)`: where the value is, and whether it is new.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable, and not in the set.
    pub(crate) unsafe fn insert(&self, value: E::V) -> Pair {
        self.ensure_created(); // Throws
        if !self.base.is_nullable() && E::is_null(&value) {
            // SAFETY: this is a set.
            unsafe { throw_invalid_null(self.as_ptr()) }
        }
        // Throws
        // SAFETY: same contract.
        let ndx = match unsafe { self.search(&value) } {
            Ok(ndx) => return Pair { ndx, ok: false },
            Err(ndx) => ndx,
        };
        // SAFETY: this is a set, which was created. The data of the value is readable.
        unsafe {
            if let Some(replication) = self.base.replication() {
                set::insert_repl(self.as_ptr(), replication.as_ptr(), ndx, E::to_mixed(value)); // Throws
            }
            E::do_insert(self, ndx, value); // Throws
        }
        self.base.bump_content_version();
        Pair { ndx, ok: true }
    }

    /// `erase(value)`: where the value was, and whether it was there.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable, and not in the set.
    pub(crate) unsafe fn erase(&self, value: E::V) -> Pair {
        // Throws
        // SAFETY: same contract.
        let Ok(ndx) = (unsafe { self.search(&value) }) else { return Pair { ndx: usize::MAX, ok: false } };
        if let Some(replication) = self.base.replication() {
            // SAFETY: this is a set. The data of the value is readable.
            unsafe { set::erase_repl(self.as_ptr(), replication.as_ptr(), ndx, E::to_mixed(value)) } // Throws
        }
        E::do_erase(self, ndx); // Throws
        self.base.bump_content_version();
        Pair { ndx, ok: true }
    }

    fn null_value(&self) -> E::V {
        E::default_value(self.base.is_nullable())
    }

    /// The value for `insert_any` and `erase_any`.
    fn value_of(&self, value: &M) -> E::V {
        if !E::MIXED && value.m_type == 0 {
            self.null_value()
        } else {
            E::from_mixed(value)
        }
    }

    /// `clear()`
    pub(crate) fn clear(&self) {
        // Throws
        if self.len() == 0 {
            return;
        }
        if let Some(replication) = self.base.replication() {
            // SAFETY: this is a set.
            unsafe { set::clear_repl(self.as_ptr(), replication.as_ptr()) } // Throws
        }
        E::do_clear(self); // Throws
        self.base.bump_content_version();
    }

    /// The tree for an aggregate, or null if the set is detached.
    fn aggregate_tree(&self) -> *mut u8 {
        self.updated_tree().map_or(null_mut(), Tree::as_ptr) // Throws
    }

    pub(crate) fn min(&self, ndx: Option<&mut usize>) -> OptM {
        // SAFETY: the tree is null or of this type.
        unsafe { lst_agg::min_max::<E>(self.aggregate_tree(), ndx, false) } // Throws
    }

    pub(crate) fn max(&self, ndx: Option<&mut usize>) -> OptM {
        // SAFETY: the tree is null or of this type.
        unsafe { lst_agg::min_max::<E>(self.aggregate_tree(), ndx, true) } // Throws
    }

    pub(crate) fn sum(&self, count: Option<&mut usize>) -> OptM {
        // SAFETY: the tree is null or of this type.
        unsafe { lst_agg::sum::<E>(self.aggregate_tree(), count) } // Throws
    }

    pub(crate) fn avg(&self, count: Option<&mut usize>) -> OptM {
        // SAFETY: the tree is null or of this type.
        unsafe { lst_agg::avg::<E>(self.aggregate_tree(), count) } // Throws
    }
}

/// The members in the form that C++ calls.
impl<E: SetElem> Set<E> {
    pub(crate) fn get_any(&self, ndx: usize) -> M {
        E::to_mixed(self.get(ndx)) // Throws
    }
    pub(crate) fn insert_null(&self) -> Pair {
        // SAFETY: a null or default value has no data.
        unsafe { self.insert(self.null_value()) } // Throws
    }
    pub(crate) fn erase_null(&self) -> Pair {
        // SAFETY: a null or default value has no data.
        unsafe { self.erase(self.null_value()) } // Throws
    }

    /// # Safety
    /// As for [`insert`](Self::insert). If the value is not null, it must have the type of the elements.
    pub(crate) unsafe fn insert_any(&self, value: M) -> Pair {
        // SAFETY: same contract.
        unsafe { self.insert(self.value_of(&value)) } // Throws
    }

    /// # Safety
    /// As for [`erase`](Self::erase). If the value is not null, it must have the type of the elements.
    pub(crate) unsafe fn erase_any(&self, value: M) -> Pair {
        // SAFETY: same contract.
        unsafe { self.erase(self.value_of(&value)) } // Throws
    }

    /// `sort(indices, ascending)`: a set is sorted, so these are all indices in one direction.
    ///
    /// # Safety
    /// `indices` must be a `std::vector<size_t>` that nothing else uses.
    pub(crate) unsafe fn sort(&self, indices: *mut u8, ascending: bool) {
        // SAFETY: same contract.
        unsafe { set::set_sorted_indices(self.len(), indices, ascending.into()) } // Throws
    }

    /// `clone_collection()`: a `shared_ptr` made from the `unique_ptr` of `clone()`.
    fn clone_collection(&self, vtable: *const u8, deleter_vtable: *const u8) -> [*mut u8; 2] {
        struct Owner<E: SetElem>(*mut Set<E>, *const u8);
        impl<E: SetElem> Drop for Owner<E> {
            fn drop(&mut self) {
                // SAFETY: this owns the set.
                unsafe { Set::<E>::delete(self.0.cast(), self.1) }
            }
        }
        let owner = Owner(self.boxed_clone(vtable), vtable); // Throws
        let set = owner.0.cast();
        // SAFETY: the vtable is that of the deleter for this class.
        let control = unsafe { new_sp_deleter(deleter_vtable, set) }; // Throws
        core::mem::forget(owner);
        [set, control]
    }
}

/// The vtable of a `Set<T>`, and that of the control block of its `shared_ptr` (in rtti.s).
pub(crate) trait Vt: SetElem {
    fn vt() -> *const u8;
    fn sp_vt() -> *const u8;
}

/// What the exports call. C++ guarantees what the types do not say.
impl<E: Vt> Set<E> {
    pub(crate) fn clone_unique(&self) -> *mut Self {
        self.boxed_clone(E::vt()) // Throws
    }
    pub(crate) fn clone_shared(&self) -> [*mut u8; 2] {
        self.clone_collection(E::vt(), E::sp_vt()) // Throws
    }
}

/// Exports one `Set<T>` member under its C++ name.
macro_rules! set_fn {
    ($E:ident, d1, $sym:literal) => {
        set_fn!(@destroy $E, destroy, 0, $sym);
    };
    ($E:ident, d0, $sym:literal) => {
        set_fn!(@destroy $E, delete, 0, $sym);
    };
    ($E:ident, thunk_d1, $sym:literal) => {
        set_fn!(@destroy $E, destroy, crate::collection_parent::set_t::ARRAY_PARENT, $sym);
    };
    ($E:ident, thunk_d0, $sym:literal) => {
        set_fn!(@destroy $E, delete, crate::collection_parent::set_t::ARRAY_PARENT, $sym);
    };
    // `this` of a thunk is the base at this offset.
    (@destroy $E:ident, $member:ident, $offset:expr, $sym:literal) => {
        export!($sym, unsafe fn(this: *mut u8) {
            // SAFETY: C++ destroys the set once, and allocated it if it deletes it.
            unsafe { Set::<$E>::$member(this.sub($offset), <$E as Vt>::vt()) }
        });
    };
    ($E:ident, update_if_needed, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>) -> UpdateStatus { this.update_if_needed() });
    };
    ($E:ident, init_from_parent, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>, allow_create: u32) -> UpdateStatus {
            // GCC leaves the upper bits of narrow argument registers undefined.
            this.init_from_parent(allow_create as u8 != 0)
        });
    };
    ($E:ident, size, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>) -> usize { this.len() });
    };
    ($E:ident, is_null, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>, ndx: usize) -> bool { this.is_null(ndx) });
    };
    ($E:ident, get_any, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>, ndx: usize) -> M { this.get_any(ndx) });
    };
    ($E:ident, find_any, $sym:literal) => {
        export!($sym, unsafe fn(this: &Set<$E>, value: M) -> usize {
            // SAFETY: C++ passes a valid value.
            unsafe { this.find_any(value) }
        });
    };
    ($E:ident, find_impl, $sym:literal) => {
        export!($sym, unsafe fn(this: &Set<$E>, value: &<$E as Elem>::V) -> Iter<<$E as Elem>::V> {
            // SAFETY: C++ passes a valid value.
            unsafe { this.find_impl(value) }
        });
    };
    ($E:ident, find, $sym:literal) => {
        export!($sym, unsafe fn(this: &Set<$E>, value: <<$E as Elem>::V as Narrow>::Reg) -> usize {
            // SAFETY: C++ passes a valid value.
            unsafe { this.find(Narrow::from_reg(value)) }
        });
    };
    ($E:ident, insert, $sym:literal) => {
        export!($sym, unsafe fn(this: &Set<$E>, value: <<$E as Elem>::V as Narrow>::Reg) -> Pair {
            // SAFETY: C++ passes a valid value.
            unsafe { this.insert(Narrow::from_reg(value)) }
        });
    };
    ($E:ident, erase, $sym:literal) => {
        export!($sym, unsafe fn(this: &Set<$E>, value: <<$E as Elem>::V as Narrow>::Reg) -> Pair {
            // SAFETY: C++ passes a valid value.
            unsafe { this.erase(Narrow::from_reg(value)) }
        });
    };
    ($E:ident, insert_any, $sym:literal) => {
        export!($sym, unsafe fn(this: &Set<$E>, value: M) -> Pair {
            // SAFETY: C++ passes a valid value.
            unsafe { this.insert_any(value) }
        });
    };
    ($E:ident, erase_any, $sym:literal) => {
        export!($sym, unsafe fn(this: &Set<$E>, value: M) -> Pair {
            // SAFETY: C++ passes a valid value.
            unsafe { this.erase_any(value) }
        });
    };
    ($E:ident, insert_null, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>) -> Pair { this.insert_null() });
    };
    ($E:ident, erase_null, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>) -> Pair { this.erase_null() });
    };
    ($E:ident, clear, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>) { this.clear() });
    };
    ($E:ident, sort, $sym:literal) => {
        export!($sym, unsafe fn(this: &Set<$E>, indices: *mut u8, ascending: u32) {
            // GCC leaves the upper bits of narrow argument registers undefined.
            // SAFETY: C++ passes a vector.
            unsafe { this.sort(indices, ascending as u8 != 0) }
        });
    };
    // A set has no duplicates, so this only sorts. The default is ascending.
    ($E:ident, distinct, $sym:literal) => {
        export!($sym, unsafe fn(this: &Set<$E>, indices: *mut u8, order: OptBoolArg) {
            // SAFETY: C++ passes a vector.
            unsafe { this.sort(indices, !order.e || order.v != 0) }
        });
    };
    // The results are `unique_ptr` and `shared_ptr`, which are returned in memory.
    ($E:ident, clone, $sym:literal) => {
        export!($sym, fn(result: &mut MaybeUninit<*mut Set<$E>>, this: &Set<$E>) -> *mut u8 {
            core::ptr::from_mut(result.write(this.clone_unique())).cast()
        });
    };
    ($E:ident, clone_collection, $sym:literal) => {
        export!($sym, fn(result: &mut MaybeUninit<[*mut u8; 2]>, this: &Set<$E>) -> *mut u8 {
            core::ptr::from_mut(result.write(this.clone_shared())).cast()
        });
    };
    // min, max, sum and avg
    ($E:ident, $aggregate:ident, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>, out: Option<&mut usize>) -> OptM { this.$aggregate(out) });
    };
}

/// Where the `ArrayParent` base is.
pub(crate) const ARRAY_PARENT: usize = BASE;

/// Exports one member of `_Sp_counted_deleter<Set<T>*, default_delete<...>>`.
macro_rules! sp_fn {
    ($E:ident, dispose, $sym:literal, $dd:literal) => {
        export!($sym, unsafe fn(this: &SpDeleter) {
            // SAFETY: the block owns the set, and C++ calls this once.
            unsafe {
                if !this.object.is_null() {
                    Set::<$E>::delete(this.object, <$E as Vt>::vt())
                }
            }
        });
    };
    ($E:ident, d1, $sym:literal, $dd:literal) => {
        export!($sym, fn(_this: *mut u8) {});
    };
    ($E:ident, d0, $sym:literal, $dd:literal) => {
        sp_fn!($E, destroy, $sym, $dd);
    };
    ($E:ident, destroy, $sym:literal, $dd:literal) => {
        export!($sym, unsafe fn(this: *mut SpDeleter) {
            // SAFETY: C++ frees the block once.
            unsafe { SpDeleter::free(this) }
        });
    };
    ($E:ident, get_deleter, $sym:literal, $dd:literal) => {
        export!($sym, unsafe fn(this: &SpDeleter, type_info: *const u8) -> *mut u8 {
            extern "C" {
                #[link_name = $dd]
                static NAME: [u8; 0];
            }
            // SAFETY: C++ passes a `std::type_info`. The other name is a string.
            unsafe { this.get_deleter(type_info, (&raw const NAME).cast()) }
        });
    };
}

pub(crate) use set_fn;
pub(crate) use sp_fn;

macro_rules! vt_impl {
    ($E:ident, $vt:literal, $sp:literal) => {
        impl Vt for $E {
            fn vt() -> *const u8 {
                extern "C" {
                    #[link_name = $vt]
                    static VTABLE: [*const u8; 0];
                }
                (&raw const VTABLE).cast()
            }
            fn sp_vt() -> *const u8 {
                extern "C" {
                    #[link_name = $sp]
                    static VTABLE: [*const u8; 0];
                }
                (&raw const VTABLE).cast()
            }
        }
    };
}
pub(crate) use vt_impl;
