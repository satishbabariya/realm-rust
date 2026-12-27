//! Port of `realm/spec.cpp`: a table's column specification.
//!
//! A Spec is a six-slot `HasRefs` top array:
//!
//! | slot | content |
//! |---|---|
//! | 0 | column types (one int per column, dictionary key type in bits 16+) |
//! | 1 | public column names (`ArrayStringShort`; backlink columns have none) |
//! | 2 | column attributes |
//! | 3 | 0 (vacant; once the nested-collections array) |
//! | 4 | 0, or the enum-keys array (`HasRefs`, one slot per public column) |
//! | 5 | column keys |
//!
//! `create_empty_spec` builds slots 0, 1, 2 and 5 as empty arrays in that
//! order (allocation order is part of the file). Columns are inserted at the
//! same index in every per-column array. A backlink column skips the names and
//! enum-keys arrays.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::mem::offset_of;

use crate::abi::array::{create_static, destroy_deep_ref, stack_array, translate, Array, MemRef};
use crate::abi::layout as L;
use crate::array_string_short::ArrayStringShort;
use crate::obj::throw_invalid_argument_fmt;
use crate::types::{Printable, StringData};

const ENUM_KEYS_NDX: usize = 4;

/// A C++ `Spec`. A reference to one makes the promises of [`Array`] for each of its arrays.
#[repr(C)]
pub struct Spec {
    top: Array,
    types: Array,
    names: ArrayStringShort,
    attr: Array,
    /// Not attached if no column has enum keys.
    enumkeys: Array,
    keys: Array,
    num_public_columns: usize,
}
const _: () = {
    assert!(size_of::<Spec>() == L::Spec_SIZE);
    assert!(offset_of!(Spec, top) == L::Spec_m_top);
    assert!(offset_of!(Spec, types) == L::Spec_m_types);
    assert!(offset_of!(Spec, names) == L::Spec_m_names);
    assert!(offset_of!(Spec, attr) == L::Spec_m_attr);
    assert!(offset_of!(Spec, enumkeys) == L::Spec_m_enumkeys);
    assert!(offset_of!(Spec, keys) == L::Spec_m_keys);
    assert!(offset_of!(Spec, num_public_columns) == L::Spec_m_num_public_columns);
};

/// The `Spec` of a table.
///
/// # Safety
/// `table` must be a constructed `Table` that stays alive during `'a`, when its spec does not
/// change.
pub(crate) unsafe fn spec_of<'a>(table: *const u8) -> &'a Spec {
    // SAFETY: same contract.
    unsafe { &*table.add(L::Table_m_spec).cast() }
}

/// The `Spec` of a table, to change it.
///
/// # Safety
/// `table` must be a constructed `Table` that stays alive during `'a`, when its spec is not used
/// in any other way.
pub(crate) unsafe fn spec_of_mut<'a>(table: *mut u8) -> &'a mut Spec {
    // SAFETY: same contract.
    unsafe { &mut *table.add(L::Table_m_spec).cast() }
}

impl Spec {
    fn is_backlink(&self, column_ndx: usize) -> bool {
        i64::from(self.types.get(column_ndx) as i32) == L::col_type_BackLink
    }

    /// `get_dictionary_key_type()`: the high half of the type.
    pub(crate) fn dictionary_key_type(&self, column_ndx: usize) -> i32 {
        (self.types.get(column_ndx) >> 16) as i32
    }

    /// `set_dictionary_key_type(column_ndx, key_type)`
    pub(crate) fn set_dictionary_key_type(&mut self, column_ndx: usize, key_type: i32) {
        let r#type = self.types.get(column_ndx) & 0xFFFF;
        self.types.set(column_ndx, r#type + (i64::from(key_type) << 16)); // Throws
    }

    /// `get_column_count()`
    pub(crate) fn column_count(&self) -> usize {
        self.types.len()
    }

    /// `get_public_column_count()`: the number of columns without those for backlinks.
    pub(crate) fn public_column_count(&self) -> usize {
        self.num_public_columns
    }

    /// `get_column_attr(column_ndx)`
    pub(crate) fn column_attr(&self, column_ndx: usize) -> u32 {
        self.attr.get(column_ndx) as u32
    }

    /// `set_column_attr(column_ndx, attr)`
    pub(crate) fn set_column_attr(&mut self, column_ndx: usize, attr: u32) {
        self.attr.set(column_ndx, attr.into()); // Throws
    }

    /// `get_column_name(column_ndx)`
    pub(crate) fn column_name(&self, column_ndx: usize) -> StringData {
        self.names.get(column_ndx).map_or(StringData::NULL, |name| StringData { data: name.as_ptr(), size: name.len() })
    }

    /// `rename_column(column_ndx, name)`
    pub(crate) fn rename_column(&mut self, column_ndx: usize, name: StringData) {
        self.names.set(column_ndx, name); // Throws
    }

    /// `get_column_index(name)`
    pub(crate) fn column_ndx(&self, name: StringData) -> Option<usize> {
        self.names.find_first(name)
    }

    /// `Spec(alloc)`: detached arrays.
    ///
    /// # Safety
    /// `this` must be writable, and `alloc` a valid allocator that outlives the spec, which must
    /// stay in place.
    pub(crate) unsafe fn construct(this: *mut Self, alloc: *const u8) {
        // SAFETY: same contract. The parent of the arrays is in the same object.
        unsafe {
            Array::construct(&raw mut (*this).top, alloc);
            let parent = (*this).top.as_mut_ptr().as_array_parent();
            ArrayStringShort::construct(&raw mut (*this).names, alloc);
            (*this).names.0.as_mut_ptr().set_parent(parent, 1);
            for (array, ndx) in [
                (&raw mut (*this).types, 0),
                (&raw mut (*this).attr, 2),
                (&raw mut (*this).enumkeys, ENUM_KEYS_NDX),
                (&raw mut (*this).keys, 5),
            ] {
                Array::construct(array, alloc);
                (*array).as_mut_ptr().set_parent(parent, ndx);
            }
            (&raw mut (*this).num_public_columns).write(0);
        }
    }

    /// `set_parent(parent, ndx_in_parent)`
    ///
    /// # Safety
    /// `parent` must be the array that has the ref of this spec at `ndx`, and outlive it.
    pub(crate) unsafe fn set_parent(&mut self, parent: *mut u8, ndx: usize) {
        // SAFETY: same contract.
        unsafe { self.top.as_mut_ptr().set_parent(parent, ndx) }
    }

    /// `init_from_parent()`
    ///
    /// # Safety
    /// The parent must have the ref of a spec.
    pub(crate) unsafe fn init_from_parent(&mut self) {
        // SAFETY: same contract.
        unsafe { spec_init_ref(self, self.top.as_ptr().get_ref_from_parent()) }
    }
}

/// `throw InvalidArgument(ErrorCodes::InvalidName, util::format(fmt, name))`.
#[cold]
fn throw_invalid_name(fmt: &CStr, name: StringData) -> ! {
    let name = if name.is_null() { Printable::bytes(b"<null>") } else { Printable::str(name.data, name.size) };
    // SAFETY: the format uses one value.
    unsafe { throw_invalid_argument_fmt(L::ErrorCodes_InvalidName, fmt, &[name]) }
}

/// `Spec::~Spec() noexcept {}`: the destructors of the arrays do nothing.
#[export_name = "_ZN5realm4SpecD1Ev"]
pub extern "C" fn spec_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm4SpecD2Ev"]
pub extern "C" fn spec_d2(_this: *mut u8) {}

/// `void Spec::detach() noexcept`
#[export_name = "_ZN5realm4Spec6detachEv"]
pub extern "C" fn spec_detach(this: &mut Spec) {
    this.top.detach();
}

/// `void Spec::init(ref_type) noexcept`
///
/// # Safety
/// `ref` must be the ref of a spec, in the allocator of `this`.
#[export_name = "_ZN5realm4Spec4initEm"]
pub unsafe extern "C" fn spec_init_ref(this: &mut Spec, r#ref: usize) {
    // SAFETY: same contract.
    unsafe {
        let addr = translate(this.top.allocator(), r#ref);
        spec_init_mem(this, MemRef { addr, r#ref });
    }
}

/// `void Spec::init(MemRef) noexcept`
///
/// # Safety
/// `mem` must be the node of a spec, in the allocator of `this`.
#[export_name = "_ZN5realm4Spec4initENS_6MemRefE"]
pub unsafe extern "C" fn spec_init_mem(this: &mut Spec, mem: MemRef) {
    // SAFETY: same contract. The parent of the other arrays is `top`, whose slots have their refs.
    unsafe {
        this.top.as_mut_ptr().init_from_mem(mem);
        this.types.as_mut_ptr().init_from_parent();
        this.names.0.as_mut_ptr().init_from_parent();
        this.attr.as_mut_ptr().init_from_parent();
        match this.top.get_ref(ENUM_KEYS_NDX) {
            0 => this.enumkeys.detach(),
            r#ref => this.enumkeys.as_mut_ptr().init_from_ref(r#ref),
        }
        this.keys.as_mut_ptr().init_from_parent();
    }

    // The backlink columns are last.
    let num_backlinks = (0..this.types.len()).rev().take_while(|i| this.is_backlink(*i)).count();
    this.num_public_columns = this.types.len() - num_backlinks;
}

/// `static MemRef Spec::create_empty_spec(Allocator&)`
///
/// # Safety
/// `alloc` must be a valid allocator.
#[export_name = "_ZN5realm4Spec17create_empty_specERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn create_empty_spec(alloc: *const u8) -> MemRef {
    // SAFETY: same contract. The refs are those of new nodes.
    unsafe {
        let empty = |wtype| create_static(L::NodeHeader_type_Normal, false, wtype, 0, 0, alloc).r#ref as i64; // Throws
        let mut top = stack_array(alloc);
        let top = top.ptr();
        top.create(L::NodeHeader_type_HasRefs, false); // Throws
        top.add(empty(L::NodeHeader_wtype_Bits)); // types
        top.add(empty(L::NodeHeader_wtype_Multiply)); // names
        top.add(empty(L::NodeHeader_wtype_Bits)); // attributes
        top.add(0); // nested collections (vacant)
        top.add(0); // enum keys
        top.add(empty(L::NodeHeader_wtype_Bits)); // column keys
        top.get_mem()
    }
}

/// `bool Spec::migrate_column_keys()`: rewrites old `col_type_LinkList` (13)
/// keys as `col_type_Link` with the same index, attributes and tag.
#[export_name = "_ZN5realm4Spec19migrate_column_keysEv"]
pub extern "C-unwind" fn migrate_column_keys(this: &mut Spec) -> bool {
    const COL_TYPE_LINK_LIST: i64 = 13;
    let mut updated = false;
    for n in 0..this.names.len() {
        if this.types.get(n) == COL_TYPE_LINK_LIST {
            let attrs = this.attr.get(n) & 0xFF;
            let col_key = this.keys.get(n);
            let index = col_key & 0xFFFF;
            let tag = (col_key >> 30) & 0xFFFF_FFFF;
            let new_key = index | ((L::col_type_Link & 0x3F) << 16) | (attrs << 22) | (tag << 30);
            this.keys.set(n, new_key); // Throws
            updated = true;
        }
    }
    updated
}

/// `void Spec::insert_column(size_t, ColKey, ColumnType, StringData, int attr)`
#[export_name = "_ZN5realm4Spec13insert_columnEmNS_6ColKeyENS_10ColumnTypeENS_10StringDataEi"]
pub extern "C-unwind" fn insert_column(
    this: &mut Spec,
    column_ndx: usize,
    col_key: i64,
    r#type: i32,
    name: StringData,
    attr: i32,
) {
    if name.size > L::Table_max_column_name_length {
        throw_invalid_name(c"Name too long: %1", name);
    }
    if this.names.find_first(name).is_some() {
        throw_invalid_name(c"Property name in use: %1", name);
    }

    let backlink = i64::from(r#type) == L::col_type_BackLink;
    if !backlink {
        this.names.insert(column_ndx, name); // Throws
        this.num_public_columns += 1;
    }

    this.types.insert(column_ndx, r#type.into()); // Throws
    this.attr.insert(column_ndx, attr.into()); // Throws
    this.keys.insert(column_ndx, col_key); // Throws

    if this.enumkeys.is_attached() && !backlink {
        this.enumkeys.insert(column_ndx, 0); // Throws
    }
}

/// `bool Spec::is_string_enum_type(size_t) const noexcept`
#[export_name = "_ZNK5realm4Spec19is_string_enum_typeEm"]
pub extern "C" fn is_string_enum_type(this: &Spec, column_ndx: usize) -> bool {
    this.enumkeys.is_attached() && this.enumkeys.get(column_ndx) != 0
}

/// `void Spec::erase_column(size_t)`
#[export_name = "_ZN5realm4Spec12erase_columnEm"]
pub extern "C-unwind" fn erase_column(this: &mut Spec, column_ndx: usize) {
    if !this.is_backlink(column_ndx) {
        if is_string_enum_type(this, column_ndx) {
            // SAFETY: the ref is valid, and is removed.
            unsafe { destroy_deep_ref(this.enumkeys.get_ref(column_ndx), this.top.allocator()) };
            this.enumkeys.set(column_ndx, 0); // Throws
        }

        if this.enumkeys.is_attached() {
            this.enumkeys.remove(column_ndx); // Throws
            if this.enumkeys.elements().iter().all(|r#ref| r#ref == 0) {
                // SAFETY: the array has no children, and its ref is removed.
                unsafe { this.enumkeys.as_mut_ptr().destroy_deep() };
                this.top.set(ENUM_KEYS_NDX, 0); // Throws
            }
        }
        this.num_public_columns -= 1;
        this.names.remove(column_ndx); // Throws
    }

    this.types.remove(column_ndx); // Throws
    this.attr.remove(column_ndx); // Throws
    this.keys.remove(column_ndx); // Throws
}

/// `void Spec::upgrade_string_to_enum(size_t, ref_type keys_ref)`
///
/// # Safety
/// `keys_ref` must be a valid ref, which the spec then owns.
#[export_name = "_ZN5realm4Spec22upgrade_string_to_enumEmm"]
pub unsafe extern "C-unwind" fn upgrade_string_to_enum(this: &mut Spec, column_ndx: usize, keys_ref: usize) {
    if !this.enumkeys.is_attached() {
        // SAFETY: the array has no node yet. Its parent is in the same object.
        unsafe {
            let enumkeys = this.enumkeys.as_mut_ptr();
            enumkeys.create_sized(L::NodeHeader_type_HasRefs, false, this.num_public_columns, 0); // Throws
            this.top.set(ENUM_KEYS_NDX, enumkeys.r#ref() as i64); // Throws
            enumkeys.set_parent(this.top.as_mut_ptr().as_array_parent(), ENUM_KEYS_NDX);
        }
    }
    this.enumkeys.set(column_ndx, keys_ref as i64); // Throws
}

/// `ref_type Spec::get_enumkeys_ref(size_t, ArrayParent*& keys_parent) noexcept`
#[export_name = "_ZN5realm4Spec16get_enumkeys_refEmRPNS_11ArrayParentE"]
pub extern "C" fn get_enumkeys_ref(this: &mut Spec, column_ndx: usize, keys_parent: &mut *mut u8) -> usize {
    // SAFETY: the array is valid.
    *keys_parent = unsafe { this.enumkeys.as_mut_ptr().as_array_parent() };
    this.enumkeys.get_ref(column_ndx)
}

/// `bool Spec::operator==(const Spec&) const noexcept`
#[export_name = "_ZNK5realm4SpeceqERKS0_"]
pub extern "C" fn spec_eq(this: &Spec, other: &Spec) -> bool {
    this.attr.elements().iter().eq(other.attr.elements().iter())
        && this.names.has_same_strings(&other.names)
        // The C++ asserts that there are no columns of type Link or TypedLink, and does not
        // compare those of a type that it does not know.
        && (0..this.types.len()).all(|i| match this.types.get(i) as i32 {
            0 | 1 | 2 | 4 | 6 | 8 | 9 | 10 | 11 | 14 | 15 | 17 => this.types.get(i) == other.types.get(i),
            _ => true,
        })
}

/// `ColKey Spec::get_key(size_t) const`
#[export_name = "_ZNK5realm4Spec7get_keyEm"]
pub extern "C" fn get_key(this: &Spec, column_ndx: usize) -> i64 {
    this.keys.get(column_ndx)
}

/// `void Spec::verify() const`: empty unless `REALM_DEBUG`.
#[export_name = "_ZNK5realm4Spec6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}
