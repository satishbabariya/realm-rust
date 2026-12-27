//! `LnkLst`: a `Lst<ObjKey>` that hides its unresolved links. An unresolved link is one to a
//! tombstone. The indices that callers use do not count them.

use core::cell::Cell;
use core::mem::offset_of;
use core::ptr::addr_of_mut;

use super::{KeyE, ListBase, Lst};
use crate::abi::layout as L;
use crate::bpt::{export, Tree};
use crate::collection::base::{CollectionType, UpdateStatus};
use crate::collection::{check_for_last_unresolved, out_of_bounds, update_unresolved};
use crate::collection_parent::elem::Elem;
use crate::cxx::{with_object, PendingException};
use crate::error_codes::code;
use crate::libstdcxx::{CxxBox, StdVec, VecCell};
use crate::obj::set::string_printable;
use crate::obj::Obj;
use crate::table::objects::{batch_erase_rows, create_linked_object, create_object, get_class_name, remove_object};
use crate::table::Table;
use crate::throw::{throw_format_in, Class};
use crate::to_string::OStream;
use crate::types::{FunctionRef, StringData};

const VPTR: usize = 0x10;
const OBJ_LIST_VPTR: usize = 0x1d8;
const NULL_KEY: i64 = -1;

extern "C" {
    #[link_name = "_ZTVN5realm6LnkLstE"]
    static VTABLE: [*const u8; 0];
}

/// A C++ `LnkLst`. A reference to one makes the promises of [`ListBase`].
#[repr(C)]
pub(crate) struct LnkLst {
    vptr: Cell<*const u8>,
    obj_list_vptr: Cell<*const u8>,
    /// The indices of the unresolved links, in order.
    unresolved: VecCell<usize>,
    list: Lst<KeyE>,
}
/// Where the `ObjList` base is.
pub(crate) const OBJ_LIST: usize = offset_of!(LnkLst, obj_list_vptr);
const _: () = {
    assert!(size_of::<LnkLst>() == L::LnkLst_SIZE);
    assert!(offset_of!(LnkLst, unresolved) == L::LnkLst_m_unresolved);
    assert!(offset_of!(LnkLst, list) == L::LnkLst_m_list);
};

/// `ObjKey::is_unresolved()`
fn is_unresolved(key: i64) -> bool {
    key <= -2
}

/// Construction, destruction and the state of the accessor.
impl LnkLst {
    /// # Safety
    /// `this` must point to a `LnkLst` as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        core::ptr::from_ref(self).cast_mut().cast()
    }

    /// Constructs all but the list.
    ///
    /// # Safety
    /// `this` must be writable.
    unsafe fn construct_base(this: *mut Self) {
        // SAFETY: same contract. The vtable has these address points.
        unsafe {
            let vtable = (&raw const VTABLE).cast::<u8>();
            addr_of_mut!((*this).vptr).write(Cell::new(vtable.add(VPTR)));
            addr_of_mut!((*this).obj_list_vptr).write(Cell::new(vtable.add(OBJ_LIST_VPTR)));
            addr_of_mut!((*this).unresolved).write(VecCell::new());
        }
    }

    /// `LnkLst()`: a list without an owner.
    ///
    /// # Safety
    /// `this` must be writable. The list must stay in place.
    pub(crate) unsafe fn construct_empty(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            Self::construct_base(this);
            Lst::construct_empty(addr_of_mut!((*this).list));
        }
    }

    /// `LnkLst(col_key)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// As for [`construct_empty`](Self::construct_empty).
    pub(crate) unsafe fn construct(this: *mut Self, col: i64) {
        // SAFETY: same contract.
        unsafe {
            Self::construct_base(this);
            Lst::construct(addr_of_mut!((*this).list), col); // Throws
        }
    }

    /// `LnkLst(owner, col_key)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// As for [`construct_empty`](Self::construct_empty).
    pub(crate) unsafe fn construct_with_owner(this: *mut Self, owner: &Obj, col: i64) {
        // SAFETY: same contract.
        unsafe {
            Self::construct_base(this);
            Lst::construct_with_owner(addr_of_mut!((*this).list), owner, col); // Throws
        }
    }

    /// `LnkLst(const LnkLst& other)`
    ///
    /// # Safety
    /// As for [`construct_empty`](Self::construct_empty).
    unsafe fn copy_construct(this: *mut Self, other: &Self) {
        // SAFETY: same contract.
        unsafe {
            Self::construct_base(this);
            (*this).unresolved.copy_from(&other.unresolved); // Throws
            Lst::copy_construct(addr_of_mut!((*this).list), &other.list);
        }
    }

    /// `std::make_unique<LnkLst>(owner, col_key)`, which the caller owns.
    pub(crate) fn new_unique(owner: &Obj, col: i64) -> *mut Self {
        // SAFETY: this constructs a list.
        unsafe { CxxBox::construct(|this| Self::construct_with_owner(this, owner, col)).into_raw() } // Throws
    }

    /// `std::make_unique<LnkLst>()`, which the caller owns.
    pub(crate) fn new_unique_empty() -> *mut Self {
        // SAFETY: this constructs a list.
        unsafe { CxxBox::construct(|this| Self::construct_empty(this)).into_raw() } // Throws
    }

    /// `std::make_unique<LnkLst>(*this)`, which the caller owns.
    pub(crate) fn clone_unique(&self) -> *mut Self {
        // SAFETY: this constructs a list.
        unsafe { CxxBox::construct(|this| Self::copy_construct(this, self)).into_raw() } // Throws
    }

    /// `~LnkLst()`
    ///
    /// # Safety
    /// `this` must point to a list that is not used again.
    unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            Lst::destroy(addr_of_mut!((*this).list));
            (*this).unresolved.free();
        }
    }

    /// Runs `f` with `obj.get_linklist(col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: this constructs a list, which stays in place and is destroyed as one.
        unsafe { with_object(|this| Self::construct_with_owner(this, owner, col), Self::destroy, f) } // Throws
    }

    /// `&get_obj()`
    pub(crate) fn obj(&self) -> *const Obj {
        self.list.base().obj()
    }

    /// `get_col_key()`
    pub(crate) fn col_key(&self) -> i64 {
        self.list.base().col_key()
    }

    /// `update_if_needed()`: of the list, and of the indices of the unresolved links.
    pub(super) fn update_if_needed(&self) -> UpdateStatus {
        let status = self.list.update_if_needed(); // Throws
        match status {
            UpdateStatus::Detached => self.unresolved.clear(),
            UpdateStatus::Updated => self.update_unresolved(), // Throws
            UpdateStatus::NoChange => {}
        }
        status
    }

    fn update_unresolved(&self) {
        // SAFETY: this is a vector of `size_t`, and the tree is null or of this type.
        unsafe { update_unresolved((&raw const self.unresolved).cast_mut().cast(), self.list.tree_ptr()) } // Throws
    }

    /// `virtual2real(ndx)`: the index in the list with the unresolved links.
    fn virtual2real(&self, ndx: usize) -> usize {
        let mut real = ndx;
        for unresolved in self.unresolved.iter() {
            if unresolved > real {
                break;
            }
            real += 1;
        }
        real
    }

    /// `real2virtual(ndx)`: the reverse of [`virtual2real`](Self::virtual2real).
    fn real2virtual(&self, ndx: usize) -> usize {
        ndx - self.unresolved.iter().take_while(|&unresolved| unresolved < ndx).count()
    }

    /// Runs `f` with `*get_target_table()`.
    fn with_target_table<R>(&self, f: impl FnOnce(&Table) -> R) -> R {
        let table = self.list.base().target_table(); // Throws
        // SAFETY: the target table is alive as long as the list is used.
        f(unsafe { Table::from_ref(&table) }) // Throws
    }
}

/// Reading.
impl LnkLst {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.update_if_needed(); // Throws
        self.list.len() - self.unresolved.len() // Throws
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> i64 {
        let len = self.len(); // Throws
        if ndx >= len {
            // SAFETY: this is a collection.
            unsafe { out_of_bounds(self.as_ptr(), c"get()".as_ptr().cast(), ndx, len) }
        }
        self.list.tree().get(self.virtual2real(ndx)) // Throws
    }

    /// `find_first(key)`: `npos` if the list does not have it.
    pub(crate) fn find_first(&self, key: i64) -> usize {
        if is_unresolved(key) {
            return usize::MAX;
        }
        self.update_if_needed(); // Throws
        // SAFETY: a key has no data.
        match unsafe { self.list.find_first(key) } {
            usize::MAX => usize::MAX,
            ndx => self.real2virtual(ndx),
        }
    }

    /// `get_object(ndx)`
    pub(crate) fn object(&self, ndx: usize) -> Obj {
        let key = self.get(ndx); // Throws
        self.with_target_table(|table| table.clusters.get(key)) // Throws
    }
}

/// Changes.
impl LnkLst {
    /// Only [`create_and_insert`](Self::create_and_insert) and [`create_and_set`](Self::create_and_set)
    /// can make links to embedded objects.
    fn check_not_embedded(&self, key: i64) {
        // Throws
        if key == NULL_KEY || !self.with_target_table(|table| table.table_type() == L::Table_Type_Embedded) {
            return;
        }
        extern "C-unwind" {
            #[link_name = "_ZNK5realm14CollectionBase17get_property_nameEv"]
            fn get_property_name(this: *const u8) -> StringData;
        }
        let pending = PendingException::new(L::Exception_SIZE);
        // SAFETY: this is a collection. The names are those of a column and a table, which stay
        // there.
        let names = unsafe {
            let property = string_printable(get_property_name(self.as_ptr())); // Throws
            [string_printable(get_class_name(self.list.base().checked_table())), property] // Throws
        };
        let message = c"Cannot insert an already managed object into list of embedded objects '%1.%2'";
        throw_format_in(pending, Class::IllegalOperation, code::IllegalOperation, message, &names)
    }

    /// `insert(ndx, key)`
    pub(crate) fn insert(&self, ndx: usize, key: i64) {
        self.check_not_embedded(key); // Throws
        self.update_if_needed(); // Throws
        // SAFETY: a key has no data.
        unsafe { self.list.insert(self.virtual2real(ndx), key) }; // Throws
        self.update_unresolved(); // Throws
    }

    /// `set(ndx, key)`: gives the old key.
    pub(crate) fn set(&self, ndx: usize, key: i64) -> i64 {
        self.check_not_embedded(key); // Throws
        self.update_if_needed(); // Throws
        // SAFETY: a key has no data.
        unsafe { self.list.set(self.virtual2real(ndx), key) } // Throws
    }

    /// `remove(ndx)`: gives the old key.
    pub(crate) fn remove(&self, ndx: usize) -> i64 {
        self.update_if_needed(); // Throws
        let old = self.list.remove(self.virtual2real(ndx)); // Throws
        self.update_unresolved(); // Throws
        old
    }

    fn create_target(&self) -> Obj {
        // Throws
        self.with_target_table(|table| {
            if table.table_type() == L::Table_Type_Embedded {
                create_linked_object(table)
            } else {
                create_object(table, NULL_KEY, &StdVec::EMPTY)
            }
        })
    }

    /// `create_and_insert_linked_object(ndx)`. The index is one in the list with the unresolved links.
    pub(crate) fn create_and_insert(&self, ndx: usize) -> Obj {
        let object = self.create_target(); // Throws
        // SAFETY: a key has no data.
        unsafe { self.list.insert(ndx, object.key) }; // Throws
        object
    }

    /// `create_and_set_linked_object(ndx)`. The index is as for
    /// [`create_and_insert`](Self::create_and_insert).
    pub(crate) fn create_and_set(&self, ndx: usize) -> Obj {
        let object = self.create_target(); // Throws
        // SAFETY: a key has no data.
        unsafe { self.list.set(ndx, object.key) }; // Throws
        object
    }

    /// `remove_target_row(ndx)`: removes the object, and with it all links to it.
    pub(crate) fn remove_target_row(&self, ndx: usize) {
        let key = self.get(ndx); // Throws
        self.with_target_table(|table| remove_object(table, key)) // Throws
    }

    /// `remove_all_target_rows()`
    pub(crate) fn remove_all_target_rows(&self) {
        if self.list.base().is_attached(CollectionType::List) {
            self.update_if_needed(); // Throws
            // SAFETY: the tree is one of keys.
            self.with_target_table(|table| unsafe { batch_erase_rows(table, self.list.tree().as_ptr()) }) // Throws
        }
    }

    /// `replace_link(old_key, new_key)`. The backlinks stay as they are.
    pub(crate) fn replace_link(&self, old_key: i64, new_key: i64) {
        self.update_if_needed(); // Throws
        let tree: Tree<'_, KeyE> = self.list.tree();
        // SAFETY: a key has no data. The tree is one of keys.
        unsafe {
            let ndx = tree.find_first(old_key).expect("the list has the link"); // Throws
            if let Some(replication) = self.list.base().replication() {
                replication.list_set(self.list.as_list(), ndx, KeyE::to_mixed(new_key)); // Throws
            }
            tree.set(ndx, new_key); // Throws
            self.list.base().bump_content_version(); // Throws
            if !is_unresolved(new_key) {
                check_for_last_unresolved(tree.as_ptr()); // Throws
            } else if !is_unresolved(old_key) {
                self.list.set_has_unresolved(true);
            }
        }
    }
}

export!("_ZN5realm6LnkLst31create_and_insert_linked_objectEm", fn(this: &LnkLst, ndx: usize) -> Obj {
    this.create_and_insert(ndx) // Throws
});
export!("_ZN5realm6LnkLst28create_and_set_linked_objectEm", fn(this: &LnkLst, ndx: usize) -> Obj {
    this.create_and_set(ndx) // Throws
});
export!("_ZN5realm6LnkLst17remove_target_rowEm", fn(this: &LnkLst, ndx: usize) {
    this.remove_target_row(ndx) // Throws
});
export!("_ZN5realm6LnkLst22remove_all_target_rowsEv", fn(this: &LnkLst) {
    this.remove_all_target_rows() // Throws
});
export!("_ZN5realm6LnkLst12replace_linkENS_6ObjKeyES1_", fn(this: &LnkLst, old_key: i64, new_key: i64) {
    this.replace_link(old_key, new_key) // Throws
});
export!("_ZNK5realm6LnkLst7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE",
    unsafe fn(this: &LnkLst, out: *mut crate::to_string::Ostream, mode: i32, print_link: FunctionRef) {
        let list: &ListBase = this.list.as_list();
        // SAFETY: C++ passes a stream, and a function for links.
        unsafe { list.to_json(OStream::from_raw(out), mode, print_link) } // Throws
    }
);
// `std::make_unique<LnkLst>(const LnkLst&)`. A `unique_ptr` is returned in memory.
export!("_ZSt11make_uniqueIN5realm6LnkLstEJRKS1_EENSt8__detail9_MakeUniqIT_E15__single_objectEDpOT0_",
    fn(result: &mut core::mem::MaybeUninit<*mut LnkLst>, other: &LnkLst) -> *mut u8 {
        core::ptr::from_mut(result.write(other.clone_unique())).cast() // Throws
    }
);
