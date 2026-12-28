//! `LinkTranslator` (link_translator.cpp): what changes the links in one property of an object. A
//! subclass has a virtual member for each kind of property that can have links.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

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
    origin: Obj,
    col: i64,
}
const _: () = {
    assert!(offset_of!(LinkTranslator, origin) == 8);
    assert!(offset_of!(LinkTranslator, col) == 0x48);
    assert!(size_of::<LinkTranslator>() == 0x50);
};

/// What to do with a property that can have links, for each kind of property. `origin` is the object
/// with the property, and `col` its column.
pub(crate) trait LinkVisitor {
    fn list_of_links(&mut self, origin: &Obj, col: i64, list: &LnkLst);
    fn list_of_mixed(&mut self, origin: &Obj, col: i64, list: &LstMixed);
    fn set_of_links(&mut self, origin: &Obj, col: i64, set: &LnkSet);
    fn set_of_mixed(&mut self, origin: &Obj, col: i64, set: &Set<MixE>);
    fn dictionary(&mut self, origin: &Obj, col: i64, dictionary: &Dictionary);
    fn link_property(&mut self, origin: &Obj, col: i64);
    fn mixed_property(&mut self, origin: &Obj, col: i64);
}

/// Calls the member of `visitor` for the kind of a property. Throws if it cannot have links.
pub(crate) fn translate(origin: &Obj, col: i64, visitor: &mut impl LinkVisitor) {
    let col_type = (col >> 16) & 0x3f;
    // Throws
    if col & COL_ATTR_LIST != 0 {
        match col_type {
            COL_TYPE_LINK => LnkLst::with_owner(origin, col, |list| visitor.list_of_links(origin, col, list)),
            COL_TYPE_MIXED => LstMixed::with_owner(origin, col, |list| visitor.list_of_mixed(origin, col, list)),
            _ => throw_unhandled(c"LinkTranslator unhandled list type: %1", col_type),
        }
    } else if col & COL_ATTR_SET != 0 {
        match col_type {
            COL_TYPE_LINK => LnkSet::with_owner(origin, col, |set| visitor.set_of_links(origin, col, set)),
            COL_TYPE_MIXED => Set::with_owner(origin, col, |set| visitor.set_of_mixed(origin, col, set)),
            _ => throw_unhandled(c"LinkTranslator unhandled set type: %1", col_type),
        }
    } else if col & COL_ATTR_DICTIONARY != 0 {
        let visit = |dictionary: &Dictionary| visitor.dictionary(origin, col, dictionary);
        // SAFETY: the object is valid. Its cells can change.
        unsafe { Dictionary::with_updated_owner(origin, col, visit) }
    } else {
        match col_type {
            COL_TYPE_LINK => visitor.link_property(origin, col),
            COL_TYPE_MIXED => visitor.mixed_property(origin, col),
            _ => throw_unhandled(c"LinkTranslator unhandled property type: %1", col_type),
        }
    }
}

/// A C++ subclass as a visitor.
struct Subclass<'a> {
    this: *const LinkTranslator,
    vtable: &'a VTable,
}

/// Members of [`Subclass`] that call a function of the vtable.
macro_rules! forward {
    ($($name:ident => $function:ident($T:ty);)*) => {$(
        fn $name(&mut self, _origin: &Obj, _col: i64, collection: &$T) {
            // SAFETY: the vtable is that of the object.
            unsafe { (self.vtable.$function)(self.this, collection) } // Throws
        }
    )*};
}

impl LinkVisitor for Subclass<'_> {
    forward! {
        list_of_links => on_list_of_links(LnkLst);
        list_of_mixed => on_list_of_mixed(LstMixed);
        set_of_links => on_set_of_links(LnkSet);
        set_of_mixed => on_set_of_mixed(Set<MixE>);
        dictionary => on_dictionary(Dictionary);
    }
    fn link_property(&mut self, _origin: &Obj, col: i64) {
        // SAFETY: the vtable is that of the object.
        unsafe { (self.vtable.on_link_property)(self.this, col) } // Throws
    }
    fn mixed_property(&mut self, _origin: &Obj, col: i64) {
        // SAFETY: the vtable is that of the object.
        unsafe { (self.vtable.on_mixed_property)(self.this, col) } // Throws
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
        this.write(LinkTranslator { vptr: address_point(&VTABLE).cast(), origin, col });
    }
);
export!("_ZN5realm14LinkTranslatorC1ENS_3ObjENS_6ColKeyE",
    noexcept fn(this: &mut MaybeUninit<LinkTranslator>, origin: Obj, col: i64) {
        this.write(LinkTranslator { vptr: address_point(&VTABLE).cast(), origin, col });
    }
);
export!("_ZN5realm14LinkTranslator3runEv", unsafe fn(this: *const LinkTranslator) {
    // SAFETY: C++ passes an object of a subclass. The functions can change it in place, so this reads what
    // it needs before.
    unsafe {
        let (vtable, col) = (&*(*this).vptr, (*this).col);
        translate(&(*this).origin, col, &mut Subclass { this, vtable }) // Throws
    }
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
