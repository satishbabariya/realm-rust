//! Port of `realm/list.cpp` and the `Lst<T>` header templates (list.hpp):
//! `Lst<T>` for the nineteen element types, `Lst<Mixed>`, the `LnkLst`
//! members list.cpp defines, and the `CollectionBaseImpl<LstBase>` members
//! the hybrid link needs from list.o.
//!
//! Every member follows the header template's calls one for one: `size()`
//! and `do_get()` go through `update_if_needed()` (devirtualised, as in the
//! oracle: `Lst<T>` is `final`), the tree is changed through the B+-tree
//! members of `bpt.rs`, and replication sees the same calls in the same
//! order. Format-relevant paths:
//! - `init_from_parent` allocates the accessor (`new BPlusTree<T>`) before it
//!   asks the parent for the ref, and `ensure_created` passes
//!   `allow_create = true`, so the first insert into an empty list allocates
//!   the leaf (`CollectionBase::do_init_from_parent`).
//! - `move(from, to)` inserts a default value at the shifted `to`, swaps,
//!   then erases `from`: the leaf grows by one element before it shrinks.
//! - `resize` inserts defaults one at a time, then removes from the back.
//! - `Lst<StringData>` keeps the column's string index in step; the
//!   `ObjKey` / `ObjLink` / `Mixed` lists keep backlinks (list/links.rs).

use crate::abi::layout as L;
use crate::bpt::{construct_tree, Bpt, Tree};
use crate::collection_parent::elem::{self as el, Elem};
use crate::collection_parent::{rd, vfn, wr, OptM, M};
use crate::cxx::{operator_delete, operator_new};
use crate::dictionary as dict;
use core::mem::MaybeUninit;

pub(crate) mod agg;
pub(crate) mod key;
pub(crate) mod links;
pub(crate) mod mixed;
pub(crate) mod misc;
mod rtti;

pub(crate) use key::KeyE;
use crate::collection::collection_d2;
use crate::collection::{do_init_from_parent, out_of_bounds};

// ---------------------------------------------------------------------------
// Layout. `CollectionBaseImpl<LstBase>` is laid out like the Dictionary's
// base (dictionary.rs), then `Lst<T>` adds `m_tree`; `Lst<Mixed>` puts its
// `CollectionParent` base first.

pub(crate) const SIZE: usize = L::LstString_SIZE;
pub(crate) const AP: usize = 0x08;
pub(crate) const OCP: usize = 0x10;
pub(crate) const OBJ: usize = 0x30;
pub(crate) const COL_PARENT: usize = 0x70;
pub(crate) const INDEX: usize = 0x80;
pub(crate) const COL_KEY: usize = 0x88;
pub(crate) const CONTENT_VERSION: usize = 0x90;
pub(crate) const LAST_CONTENT_VERSION: usize = 0x98;
pub(crate) const PARENT_VERSION: usize = 0xa0;
pub(crate) const NULLABLE: usize = 0xa4;
pub(crate) const PARENT: usize = 0xa8;
pub(crate) const ALLOC: usize = 0xb0;
pub(crate) const TREE: usize = L::LstObjKey_m_tree;
const _: () = assert!(SIZE == 0xc0 && TREE == 0xb8 && L::LstDouble_SIZE == SIZE);
const _: () = assert!(L::LnkLst_m_list == 0x28 && L::LnkLst_SIZE == 0x28 + SIZE);
const _: () = assert!(L::ObjCollectionParent_OBJ_BASE == OBJ - OCP);
/// The vtable offsets of the `LstBase` and `ArrayParent` address points.
pub(crate) const VT_MAIN: usize = 0x10;
pub(crate) const VT_AP: usize = 0x190;

pub(crate) const DETACHED: i32 = L::UpdateStatus_Detached;
pub(crate) const UPDATED: i32 = L::UpdateStatus_Updated;
pub(crate) const NO_CHANGE: i32 = 2;
const _: () = assert!(DETACHED == 0 && UPDATED == 1);

pub(crate) const NPOS: usize = usize::MAX;
pub(crate) const COLLECTION_TYPE_LIST: u32 = L::CollectionType_List;

const TREE_D0_VSLOT: usize = 8;
const NODE_SET_PARENT_VSLOT: usize = 0x30;

// `Replication` vtable slots (replication.rs builds the table).
pub(crate) const REPL_LIST_SET: usize = 0x58;
pub(crate) const REPL_LIST_INSERT: usize = 0x60;
pub(crate) const REPL_LIST_MOVE: usize = 0x68;
pub(crate) const REPL_LIST_ERASE: usize = 0x70;
pub(crate) const REPL_LIST_CLEAR: usize = 0x78;

// Column key bits.
pub(crate) const ATTR_NULLABLE: i64 = 1 << 26;
pub(crate) const ATTR_LIST: i64 = 1 << 27;
pub(crate) const ATTR_SET: i64 = 1 << 29;
pub(crate) const COL_NULL: i64 = L::ColKey_null_value;
#[inline]
pub(crate) fn col_type(col: i64) -> i64 {
    (col >> 16) & 0x3f
}
pub(crate) const CT_MIXED: i64 = 6;
pub(crate) const CT_LINK: i64 = 12;

extern "C" {
    #[link_name = "_ZTVN5realm18CollectionBaseImplINS_7LstBaseEEE"]
    static CBI_LST_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19ObjCollectionParentE"]
    pub(crate) static OCP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14CollectionBaseE"]
    static COLLECTION_BASE_VTABLE: [*const u8; 0];
}

extern "C-unwind" {
    #[link_name = "_ZNK5realm14CollectionBase17get_property_nameEv"]
    fn get_property_name(this: *const u8) -> el::Str;
    #[link_name = "_ZN5realm4util6formatIJNS_10StringDataEEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPKcDpOT_"]
    fn util_format_sd(out: *mut u8, fmt: *const u8, arg: *mut el::Str) -> *mut u8;
}

#[inline]
pub(crate) unsafe fn vt_at(table: *const [*const u8; 0], off: usize) -> *const u8 {
    table.cast::<u8>().add(off)
}

// ---------------------------------------------------------------------------
// The element types

/// How `do_set` / `do_insert` / `do_remove` / `do_clear` are specialised.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Special {
    Plain,
    /// `Lst<StringData>`: the string index is kept in step.
    String,
    /// `Lst<ObjLink>`: backlinks.
    Link,
    /// `Lst<ObjKey>`: backlinks, unresolved links, embedded targets.
    Key,
}

/// `Lst<T>` for one element type (everything but `Mixed`).
pub(crate) trait LstE: Bpt {
    /// `ColumnTypeTraits<T>::id`
    const DATA_TYPE: i32;
    /// `check_column_type<T>`: the column type, and for the `Int` lists
    /// whether the column must be nullable.
    const COL_TYPE: i64;
    const INT_NULLABLE: Option<bool> = None;
    const SPECIAL: Special = Special::Plain;
    /// `vtable for Lst<T>`
    fn vt() -> *const u8;
    /// `vtable for _Sp_counted_deleter<Lst<T>*, default_delete<Lst<T>>, ...>`
    fn sp_vt() -> *const u8;
}

/// Binds the two vtables of one `Lst<T>` (defined in rtti.s).
macro_rules! lst_vt {
    ($e:ty, $vt:literal, $sp:literal) => {
        impl $crate::lst::LstVt for $e {
            fn vt() -> *const u8 {
                extern "C" {
                    #[link_name = $vt]
                    static VT: [*const u8; 0];
                }
                (&raw const VT).cast()
            }
            fn sp_vt() -> *const u8 {
                extern "C" {
                    #[link_name = $sp]
                    static SPVT: [*const u8; 0];
                }
                (&raw const SPVT).cast()
            }
        }
    };
}

/// The vtables, bound by the generated table.
pub(crate) trait LstVt {
    fn vt() -> *const u8;
    fn sp_vt() -> *const u8;
}

macro_rules! lst_e {
    ($e:ty, $dt:expr, $ct:expr, $int:expr, $sp:expr) => {
        impl LstE for $e {
            const DATA_TYPE: i32 = $dt;
            const COL_TYPE: i64 = $ct;
            const INT_NULLABLE: Option<bool> = $int;
            const SPECIAL: Special = $sp;
            fn vt() -> *const u8 {
                <$e as LstVt>::vt()
            }
            fn sp_vt() -> *const u8 {
                <$e as LstVt>::sp_vt()
            }
        }
    };
}
lst_e!(el::I64, L::DataType_Int, 0, Some(false), Special::Plain);
lst_e!(el::OptI64E, L::DataType_Int, 0, Some(true), Special::Plain);
lst_e!(el::Bool, L::DataType_Bool, 1, None, Special::Plain);
lst_e!(el::OptBoolE, L::DataType_Bool, 1, None, Special::Plain);
lst_e!(el::StrE, L::DataType_String, 2, None, Special::String);
lst_e!(el::BinE, L::DataType_Binary, 4, None, Special::Plain);
lst_e!(el::TsE, L::DataType_Timestamp, 8, None, Special::Plain);
lst_e!(el::F32, L::DataType_Float, 9, None, Special::Plain);
lst_e!(el::OptF32E, L::DataType_Float, 9, None, Special::Plain);
lst_e!(el::F64, L::DataType_Double, 10, None, Special::Plain);
lst_e!(el::OptF64E, L::DataType_Double, 10, None, Special::Plain);
lst_e!(el::Dec, L::DataType_Decimal, 11, None, Special::Plain);
lst_e!(el::OidE, L::DataType_ObjectId, 15, None, Special::Plain);
lst_e!(el::OptOidE, L::DataType_ObjectId, 15, None, Special::Plain);
lst_e!(el::UuidE, L::DataType_UUID, 17, None, Special::Plain);
lst_e!(el::OptUuidE, L::DataType_UUID, 17, None, Special::Plain);
lst_e!(el::LinkE, L::DataType_TypedLink, 16, None, Special::Link);
lst_e!(KeyE, L::DataType_Link, CT_LINK, None, Special::Key);

// ---------------------------------------------------------------------------
// Small helpers

#[inline]
pub(crate) unsafe fn tree(this: *const u8) -> *mut u8 {
    rd(this, TREE)
}
#[inline]
pub(crate) unsafe fn tree_size(t: *const u8) -> usize {
    rd(t, L::BPlusTreeBase_m_size)
}
#[inline]
unsafe fn tree_root(t: *const u8) -> usize {
    rd(t, L::BPlusTreeBase_m_root)
}
/// `delete tree` (virtual deleting destructor).
pub(crate) unsafe fn tree_delete(t: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(t, TREE_D0_VSLOT));
    f(t)
}
/// `m_tree.reset(p)` for the tree pointer at `off`.
pub(crate) unsafe fn tree_reset_at(this: *mut u8, off: usize, p: *mut u8) {
    let old: *mut u8 = rd(this, off);
    wr(this, off, p);
    if !old.is_null() {
        tree_delete(old);
    }
}
#[inline]
pub(crate) unsafe fn nullable(this: *const u8) -> bool {
    rd::<u8>(this, NULLABLE) != 0
}
#[inline]
pub(crate) unsafe fn col_key(this: *const u8) -> i64 {
    rd(this, COL_KEY)
}

/// `CollectionBase::validate_index(msg, ndx, size)` (inline).
#[inline]
pub(crate) unsafe fn validate_index(this: *const u8, msg: &'static [u8], ndx: usize, size: usize) {
    if ndx >= size {
        out_of_bounds(this, msg.as_ptr(), ndx, size);
    }
}

/// `m_tree->set_parent(this, 0)` on a fresh tree.
pub(crate) unsafe fn tree_set_parent(t: *mut u8, parent: *mut u8) {
    wr::<*mut u8>(t, L::BPlusTreeBase_m_parent, parent);
    wr::<usize>(t, L::BPlusTreeBase_m_ndx_in_parent, 0);
    let root: *mut u8 = rd(t, L::BPlusTreeBase_m_root);
    if !root.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) = core::mem::transmute(vfn(root, NODE_SET_PARENT_VSLOT));
        f(root, parent, 0);
    }
}

/// `Base::get_collection_ref()`
pub(crate) unsafe fn get_collection_ref(this: *const u8) -> usize {
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*const u8, u64, u32) -> usize =
        core::mem::transmute(vfn(p, L::CollectionParent_get_collection_ref_VSLOT));
    f(p, rd(this, INDEX), COLLECTION_TYPE_LIST)
}

/// `Replication` virtuals for lists.
pub(crate) unsafe fn repl_set(repl: *mut u8, this: *const u8, ndx: usize, v: M) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, M) = core::mem::transmute(vfn(repl, REPL_LIST_SET));
    f(repl, this, ndx, v)
}
pub(crate) unsafe fn repl_insert(repl: *mut u8, this: *const u8, ndx: usize, v: M, prior: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, M, usize) =
        core::mem::transmute(vfn(repl, REPL_LIST_INSERT));
    f(repl, this, ndx, v, prior)
}
pub(crate) unsafe fn repl_move(repl: *mut u8, this: *const u8, from: usize, to: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, usize) = core::mem::transmute(vfn(repl, REPL_LIST_MOVE));
    f(repl, this, from, to)
}
pub(crate) unsafe fn repl_erase(repl: *mut u8, this: *const u8, ndx: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize) = core::mem::transmute(vfn(repl, REPL_LIST_ERASE));
    f(repl, this, ndx)
}
pub(crate) unsafe fn repl_clear(repl: *mut u8, this: *const u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) = core::mem::transmute(vfn(repl, REPL_LIST_CLEAR));
    f(repl, this)
}

/// `throw InvalidArgument(ErrorCodes::PropertyNotNullable,
/// util::format("List: %1", CollectionBase::get_property_name()))`: the
/// exception is allocated before the message is built.
#[cold]
pub(crate) unsafe fn throw_not_nullable(this: *const u8) -> ! {
    use crate::exceptions as E;
    let pe = crate::cxx::PendingException::new(L::Exception_SIZE);
    let mut name = get_property_name(this);
    let mut s = [0u64; 4];
    util_format_sd(s.as_mut_ptr().cast(), b"List: %1\0".as_ptr(), &mut name);
    struct Dispose(*mut u8);
    impl Drop for Dispose {
        fn drop(&mut self) {
            unsafe { crate::unicode::std_string_dispose(self.0) }
        }
    }
    let msg = Dispose(s.as_mut_ptr().cast());
    let data: *const u8 = rd(msg.0, 0);
    let len: usize = rd(msg.0, 8);
    E::invalid_argument_c1(pe.ptr(), crate::error_codes::code::PropertyNotNullable, len, data);
    *(pe.ptr() as *mut *const u8) = (E::InvalidArgument::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    drop(msg);
    unsafe extern "C" fn d1(p: *mut u8) {
        E::InvalidArgument::d1(p)
    }
    pe.throw(E::InvalidArgument::TI.as_ptr().cast(), d1)
}

// ---------------------------------------------------------------------------
// CollectionBaseImpl<LstBase>

/// `UpdateStatus CollectionBaseImpl<LstBase>::get_update_status() const`
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7LstBaseEE17get_update_statusEv"]
pub unsafe extern "C-unwind" fn cbi_get_update_status(this: *mut u8) -> i32 {
    dict::get_update_status(this)
}

/// `bool CollectionBaseImpl<LstBase>::should_update() const`
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7LstBaseEE13should_updateEv"]
pub unsafe extern "C-unwind" fn cbi_should_update(this: *mut u8) -> bool {
    dict::parent(this);
    let st = dict::get_update_status(this);
    if st == DETACHED {
        dict::throw_stale(b"Parent no longer exists");
    }
    st == UPDATED
}

/// `Replication* CollectionBaseImpl<LstBase>::get_replication() const`
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7LstBaseEE15get_replicationEv"]
pub unsafe extern "C-unwind" fn cbi_get_replication(this: *const u8) -> *mut u8 {
    dict::get_replication(this)
}

/// `Table* CollectionBaseImpl<LstBase>::get_table_unchecked() const`
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7LstBaseEE19get_table_uncheckedEv"]
pub unsafe extern "C-unwind" fn cbi_get_table_unchecked(this: *const u8) -> *mut u8 {
    dict::get_table_unchecked(this)
}

/// `void CollectionBaseImpl<LstBase>::bump_content_version()`
#[export_name = "_ZN5realm18CollectionBaseImplINS_7LstBaseEE20bump_content_versionEv"]
pub unsafe extern "C-unwind" fn cbi_bump_content_version(this: *mut u8) {
    dict::bump_content_version(this)
}

/// `void CollectionBaseImpl<LstBase>::bump_both_versions()`
#[export_name = "_ZN5realm18CollectionBaseImplINS_7LstBaseEE18bump_both_versionsEv"]
pub unsafe extern "C-unwind" fn cbi_bump_both_versions(this: *mut u8) {
    use core::sync::atomic::{AtomicU64, Ordering};
    let a: *mut u8 = rd(this, ALLOC);
    (*(a.add(L::Allocator_m_content_versioning_counter) as *const AtomicU64)).fetch_add(1, Ordering::AcqRel);
    let a: *mut u8 = rd(this, ALLOC);
    (*(a.add(L::Allocator_m_storage_versioning_counter) as *const AtomicU64)).fetch_add(1, Ordering::AcqRel);
    dict::cp_update_content_version(rd(this, PARENT));
}

/// `CollectionBaseImpl<LstBase>::CollectionBaseImpl(const CollectionBaseImpl&)`
#[export_name = "_ZN5realm18CollectionBaseImplINS_7LstBaseEEC2ERKS2_"]
pub unsafe extern "C-unwind" fn cbi_copy_c2(this: *mut u8, other: *const u8) {
    wr(this, 0, vt_at(&raw const CBI_LST_VTABLE, VT_MAIN));
    wr(this, AP, vt_at(&raw const CBI_LST_VTABLE, VT_AP));
    // ObjCollectionParent m_obj_mem: the Obj copied, the CollectionParent
    // base (level only) rebuilt.
    core::ptr::copy_nonoverlapping(other.add(OBJ), this.add(OBJ), 0x3d);
    wr::<u64>(this, OCP + 8, 0);
    wr::<u64>(this, OCP + 16, 0);
    wr::<u8>(this, OCP + L::CollectionParent_m_level, rd(other, OCP + L::CollectionParent_m_level));
    wr(this, OCP, vt_at(&raw const OCP_VTABLE, 0x10));
    // std::shared_ptr<CollectionParent> m_col_parent
    let cp: *mut u8 = rd(other, COL_PARENT);
    let cb: *mut u8 = rd(other, COL_PARENT + 8);
    wr(this, COL_PARENT, cp);
    wr(this, COL_PARENT + 8, cb);
    if !cb.is_null() {
        crate::db::sp_add_ref(cb);
    }
    wr::<u32>(this, PARENT_VERSION, 0);
    wr::<u64>(this, CONTENT_VERSION, 0);
    wr::<u64>(this, LAST_CONTENT_VERSION, 0);
    wr::<u64>(this, INDEX, rd(other, INDEX));
    wr::<i64>(this, COL_KEY, rd(other, COL_KEY));
    wr::<u8>(this, NULLABLE, rd(other, NULLABLE));
    let parent = if cp.is_null() { this.add(OCP) } else { cp };
    wr(this, PARENT, parent);
    wr::<*mut u8>(this, ALLOC, rd(other, ALLOC));
}

/// `CollectionBaseImpl<LstBase>::~CollectionBaseImpl()` (D2)
#[export_name = "_ZN5realm18CollectionBaseImplINS_7LstBaseEED2Ev"]
pub unsafe extern "C-unwind" fn cbi_d2(this: *mut u8) {
    wr(this, 0, vt_at(&raw const CBI_LST_VTABLE, VT_MAIN));
    wr(this, AP, vt_at(&raw const CBI_LST_VTABLE, VT_AP));
    let cb: *mut u8 = rd(this, COL_PARENT + 8);
    if !cb.is_null() {
        crate::db::sp_release(cb);
    }
    wr(this, OCP, vt_at(&raw const OCP_VTABLE, 0x10));
    dict::collection_parent_d2(this.add(OCP));
    wr(this, 0, vt_at(&raw const COLLECTION_BASE_VTABLE, 0x10));
    collection_d2(this);
}

/// `void CollectionBaseImpl<LstBase>::to_json(std::ostream&, JSONOutputMode,
/// util::FunctionRef<void(const Mixed&)>) const`
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7LstBaseEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
pub unsafe extern "C-unwind" fn cbi_to_json(
    this: *const u8,
    out: *mut crate::to_string::Ostream,
    mode: i32,
    fn_: crate::set::FunctionRef,
) {
    use crate::to_string::ostream_insert;
    let put = |s: &[u8]| {
        ostream_insert(out, s.as_ptr(), s.len() as isize);
    };
    let sz = crate::set::v_size(this);
    put(b"[");
    for i in 0..sz {
        if i > 0 {
            put(b",");
        }
        let val = crate::set::v_get_any(this, i);
        if val.is_type(L::DataType_Link) || val.is_type(L::DataType_TypedLink) {
            let call: unsafe extern "C-unwind" fn(*mut u8, *const crate::set::Mixed) = core::mem::transmute(fn_.call);
            call(fn_.obj, &val);
        } else {
            crate::set::mixed_to_json((&raw const val).cast(), out, mode);
        }
    }
    put(b"]");
}

/// `void LstBase::swap_repl(Replication* repl, size_t ndx1, size_t ndx2) const`
#[export_name = "_ZNK5realm7LstBase9swap_replEPNS_11ReplicationEmm"]
pub unsafe extern "C-unwind" fn swap_repl(this: *const u8, repl: *mut u8, mut ndx1: usize, mut ndx2: usize) {
    if ndx2 < ndx1 {
        core::mem::swap(&mut ndx1, &mut ndx2);
    }
    repl_move(repl, this, ndx2, ndx1);
    if ndx1 + 1 != ndx2 {
        repl_move(repl, this, ndx1 + 1, ndx2);
    }
}

// ---------------------------------------------------------------------------
// Lst<T>: construction and destruction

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

/// `CollectionBaseImpl<LstBase>(col_key)`'s stores, with `vt` as the class.
pub(crate) unsafe fn base_ctor_colkey(this: *mut u8, vt: *const u8, col: i64) {
    wr(this, 0, vt.add(VT_MAIN));
    wr(this, AP, vt.add(VT_AP));
    wr(this, OCP, vt_at(&raw const OCP_VTABLE, 0x10));
    wr::<u64>(this, OCP + 8, 0);
    wr::<u64>(this, OCP + 16, 0);
    wr::<u8>(this, OCP + L::CollectionParent_m_level, 0);
    obj_default(this.add(OBJ));
    wr::<u64>(this, COL_PARENT, 0);
    wr::<u64>(this, COL_PARENT + 8, 0);
    wr::<u64>(this, INDEX, 0);
    wr(this, COL_KEY, col);
    wr::<u64>(this, CONTENT_VERSION, 0);
    wr::<u64>(this, LAST_CONTENT_VERSION, 0);
    wr::<u32>(this, PARENT_VERSION, 0);
    wr::<u8>(this, NULLABLE, (col & ATTR_NULLABLE != 0) as u8);
    wr::<u64>(this, PARENT, 0);
    wr::<u64>(this, ALLOC, 0);
}

/// `Lst<T>::Lst(ColKey col_key)`
pub(crate) unsafe fn ctor<E: LstE>(this: *mut u8, col: i64) {
    base_ctor_colkey(this, E::vt(), col);
    wr::<u64>(this, TREE, 0);
    // The members are all empty when these throw: unwinding destroys
    // nothing that holds memory.
    if !(col & ATTR_LIST != 0 || col_type(col) == CT_MIXED) {
        dict::throw(dict::Exc::InvalidArgument, crate::error_codes::code::TypeMismatch, b"Property not a list");
    }
    check_column_type::<E>(col);
}

/// `Lst<T>::Lst(const Obj& owner, ColKey col_key)`: delegates to
/// `Lst(col_key)`, then `CollectionBaseImpl<LstBase>::set_owner(owner, col_key)`.
pub(crate) unsafe fn ctor_obj<E: LstE>(this: *mut u8, obj: *const u8, col: i64) {
    ctor::<E>(this, col);
    struct Guard(*mut u8, unsafe fn(*mut u8));
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { (self.1)(self.0) }
        }
    }
    let g = Guard(this, d1::<E>);
    crate::link_translator::cbi_lst_set_owner(this, obj, col);
    core::mem::forget(g);
}

/// `check_column_type<T>(col)`
unsafe fn check_column_type<E: LstE>(col: i64) {
    if col == COL_NULL {
        return;
    }
    if E::SPECIAL == Special::Key {
        if !((col & (ATTR_LIST | ATTR_SET)) != 0 && col_type(col) == CT_LINK) {
            dict::throw(dict::Exc::InvalidArgument, crate::error_codes::code::TypeMismatch, b"Property not a list or set");
        }
        return;
    }
    let bad = col_type(col) != E::COL_TYPE
        || match E::INT_NULLABLE {
            Some(n) => (col & ATTR_NULLABLE != 0) != n,
            None => false,
        };
    if bad {
        crate::collection_parent::throw_invalid_column_key();
    }
}

/// `Lst<T>::~Lst()` at `this`.
pub(crate) unsafe fn d1<E: LstE>(this: *mut u8) {
    let vt = E::vt();
    wr(this, 0, vt.add(VT_MAIN));
    wr(this, AP, vt.add(VT_AP));
    let t = tree(this);
    if !t.is_null() {
        tree_delete(t);
    }
    cbi_d2(this);
}

/// `Lst(const Lst& other)` into fresh storage.
pub(crate) unsafe fn copy_construct<E: LstE>(p: *mut u8, other: *const u8) {
    cbi_copy_c2(p, other);
    wr::<u64>(p, TREE, 0);
    let vt = E::vt();
    wr(p, 0, vt.add(VT_MAIN));
    wr(p, AP, vt.add(VT_AP));
}

/// `LstBasePtr Lst<T>::clone() const`: `std::make_unique<Lst<T>>(*this)`.
pub(crate) unsafe fn clone<E: LstE>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let p = operator_new(SIZE);
    struct Free(*mut u8);
    impl Drop for Free {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, SIZE) }
        }
    }
    let g = Free(p);
    copy_construct::<E>(p, this);
    core::mem::forget(g);
    *ret = p;
    ret
}

/// `CollectionBasePtr Lst<T>::clone_collection() const`: the `unique_ptr`
/// turned into a `shared_ptr` with a `_Sp_counted_deleter`.
pub(crate) unsafe fn clone_collection<E: LstE>(ret: *mut [*mut u8; 2], this: *const u8) -> *mut [*mut u8; 2] {
    let p = operator_new(SIZE);
    {
        struct Free(*mut u8);
        impl Drop for Free {
            fn drop(&mut self) {
                unsafe { operator_delete(self.0, SIZE) }
            }
        }
        let g = Free(p);
        copy_construct::<E>(p, this);
        core::mem::forget(g);
    }
    (*ret)[0] = p;
    (*ret)[1] = core::ptr::null_mut();
    // If the control block cannot be allocated, the list is destroyed.
    struct G<E: LstE>(*mut u8, core::marker::PhantomData<E>);
    impl<E: LstE> Drop for G<E> {
        fn drop(&mut self) {
            unsafe {
                d1::<E>(self.0);
                operator_delete(self.0, SIZE);
            }
        }
    }
    let g = G::<E>(p, core::marker::PhantomData);
    let cb = crate::collection_parent::new_sp_deleter(E::sp_vt(), p);
    core::mem::forget(g);
    (*ret)[1] = cb;
    ret
}

// ---------------------------------------------------------------------------
// Accessor state

/// `UpdateStatus Lst<T>::update_if_needed() const`
pub(crate) unsafe fn update_if_needed<E: LstE>(this: *mut u8) -> i32 {
    match dict::get_update_status(this) {
        DETACHED => {
            tree_reset_at(this, TREE, core::ptr::null_mut());
            DETACHED
        }
        NO_CHANGE => {
            let t = tree(this);
            if !t.is_null() && tree_root(t) != 0 {
                return NO_CHANGE;
            }
            init_from_parent::<E>(this, false)
        }
        UPDATED => init_from_parent::<E>(this, false),
        _ => unreachable_list_hpp(205),
    }
}

#[cold]
pub(crate) unsafe fn unreachable_list_hpp(line: i64) -> ! {
    const LIST_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/list.hpp\0");
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unreachable code\0".as_ptr(), LIST_HPP.as_ptr(), line, &mut empty)
}

/// `new BPlusTree<T>(get_alloc())`: `get_alloc()` checks the allocator after
/// the storage is allocated (and the storage is freed if it throws).
pub(crate) unsafe fn new_tree<E: Bpt>(this: *const u8) -> *mut u8 {
    let p = operator_new(E::TREE_SIZE);
    struct Free(*mut u8, usize);
    impl Drop for Free {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, self.1) }
        }
    }
    let g = Free(p, E::TREE_SIZE);
    let a = dict::alloc(this);
    core::mem::forget(g);
    construct_tree::<E>(p, a);
    p
}

/// `UpdateStatus Lst<T>::init_from_parent(bool allow_create) const`
pub(crate) unsafe fn init_from_parent<E: LstE>(this: *mut u8, allow_create: bool) -> i32 {
    if tree(this).is_null() {
        let t = new_tree::<E>(this);
        tree_reset_at(this, TREE, t);
        tree_set_parent(tree(this), this.add(AP));
    }
    dict::base_update_content_version(this);
    let r = get_collection_ref(this);
    do_init_from_parent(tree(this), r, u32::from(allow_create))
}

/// `Lst<T>::ensure_created()`
pub(crate) unsafe fn ensure_created<E: LstE>(this: *mut u8) {
    if cbi_should_update(this) || {
        let t = tree(this);
        t.is_null() || tree_root(t) == 0
    } {
        init_from_parent::<E>(this, true);
    }
}

/// `bool update() const`
#[inline]
pub(crate) unsafe fn update<E: LstE>(this: *mut u8) -> bool {
    update_if_needed::<E>(this) != DETACHED
}

/// `size_t Lst<T>::size() const`
pub(crate) unsafe fn size<E: LstE>(this: *mut u8) -> usize {
    if update::<E>(this) {
        tree_size(tree(this))
    } else {
        0
    }
}

/// `T Lst<T>::do_get(size_t ndx, const char* msg) const`
pub(crate) unsafe fn do_get<E: LstE>(this: *mut u8, ndx: usize, msg: &'static [u8]) -> E::V {
    let sz = size::<E>(this);
    validate_index(this, msg, ndx, sz);
    Tree::<E>::from_ptr(tree(this)).get(ndx)
}

/// `T Lst<T>::do_get(size_t ndx, const char* msg) const` (out of line).
pub(crate) unsafe fn do_get_c<E: LstE>(this: *mut u8, ndx: usize, msg: *const u8) -> E::V {
    let sz = size::<E>(this);
    if ndx >= sz {
        out_of_bounds(this, msg, ndx, sz);
    }
    Tree::<E>::from_ptr(tree(this)).get(ndx)
}

pub(crate) const MSG_GET: &[u8] = b"get()\0";
pub(crate) const MSG_SET: &[u8] = b"set()\0";
pub(crate) const MSG_INSERT: &[u8] = b"insert()\0";
pub(crate) const MSG_REMOVE: &[u8] = b"remove()\0";
pub(crate) const MSG_MOVE: &[u8] = b"move()\0";
pub(crate) const MSG_SWAP: &[u8] = b"swap()\0";

/// `T Lst<T>::get(size_t ndx) const`
pub(crate) unsafe fn get<E: LstE>(this: *mut u8, ndx: usize) -> E::V {
    do_get::<E>(this, ndx, MSG_GET)
}

/// `bool Lst<T>::is_null(size_t ndx) const`
pub(crate) unsafe fn is_null<E: LstE>(this: *mut u8, ndx: usize) -> bool {
    nullable(this) && E::is_null(&get::<E>(this, ndx))
}

/// `Mixed Lst<T>::get_any(size_t ndx) const`
pub(crate) unsafe fn get_any<E: LstE>(ret: *mut M, this: *mut u8, ndx: usize) -> *mut M {
    ret.write(E::to_mixed(get::<E>(this, ndx)));
    ret
}

/// `size_t Lst<T>::find_first(const T& value) const`
pub(crate) unsafe fn find_first<E: LstE>(this: *mut u8, value: E::V) -> usize {
    if !update::<E>(this) {
        return NPOS;
    }
    Tree::<E>::from_ptr(tree(this)).find_first(value).unwrap_or(usize::MAX)
}

/// `size_t Lst<T>::find_any(Mixed val) const`
pub(crate) unsafe fn find_any<E: LstE>(this: *mut u8, val: M) -> usize {
    if val.m_type == 0 {
        return find_first::<E>(this, E::default_value(nullable(this)));
    }
    if val.m_type as i32 - 1 == E::DATA_TYPE {
        return find_first::<E>(this, E::from_mixed(&val));
    }
    NPOS
}

// ---------------------------------------------------------------------------
// Modification

/// `void Lst<T>::do_set(size_t ndx, T value)`
pub(crate) unsafe fn do_set<E: LstE>(this: *mut u8, ndx: usize, value: E::V) {
    match E::SPECIAL {
        Special::Plain => Tree::<E>::from_ptr(tree(this)).set(ndx, value),
        Special::String => links::string_do_set(this, ndx, core::mem::transmute_copy(&value)),
        Special::Link => links::objlink_do_set(this, ndx, core::mem::transmute_copy(&value)),
        Special::Key => links::objkey_do_set(this, ndx, core::mem::transmute_copy(&value)),
    }
}
/// `void Lst<T>::do_insert(size_t ndx, T value)`
pub(crate) unsafe fn do_insert<E: LstE>(this: *mut u8, ndx: usize, value: E::V) {
    match E::SPECIAL {
        Special::Plain => Tree::<E>::from_ptr(tree(this)).insert(ndx, value),
        Special::String => links::string_do_insert(this, ndx, core::mem::transmute_copy(&value)),
        Special::Link => links::objlink_do_insert(this, ndx, core::mem::transmute_copy(&value)),
        Special::Key => links::objkey_do_insert(this, ndx, core::mem::transmute_copy(&value)),
    }
}
/// `void Lst<T>::do_remove(size_t ndx)`
pub(crate) unsafe fn do_remove<E: LstE>(this: *mut u8, ndx: usize) {
    match E::SPECIAL {
        Special::Plain => Tree::<E>::from_ptr(tree(this)).erase(ndx),
        Special::String => links::string_do_remove(this, ndx),
        Special::Link => links::objlink_do_remove(this, ndx),
        Special::Key => links::objkey_do_remove(this, ndx),
    }
}
/// `void Lst<T>::do_clear()`
pub(crate) unsafe fn do_clear<E: LstE>(this: *mut u8) {
    match E::SPECIAL {
        Special::Plain | Special::Link => Tree::<E>::from_ptr(tree(this)).clear(),
        Special::String => links::string_do_clear(this),
        Special::Key => links::objkey_do_clear(this),
    }
}

/// `T Lst<T>::set(size_t ndx, T value)`
pub(crate) unsafe fn set<E: LstE>(this: *mut u8, ndx: usize, value: E::V) -> E::V {
    if E::is_null(&value) && !nullable(this) {
        throw_not_nullable(this);
    }
    let old = do_get::<E>(this, ndx, MSG_SET);
    let repl = cbi_get_replication(this);
    if !repl.is_null() {
        repl_set(repl, this, ndx, E::to_mixed(value));
    }
    if !E::eq(&old, &value) {
        do_set::<E>(this, ndx, value);
        cbi_bump_content_version(this);
    }
    old
}

/// `void Lst<T>::insert(size_t ndx, T value)`
pub(crate) unsafe fn insert<E: LstE>(this: *mut u8, ndx: usize, value: E::V) {
    if E::is_null(&value) && !nullable(this) {
        throw_not_nullable(this);
    }
    let sz = size::<E>(this);
    validate_index(this, MSG_INSERT, ndx, sz + 1);
    ensure_created::<E>(this);
    let repl = cbi_get_replication(this);
    if !repl.is_null() {
        repl_insert(repl, this, ndx, E::to_mixed(value), sz);
    }
    do_insert::<E>(this, ndx, value);
    cbi_bump_content_version(this);
}

/// `T Lst<T>::remove(size_t ndx)`
pub(crate) unsafe fn remove<E: LstE>(this: *mut u8, ndx: usize) -> E::V {
    let old = do_get::<E>(this, ndx, MSG_REMOVE);
    let repl = cbi_get_replication(this);
    if !repl.is_null() {
        repl_erase(repl, this, ndx);
    }
    do_remove::<E>(this, ndx);
    cbi_bump_content_version(this);
    old
}

/// `void Lst<T>::remove(size_t from, size_t to)`
pub(crate) unsafe fn remove_range<E: LstE>(this: *mut u8, from: usize, mut to: usize) {
    while from < to {
        to -= 1;
        remove::<E>(this, to);
    }
}

/// `void Lst<T>::clear()`
pub(crate) unsafe fn clear<E: LstE>(this: *mut u8) {
    if size::<E>(this) > 0 {
        let repl = cbi_get_replication(this);
        if !repl.is_null() {
            repl_clear(repl, this);
        }
        do_clear::<E>(this);
        cbi_bump_content_version(this);
    }
}

pub(crate) unsafe fn set_null<E: LstE>(this: *mut u8, ndx: usize) {
    set::<E>(this, ndx, E::default_value(nullable(this)));
}
pub(crate) unsafe fn set_any<E: LstE>(this: *mut u8, ndx: usize, val: M) {
    if val.m_type == 0 {
        set_null::<E>(this, ndx);
    } else {
        set::<E>(this, ndx, E::from_mixed(&val));
    }
}
pub(crate) unsafe fn insert_null<E: LstE>(this: *mut u8, ndx: usize) {
    insert::<E>(this, ndx, E::default_value(nullable(this)));
}
pub(crate) unsafe fn insert_any<E: LstE>(this: *mut u8, ndx: usize, val: M) {
    if val.m_type == 0 {
        insert_null::<E>(this, ndx);
    } else {
        insert::<E>(this, ndx, E::from_mixed(&val));
    }
}

/// `void Lst<T>::resize(size_t new_size)`
pub(crate) unsafe fn resize<E: LstE>(this: *mut u8, new_size: usize) {
    let mut current = size::<E>(this);
    if new_size != current {
        while new_size > current {
            insert_null::<E>(this, current);
            current += 1;
        }
        remove_range::<E>(this, new_size, current);
        cbi_bump_both_versions(this);
    }
}

/// `void Lst<T>::move(size_t from, size_t to)`
pub(crate) unsafe fn move_<E: LstE>(this: *mut u8, mut from: usize, mut to: usize) {
    let sz = size::<E>(this);
    validate_index(this, MSG_MOVE, from, sz);
    validate_index(this, MSG_MOVE, to, sz);
    if from != to {
        let repl = cbi_get_replication(this);
        if !repl.is_null() {
            repl_move(repl, this, from, to);
        }
        if to > from {
            to += 1;
        } else {
            from += 1;
        }
        let t = tree(this);
        Tree::<E>::from_ptr(t).insert(to, E::default_value(nullable(this)));
        Tree::<E>::from_ptr(t).swap(from, to);
        Tree::<E>::from_ptr(t).erase(from);
        cbi_bump_content_version(this);
    }
}

/// `void Lst<T>::swap(size_t ndx1, size_t ndx2)`
pub(crate) unsafe fn swap<E: LstE>(this: *mut u8, ndx1: usize, ndx2: usize) {
    let sz = size::<E>(this);
    validate_index(this, MSG_SWAP, ndx1, sz);
    validate_index(this, MSG_SWAP, ndx2, sz);
    if ndx1 != ndx2 {
        let repl = cbi_get_replication(this);
        if !repl.is_null() {
            swap_repl(this, repl, ndx1, ndx2);
        }
        Tree::<E>::from_ptr(tree(this)).swap(ndx1, ndx2);
        cbi_bump_content_version(this);
    }
}

/// `size_t Lst<T>::translate_index(size_t ndx) const noexcept`
pub(crate) unsafe fn translate_index<E: LstE>(this: *mut u8, ndx: usize) -> usize {
    if E::SPECIAL == Special::Key {
        crate::collection::virtual2real_tree(tree(this), ndx)
    } else {
        ndx
    }
}

// ---------------------------------------------------------------------------
// Aggregates, sorting

pub(crate) unsafe fn min<E: LstE>(ret: *mut OptM, this: *mut u8, ret_ndx: *mut usize) -> *mut OptM {
    let attached = update::<E>(this);
    ret.write(agg::min_max::<E>(if attached { tree(this) } else { core::ptr::null_mut() }, ret_ndx.as_mut(), false));
    ret
}
pub(crate) unsafe fn max<E: LstE>(ret: *mut OptM, this: *mut u8, ret_ndx: *mut usize) -> *mut OptM {
    let attached = update::<E>(this);
    ret.write(agg::min_max::<E>(if attached { tree(this) } else { core::ptr::null_mut() }, ret_ndx.as_mut(), true));
    ret
}
pub(crate) unsafe fn sum<E: LstE>(ret: *mut OptM, this: *mut u8, ret_cnt: *mut usize) -> *mut OptM {
    let attached = update::<E>(this);
    ret.write(agg::sum::<E>(if attached { tree(this) } else { core::ptr::null_mut() }, ret_cnt.as_mut()));
    ret
}
pub(crate) unsafe fn avg<E: LstE>(ret: *mut OptM, this: *mut u8, ret_cnt: *mut usize) -> *mut OptM {
    let attached = update::<E>(this);
    ret.write(agg::avg::<E>(if attached { tree(this) } else { core::ptr::null_mut() }, ret_cnt.as_mut()));
    ret
}

/// `void Lst<T>::sort(std::vector<size_t>& indices, bool ascending) const`
pub(crate) unsafe fn sort<E: LstE>(this: *mut u8, indices: *mut u8, ascending: bool) {
    update::<E>(this);
    let t = tree(this);
    let sz = size::<E>(this);
    agg::do_sort(&mut *indices.cast(), sz, |a, b| {
        // `tree->get(i1) < tree->get(i2)`; the right operand is read first.
        let vb = Tree::<E>::from_ptr(t).get(b);
        let va = Tree::<E>::from_ptr(t).get(a);
        if ascending {
            E::lt(&va, &vb)
        } else {
            E::lt(&vb, &va)
        }
    });
}

/// `void Lst<T>::distinct(std::vector<size_t>& indices, util::Optional<bool>) const`
pub(crate) unsafe fn distinct<E: LstE>(this: *mut u8, indices: *mut u8, order: crate::collection_parent::set_t::OptBoolArg) {
    // indices.clear()
    wr::<*mut usize>(indices, 8, rd(indices, 0));
    let ascending = !order.e || order.v != 0;
    sort::<E>(this, indices, ascending);
    let t = tree(this);
    agg::distinct_tail(&mut *indices.cast(), order.e, |a, b| {
        let vb = Tree::<E>::from_ptr(t).get(b);
        let va = Tree::<E>::from_ptr(t).get(a);
        E::eq(&va, &vb)
    });
}

/// `DataType Lst<T>::get_data_type() const noexcept`
pub(crate) fn get_data_type<E: LstE>() -> i32 {
    E::DATA_TYPE
}

// ---------------------------------------------------------------------------
// Exports

/// Exports one `Lst<T>` member under its C++ name.
macro_rules! lst_fn {
    ($e:ty, ctor, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, col: i64) {
                lst::ctor::<$e>(this, col)
            }
        };
    };
    ($e:ty, d1, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                lst::d1::<$e>(this)
            }
        };
    };
    ($e:ty, add, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, v: <<$e as Elem>::V as crate::abi_narrow::Narrow>::Reg) {
                let v = <<$e as Elem>::V as crate::abi_narrow::Narrow>::from_reg(v);
                lst::insert::<$e>(this, lst::size::<$e>(this), v)
            }
        };
    };
    ($e:ty, ctor_obj, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, obj: *const u8, col: i64) {
                lst::ctor_obj::<$e>(this, obj, col)
            }
        };
    };
    ($e:ty, do_get, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize, msg: *const u8) -> <$e as Elem>::V {
                lst::do_get_c::<$e>(this, ndx, msg)
            }
        };
    };
    ($e:ty, do_set, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize, v: <<$e as Elem>::V as crate::abi_narrow::Narrow>::Reg) {
                let v = <<$e as Elem>::V as crate::abi_narrow::Narrow>::from_reg(v);
                lst::do_set::<$e>(this, ndx, v)
            }
        };
    };
    ($e:ty, do_insert, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize, v: <<$e as Elem>::V as crate::abi_narrow::Narrow>::Reg) {
                let v = <<$e as Elem>::V as crate::abi_narrow::Narrow>::from_reg(v);
                lst::do_insert::<$e>(this, ndx, v)
            }
        };
    };
    ($e:ty, do_remove, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize) {
                lst::do_remove::<$e>(this, ndx)
            }
        };
    };
    ($e:ty, do_clear, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                lst::do_clear::<$e>(this)
            }
        };
    };
    ($e:ty, d0, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                lst::d1::<$e>(this);
                operator_delete(this, lst::SIZE)
            }
        };
    };
    ($e:ty, thunk_d1, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                lst::d1::<$e>(this.sub(lst::AP))
            }
        };
    };
    ($e:ty, thunk_d0, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                let p = this.sub(lst::AP);
                lst::d1::<$e>(p);
                operator_delete(p, lst::SIZE)
            }
        };
    };
    ($e:ty, update_if_needed, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) -> i32 {
                lst::update_if_needed::<$e>(this)
            }
        };
    };
    ($e:ty, init_from_parent, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, allow_create: u32) -> i32 {
                // GCC leaves the upper bits of narrow argument registers undefined.
                let allow_create: bool = allow_create as u8 != 0;
                lst::init_from_parent::<$e>(this, allow_create)
            }
        };
    };
    ($e:ty, size, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) -> usize {
                lst::size::<$e>(this)
            }
        };
    };
    ($e:ty, get, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize) -> <$e as Elem>::V {
                lst::get::<$e>(this, ndx)
            }
        };
    };
    ($e:ty, is_null, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize) -> bool {
                lst::is_null::<$e>(this, ndx)
            }
        };
    };
    ($e:ty, get_any, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut M, this: *mut u8, ndx: usize) -> *mut M {
                lst::get_any::<$e>(ret, this, ndx)
            }
        };
    };
    ($e:ty, find_first, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, v: *const <$e as Elem>::V) -> usize {
                lst::find_first::<$e>(this, *v)
            }
        };
    };
    ($e:ty, find_any, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, v: M) -> usize {
                lst::find_any::<$e>(this, v)
            }
        };
    };
    ($e:ty, set, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize, v: <<$e as Elem>::V as crate::abi_narrow::Narrow>::Reg) -> <$e as Elem>::V {
                let v = <<$e as Elem>::V as crate::abi_narrow::Narrow>::from_reg(v);
                lst::set::<$e>(this, ndx, v)
            }
        };
    };
    ($e:ty, insert, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize, v: <<$e as Elem>::V as crate::abi_narrow::Narrow>::Reg) {
                let v = <<$e as Elem>::V as crate::abi_narrow::Narrow>::from_reg(v);
                lst::insert::<$e>(this, ndx, v)
            }
        };
    };
    ($e:ty, remove, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize) -> <$e as Elem>::V {
                lst::remove::<$e>(this, ndx)
            }
        };
    };
    ($e:ty, remove_range, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, from: usize, to: usize) {
                lst::remove_range::<$e>(this, from, to)
            }
        };
    };
    ($e:ty, clear, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                lst::clear::<$e>(this)
            }
        };
    };
    ($e:ty, set_null, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize) {
                lst::set_null::<$e>(this, ndx)
            }
        };
    };
    ($e:ty, insert_null, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize) {
                lst::insert_null::<$e>(this, ndx)
            }
        };
    };
    ($e:ty, set_any, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize, v: M) {
                lst::set_any::<$e>(this, ndx, v)
            }
        };
    };
    ($e:ty, insert_any, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize, v: M) {
                lst::insert_any::<$e>(this, ndx, v)
            }
        };
    };
    ($e:ty, resize, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, n: usize) {
                lst::resize::<$e>(this, n)
            }
        };
    };
    ($e:ty, move_, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, from: usize, to: usize) {
                lst::move_::<$e>(this, from, to)
            }
        };
    };
    ($e:ty, swap, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, a: usize, b: usize) {
                lst::swap::<$e>(this, a, b)
            }
        };
    };
    ($e:ty, translate_index, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ndx: usize) -> usize {
                lst::translate_index::<$e>(this, ndx)
            }
        };
    };
    ($e:ty, get_data_type, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(_this: *const u8) -> i32 {
                lst::get_data_type::<$e>()
            }
        };
    };
    ($e:ty, clone, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
                lst::clone::<$e>(ret, this)
            }
        };
    };
    ($e:ty, clone_collection, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut [*mut u8; 2], this: *const u8) -> *mut [*mut u8; 2] {
                lst::clone_collection::<$e>(ret, this)
            }
        };
    };
    ($e:ty, sort, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, indices: *mut u8, ascending: u32) {
                // GCC leaves the upper bits of narrow argument registers undefined.
                let ascending: bool = ascending as u8 != 0;
                lst::sort::<$e>(this, indices, ascending)
            }
        };
    };
    ($e:ty, distinct, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, indices: *mut u8, order: crate::collection_parent::set_t::OptBoolArg) {
                lst::distinct::<$e>(this, indices, order)
            }
        };
    };
    ($e:ty, min, $sym:literal) => { lst_fn!(@agg $e, min, $sym); };
    ($e:ty, max, $sym:literal) => { lst_fn!(@agg $e, max, $sym); };
    ($e:ty, sum, $sym:literal) => { lst_fn!(@agg $e, sum, $sym); };
    ($e:ty, avg, $sym:literal) => { lst_fn!(@agg $e, avg, $sym); };
    (@agg $e:ty, $f:ident, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut OptM, this: *mut u8, p: *mut usize) -> *mut OptM {
                lst::$f::<$e>(ret, this, p)
            }
        };
    };
}

/// Exports one member of `_Sp_counted_deleter<Lst<T>*, default_delete<Lst<T>>, ...>`.
macro_rules! lst_sp_fn {
    ($e:ty, dispose, $sym:literal, $dd:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                let p: *mut u8 = rd(this, 0x10);
                if !p.is_null() {
                    lst::d1::<$e>(p);
                    operator_delete(p, lst::SIZE)
                }
            }
        };
    };
    ($e:ty, destroy, $sym:literal, $dd:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                operator_delete(this, crate::collection_parent::SP_DELETER_SIZE)
            }
        };
    };
    ($e:ty, d1, $sym:literal, $dd:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(_this: *mut u8) {}
        };
    };
    ($e:ty, d0, $sym:literal, $dd:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                operator_delete(this, crate::collection_parent::SP_DELETER_SIZE)
            }
        };
    };
    ($e:ty, get_deleter, $sym:literal, $dd:literal) => {
        const _: () = {
            extern "C" {
                #[link_name = $dd]
                static DD_NAME: [u8; 0];
            }
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, ti: *const u8) -> *mut u8 {
                crate::collection_parent::sp_get_deleter(this, ti, (&raw const DD_NAME).cast())
            }
        };
    };
}

mod exports {
    #![allow(unused_imports)]
    use super::*;
    use crate as realm_rs;
    use crate::collection_parent::elem::*;
    use crate::lst;
    include!("lst/exports.rs");
}

const _: () = assert!(core::mem::size_of::<MaybeUninit<M>>() == 24);
