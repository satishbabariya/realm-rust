//! `Dictionary::to_json` and the empty `CollectionBaseImpl<DictionaryBase>::to_json`.
//! Nested collections are printed through a local `DummyParent` that hands out the ref.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, transmute};
use core::ptr::null_mut;

use super::nested::{ctor_parent, lst_ctor_parent, lst_mixed_d1, print_mixed_cb, LST_SIZE};
use super::{collection_parent_d2, d2, do_get, do_get_key, get_table, size, SIZE};
use crate::abi::layout as L;
use crate::cxx::CxxObj;
use crate::lst::mixed::to_json as lst_mixed_to_json;
use crate::obj::{ctor_c1 as obj_c1, Obj};
use crate::to_json::mixed_to_json;
use crate::to_string::{OStream, Ostream};
pub use crate::types::FunctionRef;
use crate::types::{data_type, Mixed, TableRef};

extern "C" {
    fn realm_rs_dict_vt_dummy_parent() -> *const u8;
}

/// `DummyParent`: a `CollectionParent` with an object without a key, for `get_table()`, and
/// the ref of its only collection.
#[repr(C)]
pub(crate) struct DummyParent {
    vptr: *const u8,
    /// The other members of `CollectionParent`.
    base: [usize; 3],
    obj: Obj,
    r#ref: usize,
}
const _: () = {
    assert!(size_of::<DummyParent>() == L::DummyParent_SIZE);
    assert!(offset_of!(DummyParent, obj) == L::DummyParent_m_obj);
    assert!(offset_of!(DummyParent, r#ref) == L::DummyParent_m_ref);
};

impl DummyParent {
    /// `DummyParent(table, ref)`
    ///
    /// # Safety
    /// `table` must be null or have an accessor, which may be detached.
    pub(crate) unsafe fn new(table: TableRef, r#ref: usize) -> Self {
        let mut obj = Obj::null();
        // SAFETY: same contract. The function returns the address of the vtable.
        let vptr = unsafe {
            obj_c1(&mut obj, table.table, table.version, null_mut(), 0, -1, 0); // Throws
            realm_rs_dict_vt_dummy_parent().add(0x10)
        };
        DummyParent { vptr, base: [0; 3], obj, r#ref }
    }

    pub(crate) fn ptr(&mut self) -> *mut u8 {
        (&raw mut *self).cast()
    }
}

impl Drop for DummyParent {
    fn drop(&mut self) {
        // SAFETY: the parent is constructed.
        unsafe { collection_parent_d2(self.ptr()) }
    }
}

/// Calls a function that takes a `const Mixed&`.
///
/// # Safety
/// `f` must be such a function, and `value` what it needs.
pub(crate) unsafe fn call_with_mixed(f: FunctionRef, value: &Mixed) {
    type Call = unsafe extern "C-unwind" fn(*mut u8, *const Mixed);
    // SAFETY: same contract.
    unsafe { transmute::<*const u8, Call>(f.call)(f.obj, value) } // Throws
}

/// Writes the collection in `value`, which is a dictionary or a list. `index` is its stable
/// index in its parent.
///
/// # Safety
/// The ref in `value` must be that of a collection of `table`, and `print_link` a function as
/// for [`call_with_mixed`].
pub(crate) unsafe fn nested_to_json(
    table: TableRef,
    index: u64,
    value: &Mixed,
    out: &mut OStream,
    mode: i32,
    print_link: FunctionRef,
) {
    /// # Safety
    /// `this` must be a constructed `Dictionary` that is not used again.
    unsafe fn destroy_dictionary(this: *mut u8) {
        // SAFETY: same contract.
        unsafe { d2(this) }
    }
    /// # Safety
    /// `this` must be a constructed `Lst<Mixed>` that is not used again.
    unsafe fn destroy_list(this: *mut u8) {
        // SAFETY: same contract.
        unsafe { lst_mixed_d1(this) }
    }
    // SAFETY: same contract. The guards have room for the collections. They and the parent stay
    // in place, and the parent is dropped last.
    unsafe {
        let mut parent = DummyParent::new(table, value.w[0] as usize); // Throws
        if value.is_type(data_type::DICTIONARY) {
            let mut dict = CxxObj::<{ SIZE / 8 }>::new();
            ctor_parent(dict.ptr(), parent.ptr(), index);
            dict.constructed(destroy_dictionary);
            to_json(dict.ptr(), out.as_mut_ptr(), mode, print_link); // Throws
        } else {
            let mut list = CxxObj::<{ LST_SIZE / 8 }>::new();
            lst_ctor_parent(list.ptr(), parent.ptr(), index);
            list.constructed(destroy_list);
            lst_mixed_to_json(list.ptr(), out.as_mut_ptr(), mode, print_link); // Throws
        }
    }
}

/// An element of a dictionary or a list.
///
/// # Safety
/// As for [`nested_to_json`].
pub(crate) unsafe fn element_to_json(
    table: TableRef,
    index: u64,
    value: &Mixed,
    out: &mut OStream,
    mode: i32,
    print_link: FunctionRef,
) {
    // SAFETY: same contract.
    unsafe {
        match value.data_type() {
            data_type::TYPED_LINK => call_with_mixed(print_link, value), // Throws
            data_type::DICTIONARY | data_type::LIST => {
                nested_to_json(table, index, value, out, mode, print_link); // Throws
            }
            _ => mixed_to_json(value, out.as_mut_ptr(), mode),
        }
    }
}

/// `void CollectionBaseImpl<DictionaryBase>::to_json(...) const` (empty).
#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
pub extern "C" fn cbi_to_json(_this: *const u8, _out: *mut Ostream, _mode: i32, _f: FunctionRef) {}

/// `void Dictionary::to_json(std::ostream&, JSONOutputMode, util::FunctionRef<void(const Mixed&)>) const`
///
/// # Safety
/// `this` must be a constructed `Dictionary`, and `out` a constructed `std::ostream`. `f` must
/// be a function that writes a link.
#[export_name = "_ZNK5realm10Dictionary7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
pub unsafe extern "C-unwind" fn to_json(this: *mut u8, out: *mut Ostream, mode: i32, f: FunctionRef) {
    // SAFETY: same contract. The positions are less than the size.
    unsafe {
        let out = OStream::from_raw(out);
        if mode == L::JSONOutputMode_xjson_plus {
            out.write(b"{ \"$dictionary\": "); // Throws
        }
        out.write(b"{"); // Throws
        for i in 0..size(this) {
            if i > 0 {
                out.write(b","); // Throws
            }
            let key = do_get_key(this, i);
            print_mixed_cb(out.as_mut_ptr(), (&raw const key).cast()); // Throws
            out.write(b":"); // Throws
            let value = do_get(this, i);
            element_to_json(get_table(this), 0, &value, out, mode, f); // Throws
        }
        out.write(b"}"); // Throws
        if mode == L::JSONOutputMode_xjson_plus {
            out.write(b"}"); // Throws
        }
    }
}
