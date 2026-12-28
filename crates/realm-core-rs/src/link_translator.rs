//! `LinkTranslator` (link_translator.cpp): what changes the links in one property of an object. A
//! subclass has a virtual member for each kind of property that can have links.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ffi::CStr;
use core::mem::{offset_of, MaybeUninit};

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::bpt::export;
use crate::collection_parent::elem::MixE;
use crate::collection_parent::set_t::Set;
use crate::cxx::PendingException;
use crate::db::LocalString;
use crate::dictionary::Dictionary;
use crate::lst::lnk_lst::LnkLst;
use crate::lst::mixed::LstMixed;
use crate::obj::Obj;
use crate::set::lnk_set::LnkSet;
use crate::types::{Mixed, Printable};

const COL_ATTR_LIST: i64 = 1 << 27;
const COL_ATTR_DICTIONARY: i64 = 1 << 28;
const COL_ATTR_SET: i64 = 1 << 29;
const COL_TYPE_MIXED: i64 = 6;
const COL_TYPE_LINK: i64 = L::col_type_Link;

/// The vtable of a subclass, from the address point on. `this` is the translator.
#[repr(C)]
struct VTable {
    on_list_of_links: unsafe extern "C-unwind" fn(*const LinkTranslator, &LnkLst),
    on_list_of_mixed: unsafe extern "C-unwind" fn(*const LinkTranslator, &LstMixed),
    on_set_of_links: unsafe extern "C-unwind" fn(*const LinkTranslator, &LnkSet),
    on_set_of_mixed: unsafe extern "C-unwind" fn(*const LinkTranslator, &Set<MixE>),
    on_dictionary: unsafe extern "C-unwind" fn(*const LinkTranslator, &Dictionary),
    on_link_property: unsafe extern "C-unwind" fn(*const LinkTranslator, i64),
    on_mixed_property: unsafe extern "C-unwind" fn(*const LinkTranslator, i64),
}

/// A C++ `LinkTranslator`. The vptr is that of a subclass, except during construction. A reference
/// to one is a promise that the object is valid.
#[repr(C)]
pub struct LinkTranslator {
    vptr: *const VTable,
    origin: UnsafeCell<Obj>,
    col: i64,
}
const _: () = {
    assert!(offset_of!(LinkTranslator, origin) == 8);
    assert!(offset_of!(LinkTranslator, col) == 0x48);
    assert!(size_of::<LinkTranslator>() == 0x50);
};

impl LinkTranslator {
    /// `LinkTranslator(origin, origin_col_key)`, with the vtable of a subclass.
    pub(crate) fn new(vtable: &'static [Slot], origin: Obj, col: i64) -> Self {
        LinkTranslator { vptr: address_point(vtable).cast(), origin: UnsafeCell::new(origin), col }
    }

    /// `m_origin_obj`: the object with the links.
    pub(crate) fn origin(&self) -> *mut Obj {
        self.origin.get()
    }

    /// `m_origin_col_key`
    pub(crate) fn col(&self) -> i64 {
        self.col
    }

    /// `run()`: calls the member for the kind of property.
    ///
    /// # Safety
    /// This must be the base of a constructed object of a subclass, whose vtable has functions of
    /// these types. `this` must be good for that whole object.
    pub(crate) unsafe fn run(this: *const Self) {
        // SAFETY: same contract. The members can change the object in place, so this uses a copy.
        unsafe {
            let (vtable, origin, col) = (&*(*this).vptr, (*(*this).origin()).clone(), (*this).col);
            let col_type = (col >> 16) & 0x3f;
            // Throws
            if col & COL_ATTR_LIST != 0 {
                match col_type {
                    COL_TYPE_LINK => {
                        LnkLst::with_owner(&origin, col, |list| (vtable.on_list_of_links)(this, list))
                    }
                    COL_TYPE_MIXED => {
                        LstMixed::with_owner(&origin, col, |list| (vtable.on_list_of_mixed)(this, list))
                    }
                    _ => throw_unhandled(c"LinkTranslator unhandled list type: %1", col_type),
                }
            } else if col & COL_ATTR_SET != 0 {
                match col_type {
                    COL_TYPE_LINK => LnkSet::with_owner(&origin, col, |set| (vtable.on_set_of_links)(this, set)),
                    COL_TYPE_MIXED => Set::with_owner(&origin, col, |set| (vtable.on_set_of_mixed)(this, set)),
                    _ => throw_unhandled(c"LinkTranslator unhandled set type: %1", col_type),
                }
            } else if col & COL_ATTR_DICTIONARY != 0 {
                Dictionary::with_updated_owner((*this).origin(), col, |dictionary| {
                    (vtable.on_dictionary)(this, dictionary)
                })
            } else {
                match col_type {
                    COL_TYPE_LINK => (vtable.on_link_property)(this, col),
                    COL_TYPE_MIXED => (vtable.on_mixed_property)(this, col),
                    _ => throw_unhandled(c"LinkTranslator unhandled property type: %1", col_type),
                }
            }
        }
    }
}

/// What `operator<<` writes for a `ColumnType`: a name, or the number if it has none.
pub(crate) fn printable_column_type(col_type: i64) -> Printable {
    let name: &'static [u8] = match col_type {
        0 => b"col_type_Int",
        1 => b"col_type_Bool",
        2 => b"col_type_String",
        3 => b"col_type_OldStringEnum",
        4 => b"col_type_Binary",
        5 => b"col_type_OldTable",
        6 => b"col_type_Mixed",
        7 => b"col_type_OldDateTime",
        8 => b"col_type_Timestamp",
        9 => b"col_type_Float",
        10 => b"col_type_Double",
        11 => b"col_type_Decimal",
        12 => b"col_type_Link",
        14 => b"col_type_BackLink",
        15 => b"col_type_ObjectId",
        16 => b"col_type_TypedLink",
        17 => b"col_type_UUID",
        _ => return Printable::int(col_type),
    };
    Printable::str(name.as_ptr(), name.len())
}

/// `throw std::runtime_error(util::format(fmt, col_type))`
#[cold]
fn throw_unhandled(fmt: &CStr, col_type: i64) -> ! {
    extern "C" {
        #[link_name = "_ZTISt13runtime_error"]
        static TYPE_INFO: u8;
        #[link_name = "_ZNSt13runtime_errorD1Ev"]
        fn destroy(this: *mut u8);
    }
    extern "C-unwind" {
        #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
        fn construct(this: *mut u8, what: *const u8);
    }
    // The exception is allocated before the message is built.
    let pending = PendingException::new(L::StdRuntimeError_SIZE);
    // SAFETY: the storage has the size of the exception, which copies the message.
    unsafe {
        let mut message = LocalString::format(fmt, &[printable_column_type(col_type)]); // Throws
        construct(pending.ptr(), message.ptr()); // Throws
        message.destroy();
        pending.throw(&raw const TYPE_INFO, destroy)
    }
}

export!("_ZN5realm14LinkTranslatorC2ENS_3ObjENS_6ColKeyE",
    noexcept fn(this: &mut MaybeUninit<LinkTranslator>, origin: Obj, col: i64) {
        this.write(LinkTranslator::new(&VTABLE, origin, col));
    }
);
export!("_ZN5realm14LinkTranslatorC1ENS_3ObjENS_6ColKeyE",
    noexcept fn(this: &mut MaybeUninit<LinkTranslator>, origin: Obj, col: i64) {
        this.write(LinkTranslator::new(&VTABLE, origin, col));
    }
);
export!("_ZN5realm14LinkTranslator3runEv", unsafe fn(this: *const LinkTranslator) {
    // SAFETY: C++ passes an object of a subclass.
    unsafe { LinkTranslator::run(this) } // Throws
});
// `link_translator.cpp` is where C++ defines this member.
export!("_ZNK5realm3SetINS_5MixedEE3getEm", fn(this: &Set<MixE>, ndx: usize) -> Mixed {
    this.get(ndx) // Throws
});

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    fn __cxa_pure_virtual();
}

#[export_name = "_ZTSN5realm14LinkTranslatorE"]
static TYPE_NAME: [u8; 25] = *b"N5realm14LinkTranslatorE\0";

#[export_name = "_ZTIN5realm14LinkTranslatorE"]
static TYPE_INFO: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TYPE_NAME.as_ptr()),
];

const PURE_VIRTUAL: Slot = Slot(__cxa_pure_virtual as *const u8);

#[export_name = "_ZTVN5realm14LinkTranslatorE"]
static VTABLE: [Slot; 9] = [
    Slot(core::ptr::null()),
    Slot(TYPE_INFO.as_ptr().cast()),
    PURE_VIRTUAL,
    PURE_VIRTUAL,
    PURE_VIRTUAL,
    PURE_VIRTUAL,
    PURE_VIRTUAL,
    PURE_VIRTUAL,
    PURE_VIRTUAL,
];
