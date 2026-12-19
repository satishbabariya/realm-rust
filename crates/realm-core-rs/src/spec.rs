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

use crate::abi::array::{create_static, destroy_deep_ref, stack_array, ArrayPtr, MemRef};
use crate::abi::layout as L;

use crate::array_string_short::StringData;

extern "C-unwind" {
    #[link_name = "_ZN5realm16ArrayStringShort6insertEmNS_10StringDataE"]
    fn ass_insert(this: *mut u8, ndx: usize, value: StringData);
    #[link_name = "_ZN5realm16ArrayStringShort5eraseEm"]
    fn ass_erase(this: *mut u8, ndx: usize);
    #[link_name = "_ZN5realm15InvalidArgumentC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn invalid_argument_ctor(this: *mut u8, code: i32, len: usize, ptr: *const u8);
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(out: *mut u8, fmt: *const u8, list: *const u8, len: usize);
    #[link_name = "__cxa_throw"]
    fn cxa_throw(obj: *mut u8, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> !;
}
extern "C" {
    #[link_name = "_ZNK5realm16ArrayStringShort10find_firstENS_10StringDataEmm"]
    fn ass_find_first(this: *const u8, value: StringData, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm16ArrayStringShort14compare_stringERKS0_"]
    fn ass_compare_string(this: *const u8, other: *const u8) -> bool;
    #[link_name = "_ZN5realm4util9PrintableC1ENS_10StringDataE"]
    fn printable_from_string_data(this: *mut u8, s: StringData);
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE10_M_disposeEv"]
    fn std_string_dispose(this: *mut u8);
    #[link_name = "__cxa_allocate_exception"]
    fn cxa_allocate_exception(size: usize) -> *mut u8;
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static TYPEINFO_INVALID_ARGUMENT: u8;
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_dtor(this: *mut u8);
}

const NPOS: usize = usize::MAX;
const S_ENUM_KEYS_NDX: usize = 4;

/// `throw InvalidArgument(ErrorCodes::InvalidName, util::format(fmt, name))`,
/// in the order GCC emits it: allocate, Printable, format, construct, dispose
/// the temporary string, throw. (With `panic = "abort"` the unwind aborts at
/// the first Rust frame; see JOURNAL.)
#[cold]
unsafe fn throw_invalid_name(fmt: &'static [u8], name: StringData) -> ! {
    let e = cxa_allocate_exception(L::InvalidArgument_SIZE);
    let mut printable = [0u64; 4];
    printable_from_string_data(printable.as_mut_ptr().cast(), name);
    let mut s = [0u64; L::STD_STRING_SIZE / 8];
    let sp = s.as_mut_ptr().cast::<u8>();
    util_format(sp, fmt.as_ptr(), printable.as_ptr().cast(), 1);
    let ptr = *(sp as *const *const u8);
    let len = *(sp.add(8) as *const usize);
    invalid_argument_ctor(e, L::ErrorCodes_InvalidName, len, ptr);
    std_string_dispose(sp);
    cxa_throw(e, &raw const TYPEINFO_INVALID_ARGUMENT, invalid_argument_dtor)
}

#[derive(Clone, Copy)]
struct Spec(*mut u8);

impl Spec {
    #[inline]
    unsafe fn top(self) -> ArrayPtr {
        ArrayPtr(self.0.add(L::Spec_m_top))
    }
    #[inline]
    unsafe fn types(self) -> ArrayPtr {
        ArrayPtr(self.0.add(L::Spec_m_types))
    }
    #[inline]
    unsafe fn names(self) -> ArrayPtr {
        ArrayPtr(self.0.add(L::Spec_m_names))
    }
    #[inline]
    unsafe fn attr(self) -> ArrayPtr {
        ArrayPtr(self.0.add(L::Spec_m_attr))
    }
    #[inline]
    unsafe fn enumkeys(self) -> ArrayPtr {
        ArrayPtr(self.0.add(L::Spec_m_enumkeys))
    }
    #[inline]
    unsafe fn keys(self) -> ArrayPtr {
        ArrayPtr(self.0.add(L::Spec_m_keys))
    }
    #[inline]
    unsafe fn num_public(self) -> *mut usize {
        self.0.add(L::Spec_m_num_public_columns).cast()
    }
}

/// `Spec::~Spec() noexcept {}` — the member arrays' destructors are trivial.
#[export_name = "_ZN5realm4SpecD1Ev"]
pub extern "C" fn spec_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm4SpecD2Ev"]
pub extern "C" fn spec_d2(_this: *mut u8) {}

/// `void Spec::detach() noexcept`
#[export_name = "_ZN5realm4Spec6detachEv"]
pub unsafe extern "C" fn spec_detach(this: *mut u8) {
    Spec(this).top().detach();
}

/// `void Spec::init(ref_type) noexcept`
#[export_name = "_ZN5realm4Spec4initEm"]
pub unsafe extern "C" fn spec_init_ref(this: *mut u8, r#ref: usize) {
    let addr = crate::abi::array::translate(Spec(this).top().alloc_ptr(), r#ref);
    spec_init_mem(this, MemRef { addr, r#ref });
}

/// `void Spec::init(MemRef) noexcept`
#[export_name = "_ZN5realm4Spec4initENS_6MemRefE"]
pub unsafe extern "C" fn spec_init_mem(this: *mut u8, mem: MemRef) {
    let s = Spec(this);
    s.top().init_from_mem(mem);

    s.types().init_from_parent();
    s.names().init_from_parent();
    s.attr().init_from_parent();

    let r = s.top().get_as_ref(S_ENUM_KEYS_NDX);
    if r != 0 {
        s.enumkeys().init_from_ref(r);
    } else {
        s.enumkeys().detach();
    }

    s.keys().init_from_parent();

    let n = s.types().size();
    *s.num_public() = n;
    let mut i = n;
    while i != 0 {
        if s.types().get(i - 1) as i32 as i64 != L::col_type_BackLink {
            return;
        }
        *s.num_public() -= 1;
        i -= 1;
    }
}

/// `static MemRef Spec::create_empty_spec(Allocator&)`
#[export_name = "_ZN5realm4Spec17create_empty_specERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn create_empty_spec(alloc: *const u8) -> MemRef {
    let mut spec_set = stack_array(alloc);
    let a = spec_set.ptr();
    a.create(L::NodeHeader_type_HasRefs, false);

    // types
    let mem = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, 0, 0, alloc);
    a.add(mem.r#ref as i64);
    // names: ArrayStringShort::create_array(0, alloc)
    let mem = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Multiply, 0, 0, alloc);
    a.add(mem.r#ref as i64);
    // attributes
    let mem = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, 0, 0, alloc);
    a.add(mem.r#ref as i64);
    a.add(0); // nested collections (vacant)
    a.add(0); // enum keys
    // column keys
    let mem = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, 0, 0, alloc);
    a.add(mem.r#ref as i64);

    a.get_mem()
}

/// `bool Spec::migrate_column_keys()`: rewrite old `col_type_LinkList` (13)
/// keys as `col_type_Link` with the same index, attributes and tag.
#[export_name = "_ZN5realm4Spec19migrate_column_keysEv"]
pub unsafe extern "C-unwind" fn migrate_column_keys(this: *mut u8) -> bool {
    const COL_TYPE_LINK_LIST: i64 = 13;
    let s = Spec(this);
    let mut updated = false;
    let sz = s.names().size();
    for n in 0..sz {
        let t = s.types().get(n);
        if t == COL_TYPE_LINK_LIST {
            let attrs = s.attr().get(n) as i32 as u64; // ColumnAttrMask(int)
            let col_key = s.keys().get(n);
            let index = (col_key as u32 & 0xFFFF) as u64;
            let tag = ((col_key >> 30) as u64) & 0xFFFF_FFFF;
            let new_key = index
                | ((L::col_type_Link as u64 & 0x3F) << 16)
                | ((attrs & 0xFF) << 22)
                | ((tag & 0xFFFF_FFFF) << 30);
            s.keys().set(n, new_key as i64);
            updated = true;
        }
    }
    updated
}

/// `void Spec::insert_column(size_t, ColKey, ColumnType, StringData, int attr)`
#[export_name = "_ZN5realm4Spec13insert_columnEmNS_6ColKeyENS_10ColumnTypeENS_10StringDataEi"]
pub unsafe extern "C-unwind" fn insert_column(
    this: *mut u8,
    column_ndx: usize,
    col_key: i64,
    r#type: i32,
    name: StringData,
    attr: i32,
) {
    let s = Spec(this);
    if name.size > L::Table_max_column_name_length {
        throw_invalid_name(b"Name too long: %1\0", name);
    }
    if ass_find_first(s.names().0, name, 0, NPOS) != NPOS {
        throw_invalid_name(b"Property name in use: %1\0", name);
    }

    let backlink = r#type as i64 == L::col_type_BackLink;
    if !backlink {
        ass_insert(s.names().0, column_ndx, name);
        *s.num_public() += 1;
    }

    s.types().insert(column_ndx, r#type as i64);
    s.attr().insert(column_ndx, attr as i64);
    s.keys().insert(column_ndx, col_key);

    if s.enumkeys().is_attached() && !backlink {
        s.enumkeys().insert(column_ndx, 0);
    }
}

/// `bool Spec::is_string_enum_type(size_t) const noexcept`
#[export_name = "_ZNK5realm4Spec19is_string_enum_typeEm"]
pub unsafe extern "C" fn is_string_enum_type(this: *const u8, column_ndx: usize) -> bool {
    let s = Spec(this as *mut u8);
    if s.enumkeys().is_attached() {
        s.enumkeys().get(column_ndx) != 0
    } else {
        false
    }
}

/// `void Spec::erase_column(size_t)`
#[export_name = "_ZN5realm4Spec12erase_columnEm"]
pub unsafe extern "C-unwind" fn erase_column(this: *mut u8, column_ndx: usize) {
    let s = Spec(this);
    if s.types().get(column_ndx) as i32 as i64 != L::col_type_BackLink {
        if is_string_enum_type(this, column_ndx) {
            let keys_ref = s.enumkeys().get_as_ref(column_ndx);
            destroy_deep_ref(keys_ref, s.top().alloc_ptr());
            s.enumkeys().set(column_ndx, 0);
        }

        if s.enumkeys().is_attached() {
            s.enumkeys().erase(column_ndx);
            let mut all_empty = true;
            for i in 0..s.enumkeys().size() {
                if s.enumkeys().get(i) != 0 {
                    all_empty = false;
                    break;
                }
            }
            if all_empty {
                s.enumkeys().destroy_deep();
                s.top().set(4, 0);
            }
        }
        *s.num_public() -= 1;
        ass_erase(s.names().0, column_ndx);
    }

    s.types().erase(column_ndx);
    s.attr().erase(column_ndx);
    s.keys().erase(column_ndx);
}

/// `void Spec::upgrade_string_to_enum(size_t, ref_type keys_ref)`
#[export_name = "_ZN5realm4Spec22upgrade_string_to_enumEmm"]
pub unsafe extern "C-unwind" fn upgrade_string_to_enum(this: *mut u8, column_ndx: usize, keys_ref: usize) {
    let s = Spec(this);
    if !s.enumkeys().is_attached() {
        s.enumkeys().create_sized(L::NodeHeader_type_HasRefs, false, *s.num_public(), 0);
        s.top().set(4, s.enumkeys().r#ref() as i64);
        s.enumkeys().set_parent(s.top().as_array_parent(), 4);
    }
    s.enumkeys().set(column_ndx, keys_ref as i64);
}

/// `ref_type Spec::get_enumkeys_ref(size_t, ArrayParent*& keys_parent) noexcept`
#[export_name = "_ZN5realm4Spec16get_enumkeys_refEmRPNS_11ArrayParentE"]
pub unsafe extern "C" fn get_enumkeys_ref(this: *mut u8, column_ndx: usize, keys_parent: *mut *mut u8) -> usize {
    let s = Spec(this);
    *keys_parent = s.enumkeys().as_array_parent();
    s.enumkeys().get_as_ref(column_ndx)
}

unsafe fn compare_arrays(a: ArrayPtr, b: ArrayPtr) -> bool {
    if a.size() != b.size() {
        return false;
    }
    for i in 0..a.size() {
        if b.get(i) != a.get(i) {
            return false;
        }
    }
    true
}

/// `bool Spec::operator==(const Spec&) const noexcept`
#[export_name = "_ZNK5realm4SpeceqERKS0_"]
pub unsafe extern "C" fn spec_eq(this: *const u8, other: *const u8) -> bool {
    let a = Spec(this as *mut u8);
    let b = Spec(other as *mut u8);
    if !compare_arrays(a.attr(), b.attr()) {
        return false;
    }
    if !ass_compare_string(a.names().0, b.names().0) {
        return false;
    }
    let column_count = a.types().size();
    for col_ndx in 0..column_count {
        let t = a.types().get(col_ndx) as i32;
        match t {
            // Link, TypedLink: REALM_ASSERT(false) (compiled out), no compare.
            12 | 16 => {}
            0 | 1 | 2 | 4 | 6 | 8 | 9 | 10 | 11 | 14 | 15 | 17 => {
                if a.types().get(col_ndx) != b.types().get(col_ndx) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// `ColKey Spec::get_key(size_t) const`
#[export_name = "_ZNK5realm4Spec7get_keyEm"]
pub unsafe extern "C" fn get_key(this: *const u8, column_ndx: usize) -> i64 {
    Spec(this as *mut u8).keys().get(column_ndx)
}

/// `void Spec::verify() const` — empty unless REALM_DEBUG.
#[export_name = "_ZNK5realm4Spec6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}
