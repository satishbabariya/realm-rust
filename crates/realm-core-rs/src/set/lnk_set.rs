//! `LnkSet`: a `Set<ObjKey>` that hides its unresolved links (collection/unresolved.rs).

use core::cell::Cell;
use core::mem::offset_of;
use core::ptr::addr_of_mut;

use super::SetBase;
use crate::abi::layout as L;
use crate::bpt::export;
use crate::collection::base::UpdateStatus;
use crate::collection::unresolved::{is_unresolved, Unresolved};
use crate::collection_parent::set_t::{Pair, Set};
use crate::cxx::{operator_delete, with_object, PendingException};
use crate::db::LocalString;
use crate::exceptions::{out_of_bounds_c1, OutOfBounds};
use crate::libstdcxx::CxxBox;
use crate::lst::KeyE;
use crate::to_string::string_printable;
use crate::obj::Obj;
use crate::table::objects::{batch_erase_rows, remove_object};
use crate::table::Table;
use crate::to_string::{OStream, Ostream};
use crate::types::{FunctionRef, StringData};

const VPTR: usize = 0x10;
const OBJ_LIST_VPTR: usize = 0x1b0;

extern "C" {
    #[link_name = "_ZTVN5realm6LnkSetE"]
    static VTABLE: [*const u8; 0];
}

/// `ObjCollectionBase<SetBase>`: what a `LnkSet` has beside the set. Its `SetBase` has no tree.
#[repr(C)]
struct LinkSetBase {
    set: SetBase,
    obj_list_vptr: Cell<*const u8>,
    unresolved: Unresolved,
}

/// A C++ `LnkSet`. A reference to one makes the promises of [`SetBase`].
#[repr(C)]
pub(crate) struct LnkSet {
    base: LinkSetBase,
    set: Set<KeyE>,
}
/// Where the `ObjList` base is.
pub(crate) const OBJ_LIST: usize = offset_of!(LinkSetBase, obj_list_vptr);
const _: () = {
    assert!(size_of::<LnkSet>() == L::LnkSet_SIZE);
    assert!(offset_of!(LnkSet, set) == L::LnkSet_m_set);
    assert!(offset_of!(LinkSetBase, unresolved) == L::LnkSet_m_unresolved);
    assert!(OBJ_LIST == 0x10);
};

impl LinkSetBase {
    /// `ObjCollectionBase()`, with the vptrs of a `LnkSet`
    fn new() -> Self {
        let vtable = (&raw const VTABLE).cast::<u8>();
        LinkSetBase {
            set: SetBase::new(vtable.wrapping_add(VPTR)),
            obj_list_vptr: Cell::new(vtable.wrapping_add(OBJ_LIST_VPTR)),
            unresolved: Unresolved::new(),
        }
    }

    /// `~ObjCollectionBase()`. The base is then not used again.
    fn destroy(&self) {
        self.unresolved.free();
        self.set.reset_tree(core::ptr::null_mut());
    }
}

/// Construction, destruction and the state of the accessor.
impl LnkSet {
    /// # Safety
    /// `this` must point to a `LnkSet` as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        core::ptr::from_ref(self).cast_mut().cast()
    }

    /// `LnkSet()`: a set without an owner.
    ///
    /// # Safety
    /// `this` must be writable. The set must stay in place.
    unsafe fn construct_empty(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            addr_of_mut!((*this).base).write(LinkSetBase::new());
            Set::construct_empty(addr_of_mut!((*this).set));
        }
    }

    /// `LnkSet(col_key)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// As for [`construct_empty`](Self::construct_empty).
    pub(crate) unsafe fn construct(this: *mut Self, col: i64) {
        // SAFETY: same contract.
        unsafe {
            addr_of_mut!((*this).base).write(LinkSetBase::new());
            Set::construct(addr_of_mut!((*this).set), col); // Throws
        }
    }

    /// `LnkSet(owner, col_key)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// As for [`construct_empty`](Self::construct_empty).
    unsafe fn construct_with_owner(this: *mut Self, owner: &Obj, col: i64) {
        // SAFETY: same contract.
        unsafe {
            addr_of_mut!((*this).base).write(LinkSetBase::new());
            Set::construct_with_owner(addr_of_mut!((*this).set), owner, col); // Throws
        }
    }

    /// `std::make_unique<LnkSet>(owner, col_key)`, which the caller owns.
    pub(crate) fn new_unique(owner: &Obj, col: i64) -> *mut Self {
        // SAFETY: this constructs a set.
        unsafe { CxxBox::construct(|this| Self::construct_with_owner(this, owner, col)).into_raw() } // Throws
    }

    /// `std::make_unique<LnkSet>()`, which the caller owns.
    pub(crate) fn new_unique_empty() -> *mut Self {
        // SAFETY: this constructs a set.
        unsafe { CxxBox::construct(|this| Self::construct_empty(this)).into_raw() } // Throws
    }

    /// `~LnkSet()`
    ///
    /// # Safety
    /// `this` must point to a set that is not used again.
    unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            Set::destroy(addr_of_mut!((*this).set));
            (*this).base.destroy();
        }
    }

    /// Runs `f` with `obj.get_linkset(col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: this constructs a set, which stays in place and is destroyed as one.
        unsafe { with_object(|this| Self::construct_with_owner(this, owner, col), Self::destroy, f) } // Throws
    }

    /// `&get_obj()`
    pub(crate) fn obj(&self) -> *const Obj {
        self.set.base.obj()
    }

    /// `get_col_key()`
    pub(crate) fn col_key(&self) -> i64 {
        self.set.base.col_key()
    }

    /// `update_if_needed()`: of the set, and of the indices of the unresolved links.
    fn update_if_needed(&self) {
        // Throws
        match self.set.update_if_needed() {
            UpdateStatus::Detached => self.base.unresolved.clear(),
            UpdateStatus::Updated => self.update_unresolved(), // Throws
            UpdateStatus::NoChange => {}
        }
    }

    fn update_unresolved(&self) {
        // SAFETY: the tree is null or of this type.
        unsafe { self.base.unresolved.update(self.set.tree_ptr()) } // Throws
    }

    /// Runs `f` with `*get_target_table()`.
    fn with_target_table<R>(&self, f: impl FnOnce(&Table) -> R) -> R {
        let table = self.set.base.target_table(); // Throws
        // SAFETY: the target table is alive as long as the set is used.
        f(unsafe { Table::from_ref(&table) }) // Throws
    }
}

/// The elements.
impl LnkSet {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.update_if_needed(); // Throws
        self.set.len() - self.base.unresolved.len() // Throws
    }

    /// `throw OutOfBounds(util::format("Invalid index into set: %1", get_property_name()), ndx, len)`
    #[cold]
    fn throw_out_of_bounds(&self, ndx: usize, len: usize) -> ! {
        extern "C-unwind" {
            #[link_name = "_ZNK5realm14CollectionBase17get_property_nameEv"]
            fn get_property_name(this: *const u8) -> StringData;
        }
        /// # Safety
        /// `this` must be such an exception, which is not used again.
        unsafe extern "C" fn destroy(this: *mut u8) {
            // SAFETY: same contract.
            unsafe { OutOfBounds::d1(this) }
        }
        // The exception is allocated before the message is built.
        let pending = PendingException::new(L::OutOfBounds_SIZE);
        // SAFETY: this is a collection. The name is that of a column, which stays there. The message
        // is not used after it is destroyed, and the storage has the size of the exception.
        unsafe {
            let name = string_printable(get_property_name(self.as_ptr())); // Throws
            let mut message = LocalString::format(c"Invalid index into set: %1", &[name]); // Throws
            let bytes = message.bytes();
            out_of_bounds_c1(pending.ptr(), bytes.len(), bytes.as_ptr(), ndx, len); // Throws
            message.destroy();
            pending.throw(OutOfBounds::TI.as_ptr().cast(), destroy)
        }
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> i64 {
        let len = self.len(); // Throws
        if ndx >= len {
            self.throw_out_of_bounds(ndx, len);
        }
        self.set.tree().get(self.base.unresolved.to_real(ndx)) // Throws
    }

    /// `find(key)`: `npos` if the set does not have it.
    pub(crate) fn find(&self, key: i64) -> usize {
        if is_unresolved(key) {
            return usize::MAX;
        }
        self.update_if_needed(); // Throws
        // SAFETY: a key has no data.
        match unsafe { self.set.find(key) } {
            usize::MAX => usize::MAX,
            ndx => self.base.unresolved.to_virtual(ndx),
        }
    }

    /// `insert(key)`: where the key is, and whether it is new.
    pub(crate) fn insert(&self, key: i64) -> Pair {
        self.update_if_needed(); // Throws
        // SAFETY: a key has no data.
        let Pair { ndx, ok } = unsafe { self.set.insert(key) }; // Throws
        if ok {
            self.update_unresolved(); // Throws
        }
        Pair { ndx: self.base.unresolved.to_virtual(ndx), ok }
    }

    /// `erase(key)`: where the key was, and whether it was there.
    pub(crate) fn erase(&self, key: i64) -> Pair {
        self.update_if_needed(); // Throws
        // SAFETY: a key has no data.
        let erased = unsafe { self.set.erase(key) }; // Throws
        if !erased.ok {
            return erased;
        }
        self.update_unresolved(); // Throws
        Pair { ndx: self.base.unresolved.to_virtual(erased.ndx), ok: true }
    }

    /// `get_object(ndx)`
    pub(crate) fn object(&self, ndx: usize) -> Obj {
        let key = self.get(ndx); // Throws
        self.with_target_table(|table| table.clusters.get(key)) // Throws
    }

    /// `remove_target_row(ndx)`: removes the object, and with it all links to it.
    fn remove_target_row(&self, ndx: usize) {
        let key = self.get(ndx); // Throws
        self.with_target_table(|table| remove_object(table, key)) // Throws
    }

    /// `remove_all_target_rows()`
    pub(crate) fn remove_all_target_rows(&self) {
        // Throws
        if self.set.update_if_needed() != UpdateStatus::Detached {
            // SAFETY: the tree is one of keys.
            self.with_target_table(|table| unsafe { batch_erase_rows(table, self.set.tree_ptr()) }) // Throws
        }
    }
}

export!("_ZN5realm6LnkSet17remove_target_rowEm", fn(this: &LnkSet, ndx: usize) {
    this.remove_target_row(ndx) // Throws
});
export!("_ZN5realm6LnkSet22remove_all_target_rowsEv", fn(this: &LnkSet) {
    this.remove_all_target_rows() // Throws
});
export!("_ZNK5realm6LnkSet7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE",
    unsafe fn(this: &LnkSet, out: *mut Ostream, mode: i32, print_link: FunctionRef) {
        // SAFETY: C++ passes a stream, and a function for links.
        unsafe { this.set.set.to_json(OStream::from_raw(out), mode, print_link) } // Throws
    }
);

/// Exports a destructor of `ObjCollectionBase<SetBase>`. `this` is the base at the offset.
macro_rules! export_destructor {
    ($sym:literal, $offset:expr, free: $free:literal) => {
        export!($sym, unsafe fn(this: *mut u8) {
            // SAFETY: C++ destroys the base once, and allocated it if it deletes it.
            unsafe {
                let this = this.sub($offset);
                (*this.cast::<LinkSetBase>()).destroy();
                if $free {
                    operator_delete(this, size_of::<LinkSetBase>());
                }
            }
        });
    };
}
export_destructor!("_ZN5realm17ObjCollectionBaseINS_7SetBaseEED2Ev", 0, free: false);
export_destructor!("_ZN5realm17ObjCollectionBaseINS_7SetBaseEED1Ev", 0, free: false);
export_destructor!("_ZN5realm17ObjCollectionBaseINS_7SetBaseEED0Ev", 0, free: true);
export_destructor!("_ZThn16_N5realm17ObjCollectionBaseINS_7SetBaseEED1Ev", OBJ_LIST, free: false);
export_destructor!("_ZThn16_N5realm17ObjCollectionBaseINS_7SetBaseEED0Ev", OBJ_LIST, free: true);
