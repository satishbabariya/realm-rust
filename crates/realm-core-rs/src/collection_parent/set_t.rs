//! `Set<T>` (set.hpp) for the element types of `elem.rs`, and the `set_fn!` / `sp_fn!` macros that
//! export one instantiation under its C++ name (the table is `exports.rs`).
//!
//! `size()` and `get()` go through `update_if_needed()` each time, as in C++. `find_impl` is
//! libstdc++'s `lower_bound` over the set's iterators.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::marker::PhantomData;
use core::mem::{offset_of, MaybeUninit};
use core::ptr::{addr_of_mut, null_mut};

use super::elem::{BinE, Bool, Dec, OidE, OptBoolE, OptF32E, OptF64E, OptI64E, OptOidE, OptUuidE, StrE, TsE, UuidE};
use super::elem::{F32, F64, I64};
use super::{new_sp_deleter, OptM, COL_ATTR_SET, M};
use crate::abi::layout as L;
use crate::bpt::{Bpt, Tree};
use crate::bplustree::TreeRef;
use crate::collection::base::{CollectionBaseImpl, CollectionType, UpdateStatus};
use crate::collection::base::CollectionBase;
use crate::collection::{do_init_from_parent, out_of_bounds};
use crate::cxx::{operator_delete, with_object};
use crate::error_codes::code;
use crate::libstdcxx::{CxxBox, StdVec};
use crate::lst::{agg as lst_agg, KeyE, LstE};
use crate::obj::Obj;
use crate::set::{fill_indices, SetBase};
use crate::throw::{throw, Class};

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
    #[link_name = "_ZN5realm7SetBase18throw_invalid_nullEv"]
    fn throw_invalid_null(this: *mut u8);
}

/// An element type of sets. The defaults are for a type without links.
pub(crate) trait SetElem: Bpt + Vt {
    /// `check_column_type<T>(col)`. The null key is allowed.
    fn check_column_type(col: i64);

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
    ($($E:ty),*) => {$(
        impl SetElem for $E {
            fn check_column_type(col: i64) {
                <Self as LstE>::check_column_type(col) // Throws
            }
        }
    )*};
}
without_links!(I64, Bool, F32, F64, StrE, BinE, TsE, OidE, Dec, UuidE);
without_links!(OptI64E, OptBoolE, OptF32E, OptF64E, OptOidE, OptUuidE);

/// A C++ `Set<T>`. A reference to one makes the promises of [`SetBase`]. The tree is one of this
/// type.
///
/// A string or binary value from the set points into the file, so its data is readable until the
/// set changes.
#[repr(C)]
pub(crate) struct Set<E> {
    pub(crate) set: SetBase,
    pub(crate) base: CollectionBaseImpl,
    element: PhantomData<E>,
}
const BASE: usize = offset_of!(Set<I64>, base);
const _: () = {
    assert!(size_of::<Set<I64>>() == 0xc0);
    assert!(BASE + 8 == L::SetImpl_m_obj_mem);
};

impl<E: SetElem + SpVt> Set<E> {
    /// `std::shared_ptr<CollectionBase>(std::make_unique<Set<T>>())`: a set without a column.
    pub(crate) fn new_empty_shared() -> crate::shared_ptr::SharedPtr {
        // SAFETY: this constructs a set of this class, which does not throw.
        let set = unsafe { crate::libstdcxx::CxxBox::construct(|this| Self::construct_empty(this)) }.into_raw(); // Throws
        // SAFETY: the set is from `operator new`, and only the block owns it.
        let delete = |p: *mut u8| unsafe { Self::delete(p.cast()) };
        let owner = super::Owner { collection: set.cast(), delete };
        let shared = owner.into_shared(E::sp_vt().cast()); // Throws
        // SAFETY: the only reference is that of the result.
        unsafe { crate::shared_ptr::SharedPtr::from_raw(shared) }
    }
}

/// Construction, destruction and the state of the accessor.
impl<E: SetElem> Set<E> {
    /// # Safety
    /// `this` must point to a `Set<E>` as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    fn as_ptr(&self) -> *mut u8 {
        self.set.as_ptr()
    }

    /// Constructs a set with this state.
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    unsafe fn write(this: *mut Self, base: CollectionBaseImpl) {
        // SAFETY: same contract. The vtable has this address point.
        unsafe { this.write(Set { set: SetBase::new(E::vt().add(VPTR)), base, element: PhantomData }) }
    }

    /// `Set()`: a set without a column.
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    pub(crate) unsafe fn construct_empty(this: *mut Self) {
        // SAFETY: same contract. The vtable has this address point.
        unsafe { Self::write(this, CollectionBaseImpl::empty(E::vt().add(ARRAY_PARENT_VPTR))) }
    }

    /// `Set(col_key)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// `this` must be writable. The set must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self, col: i64) {
        // SAFETY: same contract. The vtable has this address point.
        unsafe { Self::write(this, CollectionBaseImpl::new(E::vt().add(ARRAY_PARENT_VPTR), col)) }
        if col & COL_ATTR_SET == 0 {
            throw(Class::InvalidArgument, code::TypeMismatch, b"Property not a set");
        }
        E::check_column_type(col); // Throws
    }

    /// `Set(obj, col_key)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    pub(crate) unsafe fn construct_with_owner(this: *mut Self, owner: &Obj, col: i64) {
        // SAFETY: same contract. The set has no tree yet, and nothing else that needs destruction.
        unsafe {
            Self::construct(this, col); // Throws
            CollectionBaseImpl::set_owner(addr_of_mut!((*this).base), owner, col); // Throws
        }
    }

    /// Runs `f` with `obj.get_set<T>(col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: this constructs a set, which stays in place and is destroyed as one.
        unsafe { with_object(|this| Self::construct_with_owner(this, owner, col), Self::destroy, f) } // Throws
    }

    /// `Set(const Set& other)`
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    pub(crate) unsafe fn copy_construct(this: *mut Self, other: &Self) {
        // SAFETY: same contract. The vtable has these address points.
        unsafe {
            let vptr = E::vt().add(ARRAY_PARENT_VPTR);
            CollectionBaseImpl::copy_construct(addr_of_mut!((*this).base), &other.base, vptr);
            addr_of_mut!((*this).set).write(SetBase::new(E::vt().add(VPTR)));
        }
    }

    /// `clone()`, as a pointer that owns the new set.
    pub(crate) fn clone_unique(&self) -> *mut Self {
        // SAFETY: this constructs a set. The box has nothing to drop but the block, and that is
        // for the caller.
        unsafe { CxxBox::construct(|this| Self::copy_construct(this, self)).into_raw() } // Throws
    }

    /// `~Set()`
    ///
    /// # Safety
    /// `this` must point to a set that is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. The tree goes last. Its destructor does not use the set.
        unsafe {
            CollectionBaseImpl::destroy(addr_of_mut!((*this).base));
            (*this).set.reset_tree(null_mut());
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// As for [`destroy`](Self::destroy). The set must be from `operator new`.
    pub(crate) unsafe fn delete(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            Self::destroy(this);
            operator_delete(this.cast(), size_of::<Self>());
        }
    }

    fn try_tree(&self) -> Option<Tree<'_, E>> {
        let tree = self.tree_ptr();
        // SAFETY: if the tree is not null, it is one of this type.
        (!tree.is_null()).then(|| unsafe { Tree::from_ptr(tree) })
    }

    /// `m_tree.get()`
    pub(crate) fn tree_ptr(&self) -> *mut u8 {
        self.set.tree.get()
    }

    /// `*m_tree`
    pub(crate) fn tree(&self) -> Tree<'_, E> {
        self.try_tree().expect("the set has a tree")
    }

    fn has_attached_tree(&self) -> bool {
        self.try_tree().is_some_and(|tree| tree.is_attached())
    }

    /// `update_if_needed()`
    pub(crate) fn update_if_needed(&self) -> UpdateStatus {
        // Throws
        match self.base.update_status() {
            UpdateStatus::Detached => {
                self.set.reset_tree(null_mut());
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
        if self.tree_ptr().is_null() {
            self.set.tree.set(self.base.new_tree::<E>()); // Throws
        }
        let r#ref = self.base.collection_ref(CollectionType::Set); // Throws
        // SAFETY: the ref is 0 or that of a tree of this type.
        unsafe { do_init_from_parent(TreeRef::from_ptr(self.tree_ptr()), r#ref, allow_create.into()) } // Throws
    }

    /// The tree, or `None` if the set is detached.
    fn updated_tree(&self) -> Option<Tree<'_, E>> {
        // Throws
        (self.update_if_needed() != UpdateStatus::Detached).then(|| self.tree())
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
            unsafe { out_of_bounds(CollectionBase::from_ptr(self.as_ptr()), c"get()".as_ptr(), ndx, len) }
        }
        self.tree().get(ndx) // Throws
    }

    /// `is_null(ndx)`
    pub(crate) fn is_null(&self, ndx: usize) -> bool {
        self.base.is_nullable() && E::is_null(&self.get(ndx)) // Throws
    }

    /// `std::partition_point`: the index of the first element from `first` on that is not in the
    /// front part. `in_front` is true for the elements of that part.
    pub(crate) fn partition_point(&self, mut first: usize, in_front: impl Fn(&E::V) -> bool) -> usize {
        let mut len = self.len() - first; // Throws
        while len > 0 {
            let half = len / 2;
            let mid = first + half;
            if in_front(&self.get(mid)) {
                first = mid + 1;
                len -= half + 1;
            } else {
                len = half;
            }
        }
        first
    }

    /// `find_impl(value)`: the index of the first element that is not less than `value`.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    unsafe fn lower_bound(&self, value: &E::V) -> usize {
        // SAFETY: the data of both is readable.
        self.partition_point(0, |element| unsafe { E::lt(element, value) }) // Throws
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
                replication.set_insert(&self.set, ndx, E::to_mixed(value)); // Throws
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
            unsafe { replication.set_erase(&self.set, ndx, E::to_mixed(value)) } // Throws
        }
        E::do_erase(self, ndx); // Throws
        self.base.bump_content_version();
        Pair { ndx, ok: true }
    }

    /// Removes the link `value`, which the set has. Its backlink goes in another way.
    ///
    /// # Safety
    /// As for [`erase`](Self::erase).
    pub(crate) unsafe fn nullify(&self, value: E::V) {
        // SAFETY: same contract.
        unsafe {
            let ndx = self.search(&value).expect("the set has the link"); // Throws
            if let Some(replication) = self.base.replication() {
                replication.set_erase(&self.set, ndx, E::to_mixed(value)); // Throws
            }
            self.tree().erase(ndx); // Throws
        }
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
            replication.set_clear(&self.set); // Throws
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
    pub(crate) fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        fill_indices(indices, self.len(), ascending) // Throws
    }

    /// `clone_collection()`: a `shared_ptr` made from the `unique_ptr` of `clone()`.
    pub(crate) fn clone_shared(&self) -> [*mut u8; 2]
    where
        E: SpVt,
    {
        struct Owner<E: SetElem>(*mut Set<E>);
        impl<E: SetElem> Drop for Owner<E> {
            fn drop(&mut self) {
                // SAFETY: this owns the set.
                unsafe { Set::delete(self.0) }
            }
        }
        let owner = Owner(self.clone_unique()); // Throws
        let set = owner.0.cast();
        // SAFETY: the vtable is that of the deleter for this class.
        let control = unsafe { new_sp_deleter(E::sp_vt(), set) }; // Throws
        core::mem::forget(owner);
        [set, control]
    }
}

/// The vtable of a `Set<T>`.
pub(crate) trait Vt {
    fn vt() -> *const u8;
}

/// The vtable of the control block of the `shared_ptr` that `clone_collection()` makes (in rtti.s).
pub(crate) trait SpVt {
    fn sp_vt() -> *const u8;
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
            unsafe { Set::<$E>::$member(this.sub($offset).cast()) }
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
        export!($sym, fn(this: &Set<$E>, indices: &mut StdVec<usize>, ascending: u32) {
            // GCC leaves the upper bits of narrow argument registers undefined.
            this.sort(indices, ascending as u8 != 0)
        });
    };
    // A set has no duplicates, so this only sorts. The default is ascending.
    ($E:ident, distinct, $sym:literal) => {
        export!($sym, fn(this: &Set<$E>, indices: &mut StdVec<usize>, order: OptBoolArg) {
            this.sort(indices, !order.e || order.v != 0)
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
                    Set::<$E>::delete(this.object.cast())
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

/// Binds the vtable of a `Set<T>`, and that of the control block.
macro_rules! vt_impl {
    ($E:ident, $vt:literal, $sp:literal) => {
        vt_impl!($E, $vt);
        impl SpVt for $E {
            fn sp_vt() -> *const u8 {
                extern "C" {
                    #[link_name = $sp]
                    static VTABLE: [*const u8; 0];
                }
                (&raw const VTABLE).cast()
            }
        }
    };
    ($E:ident, $vt:literal) => {
        impl Vt for $E {
            fn vt() -> *const u8 {
                extern "C" {
                    #[link_name = $vt]
                    static VTABLE: [*const u8; 0];
                }
                (&raw const VTABLE).cast()
            }
        }
    };
}
pub(crate) use vt_impl;

// `LnkSet` never clones this set alone.
vt_impl!(KeyE, "_ZTVN5realm3SetINS_6ObjKeyEEE");
