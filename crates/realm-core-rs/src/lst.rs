//! Port of `realm/list.cpp` and of the `Lst<T>` templates in list.hpp, for every element type
//! except `Mixed` (lst/mixed.rs). `LnkLst` is in lst/lnk_lst.rs.
//!
//! Every member follows the header template's calls one for one: `size()` and `do_get()` go
//! through `update_if_needed()`, the tree is changed through the members of `bpt.rs`, and
//! replication sees the same calls in the same order. What the file format depends on:
//! - `init_from_parent` allocates the tree (`new BPlusTree<T>`) before it asks the parent for the
//!   ref. `ensure_created` allows it to create the tree, so the first insert into an empty list
//!   allocates the leaf.
//! - `move(from, to)` inserts a default value at the shifted `to`, swaps, then erases `from`: the
//!   leaf grows by one element before it shrinks.
//! - `resize` inserts defaults one at a time, then removes from the back.
//! - A list of strings keeps the string index of the column in step, and lists of links keep
//!   backlinks (lst/specialized.rs).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::ffi::{c_char, CStr};
use core::marker::PhantomData;
use core::mem::{offset_of, MaybeUninit};
use core::ptr::{addr_of_mut, null_mut};

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bplustree::TreeRef;
use crate::bpt::{export, Bpt, Tree};
use crate::collection::base::{CollectionBase, CollectionBaseImpl, CollectionType, UpdateStatus};
use crate::collection::{collection_d2, do_init_from_parent, out_of_bounds};
use crate::collection_parent::elem::{self as el, Elem};
use crate::collection_parent::set_t::OptBoolArg;
use crate::collection_parent::{OptM, Owner, SpDeleter, M};
use crate::cxx::{operator_delete, with_object, PendingException};
use crate::dictionary::json::call_with_mixed;
use crate::error_codes::code;
use crate::libstdcxx::{CxxBox, StdVec};
use crate::obj::Obj;
use crate::path_element::FullPath;
use crate::replication::handle::Replication;
use crate::throw::{throw, throw_format_in, Class};
use crate::to_json::mixed_to_json;
use crate::to_string::{OStream, Ostream};
use crate::types::{data_type, FunctionRef};

pub(crate) mod agg;
mod header_inline;
pub(crate) mod key;
pub(crate) mod lnk_lst;
pub(crate) mod misc;
pub(crate) mod mixed;
mod rtti;
pub(crate) mod sorted_view;
mod specialized;

pub(crate) use key::KeyE;

/// Where the vtable of a list has the address points of the class and its `ArrayParent`.
const VPTR: usize = 0x10;
const ARRAY_PARENT_VPTR: usize = 0x190;

const COL_ATTR_NULLABLE: i64 = 1 << 26;
const COL_ATTR_LIST: i64 = 1 << 27;
const COL_NULL: i64 = L::ColKey_null_value;

fn col_type(col: i64) -> i32 {
    ((col >> 16) & 0x3f) as i32
}

extern "C" {
    #[link_name = "_ZTVN5realm18CollectionBaseImplINS_7LstBaseEEE"]
    static CBI_LST_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14CollectionBaseE"]
    static COLLECTION_BASE_VTABLE: [*const u8; 0];
}

// ---------------------------------------------------------------------------
// LstBase

/// A C++ `CollectionBaseImpl<LstBase>`: what all lists start with. A reference to one is a
/// promise that the list is constructed, and that its owner is alive if it has one.
#[repr(C)]
pub(crate) struct ListBase {
    vptr: Cell<*const u8>,
    base: CollectionBaseImpl,
}

impl ListBase {
    /// # Safety
    /// `this` must point to a list as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    fn as_ptr(&self) -> *mut u8 {
        core::ptr::from_ref(self).cast_mut().cast()
    }

    pub(crate) fn collection(&self) -> &CollectionBase {
        // SAFETY: a list is a collection.
        unsafe { CollectionBase::from_ptr(self.as_ptr()) }
    }

    /// The virtual `insert_any(ndx, value)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable, and not in the list.
    pub(crate) unsafe fn insert_any(&self, ndx: usize, value: M) {
        type Insert = unsafe extern "C-unwind" fn(*mut u8, usize, M);
        // SAFETY: same contract. The slot has this signature.
        unsafe { vtable_fn::<Insert>(self.as_ptr(), L::LstBase_insert_any_VSLOT)(self.as_ptr(), ndx, value) }
        // Throws
    }

    /// The virtual `set_any(ndx, value)`
    ///
    /// # Safety
    /// As for [`insert_any`](Self::insert_any).
    pub(crate) unsafe fn set_any(&self, ndx: usize, value: M) {
        type Set = unsafe extern "C-unwind" fn(*mut u8, usize, M);
        // SAFETY: same contract. The slot has this signature.
        unsafe { vtable_fn::<Set>(self.as_ptr(), L::LstBase_set_any_VSLOT)(self.as_ptr(), ndx, value) } // Throws
    }

    /// The virtual `remove(from, to)`: removes the elements from `from` to before `to`.
    pub(crate) fn remove_range(&self, from: usize, to: usize) {
        type Remove = unsafe extern "C-unwind" fn(*mut u8, usize, usize);
        // SAFETY: the slot has this signature.
        unsafe { vtable_fn::<Remove>(self.as_ptr(), L::LstBase_remove_range_VSLOT)(self.as_ptr(), from, to) } // Throws
    }

    /// The virtual `move(from, to)`
    pub(crate) fn move_element(&self, from: usize, to: usize) {
        type Move = unsafe extern "C-unwind" fn(*mut u8, usize, usize);
        // SAFETY: the slot has this signature.
        unsafe { vtable_fn::<Move>(self.as_ptr(), L::LstBase_move_VSLOT)(self.as_ptr(), from, to) } // Throws
    }

    /// The virtual `get_data_type()`
    pub(crate) fn data_type(&self) -> i32 {
        type DataType = unsafe extern "C-unwind" fn(*const u8) -> i32;
        // SAFETY: the slot has this signature.
        unsafe { vtable_fn::<DataType>(self.as_ptr(), L::LstBase_get_data_type_VSLOT)(self.as_ptr()) }
    }

    /// Makes the list one of the class with this vtable.
    ///
    /// # Safety
    /// `vtable` must be that of a `Lst<T>` or of its base.
    unsafe fn set_vtable(&self, vtable: *const u8) {
        // SAFETY: the vtable has these address points.
        unsafe { self.set_vptrs(vtable.add(VPTR), vtable.add(ARRAY_PARENT_VPTR)) }
    }

    fn set_vptrs(&self, vptr: *const u8, array_parent_vptr: *const u8) {
        self.vptr.set(vptr);
        self.base.set_vptr(array_parent_vptr);
    }

    /// The virtual `size()`
    fn virtual_len(&self) -> usize {
        type Size = unsafe extern "C-unwind" fn(*const u8) -> usize;
        // SAFETY: the slot has this signature.
        unsafe { vtable_fn::<Size>(self.as_ptr(), L::CollectionBase_size_VSLOT)(self.as_ptr()) } // Throws
    }

    /// The virtual `get_any(ndx)`
    fn virtual_get_any(&self, ndx: usize) -> M {
        type GetAny = unsafe extern "C-unwind" fn(*const u8, usize) -> M;
        // SAFETY: the slot has this signature. A `Mixed` is returned in memory.
        unsafe { vtable_fn::<GetAny>(self.as_ptr(), L::CollectionBase_get_any_VSLOT)(self.as_ptr(), ndx) } // Throws
    }

    /// `validate_index(msg, ndx, size)`
    fn validate_index(&self, msg: &CStr, ndx: usize, size: usize) {
        if ndx >= size {
            // SAFETY: this is a collection.
            unsafe { out_of_bounds(CollectionBase::from_ptr(self.as_ptr()), msg.as_ptr(), ndx, size) }
        }
    }

    /// `throw InvalidArgument(ErrorCodes::PropertyNotNullable, util::format("List: %1", get_property_name()))`
    #[cold]
    fn throw_not_nullable(&self) -> ! {
        // The exception is allocated before the message is built.
        let pending = PendingException::new(L::Exception_SIZE);
        // SAFETY: this is a collection. The name is that of a column, which stays there.
        let name = unsafe { crate::to_string::string_printable(CollectionBase::from_ptr(self.as_ptr()).property_name()) }; // Throws
        throw_format_in(pending, Class::InvalidArgument, code::PropertyNotNullable, c"List: %1", &[name])
    }

    /// `swap_repl(repl, ndx1, ndx2)`: a swap as one or two moves.
    pub(crate) fn swap_repl(&self, replication: &Replication, ndx1: usize, ndx2: usize) {
        let (low, high) = (ndx1.min(ndx2), ndx1.max(ndx2));
        replication.list_move(self, high, low); // Throws
        if low + 1 != high {
            replication.list_move(self, low + 1, high); // Throws
        }
    }

    /// `to_json(out, mode, fn)`. `print_link` writes the links.
    ///
    /// # Safety
    /// `print_link` must be a function that takes a `const Mixed&`.
    unsafe fn to_json(&self, out: &mut OStream, mode: i32, print_link: FunctionRef) {
        // The size comes first: the tree can be allocated before the stream grows.
        let len = self.virtual_len(); // Throws
        out.write(b"["); // Throws
        for ndx in 0..len {
            if ndx > 0 {
                out.write(b","); // Throws
            }
            let value = self.virtual_get_any(ndx); // Throws
            // SAFETY: same contract. The data of the value is in the list.
            unsafe {
                if value.is_type(data_type::LINK) || value.is_type(data_type::TYPED_LINK) {
                    call_with_mixed(print_link, &value); // Throws
                } else {
                    mixed_to_json(&value, out.as_mut_ptr(), mode);
                }
            }
        }
        out.write(b"]"); // Throws
    }
}

export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE17get_update_statusEv", fn(this: &ListBase) -> UpdateStatus {
    this.base.update_status() // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE13should_updateEv", fn(this: &ListBase) -> bool {
    this.base.should_update() // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE15get_replicationEv", fn(this: &ListBase) -> Option<&Replication> {
    this.base.replication() // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE19get_table_uncheckedEv", fn(this: &ListBase) -> *mut u8 {
    this.base.table().as_ptr() // Throws
});
export!("_ZN5realm18CollectionBaseImplINS_7LstBaseEE20bump_content_versionEv", fn(this: &ListBase) {
    this.base.bump_content_version(); // Throws
});
export!("_ZN5realm18CollectionBaseImplINS_7LstBaseEE18bump_both_versionsEv", fn(this: &ListBase) {
    this.base.bump_both_versions(); // Throws
});
export!("_ZNK5realm7LstBase9swap_replEPNS_11ReplicationEmm",
    fn(this: &ListBase, replication: &Replication, ndx1: usize, ndx2: usize) {
        this.swap_repl(replication, ndx1, ndx2); // Throws
    }
);

/// `CollectionBaseImpl<LstBase>::CollectionBaseImpl(const CollectionBaseImpl&)`
///
/// # Safety
/// `this` must be writable, and `other` a constructed list.
#[export_name = "_ZN5realm18CollectionBaseImplINS_7LstBaseEEC2ERKS2_"]
pub unsafe extern "C-unwind" fn cbi_copy_c2(this: *mut u8, other: *const u8) {
    let this = this.cast::<ListBase>();
    // SAFETY: same contract. The vtable has these address points.
    unsafe {
        let vtable = (&raw const CBI_LST_VTABLE).cast::<u8>();
        addr_of_mut!((*this).vptr).write(Cell::new(vtable.add(VPTR)));
        let base = addr_of_mut!((*this).base);
        CollectionBaseImpl::copy_construct(base, &ListBase::from_ptr(other).base, vtable.add(ARRAY_PARENT_VPTR));
    }
}

/// `CollectionBaseImpl<LstBase>::~CollectionBaseImpl()` (D2)
///
/// # Safety
/// `this` must be a constructed list that is not used again.
#[export_name = "_ZN5realm18CollectionBaseImplINS_7LstBaseEED2Ev"]
pub unsafe extern "C-unwind" fn cbi_d2(this: *mut u8) {
    let list = this.cast::<ListBase>();
    // SAFETY: same contract. Each vptr is that of the class whose destructor runs.
    unsafe {
        (*list).set_vtable((&raw const CBI_LST_VTABLE).cast());
        CollectionBaseImpl::destroy(addr_of_mut!((*list).base));
        (*list).vptr.set((&raw const COLLECTION_BASE_VTABLE).cast::<u8>().add(VPTR));
        collection_d2(this);
    }
}

/// `void CollectionBaseImpl<LstBase>::to_json(std::ostream&, JSONOutputMode,
/// util::FunctionRef<void(const Mixed&)>) const`
///
/// # Safety
/// `this` must be a constructed list, `out` a stream that nothing else uses, and `print_link` such
/// a function.
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7LstBaseEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
pub unsafe extern "C-unwind" fn cbi_to_json(this: *const u8, out: *mut Ostream, mode: i32, print_link: FunctionRef) {
    // SAFETY: same contract.
    unsafe { ListBase::from_ptr(this).to_json(OStream::from_raw(out), mode, print_link) } // Throws
}

// ---------------------------------------------------------------------------
// The element types

/// The vtable of a `Lst<T>`, and that of the control block of its `shared_ptr` (in rtti.s).
pub(crate) trait LstVt {
    fn vt() -> *const u8;
    fn sp_vt() -> *const u8;
}

/// Binds the two vtables of one `Lst<T>`.
macro_rules! lst_vt {
    ($E:ident, $vt:literal, $sp:literal) => {
        impl LstVt for $E {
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

/// An element type of lists, except `Mixed`. The defaults are for a type that needs only the tree.
pub(crate) trait LstE: Bpt + LstVt {
    /// `ColumnTypeTraits<T>::id`, which is also the type of the column.
    const DATA_TYPE: i32;
    /// Whether the column must be nullable, or `None` if both are allowed.
    const NULLABLE: Option<bool> = None;

    /// `check_column_type<T>(col)`. The null key is allowed.
    fn check_column_type(col: i64) {
        let nullable = col & COL_ATTR_NULLABLE != 0;
        let matches = col_type(col) == Self::DATA_TYPE && Self::NULLABLE.is_none_or(|expected| nullable == expected);
        if col != COL_NULL && !matches {
            crate::collection_parent::throw_invalid_column_key();
        }
    }

    /// `do_set(ndx, value)`
    ///
    /// # Safety
    /// As for [`Tree::set`]. The list must have been created.
    unsafe fn do_set(list: &Lst<Self>, ndx: usize, value: Self::V) {
        // SAFETY: same contract.
        unsafe { list.tree().set(ndx, value) } // Throws
    }

    /// `do_insert(ndx, value)`
    ///
    /// # Safety
    /// As for [`Tree::insert`]. The list must have been created.
    unsafe fn do_insert(list: &Lst<Self>, ndx: usize, value: Self::V) {
        // SAFETY: same contract.
        unsafe { list.tree().insert(ndx, value) } // Throws
    }

    /// `do_remove(ndx)`
    fn do_remove(list: &Lst<Self>, ndx: usize) {
        list.tree().erase(ndx); // Throws
    }

    /// `do_clear()`
    fn do_clear(list: &Lst<Self>) {
        list.tree().clear(); // Throws
    }

    /// `translate_index(ndx)`: the index as the user of the list sees it.
    fn translate_index(_list: &Lst<Self>, ndx: usize) -> usize {
        ndx
    }
}

macro_rules! plain {
    ($($E:ident: $data_type:ident $(, nullable: $nullable:literal)?;)*) => {$(
        impl LstE for el::$E {
            const DATA_TYPE: i32 = L::$data_type;
            $(const NULLABLE: Option<bool> = Some($nullable);)?
        }
    )*};
}
plain! {
    I64: DataType_Int, nullable: false;
    OptI64E: DataType_Int, nullable: true;
    Bool: DataType_Bool;
    OptBoolE: DataType_Bool;
    BinE: DataType_Binary;
    TsE: DataType_Timestamp;
    F32: DataType_Float;
    OptF32E: DataType_Float;
    F64: DataType_Double;
    OptF64E: DataType_Double;
    Dec: DataType_Decimal;
    OidE: DataType_ObjectId;
    OptOidE: DataType_ObjectId;
    UuidE: DataType_UUID;
    OptUuidE: DataType_UUID;
}

// ---------------------------------------------------------------------------
// Lst<T>

/// A C++ `Lst<T>`. A reference to one makes the promises of [`ListBase`].
///
/// A string or binary value from the list points into the file, so its data is readable until the
/// list changes.
#[repr(C)]
pub(crate) struct Lst<E> {
    list: ListBase,
    /// Null, or a `BPlusTree<T>` that the list owns.
    tree: Cell<*mut u8>,
    element: PhantomData<E>,
}
/// Where the `ArrayParent` base is.
const ARRAY_PARENT: usize = offset_of!(ListBase, base);
const _: () = {
    assert!(size_of::<Lst<el::I64>>() == L::LstString_SIZE);
    assert!(size_of::<Lst<el::F64>>() == L::LstDouble_SIZE);
    assert!(offset_of!(Lst<KeyE>, tree) == L::LstObjKey_m_tree);
    assert!(ARRAY_PARENT == L::Dictionary_ARRAYPARENT_BASE);
    assert!(L::LnkLst_SIZE == L::LnkLst_m_list + size_of::<Lst<KeyE>>());
};

/// Construction, destruction and the state of the accessor.
impl<E: LstE> Lst<E> {
    /// # Safety
    /// `this` must point to a `Lst<E>` as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    fn as_ptr(&self) -> *mut u8 {
        self.list.as_ptr()
    }

    fn as_list(&self) -> &ListBase {
        &self.list
    }

    fn base(&self) -> &CollectionBaseImpl {
        &self.list.base
    }

    /// `Lst(col_key)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// `this` must be writable. The list must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self, col: i64) {
        // SAFETY: same contract. The vtable has these address points.
        unsafe {
            this.write(Lst {
                list: ListBase {
                    vptr: Cell::new(E::vt().add(VPTR)),
                    base: CollectionBaseImpl::new(E::vt().add(ARRAY_PARENT_VPTR), col),
                },
                tree: Cell::new(null_mut()),
                element: PhantomData,
            });
        }
        if col & COL_ATTR_LIST == 0 && col_type(col) != L::DataType_Mixed {
            throw(Class::InvalidArgument, code::TypeMismatch, b"Property not a list");
        }
        E::check_column_type(col); // Throws
    }

    /// `Lst()`: a list without a column.
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    unsafe fn construct_empty(this: *mut Self) {
        // SAFETY: same contract. The vtable has these address points.
        unsafe {
            this.write(Lst {
                list: ListBase {
                    vptr: Cell::new(E::vt().add(VPTR)),
                    base: CollectionBaseImpl::empty(E::vt().add(ARRAY_PARENT_VPTR)),
                },
                tree: Cell::new(null_mut()),
                element: PhantomData,
            });
        }
    }

    /// `std::shared_ptr<CollectionBase>(std::make_unique<Lst<T>>())`: a list without a column.
    pub(crate) fn new_empty_shared() -> crate::shared_ptr::SharedPtr {
        // SAFETY: this constructs a list of this class, which does not throw.
        let list = unsafe { CxxBox::construct(|this| Self::construct_empty(this)) }.into_raw(); // Throws
        let owner = Owner { collection: list.cast(), delete: Self::delete };
        let shared = owner.into_shared(E::sp_vt().cast()); // Throws
        // SAFETY: the only reference is that of the result.
        unsafe { crate::shared_ptr::SharedPtr::from_raw(shared) }
    }

    /// `Lst(obj, col_key)`
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    pub(crate) unsafe fn construct_with_owner(this: *mut Self, owner: &Obj, col: i64) {
        struct OnUnwind<E: LstE>(*mut Lst<E>);
        impl<E: LstE> Drop for OnUnwind<E> {
            fn drop(&mut self) {
                // SAFETY: the list is constructed.
                unsafe { Lst::destroy(self.0) }
            }
        }
        // SAFETY: same contract.
        unsafe {
            Self::construct(this, col); // Throws
            let constructed = OnUnwind(this);
            CollectionBaseImpl::set_owner(addr_of_mut!((*this).list.base), owner, col); // Throws
            core::mem::forget(constructed);
        }
    }

    /// `Lst(const Lst& other)`
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    unsafe fn copy_construct(this: *mut Self, other: &Self) {
        // SAFETY: same contract. The vtable is that of the class.
        unsafe {
            cbi_copy_c2(this.cast(), other.as_ptr());
            addr_of_mut!((*this).tree).write(Cell::new(null_mut()));
            (*this).list.set_vtable(E::vt());
        }
    }

    /// `clone()`: a new list, which the caller owns.
    fn clone_unique(&self) -> *mut Self {
        // SAFETY: this constructs a list. The box has nothing to drop but the block, and that is
        // for the caller.
        unsafe { CxxBox::construct(|this| Self::copy_construct(this, self)).into_raw() } // Throws
    }

    /// `clone_collection()`: a `shared_ptr` made from the `unique_ptr` of `clone()`.
    fn clone_shared(&self) -> [*mut u8; 2] {
        let owner = Owner { collection: self.clone_unique().cast(), delete: Self::delete }; // Throws
        owner.into_shared(E::sp_vt().cast()) // Throws
    }

    /// Runs `f` with `Lst(owner, col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: this constructs a list, which stays in place and is destroyed as one.
        unsafe { with_object(|this| Self::construct_with_owner(this, owner, col), Self::destroy, f) } // Throws
    }

    /// `~Lst()`
    ///
    /// # Safety
    /// `this` must point to a list that is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (*this).list.set_vtable(E::vt());
            (*this).reset_tree(null_mut());
            cbi_d2(this.cast());
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// As for [`destroy`](Self::destroy). The list must be from `operator new`.
    unsafe fn delete(this: *mut u8) {
        // SAFETY: same contract.
        unsafe {
            Self::destroy(this.cast());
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
        self.try_tree().expect("the list has a tree")
    }

    /// `m_tree.get()`
    fn tree_ptr(&self) -> *mut u8 {
        self.tree.get()
    }

    fn has_attached_tree(&self) -> bool {
        self.try_tree().is_some_and(|tree| tree.is_attached())
    }

    /// `m_tree.reset(tree)`
    fn reset_tree(&self, tree: *mut u8) {
        let old = self.tree.replace(tree);
        if !old.is_null() {
            // SAFETY: the list owned the tree, and does not have it any more.
            unsafe { TreeRef::from_ptr(old).delete() }
        }
    }

    /// `update_if_needed()`
    pub(crate) fn update_if_needed(&self) -> UpdateStatus {
        // Throws
        match self.base().update_status() {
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
        if self.base().should_update() || !self.has_attached_tree() {
            self.init_from_parent(true); // Throws
        }
    }

    /// `init_from_parent(allow_create)`
    fn init_from_parent(&self, allow_create: bool) -> UpdateStatus {
        if self.tree.get().is_null() {
            self.tree.set(self.base().new_tree::<E>()); // Throws
        }
        self.base().update_content_version(); // Throws
        let r#ref = self.base().collection_ref(CollectionType::List); // Throws
        // SAFETY: the ref is 0 or that of a tree of this type.
        unsafe { do_init_from_parent(TreeRef::from_ptr(self.tree.get()), r#ref, allow_create.into()) } // Throws
    }

    /// The tree, or `None` if the list is detached.
    fn updated_tree(&self) -> Option<Tree<'_, E>> {
        // Throws
        (self.update_if_needed() != UpdateStatus::Detached).then(|| self.tree())
    }
}

/// Reading.
impl<E: LstE> Lst<E> {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.updated_tree().map_or(0, Tree::len) // Throws
    }

    /// `do_get(ndx, msg)`
    fn do_get(&self, ndx: usize, msg: &CStr) -> E::V {
        self.list.validate_index(msg, ndx, self.len()); // Throws
        self.tree().get(ndx) // Throws
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> E::V {
        self.do_get(ndx, c"get()") // Throws
    }

    /// `is_null(ndx)`
    fn is_null(&self, ndx: usize) -> bool {
        self.base().is_nullable() && E::is_null(&self.get(ndx)) // Throws
    }

    /// `get_any(ndx)`
    fn get_any(&self, ndx: usize) -> M {
        E::to_mixed(self.get(ndx)) // Throws
    }

    /// `find_first(value)`: `npos` if the list does not have it.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find_first(&self, value: E::V) -> usize {
        // SAFETY: same contract.
        self.updated_tree().and_then(|tree| unsafe { tree.find_first(value) }).unwrap_or(usize::MAX) // Throws
    }

    /// `find_any(value)`
    ///
    /// # Safety
    /// As for [`find_first`](Self::find_first).
    unsafe fn find_any(&self, value: M) -> usize {
        if value.m_type != 0 && !value.is_type(E::DATA_TYPE) {
            return usize::MAX;
        }
        // SAFETY: same contract.
        unsafe { self.find_first(self.value_of(&value)) } // Throws
    }

    fn null_value(&self) -> E::V {
        E::default_value(self.base().is_nullable())
    }

    /// The value for the members that take a `Mixed`.
    fn value_of(&self, value: &M) -> E::V {
        if value.m_type == 0 {
            self.null_value()
        } else {
            E::from_mixed(value)
        }
    }

    /// The tree for an aggregate, or null if the list is detached.
    fn aggregate_tree(&self) -> *mut u8 {
        self.updated_tree().map_or(null_mut(), Tree::as_ptr) // Throws
    }

    fn min(&self, ndx: Option<&mut usize>) -> OptM {
        // SAFETY: the tree is null or of this type.
        unsafe { agg::min_max::<E>(self.aggregate_tree(), ndx, false) } // Throws
    }

    fn max(&self, ndx: Option<&mut usize>) -> OptM {
        // SAFETY: the tree is null or of this type.
        unsafe { agg::min_max::<E>(self.aggregate_tree(), ndx, true) } // Throws
    }

    fn sum(&self, count: Option<&mut usize>) -> OptM {
        // SAFETY: the tree is null or of this type.
        unsafe { agg::sum::<E>(self.aggregate_tree(), count) } // Throws
    }

    fn avg(&self, count: Option<&mut usize>) -> OptM {
        // SAFETY: the tree is null or of this type.
        unsafe { agg::avg::<E>(self.aggregate_tree(), count) } // Throws
    }

    /// Compares two elements. The second is read first, as in C++.
    fn compare(&self, compare: unsafe fn(&E::V, &E::V) -> bool, left: usize, right: usize) -> bool {
        let right = self.tree().get(right); // Throws
        let left = self.tree().get(left); // Throws
        // SAFETY: the data of both is in the list, which does not change here.
        unsafe { compare(&left, &right) }
    }

    /// `sort(indices, ascending)`: the indices in the order of their elements.
    fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.update_if_needed(); // Throws
        // Throws
        agg::do_sort(indices, self.len(), |a, b| {
            // The right operand is read first.
            let b_value = self.tree().get(b); // Throws
            let a_value = self.tree().get(a); // Throws
            // SAFETY: the data of both is in the list, which does not change here.
            unsafe { if ascending { E::lt(&a_value, &b_value) } else { E::lt(&b_value, &a_value) } }
        });
    }

    /// `distinct(indices, sort_order)`: one index for each value.
    fn distinct(&self, indices: &mut StdVec<usize>, order: OptBoolArg) {
        indices.clear();
        self.sort(indices, !order.e || order.v != 0); // Throws
        agg::distinct_tail(indices, order.e, |a, b| self.compare(E::eq, a, b)); // Throws
    }
}

/// Changes. The data of a string or binary value must not be in the list, because it can move.
impl<E: LstE> Lst<E> {
    fn check_nullable(&self, value: &E::V) {
        if E::is_null(value) && !self.base().is_nullable() {
            self.list.throw_not_nullable();
        }
    }

    /// `set(ndx, value)`: gives the old value.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn set(&self, ndx: usize, value: E::V) -> E::V {
        self.check_nullable(&value); // Throws
        let old = self.do_get(ndx, c"set()"); // Throws
        // SAFETY: same contract. The list has a tree, because it has an element.
        unsafe {
            if let Some(replication) = self.base().replication() {
                replication.list_set(&self.list, ndx, E::to_mixed(value)); // Throws
            }
            if !E::eq(&old, &value) {
                E::do_set(self, ndx, value); // Throws
                self.base().bump_content_version(); // Throws
            }
        }
        old
    }

    /// `insert(ndx, value)`
    ///
    /// # Safety
    /// As for [`set`](Self::set).
    pub(crate) unsafe fn insert(&self, ndx: usize, value: E::V) {
        self.check_nullable(&value); // Throws
        let len = self.len(); // Throws
        self.list.validate_index(c"insert()", ndx, len + 1); // Throws
        self.ensure_created(); // Throws
        // SAFETY: same contract.
        unsafe {
            if let Some(replication) = self.base().replication() {
                replication.list_insert(&self.list, ndx, E::to_mixed(value), len); // Throws
            }
            E::do_insert(self, ndx, value); // Throws
        }
        self.base().bump_content_version(); // Throws
    }

    /// `add(value)`
    ///
    /// # Safety
    /// As for [`set`](Self::set).
    pub(crate) unsafe fn add(&self, value: E::V) {
        // SAFETY: same contract.
        unsafe { self.insert(self.len(), value) } // Throws
    }

    /// `remove(ndx)`: gives the old value.
    fn remove(&self, ndx: usize) -> E::V {
        let old = self.do_get(ndx, c"remove()"); // Throws
        if let Some(replication) = self.base().replication() {
            replication.list_erase(&self.list, ndx); // Throws
        }
        E::do_remove(self, ndx); // Throws
        self.base().bump_content_version(); // Throws
        old
    }

    /// `remove(from, to)`: from the back.
    pub(crate) fn remove_range(&self, from: usize, to: usize) {
        for ndx in (from..to).rev() {
            self.remove(ndx); // Throws
        }
    }

    /// `clear()`
    fn clear(&self) {
        // Throws
        if self.len() == 0 {
            return;
        }
        if let Some(replication) = self.base().replication() {
            replication.list_clear(&self.list); // Throws
        }
        E::do_clear(self); // Throws
        self.base().bump_content_version(); // Throws
    }

    fn set_null(&self, ndx: usize) {
        // SAFETY: a null or default value has no data.
        unsafe { self.set(ndx, self.null_value()) }; // Throws
    }

    fn insert_null(&self, ndx: usize) {
        // SAFETY: a null or default value has no data.
        unsafe { self.insert(ndx, self.null_value()) } // Throws
    }

    /// `resize(new_size)`
    fn resize(&self, new_len: usize) {
        let len = self.len(); // Throws
        if new_len == len {
            return;
        }
        for ndx in len..new_len {
            self.insert_null(ndx); // Throws
        }
        self.remove_range(new_len, len); // Throws
        self.base().bump_both_versions(); // Throws
    }

    /// `move(from, to)`
    fn move_element(&self, from: usize, to: usize) {
        let len = self.len(); // Throws
        self.list.validate_index(c"move()", from, len); // Throws
        self.list.validate_index(c"move()", to, len); // Throws
        if from == to {
            return;
        }
        if let Some(replication) = self.base().replication() {
            replication.list_move(&self.list, from, to); // Throws
        }
        let (from, to) = if to > from { (from, to + 1) } else { (from + 1, to) };
        let tree = self.tree();
        // SAFETY: a null or default value has no data.
        unsafe { tree.insert(to, self.null_value()) }; // Throws
        tree.swap(from, to); // Throws
        tree.erase(from); // Throws
        self.base().bump_content_version(); // Throws
    }

    /// `swap(ndx1, ndx2)`
    fn swap(&self, ndx1: usize, ndx2: usize) {
        let len = self.len(); // Throws
        self.list.validate_index(c"swap()", ndx1, len); // Throws
        self.list.validate_index(c"swap()", ndx2, len); // Throws
        if ndx1 == ndx2 {
            return;
        }
        if let Some(replication) = self.base().replication() {
            self.list.swap_repl(replication, ndx1, ndx2); // Throws
        }
        self.tree().swap(ndx1, ndx2); // Throws
        self.base().bump_content_version(); // Throws
    }
}

impl Lst<KeyE> {
    /// `get_path()`
    pub(crate) fn path(&self) -> FullPath {
        self.base().path() // Throws
    }

    /// `nullify_linklist`: removes the first link to `target`, which the list has. The object of the
    /// list updates the content version.
    pub(crate) fn nullify_link(&self, target: i64) {
        // SAFETY: a key has no data.
        let ndx = unsafe { self.find_first(target) }; // Throws
        if let Some(replication) = self.base().replication() {
            replication.link_list_nullify(&self.list, ndx); // Throws
        }
        self.tree().erase(ndx); // Throws
    }
}

// ---------------------------------------------------------------------------
// Exports

/// Exports one `Lst<T>` member under its C++ name.
macro_rules! lst_fn {
    ($E:ident, ctor, $sym:literal) => {
        export!($sym, unsafe fn(this: *mut Lst<$E>, col: i64) {
            // SAFETY: C++ passes memory for a list.
            unsafe { Lst::construct(this, col) } // Throws
        });
    };
    ($E:ident, ctor_obj, $sym:literal) => {
        export!($sym, unsafe fn(this: *mut Lst<$E>, owner: &Obj, col: i64) {
            // SAFETY: C++ passes memory for a list.
            unsafe { Lst::construct_with_owner(this, owner, col) } // Throws
        });
    };
    ($E:ident, d1, $sym:literal) => {
        lst_fn!(@destroy $E, 0, false, $sym);
    };
    ($E:ident, d0, $sym:literal) => {
        lst_fn!(@destroy $E, 0, true, $sym);
    };
    ($E:ident, thunk_d1, $sym:literal) => {
        lst_fn!(@destroy $E, ARRAY_PARENT, false, $sym);
    };
    ($E:ident, thunk_d0, $sym:literal) => {
        lst_fn!(@destroy $E, ARRAY_PARENT, true, $sym);
    };
    // `this` of a thunk is the base at this offset.
    (@destroy $E:ident, $offset:expr, $free:literal, $sym:literal) => {
        export!($sym, unsafe fn(this: *mut u8) {
            // SAFETY: C++ destroys the list once, and allocated it if it deletes it.
            unsafe {
                let this = this.sub($offset);
                if $free {
                    Lst::<$E>::delete(this)
                } else {
                    Lst::<$E>::destroy(this.cast())
                }
            }
        });
    };
    ($E:ident, update_if_needed, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>) -> UpdateStatus { this.update_if_needed() });
    };
    ($E:ident, init_from_parent, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, allow_create: u32) -> UpdateStatus {
            // GCC leaves the upper bits of narrow argument registers undefined.
            this.init_from_parent(allow_create as u8 != 0)
        });
    };
    ($E:ident, size, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>) -> usize { this.len() });
    };
    ($E:ident, do_get, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, ndx: usize, msg: *const c_char) -> <$E as Elem>::V {
            // SAFETY: C++ passes a string.
            this.do_get(ndx, unsafe { CStr::from_ptr(msg) })
        });
    };
    ($E:ident, get, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, ndx: usize) -> <$E as Elem>::V { this.get(ndx) });
    };
    ($E:ident, is_null, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, ndx: usize) -> bool { this.is_null(ndx) });
    };
    ($E:ident, get_any, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, ndx: usize) -> M { this.get_any(ndx) });
    };
    ($E:ident, find_first, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, value: &<$E as Elem>::V) -> usize {
            // SAFETY: C++ passes a valid value.
            unsafe { this.find_first(*value) }
        });
    };
    ($E:ident, find_any, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, value: M) -> usize {
            // SAFETY: C++ passes a valid value.
            unsafe { this.find_any(value) }
        });
    };
    ($E:ident, set, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, ndx: usize, value: <<$E as Elem>::V as Narrow>::Reg) -> <$E as Elem>::V {
            // SAFETY: C++ passes a valid value.
            unsafe { this.set(ndx, Narrow::from_reg(value)) }
        });
    };
    ($E:ident, insert, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, ndx: usize, value: <<$E as Elem>::V as Narrow>::Reg) {
            // SAFETY: C++ passes a valid value.
            unsafe { this.insert(ndx, Narrow::from_reg(value)) }
        });
    };
    ($E:ident, add, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, value: <<$E as Elem>::V as Narrow>::Reg) {
            // SAFETY: C++ passes a valid value.
            unsafe { this.add(Narrow::from_reg(value)) }
        });
    };
    ($E:ident, do_set, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, ndx: usize, value: <<$E as Elem>::V as Narrow>::Reg) {
            // SAFETY: C++ passes a valid value, after it created the list.
            unsafe { LstE::do_set(this, ndx, Narrow::from_reg(value)) }
        });
    };
    ($E:ident, do_insert, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, ndx: usize, value: <<$E as Elem>::V as Narrow>::Reg) {
            // SAFETY: C++ passes a valid value, after it created the list.
            unsafe { LstE::do_insert(this, ndx, Narrow::from_reg(value)) }
        });
    };
    ($E:ident, do_remove, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, ndx: usize) { LstE::do_remove(this, ndx) });
    };
    ($E:ident, do_clear, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>) { LstE::do_clear(this) });
    };
    ($E:ident, remove, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, ndx: usize) -> <$E as Elem>::V { this.remove(ndx) });
    };
    ($E:ident, remove_range, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, from: usize, to: usize) { this.remove_range(from, to) });
    };
    ($E:ident, clear, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>) { this.clear() });
    };
    ($E:ident, set_null, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, ndx: usize) { this.set_null(ndx) });
    };
    ($E:ident, insert_null, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, ndx: usize) { this.insert_null(ndx) });
    };
    ($E:ident, set_any, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, ndx: usize, value: M) {
            // SAFETY: C++ passes a valid value.
            unsafe { this.set(ndx, this.value_of(&value)) };
        });
    };
    ($E:ident, insert_any, $sym:literal) => {
        export!($sym, unsafe fn(this: &Lst<$E>, ndx: usize, value: M) {
            // SAFETY: C++ passes a valid value.
            unsafe { this.insert(ndx, this.value_of(&value)) }
        });
    };
    ($E:ident, resize, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, new_len: usize) { this.resize(new_len) });
    };
    ($E:ident, move_, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, from: usize, to: usize) { this.move_element(from, to) });
    };
    ($E:ident, swap, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, ndx1: usize, ndx2: usize) { this.swap(ndx1, ndx2) });
    };
    ($E:ident, translate_index, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, ndx: usize) -> usize { LstE::translate_index(this, ndx) });
    };
    ($E:ident, get_data_type, $sym:literal) => {
        export!($sym, fn(_this: &Lst<$E>) -> i32 { <$E as LstE>::DATA_TYPE });
    };
    // The results are `unique_ptr` and `shared_ptr`, which are returned in memory.
    ($E:ident, clone, $sym:literal) => {
        export!($sym, fn(result: &mut MaybeUninit<*mut Lst<$E>>, this: &Lst<$E>) -> *mut u8 {
            core::ptr::from_mut(result.write(this.clone_unique())).cast()
        });
    };
    ($E:ident, clone_collection, $sym:literal) => {
        export!($sym, fn(result: &mut MaybeUninit<[*mut u8; 2]>, this: &Lst<$E>) -> *mut u8 {
            core::ptr::from_mut(result.write(this.clone_shared())).cast()
        });
    };
    ($E:ident, sort, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, indices: &mut StdVec<usize>, ascending: u32) {
            // GCC leaves the upper bits of narrow argument registers undefined.
            this.sort(indices, ascending as u8 != 0)
        });
    };
    ($E:ident, distinct, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, indices: &mut StdVec<usize>, order: OptBoolArg) {
            this.distinct(indices, order)
        });
    };
    // min, max, sum and avg
    ($E:ident, $aggregate:ident, $sym:literal) => {
        export!($sym, fn(this: &Lst<$E>, out: Option<&mut usize>) -> OptM { this.$aggregate(out) });
    };
}

/// Exports one member of `_Sp_counted_deleter<Lst<T>*, default_delete<Lst<T>>, ...>`.
macro_rules! lst_sp_fn {
    ($E:ident, dispose, $sym:literal, $dd:literal) => {
        export!($sym, unsafe fn(this: &SpDeleter) {
            // SAFETY: the block owns the list, and C++ calls this once.
            unsafe {
                if !this.object.is_null() {
                    Lst::<$E>::delete(this.object)
                }
            }
        });
    };
    // The others do not depend on the class.
    ($E:ident, $member:ident, $sym:literal, $dd:literal) => {
        sp_fn!($E, $member, $sym, $dd);
    };
}

mod exports {
    use super::*;
    use crate::abi_narrow::Narrow;
    use crate::collection_parent::elem::*;
    use crate::collection_parent::set_t::sp_fn;
    include!("lst/exports.rs");
}
