//! Port of `realm/dictionary.cpp`: `Dictionary`, `DictionaryLinkValues`, and
//! the template members dictionary.o is the only linked definer of
//! (`CollectionBaseImpl<DictionaryBase>` destructors and helpers,
//! `ObjCollectionBase<CollectionBase>`, `BPlusTree<StringData>::get`).
//!
//! Format-relevant paths:
//! - `init_from_parent(allow_create)` builds the accessors (`new Array`, then
//!   the key tree, then `new BPlusTreeMixed`) and, on create, allocates the
//!   top array `(HasRefs, size 2)`, then the value tree, then the key tree,
//!   then writes the top ref into the parent. That allocation order is part
//!   of the file.
//! - `insert` finds the key with a binary search over the sorted key tree,
//!   inserts key then value, replicates, bumps the content version, and only
//!   then overwrites an existing value (and only if it differs). Nested
//!   collections get a stable key (`CollectionParent::set_key`).
//! - `do_erase` clears backlinks first, then replicates, then erases key and
//!   value. `clear` destroys the whole top array and writes ref 0.
//! - `migrate` rebuilds a pre-v22 dictionary (a cluster tree of key/value
//!   columns) into the B+-tree pair, then frees the old tree.
//!
//! The header-inline `CollectionBaseImpl` members are mirrored at their call
//! sites. Header templates that other linked objects (list.o, obj.o,
//! to_json.o) also emit are reached through weak references (`rtti.rs`).

use crate::abi::array::{ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::cxx::{operator_new, PendingException};
use crate::db::{sp_add_ref, sp_release};

mod agg;
pub(crate) mod json;
mod links;
pub(crate) mod nested;
mod rtti;
pub(crate) mod tree;


// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

pub(crate) const SIZE: usize = L::Dictionary_SIZE;
const AP: usize = L::Dictionary_ARRAYPARENT_BASE;
const OCP: usize = L::Dictionary_m_obj_mem;
const OBJ: usize = OCP + L::ObjCollectionParent_OBJ_BASE;
const COL_PARENT: usize = L::Dictionary_m_col_parent;
const INDEX: usize = L::Dictionary_m_index;
const COL_KEY: usize = L::Dictionary_m_col_key;
const CONTENT_VERSION: usize = L::Dictionary_m_content_version;
const LAST_CONTENT_VERSION: usize = L::Dictionary_m_last_content_version;
const PARENT_VERSION: usize = L::Dictionary_m_parent_version;
const NULLABLE: usize = L::Dictionary_m_nullable;
const PARENT: usize = L::Dictionary_m_parent;
const ALLOC: usize = L::Dictionary_m_alloc;
const CP: usize = L::Dictionary_COLLECTIONPARENT_BASE;
const LEVEL: usize = CP + L::CollectionParent_m_level;
const TOP: usize = L::Dictionary_m_dictionary_top;
const KEYS: usize = L::Dictionary_m_keys;
const VALUES: usize = L::Dictionary_m_values;
const KEY_TYPE: usize = L::Dictionary_m_key_type;
/// The 61 bytes of `Obj` that its (implicit) copy assignment moves: up to and
/// including `m_valid`.
const OBJ_COPY: usize = 0x3d;

const _: () = assert!(SIZE == 0xf8 && AP == 8 && OCP == 0x10 && OBJ == 0x30);
const _: () = assert!(COL_PARENT == 0x70 && INDEX == 0x80 && COL_KEY == 0x88);
const _: () = assert!(CONTENT_VERSION == 0x90 && LAST_CONTENT_VERSION == 0x98 && PARENT_VERSION == 0xa0);
const _: () = assert!(NULLABLE == 0xa4 && PARENT == 0xa8 && ALLOC == 0xb0 && CP == 0xb8 && LEVEL == 0xd0);
const _: () = assert!(TOP == 0xd8 && KEYS == 0xe0 && VALUES == 0xe8 && KEY_TYPE == 0xf0);
const _: () = assert!(L::CollectionParent_SIZE == 32 && L::ObjCollectionParent_SIZE == 96);
const _: () = assert!(L::Obj_SIZE == 64 && L::Mixed_SIZE == 24 && L::StableIndex_SIZE == 8);
const _: () = assert!(L::UpdateStatus_Detached == 0 && L::UpdateStatus_Updated == 1);

const UPDATED: i32 = L::UpdateStatus_Updated;
const DETACHED: i32 = L::UpdateStatus_Detached;
const NO_CHANGE: i32 = 2;
const NPOS: usize = usize::MAX;

const T_INT: i32 = L::DataType_Int;
const T_STRING: i32 = L::DataType_String;
const T_FLOAT: i32 = L::DataType_Float;
const T_DOUBLE: i32 = L::DataType_Double;
const T_LINK: i32 = L::DataType_Link;
const T_TYPED_LINK: i32 = L::DataType_TypedLink;
const T_LIST: i32 = L::DataType_List;
const T_DICTIONARY: i32 = L::DataType_Dictionary;
const COLLECTION_TYPE_DICT: u32 = L::CollectionType_Dictionary;
const COLLECTION_TYPE_SET: u32 = L::CollectionType_Set;
const COL_TYPE_MIXED: i32 = 6;
const COL_TYPE_LINK: i32 = 12;
const ATTR_NULLABLE_SHIFT: u32 = 26;
const ATTR_DICTIONARY: u64 = 1 << 28;
const ATTR_COLLECTION: u64 = L::ColKey_collection_mask;
const NULL_COL_KEY: i64 = L::ColKey_null_value;

// ---------------------------------------------------------------------------
// Raw access
// ---------------------------------------------------------------------------

#[inline(always)]
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    (p.add(off) as *const T).read_unaligned()
}
#[inline(always)]
unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    (p.add(off) as *mut T).write_unaligned(v)
}
/// The function at byte offset `slot` of `obj`'s vtable.
#[inline(always)]
unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    let vt: *const u8 = rd(obj, 0);
    rd(vt, slot)
}

#[inline]
pub(crate) unsafe fn col_key(this: *const u8) -> i64 {
    rd(this, COL_KEY)
}
fn col_type(ck: i64) -> i32 {
    ((ck as u64 >> 16) & 0x3f) as i32
}
#[inline]
unsafe fn top(this: *const u8) -> *mut u8 {
    rd(this, TOP)
}
#[inline]
unsafe fn keys(this: *const u8) -> *mut u8 {
    rd(this, KEYS)
}
#[inline]
unsafe fn values(this: *const u8) -> *mut u8 {
    rd(this, VALUES)
}
#[inline]
unsafe fn key_type(this: *const u8) -> i32 {
    rd(this, KEY_TYPE)
}
#[inline]
unsafe fn level(this: *const u8) -> u8 {
    rd(this, LEVEL)
}

/// `std::unique_ptr<T>::reset(p)`: store first, then delete the old pointee
/// through its virtual deleting destructor.
unsafe fn uptr_reset(this: *mut u8, off: usize, p: *mut u8) {
    let old: *mut u8 = rd(this, off);
    wr(this, off, p);
    if !old.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(old, 8));
        f(old);
    }
}

// ---------------------------------------------------------------------------
// Mixed
// ---------------------------------------------------------------------------

const NULL_MIXED: Mixed = Mixed { m_type: 0, _pad: 0, w: [0; 2] };

#[inline]
fn m_is_null(m: &Mixed) -> bool {
    m.m_type == 0
}
#[inline]
fn m_is(m: &Mixed, t: i32) -> bool {
    m.m_type == (t + 1) as u32
}
fn m_int(v: i64) -> Mixed {
    Mixed { m_type: (T_INT + 1) as u32, _pad: 0, w: [v as u64, 0] }
}
/// `Mixed(StringData)`: null for a null string.
fn m_string(s: StringData) -> Mixed {
    if s.data.is_null() {
        let mut m = NULL_MIXED;
        m.w = [0, 0];
        return m;
    }
    Mixed { m_type: (T_STRING + 1) as u32, _pad: 0, w: [s.data as u64, s.size as u64] }
}
fn m_string_val(m: &Mixed) -> StringData {
    StringData { data: m.w[0] as *const u8, size: m.w[1] as usize }
}
/// `Mixed(ObjLink)`: null unless both keys are set.
fn m_link(l: ObjLink) -> Mixed {
    if l.truthy() {
        Mixed { m_type: (T_TYPED_LINK + 1) as u32, _pad: 0, w: [l.key as u64, (l.table as u64) | ((l._pad as u64) << 32)] }
    } else {
        NULL_MIXED
    }
}
fn m_link_val(m: &Mixed) -> ObjLink {
    ObjLink { key: m.w[0] as i64, table: m.w[1] as u32, _pad: (m.w[1] >> 32) as u32 }
}
/// `Mixed(ref, CollectionType)`
fn m_ref(r: usize, ct: u32) -> Mixed {
    Mixed { m_type: ct + 1, _pad: 0, w: [r as u64, 0] }
}
// REALM_ASSERT is compiled out (REALM_ENABLE_ASSERTIONS=OFF), so the typed
// getters read their union member unchecked.

/// `Mixed::get_type()`
#[inline]
fn m_get_type(m: &Mixed) -> i32 {
    (m.m_type as i32).wrapping_sub(1)
}
/// `Mixed::get<ObjKey>()`: both `Link` and `TypedLink` keep the key first.
#[inline]
fn m_objkey(m: &Mixed) -> i64 {
    m.w[0] as i64
}
/// `Mixed::get<ObjLink>()`
#[inline]
fn m_get_link(m: &Mixed) -> ObjLink {
    m_link_val(m)
}
/// `Mixed::get<StringData>()`: null for a null `Mixed`.
#[inline]
fn m_get_string(m: &Mixed) -> StringData {
    if m_is_null(m) {
        return StringData { data: core::ptr::null(), size: 0 };
    }
    m_string_val(m)
}
/// `Mixed::get<Int>()`
#[inline]
fn m_get_int(m: &Mixed) -> i64 {
    m.w[0] as i64
}
#[inline]
unsafe fn m_compare(a: &Mixed, b: &Mixed) -> i32 {
    crate::mixed::compare(a as *const Mixed as *const _, b as *const Mixed as *const _)
}
#[inline]
unsafe fn m_eq(a: &Mixed, b: &Mixed) -> bool {
    m_compare(a, b) == 0
}

/// `ObjLink` (`ObjKey`, `TableKey`, 4 bytes of padding).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ObjLink {
    pub(crate) key: i64,
    pub(crate) table: u32,
    pub(crate) _pad: u32,
}
const _: () = assert!(core::mem::size_of::<ObjLink>() == 16);
const _: () = assert!(L::ObjLink_m_obj_key == 0 && L::ObjLink_m_table_key == 8);
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;

impl ObjLink {
    pub(crate) const NULL: ObjLink = ObjLink { key: -1, table: NULL_TABLE_KEY, _pad: 0 };
    pub(crate) fn truthy(&self) -> bool {
        self.table != NULL_TABLE_KEY && self.key != -1
    }
    pub(crate) fn is_unresolved(&self) -> bool {
        self.key <= -2
    }
    pub(crate) fn ne(&self, o: &ObjLink) -> bool {
        self.key != o.key || self.table != o.table
    }
}

/// `TableRef` (`{Table*, instance_version}`), returned in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TableRef {
    pub(crate) ptr: *mut u8,
    pub(crate) ver: u64,
}
const _: () = assert!(core::mem::size_of::<TableRef>() == L::TableRef_SIZE);

// ---------------------------------------------------------------------------
// Externals
// ---------------------------------------------------------------------------

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm8TableRefptEv"]
    pub(crate) fn table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj11build_indexENS_6ColKeyE"]
    pub(crate) fn obj_build_index(obj: *const u8, col: i64) -> u64;
    #[link_name = "_ZNK5realm3Obj9get_allocEv"]
    pub(crate) fn obj_get_alloc(obj: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm16CollectionParentD2Ev"]
    pub(crate) fn collection_parent_d2(p: *mut u8);
    #[link_name = "_ZNK5realm16CollectionParent11check_levelEv"]
    pub(crate) fn collection_parent_check_level(p: *const u8);
    #[link_name = "_ZN5realm16CollectionParent7set_keyERNS_14BPlusTreeMixedEm"]
    pub(crate) fn collection_parent_set_key(tree: *mut u8, index: usize);
    #[link_name = "_ZNK5realm5Table22get_opposite_table_keyENS_6ColKeyE"]
    pub(crate) fn table_get_opposite_table_key(t: *const u8, col: i64) -> u32;
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    pub(crate) fn table_get_opposite_table(t: *const u8, col: i64) -> TableRef;
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    pub(crate) fn table_get_parent_group(t: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5Table16remove_recursiveERNS_12CascadeStateE"]
    pub(crate) fn table_remove_recursive(t: *mut u8, state: *mut u8);
    #[link_name = "_ZNK5realm5Group8validateENS_7ObjLinkE"]
    pub(crate) fn group_validate(g: *const u8, link: ObjLink);
    #[link_name = "_ZNK5realm3Obj16replace_backlinkENS_6ColKeyENS_7ObjLinkES2_RNS_12CascadeStateE"]
    pub(crate) fn obj_replace_backlink(obj: *const u8, col: i64, old: ObjLink, new: ObjLink, state: *mut u8) -> bool;
    #[link_name = "_ZNK5realm3Obj15remove_backlinkENS_6ColKeyENS_7ObjLinkERNS_12CascadeStateE"]
    pub(crate) fn obj_remove_backlink(obj: *const u8, col: i64, link: ObjLink, state: *mut u8) -> bool;
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
}

// ---------------------------------------------------------------------------
// Assertions and exceptions
// ---------------------------------------------------------------------------

const DICTIONARY_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/dictionary.cpp\0");
/// `REALM_UNREACHABLE()` (the only assertion compiled into the release build).
#[cold]
unsafe fn unreachable(line: i64) -> ! {
    let mut empty: [usize; 2] = [0, 0];
    util_terminate(b"Unreachable code\0".as_ptr(), DICTIONARY_CPP.as_ptr(), line, &mut empty)
}

/// The exception classes thrown here, by how they are constructed.
#[derive(Clone, Copy)]
pub(crate) enum Exc {
    /// `Exception(code, msg)`
    Exception,
    /// `InvalidArgument(code, msg)`
    InvalidArgument,
    /// `KeyNotFound(msg)`
    KeyNotFound,
    /// `StaleAccessor(msg)`
    StaleAccessor,
    /// `IllegalOperation(msg)`
    IllegalOperation,
}

#[cold]
pub(crate) unsafe fn throw(kind: Exc, code: i32, msg: &[u8]) -> ! {
    use crate::error_codes::code;
    use crate::exceptions as E;
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    macro_rules! go {
        ($m:ident, $code:expr, $ctor:path) => {{
            unsafe extern "C" fn d1(p: *mut u8) {
                E::$m::d1(p)
            }
            $ctor(e, $code, msg.len(), msg.as_ptr());
            *(e as *mut *const u8) = (E::$m::VTABLE.as_ptr() as *const u8).wrapping_add(16);
            pe.throw(E::$m::TI.as_ptr().cast(), d1)
        }};
    }
    match kind {
        Exc::Exception => go!(Exception, code, E::exception_c1),
        Exc::InvalidArgument => go!(InvalidArgument, code, E::invalid_argument_c1),
        Exc::KeyNotFound => go!(KeyNotFound, code::KeyNotFound, E::logic_error_c1),
        Exc::StaleAccessor => go!(StaleAccessor, code::StaleAccessor, E::logic_error_c1),
        Exc::IllegalOperation => go!(IllegalOperation, code::IllegalOperation, E::logic_error_c1),
    }
}
#[cold]
pub(crate) unsafe fn throw_stale(msg: &[u8]) -> ! {
    throw(Exc::StaleAccessor, 0, msg)
}

// ---------------------------------------------------------------------------
// CollectionBaseImpl<DictionaryBase> (header-inline members)
// ---------------------------------------------------------------------------

/// `check_parent()` + `m_parent`
pub(crate) unsafe fn parent(this: *const u8) -> *mut u8 {
    let p: *mut u8 = rd(this, PARENT);
    if p.is_null() {
        throw_stale(b"Collection has no owner");
    }
    p
}
/// `get_alloc()`: `check_alloc()` + `*m_alloc`
pub(crate) unsafe fn alloc(this: *const u8) -> *mut u8 {
    let a: *mut u8 = rd(this, ALLOC);
    if a.is_null() {
        throw_stale(b"Allocator not set");
    }
    a
}

/// `Allocator::get_content_version()`
pub(crate) unsafe fn alloc_content_version(a: *const u8) -> u64 {
    (*(a.add(L::Allocator_m_content_versioning_counter) as *const core::sync::atomic::AtomicU64))
        .load(core::sync::atomic::Ordering::Acquire)
}
/// `Allocator::bump_content_version()`
pub(crate) unsafe fn alloc_bump_content_version(a: *const u8) -> u64 {
    (*(a.add(L::Allocator_m_content_versioning_counter) as *const core::sync::atomic::AtomicU64))
        .fetch_add(1, core::sync::atomic::Ordering::AcqRel)
        + 1
}

pub(crate) unsafe fn cp_vcall_status(p: *mut u8) -> i32 {
    let f: unsafe extern "C-unwind" fn(*const u8) -> i32 =
        core::mem::transmute(vfn(p, L::CollectionParent_update_if_needed_VSLOT));
    f(p)
}
pub(crate) unsafe fn cp_parent_version(p: *mut u8) -> u32 {
    let f: unsafe extern "C-unwind" fn(*const u8) -> u32 =
        core::mem::transmute(vfn(p, L::CollectionParent_parent_version_VSLOT));
    f(p)
}
pub(crate) unsafe fn cp_update_content_version(p: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*const u8) =
        core::mem::transmute(vfn(p, L::CollectionParent_update_content_version_VSLOT));
    f(p)
}
pub(crate) unsafe fn cp_get_table(p: *mut u8) -> TableRef {
    let f: unsafe extern "C-unwind" fn(*const u8) -> TableRef =
        core::mem::transmute(vfn(p, L::CollectionParent_get_table_VSLOT));
    f(p)
}
pub(crate) unsafe fn cp_get_object(p: *mut u8) -> *const u8 {
    let f: unsafe extern "C-unwind" fn(*const u8) -> *const u8 =
        core::mem::transmute(vfn(p, L::CollectionParent_get_object_VSLOT));
    f(p)
}

/// `get_update_status()`
pub(crate) unsafe fn get_update_status(this: *mut u8) -> i32 {
    let p: *mut u8 = rd(this, PARENT);
    let mut status = if p.is_null() { DETACHED } else { cp_vcall_status(p) };
    if status != DETACHED {
        let content_version = alloc_content_version(rd(this, ALLOC));
        let parent_version = cp_parent_version(p);
        if content_version != rd::<u64>(this, CONTENT_VERSION) || rd::<u32>(this, PARENT_VERSION) != parent_version {
            wr(this, CONTENT_VERSION, content_version);
            wr(this, PARENT_VERSION, parent_version);
            status = UPDATED;
        }
    }
    status
}

/// `Base::update_content_version()`
pub(crate) unsafe fn base_update_content_version(this: *mut u8) {
    wr(this, CONTENT_VERSION, alloc_content_version(rd(this, ALLOC)));
}

/// `bump_content_version()`
pub(crate) unsafe fn bump_content_version(this: *mut u8) {
    wr(this, CONTENT_VERSION, alloc_bump_content_version(rd(this, ALLOC)));
    cp_update_content_version(rd(this, PARENT));
}

/// `get_replication()`
pub(crate) unsafe fn get_replication(this: *const u8) -> *mut u8 {
    let t = cp_get_table(parent(this));
    let table = table_ref_arrow(&t);
    *rd::<*const *mut u8>(table, L::Table_m_repl)
}

/// `get_table_unchecked()`
pub(crate) unsafe fn get_table_unchecked(this: *const u8) -> *mut u8 {
    cp_get_table(parent(this)).ptr
}

/// `Base::get_collection_ref()`
unsafe fn base_get_collection_ref(this: *const u8) -> usize {
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*const u8, u64, u32) -> usize =
        core::mem::transmute(vfn(p, L::CollectionParent_get_collection_ref_VSLOT));
    f(p, rd(this, INDEX), COLLECTION_TYPE_DICT)
}
/// `Base::set_collection_ref(ref)`
unsafe fn base_set_collection_ref(this: *mut u8, r: usize) {
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*mut u8, u64, usize, u32) =
        core::mem::transmute(vfn(p, L::CollectionParent_set_collection_ref_VSLOT));
    f(p, rd(this, INDEX), r, COLLECTION_TYPE_DICT)
}

/// `get_table()` = `get_obj().get_table()`, then `operator->`.
unsafe fn table_of_obj(this: *const u8) -> *mut u8 {
    let t: TableRef = rd(this, OBJ + L::Obj_m_table);
    table_ref_arrow(&t)
}

/// `replace_backlink(col_key, old, new, state)`
pub(crate) unsafe fn replace_backlink(this: *const u8, old: ObjLink, new: ObjLink, state: *mut u8) -> bool {
    let obj = cp_get_object(parent(this));
    obj_replace_backlink(obj, col_key(this), old, new, state)
}
/// `remove_backlink(col_key, old, state)`
pub(crate) unsafe fn remove_backlink(this: *const u8, old: ObjLink, state: *mut u8) -> bool {
    let obj = cp_get_object(parent(this));
    obj_remove_backlink(obj, col_key(this), old, state)
}

/// `Replication` virtuals.
unsafe fn repl_call4(repl: *mut u8, slot: usize, this: *const u8, ndx: usize, key: Mixed, value: Mixed) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, Mixed, Mixed) = core::mem::transmute(vfn(repl, slot));
    f(repl, this, ndx, key, value)
}
unsafe fn repl_erase(repl: *mut u8, this: *const u8, ndx: usize, key: Mixed) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, Mixed) =
        core::mem::transmute(vfn(repl, L::Replication_dictionary_erase_VSLOT));
    f(repl, this, ndx, key)
}
unsafe fn repl_clear(repl: *mut u8, this: *const u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) =
        core::mem::transmute(vfn(repl, L::Replication_dictionary_clear_VSLOT));
    f(repl, this)
}

/// A `CascadeState(Mode::Strong)` local; its two vectors are freed with the
/// scope (also while unwinding).
pub(crate) struct Cascade {
    buf: [u64; 8],
}
const _: () = assert!(L::CascadeState_SIZE == 64 && L::CascadeState_m_mode == 0);
impl Cascade {
    pub(crate) fn strong() -> Self {
        Self::with_mode(L::CascadeState_Mode_Strong as u32)
    }
    /// `CascadeState(mode)`
    pub(crate) fn with_mode(mode: u32) -> Self {
        let mut c = Cascade { buf: [0; 8] };
        c.buf[0] = mode as u64;
        c
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for Cascade {
    fn drop(&mut self) {
        unsafe {
            for off in [L::CascadeState_m_to_be_nullified, L::CascadeState_m_to_be_deleted] {
                let p = self.ptr();
                let start: *mut u8 = rd(p, off);
                if !start.is_null() {
                    let eos: usize = rd(p, off + 16);
                    crate::cxx::operator_delete(start, eos - start as usize);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Construction and destruction
// ---------------------------------------------------------------------------

extern "C" {
    fn realm_rs_dict_vt_cbi() -> *const u8;
}
#[inline]
unsafe fn realm_rs_dict_vt_ocp() -> *const u8 {
    nested::vt_ocp()
}
#[inline]
unsafe fn realm_rs_dict_vt_collection_base() -> *const u8 {
    nested::vt_collection_base()
}
#[inline]
fn dict_vt() -> *const u8 {
    rtti::dictionary_vtable()
}

/// The default-constructed `Obj` at `o`.
pub(crate) unsafe fn obj_default(o: *mut u8) {
    core::ptr::write_bytes(o, 0, 0x10);
    wr::<i64>(o, 0x10, -1);
    wr::<u64>(o, 0x18, 0);
    wr::<u64>(o, 0x20, 0);
    wr::<i64>(o, 0x28, -1);
    wr::<i64>(o, 0x30, -1);
    wr::<u32>(o, 0x38, 0);
    wr::<u8>(o, 0x3c, 0);
}

/// `ObjCollectionParent()` at `this + OCP` (vptr, empty weak_ptr, level 0,
/// default `Obj`).
unsafe fn ocp_default(this: *mut u8) {
    wr(this, OCP, realm_rs_dict_vt_ocp().add(0x10));
    wr::<u64>(this, OCP + 8, 0);
    wr::<u64>(this, OCP + 16, 0);
    wr::<u8>(this, OCP + L::CollectionParent_m_level, 0);
    obj_default(this.add(OBJ));
}

/// The `CollectionParent(level)` base and Dictionary's own members.
unsafe fn cp_and_members(this: *mut u8, lvl: u8) {
    wr(this, CP, dict_vt().add(0x1b8));
    wr::<u64>(this, CP + 8, 0);
    wr::<u64>(this, CP + 16, 0);
    wr::<u8>(this, LEVEL, lvl);
    wr::<u64>(this, TOP, 0);
    wr::<u64>(this, KEYS, 0);
    wr::<u64>(this, VALUES, 0);
    wr::<i32>(this, KEY_TYPE, T_STRING);
}

unsafe fn set_dict_vptrs(this: *mut u8) {
    let vt = dict_vt();
    wr(this, 0, vt.add(0x10));
    wr(this, AP, vt.add(0x188));
    wr(this, CP, vt.add(0x1b8));
}

/// `Dictionary::Dictionary(ColKey col_key, uint8_t level)`
#[export_name = "_ZN5realm10DictionaryC2ENS_6ColKeyEh"]
pub unsafe extern "C-unwind" fn ctor_colkey_c2(this: *mut u8, ck: i64, lvl: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let lvl: u8 = lvl as u8;
    ctor_colkey(this, ck, lvl.into())
}
#[export_name = "_ZN5realm10DictionaryC1ENS_6ColKeyEh"]
pub unsafe extern "C-unwind" fn ctor_colkey(this: *mut u8, ck: i64, lvl: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let lvl: u8 = lvl as u8;
    // Base(col_key)
    wr::<u64>(this, OCP + 8, 0);
    ocp_default(this);
    wr::<u64>(this, COL_PARENT, 0);
    wr::<u64>(this, COL_PARENT + 8, 0);
    wr::<u64>(this, INDEX, 0);
    wr(this, COL_KEY, ck);
    wr::<u64>(this, CONTENT_VERSION, 0);
    wr::<u64>(this, LAST_CONTENT_VERSION, 0);
    wr::<u32>(this, PARENT_VERSION, 0);
    wr::<u8>(this, NULLABLE, ((ck as u64 >> ATTR_NULLABLE_SHIFT) & 1) as u8);
    wr::<u64>(this, PARENT, 0);
    wr::<u64>(this, ALLOC, 0);
    // CollectionParent(level), members, vptrs
    cp_and_members(this, lvl);
    set_dict_vptrs(this);
    if !(ck as u64 & ATTR_DICTIONARY != 0 || col_type(ck) == COL_TYPE_MIXED) {
        // The members are all empty: unwinding destroys only the bases, which
        // hold nothing.
        throw(Exc::InvalidArgument, crate::error_codes::code::TypeMismatch, b"Property not a dictionary");
    }
}

/// `Dictionary::Dictionary(Allocator&, ColKey, ref_type)`
#[export_name = "_ZN5realm10DictionaryC2ERNS_9AllocatorENS_6ColKeyEm"]
pub unsafe extern "C-unwind" fn ctor_alloc_c2(this: *mut u8, a: *mut u8, ck: i64, r: usize) {
    ctor_alloc(this, a, ck, r)
}
#[export_name = "_ZN5realm10DictionaryC1ERNS_9AllocatorENS_6ColKeyEm"]
pub unsafe extern "C-unwind" fn ctor_alloc(this: *mut u8, a: *mut u8, ck: i64, r: usize) {
    // Base(Obj{}, col_key)
    let cbi = realm_rs_dict_vt_cbi();
    wr(this, 0, cbi.add(0x10));
    wr(this, AP, cbi.add(0x140));
    ocp_default(this);
    wr::<u64>(this, COL_PARENT, 0);
    wr::<u64>(this, COL_PARENT + 8, 0);
    let mut tmp = [0u64; 8];
    obj_default(tmp.as_mut_ptr().cast());
    wr(this, INDEX, obj_build_index(tmp.as_ptr().cast(), ck));
    wr(this, COL_KEY, ck);
    wr::<u64>(this, CONTENT_VERSION, 0);
    wr::<u64>(this, LAST_CONTENT_VERSION, 0);
    wr::<u32>(this, PARENT_VERSION, 0);
    wr::<u8>(this, NULLABLE, ((ck as u64 >> ATTR_NULLABLE_SHIFT) & 1) as u8);
    wr(this, PARENT, this.add(OCP));
    wr::<u64>(this, ALLOC, 0);
    // (the temporary Obj{} is null, so m_alloc is not taken from it)
    cp_and_members(this, 0);
    set_dict_vptrs(this);
    wr(this, ALLOC, a);
    let guard = PartialDict(this);
    let t = new_array(a);
    uptr_reset(this, TOP, t);
    tree::array_init_from_ref(ArrayPtr(top(this)), r);
    uptr_reset(this, KEYS, tree::new_string(a));
    uptr_reset(this, VALUES, tree::new_mixed(a));
    tree::set_parent(keys(this), top(this).add(L::Array_ARRAYPARENT_BASE), 0);
    tree::set_parent(values(this), top(this).add(L::Array_ARRAYPARENT_BASE), 1);
    tree::init_from_parent(keys(this));
    tree::init_from_parent(values(this));
    core::mem::forget(guard);
}

/// Destroys a partly constructed `Dictionary` if a constructor body throws.
struct PartialDict(*mut u8);
impl Drop for PartialDict {
    fn drop(&mut self) {
        unsafe { d2(self.0) }
    }
}

/// `new Array(alloc)`
unsafe fn new_array(a: *const u8) -> *mut u8 {
    let p = operator_new(L::Array_SIZE);
    let avt = (&raw const crate::abi::array::ARRAY_VTABLE).cast::<u8>();
    crate::abi::array::construct_array_at(p, avt.add(L::Array_VT_NODE), avt.add(L::Array_VT_PARENT), a);
    p
}

/// `~Dictionary()` (D2)
#[export_name = "_ZN5realm10DictionaryD2Ev"]
pub unsafe extern "C-unwind" fn d2(this: *mut u8) {
    set_dict_vptrs(this);
    for off in [VALUES, KEYS, TOP] {
        let p: *mut u8 = rd(this, off);
        if !p.is_null() {
            tree::delete(p);
        }
    }
    collection_parent_d2(this.add(CP));
    cbi_d2_body(this);
}

/// `~CollectionBaseImpl<DictionaryBase>()` after the derived part.
unsafe fn cbi_d2_body(this: *mut u8) {
    let cbi = realm_rs_dict_vt_cbi();
    wr(this, 0, cbi.add(0x10));
    wr(this, AP, cbi.add(0x140));
    let cb: *mut u8 = rd(this, COL_PARENT + 8);
    if !cb.is_null() {
        sp_release(cb);
    }
    wr(this, OCP, realm_rs_dict_vt_ocp().add(0x10));
    collection_parent_d2(this.add(OCP));
    wr(this, 0, realm_rs_dict_vt_collection_base().add(0x10));
    crate::collection::collection_d2(this);
}

#[export_name = "_ZN5realm10DictionaryD1Ev"]
pub unsafe extern "C-unwind" fn d1(this: *mut u8) {
    d2(this)
}
#[export_name = "_ZN5realm10DictionaryD0Ev"]
pub unsafe extern "C-unwind" fn d0(this: *mut u8) {
    d2(this);
    crate::cxx::operator_delete(this, SIZE);
}

#[export_name = "_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEED2Ev"]
pub unsafe extern "C-unwind" fn cbi_d2(this: *mut u8) {
    cbi_d2_body(this)
}
#[export_name = "_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEED1Ev"]
pub unsafe extern "C-unwind" fn cbi_d1(this: *mut u8) {
    cbi_d2_body(this)
}
#[export_name = "_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEED0Ev"]
pub unsafe extern "C-unwind" fn cbi_d0(this: *mut u8) {
    cbi_d2_body(this);
    crate::cxx::operator_delete(this, L::Dictionary_COLLECTIONPARENT_BASE);
}

/// `__shared_count::operator=`: take the new count first, then drop the old.
unsafe fn shared_count_assign(dst_cb: *mut *mut u8, src_cb: *mut u8) {
    if src_cb != *dst_cb {
        if !src_cb.is_null() {
            sp_add_ref(src_cb);
        }
        if !(*dst_cb).is_null() {
            sp_release(*dst_cb);
        }
        *dst_cb = src_cb;
    }
}

/// `Dictionary& Dictionary::operator=(const Dictionary&)`
#[export_name = "_ZN5realm10DictionaryaSERKS0_"]
pub unsafe extern "C-unwind" fn assign(this: *mut u8, other: *const u8) -> *mut u8 {
    if this as *const u8 != other {
        // Base::operator=: m_obj_mem (CollectionParent level + Obj), the
        // parent pointer, then the scalar members.
        core::ptr::copy(other.add(OBJ), this.add(OBJ), OBJ_COPY);
        wr::<u8>(this, OCP + L::CollectionParent_m_level, rd(other, OCP + L::CollectionParent_m_level));
        wr::<*mut u8>(this, COL_PARENT, rd(other, COL_PARENT));
        shared_count_assign(this.add(COL_PARENT + 8) as *mut *mut u8, rd(other, COL_PARENT + 8));
        let cp: *mut u8 = rd(this, COL_PARENT);
        wr(this, PARENT, if cp.is_null() { this.add(OCP) } else { cp });
        wr::<*mut u8>(this, ALLOC, rd(other, ALLOC));
        wr::<u64>(this, INDEX, rd(other, INDEX));
        wr::<i64>(this, COL_KEY, rd(other, COL_KEY));
        wr::<u8>(this, NULLABLE, rd(other, NULLABLE));
        // CollectionParent::operator=
        wr::<u8>(this, LEVEL, rd(other, LEVEL));
        // Back to scratch
        uptr_reset(this, TOP, core::ptr::null_mut());
        wr::<u64>(this, CONTENT_VERSION, 0);
    }
    this
}

/// The inline copy constructor `Dictionary(const Dictionary& other)` at `this`.
pub(crate) unsafe fn copy_construct(this: *mut u8, other: *const u8) {
    // Base(other): CollectionBaseImpl vptrs, m_obj_mem, m_col_parent, ...
    let cbi = realm_rs_dict_vt_cbi();
    wr(this, 0, cbi.add(0x10));
    wr(this, AP, cbi.add(0x140));
    wr(this, OCP, realm_rs_dict_vt_ocp().add(0x10));
    wr::<u64>(this, OCP + 8, 0);
    wr::<u64>(this, OCP + 16, 0);
    wr::<u8>(this, OCP + L::CollectionParent_m_level, rd(other, OCP + L::CollectionParent_m_level));
    core::ptr::copy_nonoverlapping(other.add(OBJ), this.add(OBJ), OBJ_COPY);
    let cp: *mut u8 = rd(other, COL_PARENT);
    let cb: *mut u8 = rd(other, COL_PARENT + 8);
    wr(this, COL_PARENT, cp);
    wr(this, COL_PARENT + 8, cb);
    if !cb.is_null() {
        sp_add_ref(cb);
    }
    wr::<u64>(this, INDEX, rd(other, INDEX));
    wr::<i64>(this, COL_KEY, rd(other, COL_KEY));
    wr::<u64>(this, CONTENT_VERSION, 0);
    wr::<u64>(this, LAST_CONTENT_VERSION, 0);
    wr::<u32>(this, PARENT_VERSION, 0);
    wr::<u8>(this, NULLABLE, rd(other, NULLABLE));
    wr(this, PARENT, if cp.is_null() { this.add(OCP) } else { cp });
    wr::<*mut u8>(this, ALLOC, rd(other, ALLOC));
    // CollectionParent(other.get_level()), m_key_type(other.m_key_type)
    cp_and_members(this, level(other));
    wr::<i32>(this, KEY_TYPE, key_type(other));
    set_dict_vptrs(this);
    // *this = other
    assign(this, other);
}

// ---------------------------------------------------------------------------
// Accessor refresh
// ---------------------------------------------------------------------------

/// `UpdateStatus Dictionary::init_from_parent(bool allow_create) const`
#[export_name = "_ZNK5realm10Dictionary16init_from_parentEb"]
pub unsafe extern "C-unwind" fn init_from_parent(this: *mut u8, allow_create: u32) -> i32 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let allow_create: bool = allow_create as u8 != 0;
    base_update_content_version(this);
    // catch (...) { m_dictionary_top.reset(); throw; }
    struct ResetTop(*mut u8);
    impl Drop for ResetTop {
        fn drop(&mut self) {
            unsafe { uptr_reset(self.0, TOP, core::ptr::null_mut()) }
        }
    }
    let guard = ResetTop(this);
    let r = base_get_collection_ref(this);
    if (r != 0 || allow_create) && top(this).is_null() {
        let a = alloc(this);
        uptr_reset(this, TOP, new_array(a));
        ArrayPtr(top(this)).set_parent(this.add(AP), 0);
        match key_type(this) {
            T_STRING => uptr_reset(this, KEYS, tree::new_string(a)),
            T_INT => uptr_reset(this, KEYS, tree::new_int(a)),
            _ => {}
        }
        tree::set_parent(keys(this), top_parent(this), 0);
        uptr_reset(this, VALUES, tree::new_mixed(a));
        tree::set_parent(values(this), top_parent(this), 1);
    }
    if r != 0 {
        tree::array_init_from_ref(ArrayPtr(top(this)), r);
        tree::init_from_parent(keys(this));
        tree::init_from_parent(values(this));
    } else {
        if !allow_create {
            core::mem::forget(guard);
            uptr_reset(this, TOP, core::ptr::null_mut());
            return DETACHED;
        }
        // Create dictionary
        let t = ArrayPtr(top(this));
        t.create_sized(2 /* Array::type_HasRefs */, false, 2, 0);
        tree::create(values(this));
        tree::create(keys(this));
        t.update_parent();
    }
    core::mem::forget(guard);
    UPDATED
}

/// `m_dictionary_top.get()` as an `ArrayParent*` (null stays null).
unsafe fn top_parent(this: *const u8) -> *mut u8 {
    let t = top(this);
    if t.is_null() {
        t
    } else {
        t.add(L::Array_ARRAYPARENT_BASE)
    }
}

/// `UpdateStatus Dictionary::do_update_if_needed(bool allow_create) const`
#[export_name = "_ZNK5realm10Dictionary19do_update_if_neededEb"]
pub unsafe extern "C-unwind" fn do_update_if_needed(this: *mut u8, allow_create: u32) -> i32 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let allow_create: bool = allow_create as u8 != 0;
    match get_update_status(this) {
        DETACHED => {
            uptr_reset(this, TOP, core::ptr::null_mut());
            DETACHED
        }
        NO_CHANGE => {
            let t = top(this);
            if !t.is_null() && ArrayPtr(t).is_attached() {
                NO_CHANGE
            } else {
                init_from_parent(this, (allow_create) as u32)
            }
        }
        UPDATED => init_from_parent(this, (allow_create) as u32),
        _ => unreachable(682),
    }
}

/// `UpdateStatus Dictionary::update_if_needed() const`
#[export_name = "_ZNK5realm10Dictionary16update_if_neededEv"]
pub unsafe extern "C-unwind" fn update_if_needed(this: *mut u8) -> i32 {
    do_update_if_needed(this, (false) as u32)
}

/// `bool update() const`
#[inline]
unsafe fn update(this: *mut u8) -> bool {
    update_if_needed(this) != DETACHED
}

/// `void Dictionary::ensure_created()`
#[export_name = "_ZN5realm10Dictionary14ensure_createdEv"]
pub unsafe extern "C-unwind" fn ensure_created(this: *mut u8) {
    if do_update_if_needed(this, (true) as u32) == DETACHED {
        throw_stale(b"Dictionary no longer exists");
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// `size_t Dictionary::size() const`
#[export_name = "_ZNK5realm10Dictionary4sizeEv"]
pub unsafe extern "C-unwind" fn size(this: *mut u8) -> usize {
    if !update(this) {
        return 0;
    }
    tree::size(values(this))
}

#[export_name = "_ZNK5realm10Dictionary17get_key_data_typeEv"]
pub unsafe extern "C" fn get_key_data_type(this: *const u8) -> i32 {
    key_type(this)
}

#[export_name = "_ZNK5realm10Dictionary19get_value_data_typeEv"]
pub unsafe extern "C" fn get_value_data_type(this: *const u8) -> i32 {
    col_type(col_key(this))
}

#[export_name = "_ZNK5realm10Dictionary7is_nullEm"]
pub unsafe extern "C-unwind" fn is_null(this: *mut u8, ndx: usize) -> bool {
    let mut m = NULL_MIXED;
    get_any(&mut m, this, ndx);
    m_is_null(&m)
}

/// `CollectionBase::validate_index(msg, index, size)`
unsafe fn validate_index(this: *const u8, msg: &[u8], ndx: usize, sz: usize) {
    if ndx >= sz {
        crate::collection::out_of_bounds(this, msg.as_ptr(), ndx, sz);
    }
}

/// `Mixed Dictionary::get_any(size_t ndx) const`
#[export_name = "_ZNK5realm10Dictionary7get_anyEm"]
pub unsafe extern "C-unwind" fn get_any(ret: *mut Mixed, this: *mut u8, ndx: usize) -> *mut Mixed {
    let current_size = size(this);
    validate_index(this, b"get_any()\0", ndx, current_size);
    *ret = do_get(this, ndx);
    ret
}

/// `std::pair<Mixed, Mixed> Dictionary::get_pair(size_t ndx) const`
#[export_name = "_ZNK5realm10Dictionary8get_pairEm"]
pub unsafe extern "C-unwind" fn get_pair(ret: *mut [Mixed; 2], this: *mut u8, ndx: usize) -> *mut [Mixed; 2] {
    let current_size = size(this);
    validate_index(this, b"get_pair()\0", ndx, current_size);
    do_get_pair_into(ret, this, ndx);
    ret
}

/// `Mixed Dictionary::get_key(size_t ndx) const`
#[export_name = "_ZNK5realm10Dictionary7get_keyEm"]
pub unsafe extern "C-unwind" fn get_key(ret: *mut Mixed, this: *mut u8, ndx: usize) -> *mut Mixed {
    let sz = size(this);
    validate_index(this, b"get_key()\0", ndx, sz);
    *ret = do_get_key(this, ndx);
    ret
}

/// `PathElement Dictionary::get_path_element(size_t ndx) const`:
/// `{get_key(ndx).get_string()}`.
#[export_name = "_ZNK5realm10Dictionary16get_path_elementEm"]
pub unsafe extern "C-unwind" fn get_path_element(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
    let mut k = NULL_MIXED;
    get_key(&mut k, this, ndx);
    nested::path_element_from_string(ret, m_get_string(&k));
    ret
}

/// `size_t Dictionary::find_any(Mixed value) const`
#[export_name = "_ZNK5realm10Dictionary8find_anyENS_5MixedE"]
pub unsafe extern "C-unwind" fn find_any(this: *mut u8, value: Mixed) -> usize {
    if size(this) != 0 {
        tree::mixed_find_first(values(this), value)
    } else {
        NPOS
    }
}

/// `size_t Dictionary::find_any_key(Mixed key) const noexcept`
#[export_name = "_ZNK5realm10Dictionary12find_any_keyENS_5MixedE"]
pub unsafe extern "C-unwind" fn find_any_key(this: *mut u8, key: Mixed) -> usize {
    crate::cxx::noexcept(|| {
        if update(this) {
            return do_find_key(this, key);
        }
        NPOS
    })
}

/// `size_t Dictionary::find_first(Mixed value) const`
#[export_name = "_ZNK5realm10Dictionary10find_firstENS_5MixedE"]
pub unsafe extern "C-unwind" fn find_first(this: *mut u8, value: Mixed) -> usize {
    if update(this) {
        tree::mixed_find_first(values(this), value)
    } else {
        NPOS
    }
}

/// `Mixed Dictionary::find_value(Mixed) const noexcept`
#[export_name = "_ZNK5realm10Dictionary10find_valueENS_5MixedE"]
pub unsafe extern "C-unwind" fn find_value(ret: *mut Mixed, this: *mut u8, value: Mixed) -> *mut Mixed {
    crate::cxx::noexcept(|| {
        let ndx = if update(this) { tree::mixed_find_first(values(this), value) } else { NPOS };
        *ret = if ndx == NPOS { NULL_MIXED } else { do_get_key(this, ndx) };
    });
    ret
}

/// `Mixed Dictionary::get(Mixed key) const`
#[export_name = "_ZNK5realm10Dictionary3getENS_5MixedE"]
pub unsafe extern "C-unwind" fn get(ret: *mut Mixed, this: *mut u8, key: Mixed) -> *mut Mixed {
    if let Some(v) = try_get_impl(this, key) {
        *ret = v;
        return ret;
    }
    throw(Exc::KeyNotFound, 0, b"Dictionary::get")
}

unsafe fn try_get_impl(this: *mut u8, key: Mixed) -> Option<Mixed> {
    if update(this) {
        let ndx = do_find_key(this, key);
        if ndx != NPOS {
            return Some(do_get(this, ndx));
        }
    }
    None
}

/// `std::optional<Mixed>`: the value, then the engaged flag.
#[repr(C)]
pub struct OptMixed {
    val: Mixed,
    engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptMixed>() == 32);
impl OptMixed {
    pub(crate) fn engaged(&self) -> bool {
        self.engaged
    }
    pub(crate) fn value(&self) -> Mixed {
        self.val
    }
}

/// `util::Optional<Mixed> Dictionary::try_get(Mixed key) const`
#[export_name = "_ZNK5realm10Dictionary7try_getENS_5MixedE"]
pub unsafe extern "C-unwind" fn try_get(ret: *mut OptMixed, this: *mut u8, key: Mixed) -> *mut OptMixed {
    match try_get_impl(this, key) {
        Some(v) => {
            (*ret).val = v;
            (*ret).engaged = true;
        }
        None => (*ret).engaged = false,
    }
    ret
}

/// `Dictionary::Iterator`: `{mutable pair<Mixed,Mixed> m_val; const Dictionary* m_list; size_t m_ndx}`.
#[repr(C)]
pub struct Iter {
    val: [Mixed; 2],
    list: *const u8,
    ndx: usize,
}
const _: () = assert!(core::mem::size_of::<Iter>() == L::DictIter_SIZE);
const _: () = assert!(L::DictIter_m_list == 48 && L::DictIter_m_ndx == 56);

/// `Iterator(l, ndx)`: the pair is default-constructed (two null Mixed: only
/// `m_type` is written).
unsafe fn iter_init(it: *mut Iter, list: *const u8, ndx: usize) {
    (*it).val[0].m_type = 0;
    (*it).val[1].m_type = 0;
    (*it).list = list;
    (*it).ndx = ndx;
}

#[export_name = "_ZNK5realm10Dictionary5beginEv"]
pub unsafe extern "C-unwind" fn begin(ret: *mut Iter, this: *mut u8) -> *mut Iter {
    update(this);
    iter_init(ret, this, 0);
    ret
}

#[export_name = "_ZNK5realm10Dictionary3endEv"]
pub unsafe extern "C-unwind" fn end(ret: *mut Iter, this: *mut u8) -> *mut Iter {
    let sz = size(this);
    iter_init(ret, this, sz);
    ret
}

/// `bool Dictionary::contains(Mixed key) const noexcept`
#[export_name = "_ZNK5realm10Dictionary8containsENS_5MixedE"]
pub unsafe extern "C-unwind" fn contains(this: *mut u8, key: Mixed) -> bool {
    find_any_key(this, key) != NPOS
}

/// `Dictionary::Iterator Dictionary::find(Mixed key) const noexcept`
#[export_name = "_ZNK5realm10Dictionary4findENS_5MixedE"]
pub unsafe extern "C-unwind" fn find(ret: *mut Iter, this: *mut u8, key: Mixed) -> *mut Iter {
    let ndx = find_any_key(this, key);
    if ndx != NPOS {
        iter_init(ret, this, ndx);
        return ret;
    }
    crate::cxx::noexcept(|| end(ret, this))
}

/// `size_t Dictionary::do_find_key(Mixed key) const noexcept`
#[export_name = "_ZNK5realm10Dictionary11do_find_keyENS_5MixedE"]
pub unsafe extern "C-unwind" fn do_find_key(this: *mut u8, key: Mixed) -> usize {
    let (ndx, actual) = find_impl_raw(this, key);
    if m_eq(&actual, &key) {
        return ndx;
    }
    NPOS
}

/// `std::pair<size_t, Mixed> Dictionary::find_impl(Mixed key) const noexcept`
#[export_name = "_ZNK5realm10Dictionary9find_implENS_5MixedE"]
pub unsafe extern "C-unwind" fn find_impl(ret: *mut u8, this: *mut u8, key: Mixed) -> *mut u8 {
    let (ndx, actual) = find_impl_raw(this, key);
    wr(ret, 0, ndx);
    wr(ret, 8, actual);
    ret
}

unsafe fn find_impl_raw(this: *mut u8, key: Mixed) -> (usize, Mixed) {
    let k = keys(this);
    let sz = tree::size(k);
    let mut actual = NULL_MIXED;
    let kt = key_type(this);
    if sz != 0 && m_is(&key, kt) {
        match kt {
            T_STRING => {
                let val = m_get_string(&key);
                let i = tree::string_lower_bound(k, val);
                if i < sz {
                    actual = m_string(tree::string_get(k, i));
                }
                return (i, actual);
            }
            T_INT => {
                let val = m_get_int(&key);
                let i = tree::int_lower_bound(k, val);
                if i < sz {
                    actual = m_int(tree::int_get(k, i));
                }
                return (i, actual);
            }
            _ => {}
        }
    }
    (sz, actual)
}

/// `Mixed Dictionary::do_get(size_t ndx) const`: unresolved links read as null.
#[export_name = "_ZNK5realm10Dictionary6do_getEm"]
pub unsafe extern "C-unwind" fn do_get_export(ret: *mut Mixed, this: *mut u8, ndx: usize) -> *mut Mixed {
    *ret = do_get(this, ndx);
    ret
}
unsafe fn do_get(this: *mut u8, ndx: usize) -> Mixed {
    let val = tree::mixed_get(values(this), ndx);
    if m_is(&val, T_TYPED_LINK) && m_objkey(&val) <= -2 {
        return NULL_MIXED;
    }
    val
}

/// `Mixed Dictionary::do_get_key(size_t ndx) const`
#[export_name = "_ZNK5realm10Dictionary10do_get_keyEm"]
pub unsafe extern "C-unwind" fn do_get_key_export(ret: *mut Mixed, this: *mut u8, ndx: usize) -> *mut Mixed {
    *ret = do_get_key(this, ndx);
    ret
}
unsafe fn do_get_key(this: *mut u8, ndx: usize) -> Mixed {
    match key_type(this) {
        T_STRING => m_string(tree::string_get(keys(this), ndx)),
        T_INT => m_int(tree::int_get(keys(this), ndx)),
        _ => NULL_MIXED,
    }
}

/// `std::pair<Mixed, Mixed> Dictionary::do_get_pair(size_t ndx) const`
#[export_name = "_ZNK5realm10Dictionary11do_get_pairEm"]
pub unsafe extern "C-unwind" fn do_get_pair(ret: *mut [Mixed; 2], this: *mut u8, ndx: usize) -> *mut [Mixed; 2] {
    do_get_pair_into(ret, this, ndx);
    ret
}
unsafe fn do_get_pair_into(ret: *mut [Mixed; 2], this: *mut u8, ndx: usize) {
    // {do_get_key(ndx), do_get(ndx)}: the braced list is evaluated left to right.
    let k = do_get_key(this, ndx);
    let v = do_get(this, ndx);
    (*ret)[0] = k;
    (*ret)[1] = v;
}

/// `StableIndex Dictionary::build_index(Mixed key) const`
#[export_name = "_ZNK5realm10Dictionary11build_indexENS_5MixedE"]
pub unsafe extern "C-unwind" fn build_index(this: *mut u8, key: Mixed) -> u64 {
    let ndx = find_any_key(this, key);
    let it_ndx = if ndx != NPOS { ndx } else { crate::cxx::noexcept(|| size(this)) };
    let end_ndx = size(this);
    let index = if it_ndx != end_ndx { tree::mixed_get_key(values(this), it_ndx) } else { 0 };
    nested::stable_index(index)
}

/// `void Dictionary::verify() const`
#[export_name = "_ZNK5realm10Dictionary6verifyEv"]
pub unsafe extern "C-unwind" fn verify(this: *mut u8) {
    tree::verify(keys(this));
    tree::verify(values(this));
}

/// `void Dictionary::get_key_type()`
#[export_name = "_ZN5realm10Dictionary12get_key_typeEv"]
pub unsafe extern "C-unwind" fn get_key_type(this: *mut u8) {
    let t = table_of_obj(this);
    let ck = col_key(this);
    let kt = if ck as u64 & ATTR_DICTIONARY == 0 {
        T_STRING
    } else {
        let leaf_ndx = (ck as u64 & 0xFFFF) as usize;
        let map: *const usize = rd(t, L::Table_m_leaf_ndx2spec_ndx + L::StdVector_start);
        let types = ArrayPtr(t.add(L::Table_m_spec + L::Spec_m_types));
        (types.get(*map.add(leaf_ndx)) >> 16) as i32
    };
    wr(this, KEY_TYPE, kt);
    if !(kt == T_STRING || kt == T_INT) {
        throw(
            Exc::Exception,
            crate::error_codes::code::InvalidDictionaryKey,
            b"Dictionary keys can only be strings or integers",
        );
    }
}

// ---------------------------------------------------------------------------
// Owner and identity (header-inline virtuals)
// ---------------------------------------------------------------------------

/// `void Dictionary::set_owner(const Obj& obj, ColKey ck)`
#[export_name = "_ZN5realm10Dictionary9set_ownerERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn set_owner_obj(this: *mut u8, obj: *const u8, ck: i64) {
    // Base::set_owner(obj, ck)
    core::ptr::copy(obj, this.add(OBJ), OBJ_COPY);
    wr(this, PARENT, this.add(OCP));
    wr(this, INDEX, obj_build_index(obj, ck));
    if obj_truthy(obj) {
        wr(this, ALLOC, obj_get_alloc(obj));
    }
    get_key_type(this);
}

/// `bool(obj)`: `m_table != nullptr`, a `ConstTableRef` comparison of both
/// the pointer and the instance version against `{nullptr, 0}`.
pub(crate) unsafe fn obj_truthy(obj: *const u8) -> bool {
    rd::<u64>(obj, 0) != 0 || rd::<u64>(obj, 8) != 0
}

/// `void Dictionary::set_owner(std::shared_ptr<CollectionParent>, Index)`
#[export_name = "_ZN5realm10Dictionary9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE"]
pub unsafe extern "C-unwind" fn set_owner_parent(this: *mut u8, parent: *mut [*mut u8; 2], index: u64) {
    // Base::set_owner(std::move(parent), index): the shared_ptr argument is
    // moved into a by-value temporary first.
    let mut tmp = [(*parent)[0], (*parent)[1]];
    (*parent) = [core::ptr::null_mut(); 2];
    struct Release<'a>(&'a mut [*mut u8; 2]);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            if !self.0[1].is_null() {
                unsafe { sp_release(self.0[1]) }
            }
        }
    }
    let rel = Release(&mut tmp);
    let p = rel.0[0];
    let obj = cp_get_object(p);
    core::ptr::copy(obj, this.add(OBJ), OBJ_COPY);
    // m_col_parent = std::move(parent)
    let old_cb: *mut u8 = rd(this, COL_PARENT + 8);
    wr(this, COL_PARENT, rel.0[0]);
    wr(this, COL_PARENT + 8, rel.0[1]);
    rel.0[0] = core::ptr::null_mut();
    rel.0[1] = core::ptr::null_mut();
    if !old_cb.is_null() {
        sp_release(old_cb);
    }
    wr::<*mut u8>(this, PARENT, rd(this, COL_PARENT));
    wr(this, INDEX, index);
    if obj_truthy(this.add(OBJ)) {
        wr(this, ALLOC, obj_get_alloc(this.add(OBJ)));
    }
    wr::<u64>(this, CONTENT_VERSION, 0);
    drop(rel);
    get_key_type(this);
}

#[export_name = "_ZNK5realm10Dictionary11get_col_keyEv"]
pub unsafe extern "C" fn get_col_key(this: *const u8) -> i64 {
    col_key(this)
}

/// `TableRef Dictionary::get_table() const noexcept` = `get_obj().get_table()`.
#[export_name = "_ZNK5realm10Dictionary9get_tableEv"]
pub unsafe extern "C" fn get_table(this: *const u8) -> TableRef {
    rd(this, OBJ + L::Obj_m_table)
}

#[export_name = "_ZNK5realm10Dictionary10get_objectEv"]
pub unsafe extern "C" fn get_object_ref(this: *const u8) -> *const u8 {
    this.add(OBJ)
}

#[export_name = "_ZNK5realm10Dictionary14parent_versionEv"]
pub unsafe extern "C" fn parent_version(this: *const u8) -> u32 {
    rd(this, PARENT_VERSION)
}

#[export_name = "_ZNK5realm10Dictionary22update_content_versionEv"]
pub unsafe extern "C" fn update_content_version(this: *mut u8) {
    base_update_content_version(this)
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// `validate_key_value(const Mixed& key)` (anonymous namespace).
unsafe fn validate_key_value(key: *const Mixed) {
    let key = &*key;
    if m_is(key, T_STRING) {
        let s = m_get_string(key);
        if s.size != 0 {
            if *s.data == b'$' {
                throw(
                    Exc::Exception,
                    crate::error_codes::code::InvalidDictionaryKey,
                    b"Dictionary::insert: key must not start with '$'",
                );
            }
            if !memchr(s.data, b'.' as i32, s.size).is_null() {
                throw(
                    Exc::Exception,
                    crate::error_codes::code::InvalidDictionaryKey,
                    b"Dictionary::insert: key must not contain '.'",
                );
            }
        }
    }
}

extern "C" {
    fn memchr(s: *const u8, c: i32, n: usize) -> *const u8;
}

/// `std::pair<Iterator, bool>`
#[repr(C)]
pub struct InsertResult {
    it: Iter,
    inserted: bool,
}
const _: () = assert!(core::mem::size_of::<InsertResult>() == L::DictionaryInsertResult_SIZE);
const _: () = assert!(L::DictionaryInsertResult_second == 64);

/// `std::pair<Dictionary::Iterator, bool> Dictionary::insert(Mixed key, Mixed value)`
#[export_name = "_ZN5realm10Dictionary6insertENS_5MixedES1_"]
pub unsafe extern "C-unwind" fn insert(ret: *mut InsertResult, this: *mut u8, key: Mixed, value: Mixed) -> *mut InsertResult {
    let (ndx, inserted) = insert_impl(this, key, value);
    iter_init(&mut (*ret).it, this, ndx);
    (*ret).inserted = inserted;
    ret
}

pub(crate) unsafe fn insert_impl(this: *mut u8, key: Mixed, mut value: Mixed) -> (usize, bool) {
    use crate::error_codes::code;
    let my_table = get_table_unchecked(this);
    if m_get_type(&key) != key_type(this) {
        throw(Exc::InvalidArgument, code::InvalidDictionaryKey, b"Dictionary::insert: Invalid key type");
    }
    let ck = col_key(this);
    if ck != NULL_COL_KEY {
        if m_is_null(&value) {
            if (ck as u64 >> ATTR_NULLABLE_SHIFT) & 1 == 0 {
                throw(Exc::InvalidArgument, code::InvalidDictionaryValue, b"Dictionary::insert: Value cannot be null");
            }
        } else if col_type(ck) == COL_TYPE_LINK && m_get_type(&value) == T_TYPED_LINK {
            if table_get_opposite_table_key(my_table, ck) != m_get_link(&value).table {
                throw(Exc::InvalidArgument, code::InvalidDictionaryValue, b"Dictionary::insert: Wrong object type");
            }
        } else if col_type(ck) != COL_TYPE_MIXED && m_get_type(&value) != col_type(ck) {
            throw(Exc::InvalidArgument, code::InvalidDictionaryValue, b"Dictionary::insert: Wrong value type");
        } else if m_is(&value, T_LINK) && col_type(ck) != COL_TYPE_LINK {
            throw(Exc::InvalidArgument, code::InvalidDictionaryValue, b"Dictionary::insert: No target table for link");
        }
    }

    validate_key_value(&key);
    ensure_created(this);

    let mut new_link = ObjLink::NULL;
    if m_is(&value, T_TYPED_LINK) {
        new_link = m_get_link(&value);
        if !new_link.is_unresolved() {
            group_validate(table_get_parent_group(my_table), new_link);
        }
    } else if m_is(&value, T_LINK) {
        let target_table = table_get_opposite_table(my_table, ck);
        let k = m_objkey(&value);
        if !(k <= -2) {
            let tt = table_ref_arrow(&target_table);
            if !(k != -1 && crate::cluster_tree::tree_is_valid(tt.add(L::Table_m_clusters), k)) {
                throw(Exc::InvalidArgument, code::KeyNotFound, b"Target object not found");
            }
        }
        let tt = table_ref_arrow(&target_table);
        new_link = ObjLink { key: k, table: rd(tt, L::Table_m_key), _pad: 0 };
        value = m_link(new_link);
    }

    if top(this).is_null() {
        throw_stale(b"Stale dictionary");
    }

    let mut set_nested_collection_key = m_is(&value, T_DICTIONARY) || m_is(&value, T_LIST);
    let mut old_entry = false;
    let (ndx, actual_key) = find_impl_raw(this, key);
    if m_compare(&actual_key, &key) != 0 {
        // key does not already exist
        match key_type(this) {
            T_STRING => tree::string_insert(keys(this), ndx, m_get_string(&key)),
            T_INT => tree::int_insert(keys(this), ndx, m_get_int(&key)),
            _ => {}
        }
        tree::mixed_insert(values(this), ndx, value);
    } else {
        old_entry = true;
    }

    let repl = get_replication(this);
    if !repl.is_null() {
        let slot = if old_entry { L::Replication_dictionary_set_VSLOT } else { L::Replication_dictionary_insert_VSLOT };
        repl_call4(repl, slot, this, ndx, key, value);
    }
    bump_content_version(this);

    let mut old_link = ObjLink::NULL;
    if old_entry {
        let old_value = tree::mixed_get(values(this), ndx);
        if m_is(&old_value, T_TYPED_LINK) {
            old_link = m_get_link(&old_value);
        }
        if value.m_type != old_value.m_type || m_compare(&value, &old_value) != 0 {
            tree::mixed_set(values(this), ndx, value);
        } else {
            set_nested_collection_key = false;
        }
    }

    if set_nested_collection_key {
        tree::mixed_ensure_keys(values(this));
        collection_parent_set_key(values(this), ndx);
    }

    if new_link.ne(&old_link) {
        let mut cascade_state = Cascade::strong();
        let recurse = replace_backlink(this, old_link, new_link, cascade_state.ptr());
        if recurse {
            table_remove_recursive(my_table, cascade_state.ptr());
        }
    }

    (ndx, !old_entry)
}

/// `const Mixed Dictionary::operator[](Mixed key)`
#[export_name = "_ZN5realm10DictionaryixENS_5MixedE"]
pub unsafe extern "C-unwind" fn index_op(ret: *mut Mixed, this: *mut u8, key: Mixed) -> *mut Mixed {
    let r = match try_get_impl(this, key) {
        Some(v) => v,
        None => {
            insert_impl(this, key, NULL_MIXED);
            NULL_MIXED
        }
    };
    *ret = r;
    ret
}

/// `bool Dictionary::try_erase(Mixed key)`
#[export_name = "_ZN5realm10Dictionary9try_eraseENS_5MixedE"]
pub unsafe extern "C-unwind" fn try_erase(this: *mut u8, key: Mixed) -> bool {
    validate_key_value(&key);
    if !update(this) {
        return false;
    }
    let ndx = do_find_key(this, key);
    if ndx == NPOS {
        return false;
    }
    do_erase(this, ndx, key);
    true
}

/// `void Dictionary::erase(Mixed key)`
#[export_name = "_ZN5realm10Dictionary5eraseENS_5MixedE"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, key: Mixed) {
    if !try_erase(this, key) {
        nested::throw_key_not_found_for(&key);
    }
}

/// `Dictionary::Iterator Dictionary::erase(Iterator it)`
#[export_name = "_ZN5realm10Dictionary5eraseENS0_8IteratorE"]
pub unsafe extern "C-unwind" fn erase_iter(ret: *mut Iter, this: *mut u8, it: Iter) -> *mut Iter {
    // `Iterator` is trivially copyable but 64 bytes: passed in memory, by value.
    let mut pos = it.ndx;
    let sz = size(this);
    validate_index(this, b"erase()\0", pos, sz);
    let k = do_get_key(this, pos);
    do_erase(this, pos, k);
    if pos < size(this) {
        pos += 1;
    }
    iter_init(ret, this, pos);
    ret
}

/// `void Dictionary::do_erase(size_t ndx, Mixed key)`
#[export_name = "_ZN5realm10Dictionary8do_eraseEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn do_erase(this: *mut u8, ndx: usize, key: Mixed) {
    {
        let mut cascade_state = Cascade::strong();
        let recurse = links::clear_backlink(this, ndx, cascade_state.ptr());
        if recurse {
            table_remove_recursive(get_table_unchecked(this), cascade_state.ptr());
        }
    }
    let repl = get_replication(this);
    if !repl.is_null() {
        repl_erase(repl, this, ndx, key);
    }
    tree::erase(keys(this), ndx);
    tree::erase(values(this), ndx);
    bump_content_version(this);
}

/// `void Dictionary::clear()`
#[export_name = "_ZN5realm10Dictionary5clearEv"]
pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
    let sz = size(this);
    let repl = get_replication(this);
    if !repl.is_null() && (sz > 0 || col_key(this) as u64 & ATTR_COLLECTION == 0 || level(this) > 1) {
        repl_clear(repl, this);
    }
    if sz > 0 {
        let mut cascade_state = Cascade::strong();
        let recurse = links::remove_backlinks(this, cascade_state.ptr());

        // Just destroy the whole cluster
        ArrayPtr(top(this)).destroy_deep();
        uptr_reset(this, TOP, core::ptr::null_mut());

        // update_child_ref(0, 0) = set_collection_ref(0)
        base_set_collection_ref(this, 0);

        if recurse {
            table_remove_recursive(get_table_unchecked(this), cascade_state.ptr());
        }
    }
}

/// `void Dictionary::swap_content(Array&, Array&, size_t, size_t)`
#[export_name = "_ZN5realm10Dictionary12swap_contentERNS_5ArrayES2_mm"]
pub unsafe extern "C-unwind" fn swap_content(this: *mut u8, fields1: *mut u8, fields2: *mut u8, index1: usize, index2: usize) {
    nested::swap_content(this, fields1, fields2, index1, index2)
}

#[allow(dead_code)]
fn _unused(_: MemRef) {}
