//! Port of `realm/spec.cpp`: a table's column specification.
//!
//! A Spec is a six-slot `HasRefs` top array:
//!
//! | slot | content |
//! |---|---|
//! | 0 | column types (one int per column, dictionary key type in bits 16+) |
//! | 1 | public column names ([`ShortTexts`]; backlink columns have none) |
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

use crate::alloc::AllocRef;
use core::ffi::CStr;

use crate::array::{create_static, destroy_deep_ref, Array, LocalArray, MemRef, Place};
use crate::abi::layout as L;
use crate::leaf::child::Accessor;
use crate::leaf::short_texts::ShortTexts;
use crate::obj::throw_invalid_argument_fmt;
use crate::printable::Printable;

const ENUM_KEYS_NDX: usize = 4;

/// A C++ `Spec`. A reference to one makes the promises of [`Array`] for each of its arrays.
pub struct Spec {
    top: Array,
    types: Array,
    names: ShortTexts,
    attr: Array,
    /// Not attached if no column has enum keys.
    enumkeys: Array,
    keys: Array,
    num_public_columns: usize,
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
    pub(crate) fn column_name(&self, column_ndx: usize) -> &[u8] {
        self.names.get(column_ndx).unwrap_or_default()
    }

    /// `rename_column(column_ndx, name)`
    pub(crate) fn rename_column(&mut self, column_ndx: usize, name: &[u8]) {
        self.names.set(column_ndx, Some(name)); // Throws
    }

    /// `get_column_index(name)`
    pub(crate) fn column_ndx(&self, name: &[u8]) -> Option<usize> {
        self.names.find(Some(name), 0..self.names.len())
    }

    /// `Spec(alloc)`: detached arrays.
    ///
    /// # Safety
    /// `this` must be writable, and `alloc` a valid allocator that outlives the spec, which must
    /// stay in place.
    pub(crate) unsafe fn construct(this: *mut Self, alloc: AllocRef) {
        // SAFETY: same contract. The parent of the arrays is in the same object.
        unsafe {
            (&raw mut (*this).top).write(Array::new(alloc));
            let top = &raw mut (*this).top;
            (&raw mut (*this).names).write(ShortTexts::new(alloc, false));
            (*this).names.root_mut().set_parent((*top).place(1));
            for (array, ndx) in [
                (&raw mut (*this).types, 0),
                (&raw mut (*this).attr, 2),
                (&raw mut (*this).enumkeys, ENUM_KEYS_NDX),
                (&raw mut (*this).keys, 5),
            ] {
                array.write(Array::new(alloc));
                (*array).set_parent((*top).place(ndx));
            }
            (&raw mut (*this).num_public_columns).write(0);
        }
    }

    /// `set_parent(parent, ndx_in_parent)`: the ref of this spec is in this place.
    pub(crate) fn set_parent(&mut self, place: Place) {
        self.top.set_parent(place)
    }

    /// `init_from_parent()`
    pub(crate) fn init_from_parent(&mut self) {
        // SAFETY: what is in the place is the ref of a spec.
        unsafe { spec_init_ref(self, self.top.parent().child_ref()) }
    }
}

/// `throw InvalidArgument(ErrorCodes::InvalidName, util::format(fmt, name))`.
#[cold]
fn throw_invalid_name(fmt: &CStr, name: &[u8]) -> ! {
    throw_invalid_argument_fmt(L::ErrorCodes_InvalidName, fmt, &[Printable::bytes(name)])
}

/// `void Spec::detach() noexcept`
pub fn spec_detach(this: &mut Spec) {
    this.top.detach();
}

/// `void Spec::init(ref_type) noexcept`
///
/// # Safety
/// `ref` must be the ref of a spec, in the allocator of `this`.
pub unsafe fn spec_init_ref(this: &mut Spec, r#ref: usize) {
    // SAFETY: same contract.
    unsafe { spec_init_mem(this, this.top.allocator().node(r#ref)) }
}

/// `void Spec::init(MemRef) noexcept`
///
/// # Safety
/// `mem` must be the node of a spec, in the allocator of `this`.
pub unsafe fn spec_init_mem(this: &mut Spec, mem: MemRef) {
    // SAFETY: same contract. The parent of the other arrays is `top`, whose slots have their refs.
    unsafe {
        this.top.init_from_mem(mem);
        this.types.init_from_parent();
        this.names.root_mut().init_from_parent();
        this.attr.init_from_parent();
        match this.top.get_ref(ENUM_KEYS_NDX) {
            0 => this.enumkeys.detach(),
            r#ref => this.enumkeys.init_from_ref(r#ref),
        }
        this.keys.init_from_parent();
    }

    // The backlink columns are last.
    let num_backlinks = (0..this.types.len()).rev().take_while(|i| this.is_backlink(*i)).count();
    this.num_public_columns = this.types.len() - num_backlinks;
}

/// `static MemRef Spec::create_empty_spec(Allocator&)`
pub(crate) fn create_empty_spec(alloc: AllocRef) -> MemRef {
    let empty = |wtype| create_static(L::NodeHeader_type_Normal, false, wtype, 0, 0, alloc).r#ref as i64; // Throws
    let top = LocalArray::new(alloc);
    top.create(L::NodeHeader_type_HasRefs, false, 0, 0); // Throws
    top.push(empty(L::NodeHeader_wtype_Bits)); // types
    top.push(empty(L::NodeHeader_wtype_Multiply)); // names
    top.push(empty(L::NodeHeader_wtype_Bits)); // attributes
    top.push(0); // nested collections (vacant)
    top.push(0); // enum keys
    top.push(empty(L::NodeHeader_wtype_Bits)); // column keys
    top.mem()
}

/// `bool Spec::migrate_column_keys()`: rewrites old `col_type_LinkList` (13)
/// keys as `col_type_Link` with the same index, attributes and tag.
pub fn migrate_column_keys(this: &mut Spec) -> bool {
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
pub fn insert_column(
    this: &mut Spec,
    column_ndx: usize,
    col_key: i64,
    r#type: i32,
    name: &[u8],
    attr: i32,
) {
    if name.len() > L::Table_max_column_name_length {
        throw_invalid_name(c"Name too long: %1", name);
    }
    if this.column_ndx(name).is_some() {
        throw_invalid_name(c"Property name in use: %1", name);
    }

    let backlink = i64::from(r#type) == L::col_type_BackLink;
    if !backlink {
        this.names.insert(column_ndx, Some(name)); // Throws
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
pub fn is_string_enum_type(this: &Spec, column_ndx: usize) -> bool {
    this.enumkeys.is_attached() && this.enumkeys.get(column_ndx) != 0
}

/// `void Spec::erase_column(size_t)`
pub fn erase_column(this: &mut Spec, column_ndx: usize) {
    if !this.is_backlink(column_ndx) {
        if is_string_enum_type(this, column_ndx) {
            // SAFETY: the ref is valid, and is removed.
            unsafe { destroy_deep_ref(this.enumkeys.get_ref(column_ndx), this.top.allocator()) };
            this.enumkeys.set(column_ndx, 0); // Throws
        }

        if this.enumkeys.is_attached() {
            this.enumkeys.remove(column_ndx); // Throws
            if this.enumkeys.elements().iter().all(|r#ref| r#ref == 0) {
                this.enumkeys.destroy_deep();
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

/// `ref_type Spec::get_enumkeys_ref(size_t, ArrayParent*& keys_parent) noexcept`: the place of the values of an enumerated column.
///
/// # Safety
/// As for [`Place::new`].
pub(crate) unsafe fn enumkeys_place(this: &mut Spec, column_ndx: usize) -> Place {
    // SAFETY: same contract.
    unsafe { this.enumkeys.place(column_ndx) }
}

/// `ColKey Spec::get_key(size_t) const`
pub fn get_key(this: &Spec, column_ndx: usize) -> i64 {
    this.keys.get(column_ndx)
}
