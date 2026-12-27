//! Port of `upstream/src/realm/util/enum.cpp`: `_impl::EnumMapper`'s
//! constructor and `parse`.
//!
//! `EnumMapper` holds `std::map<int, std::string> value_to_name` and
//! `std::map<std::string, int> name_to_value`. Both are built here exactly as
//! libstdc++ (GCC 13, C++17) builds them, because the nodes are heap objects
//! whose sizes and order the unwind probe compares:
//!
//! * `map::emplace(k, v)` is `lower_bound(k)`, then, only when `k` is absent,
//!   `_M_emplace_hint_unique`: allocate the node (72 bytes), construct the
//!   pair (the string is copied with capacity == length), find the slot and
//!   `_Rb_tree_insert_and_rebalance`. A duplicate allocates nothing
//!   (`REALM_ASSERT(was_inserted)` compiles to nothing in this build).
//! * `ctype<char>::tolower` of the classic locale maps only `A`..`Z`.
//!
//! On an exception (only `bad_alloc` can occur) the local `name` and both
//! member maps are destroyed, as the C++ constructor's cleanup does.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};
use core::mem::offset_of;

use crate::abi::layout as L;
use crate::cxx::StdStringObj;
use crate::libstdcxx::StdString;
use crate::rb_tree::RbTree;
use crate::unicode::std_string_from_bytes;

/// `util::EnumAssoc { const int value; const char* const name; }`.
#[repr(C)]
pub struct EnumAssoc {
    value: i32,
    name: *const c_char,
}

/// `std::pair<const int, std::string>`.
#[repr(C)]
struct ValueAndName {
    value: i32,
    name: StdString,
}

/// `std::pair<const std::string, int>`.
#[repr(C)]
struct NameAndValue {
    name: StdString,
    value: i32,
}

/// A C++ `_impl::EnumMapper`.
#[repr(C)]
pub struct EnumMapper {
    value_to_name: RbTree<ValueAndName>,
    name_to_value: RbTree<NameAndValue>,
}
const _: () = {
    assert!(size_of::<EnumMapper>() == L::EnumMapper_SIZE);
    assert!(offset_of!(EnumMapper, value_to_name) == L::EnumMapper_value_to_name);
    assert!(offset_of!(EnumMapper, name_to_value) == L::EnumMapper_name_to_value);
    assert!(L::RbNode_value + size_of::<ValueAndName>() == L::RbNodeIntString_SIZE);
    assert!(L::RbNode_value + size_of::<NameAndValue>() == L::RbNodeStringInt_SIZE);
    assert!(offset_of!(ValueAndName, name) == L::PairIntString_second);
    assert!(offset_of!(NameAndValue, value) == L::PairStringInt_second);
};

/// Destroys both member maps if the constructor body unwinds.
struct MapsGuard(*mut EnumMapper);
impl Drop for MapsGuard {
    fn drop(&mut self) {
        // SAFETY: the maps are constructed, and the caller gets no mapper.
        unsafe {
            RbTree::destroy(&raw mut (*self.0).name_to_value, |pair| StdString::destroy(&raw mut (*pair).name));
            RbTree::destroy(&raw mut (*self.0).value_to_name, |pair| StdString::destroy(&raw mut (*pair).name));
        }
    }
}

/// `std::string s = name;`
///
/// # Safety
/// `s` must stay in place after this call.
unsafe fn copy_name(s: &mut StdStringObj, name: &[u8]) {
    // SAFETY: same contract.
    unsafe { s.construct(|s| std_string_from_bytes(s, name)) } // Throws
}

/// The constructor.
///
/// # Safety
/// `this` must be writable, and the mapper must stay in place. `map` must be an array
/// that ends with an entry without a name.
#[export_name = "_ZN5realm5_impl10EnumMapperC2EPKNS_4util9EnumAssocEb"]
pub unsafe extern "C-unwind" fn enum_mapper_c2(this: *mut EnumMapper, mut map: *const EnumAssoc, ignore_case: i32) {
    // SAFETY: same contract. Each new pair has the key that it was looked up with.
    unsafe {
        let value_to_name = &raw mut (*this).value_to_name;
        let name_to_value = &raw mut (*this).name_to_value;
        RbTree::construct(value_to_name);
        RbTree::construct(name_to_value);
        let maps = MapsGuard(this);
        while !(*map).name.is_null() {
            let EnumAssoc { value, name: c_name } = *map;
            let mut name = StdStringObj::new();
            copy_name(&mut name, CStr::from_ptr(c_name).to_bytes()); // Throws
            let bytes = name.string().as_bytes_mut();
            RbTree::emplace(
                value_to_name,
                |pair| pair.value.cmp(&value),
                |pair| {
                    (&raw mut (*pair).value).write(value);
                    StdString::construct_from(&raw mut (*pair).name, bytes); // Throws
                },
            );
            if ignore_case as u8 != 0 {
                bytes.make_ascii_lowercase();
            }
            RbTree::emplace(
                name_to_value,
                |pair| pair.name.as_bytes().cmp(bytes),
                |pair| {
                    StdString::construct_from(&raw mut (*pair).name, bytes); // Throws
                    (&raw mut (*pair).value).write(value);
                },
            );
            map = map.add(1);
        }
        core::mem::forget(maps);
    }
}

/// The complete object constructor, which is the same.
///
/// # Safety
/// As for [`enum_mapper_c2`].
#[export_name = "_ZN5realm5_impl10EnumMapperC1EPKNS_4util9EnumAssocEb"]
pub unsafe extern "C-unwind" fn enum_mapper_c1(this: *mut EnumMapper, map: *const EnumAssoc, ignore_case: i32) {
    // SAFETY: same contract.
    unsafe { enum_mapper_c2(this, map, ignore_case) } // Throws
}

/// `bool parse(const std::string&, int& value, bool ignore_case) const`.
#[export_name = "_ZNK5realm5_impl10EnumMapper5parseERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERib"]
pub extern "C-unwind" fn enum_mapper_parse(
    this: &EnumMapper,
    string: &StdString,
    value: &mut i32,
    ignore_case: i32,
) -> bool {
    let mut name = StdStringObj::new();
    // SAFETY: the string stays in place.
    unsafe { copy_name(&mut name, string.as_bytes()) }; // Throws
    let name = name.string().as_bytes_mut();
    if ignore_case as u8 != 0 {
        name.make_ascii_lowercase();
    }
    let Some(pair) = this.name_to_value.find(|pair| pair.name.as_bytes().cmp(name)) else {
        return false;
    };
    *value = pair.value;
    true
}
