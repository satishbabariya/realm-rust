//! collection_parent.cpp: `CollectionParent`'s own members, the
//! `create_collection<LstBase|SetBase>` factories, and everything those
//! factories instantiate that collection_parent.cpp.o is the first archive
//! member to define.
//!
//! The factory for sets inlines `Set<T>(ColKey)` for every element type, so
//! the object is also the first definer of the fifteen `Set<T>` instantiations
//! whose element is a scalar (`bool`, `int64_t`, `float`, `double`,
//! `Timestamp`, `ObjectId`, `Decimal128`, `UUID`, `ObjLink`, and the six
//! `std::optional`s): their vtables and RTTI, every virtual member, the
//! `_Sp_counted_deleter`s that `clone_collection` builds, and the members the
//! vtables reach (`CollectionBaseImpl<SetBase>`'s copy constructor,
//! `get_update_status`, `should_update`). Those are generic over an element
//! trait (`collection_parent/elem.rs`, `collection_parent/set_t.rs`) and
//! exported under their C++ names by a table generated from the oracle
//! object (`collection_parent/exports.rs`). The data objects are copied slot
//! for slot from the oracle object (`collection_parent/rtti.s`).
//!
//! `Set<StringData>`, `Set<BinaryData>`, `Set<Mixed>`, `Set<ObjKey>` and
//! `LnkSet` are first defined by other members (table, link_translator,
//! query); the factory only stores their vtables.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod elem;
mod key_generator;
pub(crate) mod set_t;

use core::mem::{offset_of, ManuallyDrop, MaybeUninit};
use core::ptr::null_mut;

pub(crate) use key_generator::generate_key;

use crate::abi::layout as L;
use crate::bplustree::{NodeFn, TreeRef};
use crate::collection::base::{CollectionBaseImpl, UpdateStatus};
use crate::cxx::operator_delete;
use crate::db::{sp_counts, sp_weak_add_ref, sp_weak_release, SP_USE};
use crate::error_codes::code;
use crate::libstdcxx::{CxxBox, StdVec};
use crate::link_translator as lt;
use crate::lst::{self, LstE};
use crate::path_element::PathElement;
use crate::throw::{throw, Class};
use crate::to_string::OStream;
use crate::transact_log::StableIndex;
pub(crate) use crate::types::Mixed as M;

core::arch::global_asm!(include_str!("collection_parent/rtti.s"), options(att_syntax));

mod exports {
    use core::mem::MaybeUninit;

    use super::elem::*;
    use super::set_t::{set_fn, sp_fn, vt_impl, Iter, OptBoolArg, Pair, Set, Vt};
    use super::{OptM, SpDeleter, M};
    use crate::abi_narrow::Narrow;
    use crate::bpt::export;
    use crate::collection::base::UpdateStatus;
    include!("collection_parent/exports.rs");
}

/// `std::optional<Mixed>` (returned through a hidden pointer).
#[repr(C)]
pub(crate) struct OptM {
    pub m: M,
    pub e: bool,
    pub _pad: [u8; 7],
}
const _: () = assert!(size_of::<M>() == L::Mixed_SIZE && L::Mixed_m_type == 0);
const _: () = assert!(size_of::<OptM>() == 32 && offset_of!(OptM, e) == 24);

/// Reads a field of a C++ object that has no Rust type yet.
///
/// # Safety
/// `p + off` must point to a constructed `T`.
#[inline]
pub(crate) unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: same contract.
    unsafe { p.add(off).cast::<T>().read() }
}

/// Writes a field, as [`rd`] reads one.
///
/// # Safety
/// `p + off` must point to memory for a `T`.
#[inline]
pub(crate) unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: same contract.
    unsafe { p.add(off).cast::<T>().write(v) }
}

/// The virtual function at a byte offset in the vtable of an object.
///
/// # Safety
/// `obj` must be a constructed object of a class with such a slot.
#[inline]
pub(crate) unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    // SAFETY: same contract.
    unsafe { rd(rd(obj, 0), slot) }
}

extern "C" {
    #[link_name = "_ZTVN5realm18CollectionBaseImplINS_7SetBaseEEE"]
    static CBI_SET_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm16CollectionParentE"]
    static CP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm7SetBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_SETBASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm7LstBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_LSTBASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm10DictionaryESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DICTIONARY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTSSt14default_deleteIN5realm7SetBaseEE"]
    static DD_SETBASE: [u8; 0];
    #[link_name = "_ZTSSt14default_deleteIN5realm7LstBaseEE"]
    static DD_LSTBASE: [u8; 0];
    #[link_name = "_ZTSSt14default_deleteIN5realm10DictionaryEE"]
    static DD_DICTIONARY: [u8; 0];

    fn strcmp(a: *const u8, b: *const u8) -> i32;
}

// ---------------------------------------------------------------------------
// ColKey

const COL_ATTR_LIST: i64 = 1 << 27;
const COL_ATTR_DICTIONARY: i64 = 1 << 28;
const COL_ATTR_SET: i64 = 1 << 29;
const COL_NULLABLE: i64 = 1 << 26;
const COL_NULL: i64 = L::ColKey_null_value;

const CT_INT: i64 = 0;
const CT_BOOL: i64 = 1;
const CT_STRING: i64 = 2;
const CT_BINARY: i64 = 4;
const CT_MIXED: i64 = 6;
const CT_TIMESTAMP: i64 = 8;
const CT_FLOAT: i64 = 9;
const CT_DOUBLE: i64 = 10;
const CT_DECIMAL: i64 = 11;
const CT_LINK: i64 = 12;
const CT_OBJECTID: i64 = 15;
const CT_TYPEDLINK: i64 = 16;
const CT_UUID: i64 = 17;

fn col_type(col: i64) -> i64 {
    (col >> 16) & 0x3f
}

/// `throw InvalidColumnKey()`
#[cold]
pub(crate) fn throw_invalid_column_key() -> ! {
    throw(Class::InvalidColumnKey, code::InvalidProperty, b"Invalid column key")
}

/// Throws if the column is not of this type. The null key is allowed.
fn check_column_type(col: i64, column_type: i64) {
    if col != COL_NULL && col_type(col) != column_type {
        throw_invalid_column_key();
    }
}

/// `check_column_type<Mixed>(ColKey)`
#[export_name = "_ZN5realm17check_column_typeINS_5MixedEEEvNS_6ColKeyE"]
pub extern "C-unwind" fn check_column_type_mixed(col: i64) {
    check_column_type(col, CT_MIXED);
}

/// `check_column_type<ObjKey>(ColKey)`
#[export_name = "_ZN5realm17check_column_typeINS_6ObjKeyEEEvNS_6ColKeyE"]
pub extern "C-unwind" fn check_column_type_objkey(col: i64) {
    let is_list_or_set = col & (COL_ATTR_LIST | COL_ATTR_SET) != 0;
    if col != COL_NULL && !(is_list_or_set && col_type(col) == CT_LINK) {
        throw(Class::InvalidArgument, code::TypeMismatch, b"Property not a list or set");
    }
}

// ---------------------------------------------------------------------------
// Path and StablePath

/// `std::ostream& operator<<(std::ostream&, const PathElement&)`
///
/// # Safety
/// `os` must be a `std::ostream` that nothing else uses, and `e` a `PathElement`.
#[export_name = "_ZN5realmlsERSoRKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn ostream_path_element(os: *mut u8, e: *const u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { (*e.cast::<PathElement>()).write_to(OStream::from_raw(os.cast())) } // Throws
    os
}

/// `std::ostream& operator<<(std::ostream&, const Path&)`
///
/// # Safety
/// `os` must be a `std::ostream` that nothing else uses, and `path` a `std::vector<PathElement>`.
#[export_name = "_ZN5realmlsERSoRKSt6vectorINS_11PathElementESaIS2_EE"]
pub unsafe extern "C-unwind" fn ostream_path(os: *mut u8, path: *const u8) -> *mut u8 {
    // SAFETY: same contract.
    let (out, path) = unsafe { (OStream::from_raw(os.cast()), &*path.cast::<StdVec<PathElement>>()) };
    for element in path.as_slice() {
        out.put(b'['); // Throws
        element.write_to(out); // Throws
        out.put(b']'); // Throws
    }
    os
}

/// `bool StablePath::is_prefix_of(const StablePath&) const noexcept`
///
/// # Safety
/// Both must be a `std::vector<StableIndex>`.
#[export_name = "_ZNK5realm10StablePath12is_prefix_ofERKS0_"]
pub unsafe extern "C" fn stable_path_is_prefix_of(this: *const u8, other: *const u8) -> bool {
    // SAFETY: same contract.
    let [this, other] = unsafe { [this, other].map(|path| (*path.cast::<StdVec<StableIndex>>()).as_slice()) };
    other.starts_with(this)
}

// ---------------------------------------------------------------------------
// CollectionParent

/// Where the `std::weak_ptr` of `enable_shared_from_this` is in a `CollectionParent`.
const WEAK_SELF: usize = 8;

/// `CollectionParent::~CollectionParent()`
///
/// # Safety
/// `this` must be a constructed `CollectionParent` that is not used again.
#[export_name = "_ZN5realm16CollectionParentD2Ev"]
pub unsafe extern "C-unwind" fn collection_parent_d2(this: *mut u8) {
    // SAFETY: same contract. The weak pointer has its own reference to the control block.
    unsafe {
        wr(this, 0, (&raw const CP_VTABLE).cast::<u8>().add(0x10));
        let [_, control] = rd::<[*mut u8; 2]>(this, WEAK_SELF);
        if !control.is_null() {
            sp_weak_release(control);
        }
    }
}

/// `void CollectionParent::check_level() const`
///
/// # Safety
/// `this` must be a constructed `CollectionParent`.
#[export_name = "_ZNK5realm16CollectionParent11check_levelEv"]
pub unsafe extern "C-unwind" fn check_level(this: *const u8) {
    const MAX_LEVEL: u8 = 100;
    // SAFETY: same contract.
    if unsafe { rd::<u8>(this, L::CollectionParent_m_level) } >= MAX_LEVEL {
        throw(Class::LogicError, code::LimitExceeded, b"Max nesting level reached");
    }
}

/// The `FunctionRef` trampoline of the lambda in `BPlusTreeMixed::set_key`, which captures the key.
///
/// # Safety
/// `node` must be a leaf of a tree of `Mixed` that has this element.
#[export_name = "_ZZN5realm4util11FunctionRefIFvPNS_13BPlusTreeNodeEmEEC4IRZNKS_14BPlusTreeMixed7set_keyEmlEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESC_S3_m"]
pub unsafe extern "C-unwind" fn set_key_fun(key: &i64, node: *mut u8, ndx: usize) {
    // SAFETY: same contract. The array comes after the node.
    unsafe { crate::array_mixed::set_key(node.add(0x10), ndx, *key) } // Throws
}

/// `void CollectionParent::set_key(BPlusTreeMixed& tree, size_t index)`: gives the element a key
/// that no other element has.
///
/// # Safety
/// `tree` must be an attached tree of `Mixed` that has this element.
#[export_name = "_ZN5realm16CollectionParent7set_keyERNS_14BPlusTreeMixedEm"]
pub unsafe extern "C-unwind" fn set_key(tree: *mut u8, index: usize) {
    // SAFETY: same contract. The function gets a leaf of this tree.
    unsafe {
        let tree = TreeRef::from_ptr(tree);
        let mut key = generate_key(tree.len());
        while crate::dictionary::tree::mixed_find_key(tree.as_ptr(), key) != usize::MAX {
            key += 1;
        }
        tree.access(index, NodeFn::from_raw((&raw mut key).cast(), set_key_fun as *const u8)); // Throws
    }
}

// ---------------------------------------------------------------------------
// The collection factories

/// Memory for a collection of `WORDS` words. It frees the block when dropped, not the collection.
type Block<const WORDS: usize> = CxxBox<[u64; WORDS]>;
const LST_WORDS: usize = lst::SIZE / 8;

/// Runs a function when dropped, to undo part of a constructor that throws.
struct OnUnwind<F: FnMut()>(F);
impl<F: FnMut()> Drop for OnUnwind<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// `new Set<T>(col_key)`, for a column of this type
fn new_set<E: set_t::Vt>(col: i64, column_type: i64) -> *mut u8 {
    let construct = |this: *mut set_t::Set<E>| {
        // SAFETY: the block is for a set of this class. It is destroyed if the checks throw.
        unsafe {
            set_t::Set::construct(this, E::vt(), col);
            let base = OnUnwind(|| set_t::cbi_set_d2(this.cast()));
            check_is_set(col); // Throws
            check_column_type(col, column_type); // Throws
            core::mem::forget(base);
        }
    };
    // SAFETY: this constructs a set.
    unsafe { CxxBox::construct(construct) }.into_raw().cast() // Throws
}

fn check_is_set(col: i64) {
    if col & COL_ATTR_SET == 0 {
        // SAFETY: this only throws.
        unsafe { lt::throw_property_not_a_set() }
    }
}

/// `new LnkSet(col_key)`
fn new_lnkset(col: i64) -> *mut u8 {
    const LS_SET: usize = L::LnkSet_m_set;
    let construct = |this: *mut [u64; L::LnkSet_SIZE / 8]| {
        // SAFETY: the block is for a `LnkSet`: an `ObjCollectionBase<SetBase>`, then the
        // `Set<ObjKey>`. What is constructed is destroyed if the checks throw.
        unsafe {
            this.write([0; L::LnkSet_SIZE / 8]);
            let this = this.cast::<u8>();
            let vtable = (&raw const lt::LNKSET_VTABLE).cast::<u8>();
            wr(this, 0, vtable.add(0x10));
            wr(this, 0x10, vtable.add(0x1b0));
            lt::set_init_at(this.add(LS_SET), &raw const lt::SET_OBJKEY_VTABLE, col);
            let bases = OnUnwind(|| {
                set_t::cbi_set_d2(this.add(LS_SET));
                lt::ocb_set_d2(this);
            });
            check_is_set(col); // Throws
            check_column_type_objkey(col); // Throws
            core::mem::forget(bases);
        }
    };
    // SAFETY: as described above.
    unsafe { CxxBox::construct(construct) }.into_raw().cast() // Throws
}

fn unsupported_column_type() -> ! {
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/collection_parent.cpp\0");
    let mut empty = [0usize; 2];
    // SAFETY: both are C strings, and there are no values to print.
    unsafe { crate::terminate::terminate(c"Unsupported column type.".as_ptr().cast(), FILE.as_ptr(), 127, &mut empty) }
}

/// `new Set<T>(col_key)` or `new LnkSet(col_key)`
fn new_set_for_column(col: i64) -> *mut u8 {
    use elem::*;
    let nullable = col & COL_NULLABLE != 0;
    let column_type = col_type(col);
    let new = match (column_type, nullable) {
        (CT_INT, false) => new_set::<I64>,
        (CT_INT, true) => new_set::<OptI64E>,
        (CT_BOOL, false) => new_set::<Bool>,
        (CT_BOOL, true) => new_set::<OptBoolE>,
        (CT_FLOAT, false) => new_set::<F32>,
        (CT_FLOAT, true) => new_set::<OptF32E>,
        (CT_DOUBLE, false) => new_set::<F64>,
        (CT_DOUBLE, true) => new_set::<OptF64E>,
        (CT_STRING, _) => new_set::<StrE>,
        (CT_BINARY, _) => new_set::<BinE>,
        (CT_TIMESTAMP, _) => new_set::<TsE>,
        (CT_DECIMAL, _) => new_set::<Dec>,
        (CT_OBJECTID, false) => new_set::<OidE>,
        (CT_OBJECTID, true) => new_set::<OptOidE>,
        (CT_UUID, false) => new_set::<UuidE>,
        (CT_UUID, true) => new_set::<OptUuidE>,
        (CT_TYPEDLINK, _) => new_set::<LinkE>,
        (CT_MIXED, _) => new_set::<MixE>,
        (CT_LINK, _) => return new_lnkset(col), // Throws
        _ => unsupported_column_type(),
    };
    new(col, column_type) // Throws
}

/// `new Lst<T>(col_key)`
fn new_lst<E: LstE>(col: i64) -> *mut u8 {
    // SAFETY: this constructs a list of this class. The box does not know that.
    unsafe { Block::<LST_WORDS>::construct(|this| lst::ctor::<E>(this.cast(), col)) }.into_raw().cast() // Throws
}

/// `new Lst<Mixed>(col_key, level)`
fn new_lst_mixed(col: i64, level: u8) -> *mut u8 {
    const WORDS: usize = 0xe0 / 8;
    const LEVEL: usize = 0xd0;
    let construct = |this: *mut [u64; WORDS]| {
        // SAFETY: the block is for such a list.
        unsafe {
            this.write([0; WORDS]);
            lt::lst_mixed_init_colkey(this.cast(), col); // Throws
            wr(this.cast(), LEVEL, level);
        }
    };
    // SAFETY: as described above.
    unsafe { CxxBox::construct(construct) }.into_raw().cast() // Throws
}

/// `new LnkLst(col_key)`
fn new_lnklst(col: i64) -> *mut u8 {
    const WORDS: usize = L::LnkLst_SIZE / 8;
    let construct = |this: *mut [u64; WORDS]| {
        // SAFETY: the block is for a `LnkLst`: an `ObjCollectionBase<LstBase>`, then the
        // `Lst<ObjKey>`. The first is destroyed if the second throws.
        unsafe {
            this.write([0; WORDS]);
            let this = this.cast::<u8>();
            let vtable = (&raw const lt::LNKLST_VTABLE).cast::<u8>();
            wr(this, 0, vtable.add(0x10));
            wr(this, 8, vtable.add(0x1d8));
            let base = OnUnwind(|| lt::realm_rs_lt_ocb_lst_d2(this));
            lst::ctor::<lst::KeyE>(this.add(L::LnkLst_m_list), col); // Throws
            core::mem::forget(base);
        }
    };
    // SAFETY: as described above.
    unsafe { CxxBox::construct(construct) }.into_raw().cast() // Throws
}

/// `new Lst<T>(col_key)` or `new LnkLst(col_key)`. `level` is that of the parent.
fn new_lst_for_column(col: i64, level: u8) -> *mut u8 {
    use elem::*;
    let nullable = col & COL_NULLABLE != 0;
    // Throws
    match (col_type(col), nullable) {
        (CT_INT, false) => new_lst::<I64>(col),
        (CT_INT, true) => new_lst::<OptI64E>(col),
        (CT_BOOL, false) => new_lst::<Bool>(col),
        (CT_BOOL, true) => new_lst::<OptBoolE>(col),
        (CT_FLOAT, false) => new_lst::<F32>(col),
        (CT_FLOAT, true) => new_lst::<OptF32E>(col),
        (CT_DOUBLE, false) => new_lst::<F64>(col),
        (CT_DOUBLE, true) => new_lst::<OptF64E>(col),
        (CT_STRING, _) => new_lst::<StrE>(col),
        (CT_BINARY, _) => new_lst::<BinE>(col),
        (CT_TIMESTAMP, _) => new_lst::<TsE>(col),
        (CT_DECIMAL, _) => new_lst::<Dec>(col),
        (CT_OBJECTID, false) => new_lst::<OidE>(col),
        (CT_OBJECTID, true) => new_lst::<OptOidE>(col),
        (CT_UUID, false) => new_lst::<UuidE>(col),
        (CT_UUID, true) => new_lst::<OptUuidE>(col),
        (CT_TYPEDLINK, _) => new_lst::<LinkE>(col),
        (CT_MIXED, _) => new_lst_mixed(col, level.wrapping_add(1)),
        (CT_LINK, _) => new_lnklst(col),
        _ => unsupported_column_type(),
    }
}

/// `new Dictionary(col_key, level)`
fn new_dictionary(col: i64, level: u8) -> *mut u8 {
    // SAFETY: this constructs a dictionary. The box does not know that.
    unsafe {
        Block::<{ L::Dictionary_SIZE / 8 }>::construct(|this| {
            crate::dictionary::ctor_colkey(this.cast(), col, level.into()) // Throws
        })
    }
    .into_raw()
    .cast()
}

/// A `std::unique_ptr` to a collection, in the memory that the caller has for the result.
type UniqueResult<'a> = &'a mut MaybeUninit<*mut u8>;
/// The same for a `std::shared_ptr`.
type SharedResult<'a> = &'a mut MaybeUninit<[*mut u8; 2]>;

/// `std::unique_ptr<SetBase> create_collection<SetBase, Set, LnkSet>(ColKey, uint8_t)`
#[export_name = "_ZN5realm17create_collectionINS_7SetBaseENS_3SetENS_6LnkSetEEESt10unique_ptrIT_St14default_deleteIS5_EENS_6ColKeyEh"]
pub extern "C-unwind" fn create_collection_set(ret: UniqueResult<'_>, col: i64, _level: u32) -> UniqueResult<'_> {
    ret.write(new_set_for_column(col)); // Throws
    ret
}

/// `std::unique_ptr<LstBase> create_collection<LstBase, Lst, LnkLst>(ColKey, uint8_t)`
#[export_name = "_ZN5realm17create_collectionINS_7LstBaseENS_3LstENS_6LnkLstEEESt10unique_ptrIT_St14default_deleteIS5_EENS_6ColKeyEh"]
pub extern "C-unwind" fn create_collection_lst(ret: UniqueResult<'_>, col: i64, level: u32) -> UniqueResult<'_> {
    // GCC leaves the upper bits of narrow argument registers undefined.
    ret.write(new_lst_for_column(col, level as u8)); // Throws
    ret
}

/// `LstBasePtr CollectionParent::get_listbase_ptr(ColKey, uint8_t)`
#[export_name = "_ZN5realm16CollectionParent16get_listbase_ptrENS_6ColKeyEh"]
pub extern "C-unwind" fn get_listbase_ptr(ret: UniqueResult<'_>, col: i64, level: u32) -> UniqueResult<'_> {
    create_collection_lst(ret, col, level) // Throws
}

/// `SetBasePtr CollectionParent::get_setbase_ptr(ColKey, uint8_t)`
#[export_name = "_ZN5realm16CollectionParent15get_setbase_ptrENS_6ColKeyEh"]
pub extern "C-unwind" fn get_setbase_ptr(ret: UniqueResult<'_>, col: i64, level: u32) -> UniqueResult<'_> {
    create_collection_set(ret, col, level) // Throws
}

/// `_Sp_counted_deleter<T*, default_delete<T>, ...>`: the control block of a `shared_ptr` made
/// from a `unique_ptr`.
#[repr(C)]
pub(crate) struct SpDeleter {
    vptr: *const u8,
    use_count: i32,
    weak_count: i32,
    /// The deleter has no state, and is at the same address.
    pub(crate) object: *mut u8,
}
const _: () = assert!(size_of::<SpDeleter>() == 0x18);

impl SpDeleter {
    /// `operator delete(this, sizeof *this)`
    ///
    /// # Safety
    /// `this` must be a block from [`new_sp_deleter`] that is not used again.
    pub(crate) unsafe fn free(this: *mut SpDeleter) {
        // SAFETY: same contract.
        unsafe { operator_delete(this.cast(), size_of::<Self>()) }
    }

    /// `_M_get_deleter(type_info)`: the address of the deleter if that is its type. `name` is the
    /// name of the type.
    ///
    /// # Safety
    /// `type_info` must be a `std::type_info`, and `name` a C string.
    pub(crate) unsafe fn get_deleter(&self, type_info: *const u8, name: *const u8) -> *mut u8 {
        // SAFETY: same contract. The name comes after the vptr. One that starts with `*` is only
        // compared by address.
        let equal = unsafe {
            let other = *type_info.add(8).cast::<*const u8>();
            other == name || (*other != b'*' && strcmp(other, name) == 0)
        };
        if equal {
            (&raw const self.object).cast_mut().cast()
        } else {
            null_mut()
        }
    }
}

/// A new control block, with one reference, that owns `object`.
///
/// # Safety
/// `vtable` must be that of the `_Sp_counted_deleter` for the class of the object.
pub(crate) unsafe fn new_sp_deleter(vtable: *const u8, object: *mut u8) -> *mut u8 {
    // SAFETY: same contract. The block is a plain value.
    unsafe {
        let vptr = vtable.add(0x10);
        let block = SpDeleter { vptr, use_count: 1, weak_count: 1, object };
        CxxBox::construct(|this: *mut SpDeleter| this.write(block)).into_raw().cast() // Throws
    }
}

/// A collection that is deleted if the control block for it cannot be allocated.
struct Owner {
    collection: *mut u8,
    delete: unsafe fn(*mut u8),
}

impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: this owns the collection, and the function is for it.
        unsafe { (self.delete)(self.collection) }
    }
}

impl Owner {
    /// `std::shared_ptr<T>(std::unique_ptr<T>&&)`. `vtable` is that of the control block.
    fn into_shared(self, vtable: *const [*const u8; 0]) -> [*mut u8; 2] {
        // SAFETY: each caller passes the vtable for its type of pointer.
        let control = unsafe { new_sp_deleter(vtable.cast(), self.collection) }; // Throws
        [ManuallyDrop::new(self).collection, control]
    }
}

/// `CollectionBasePtr CollectionParent::get_collection_ptr(ColKey, uint8_t)`: null if the column
/// is not a collection.
#[export_name = "_ZN5realm16CollectionParent18get_collection_ptrENS_6ColKeyEh"]
pub extern "C-unwind" fn get_collection_ptr(ret: SharedResult<'_>, col: i64, level: u32) -> SharedResult<'_> {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let level = level as u8;
    // Throws
    ret.write(if col & COL_ATTR_LIST != 0 {
        let list = Owner { collection: new_lst_for_column(col, level), delete: delete_virtual };
        list.into_shared(&raw const SP_LSTBASE_VTABLE)
    } else if col & COL_ATTR_SET != 0 {
        let set = Owner { collection: new_set_for_column(col), delete: delete_virtual };
        set.into_shared(&raw const SP_SETBASE_VTABLE)
    } else if col & COL_ATTR_DICTIONARY != 0 {
        let dictionary = Owner { collection: new_dictionary(col, level.wrapping_add(1)), delete: delete_dictionary };
        let shared = dictionary.into_shared(&raw const SP_DICTIONARY_VTABLE);
        // SAFETY: the dictionary is constructed, and has this base.
        unsafe { enable_shared_from_this(shared[0].add(L::Dictionary_COLLECTIONPARENT_BASE), shared[1]) };
        shared
    } else {
        [null_mut(); 2]
    });
    ret
}

/// `_M_enable_shared_from_this_with`: sets the weak pointer of the parent to itself, if that has
/// expired.
///
/// # Safety
/// `parent` must be the `CollectionParent` in the object that `control` is the control block of.
unsafe fn enable_shared_from_this(parent: *mut u8, control: *mut u8) {
    // SAFETY: same contract. The weak pointer has a reference to its block.
    unsafe {
        let [_, old] = rd::<[*mut u8; 2]>(parent, WEAK_SELF);
        if !old.is_null() && sp_counts(old, SP_USE).load(core::sync::atomic::Ordering::Relaxed) != 0 {
            return;
        }
        sp_weak_add_ref(control);
        if !old.is_null() {
            sp_weak_release(old);
        }
        wr(parent, WEAK_SELF, [parent, control]);
    }
}

// ---------------------------------------------------------------------------
// _Sp_counted_deleter<SetBase*|LstBase*|Dictionary*>

/// `_M_get_deleter(const std::type_info&)`
///
/// # Safety
/// `this` must be a [`SpDeleter`]. For the rest, see its `get_deleter`.
pub(crate) unsafe fn sp_get_deleter(this: *mut u8, ti: *const u8, dd_name: *const u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { (*this.cast::<SpDeleter>()).get_deleter(ti, dd_name) }
}

macro_rules! sp_base {
    ($dispose:literal, $destroy:literal, $get:literal, $d1:literal, $d0:literal, $dd:ident, $delete:expr) => {
        crate::bpt::export!($dispose, unsafe fn(this: &SpDeleter) {
            // SAFETY: the block owns the collection, and C++ calls this once.
            unsafe {
                if !this.object.is_null() {
                    $delete(this.object)
                }
            }
        });
        crate::bpt::export!($destroy, unsafe fn(this: *mut SpDeleter) {
            // SAFETY: C++ frees the block once.
            unsafe { SpDeleter::free(this) }
        });
        crate::bpt::export!($get, unsafe fn(this: &SpDeleter, type_info: *const u8) -> *mut u8 {
            // SAFETY: C++ passes a `std::type_info`. The other name is a string.
            unsafe { this.get_deleter(type_info, (&raw const $dd).cast()) }
        });
        crate::bpt::export!($d1, fn(_this: *mut u8) {});
        crate::bpt::export!($d0, unsafe fn(this: *mut SpDeleter) {
            // SAFETY: C++ frees the block once.
            unsafe { SpDeleter::free(this) }
        });
    };
}

/// `delete collection`, with the virtual destructor.
///
/// # Safety
/// `collection` must be a `CollectionBase` from `operator new` that is not used again.
unsafe fn delete_virtual(collection: *mut u8) {
    type Delete = unsafe extern "C-unwind" fn(*mut u8);
    // SAFETY: same contract. The slot has this signature.
    unsafe { crate::abi::array::vtable_fn::<Delete>(collection, 8)(collection) }
}

/// `delete dictionary`
///
/// # Safety
/// As for [`delete_virtual`].
unsafe fn delete_dictionary(dictionary: *mut u8) {
    // SAFETY: same contract.
    unsafe { crate::dictionary::d0(dictionary) }
}

sp_base!(
    "_ZNSt19_Sp_counted_deleterIPN5realm7SetBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv",
    "_ZNSt19_Sp_counted_deleterIPN5realm7SetBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv",
    "_ZNSt19_Sp_counted_deleterIPN5realm7SetBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info",
    "_ZNSt19_Sp_counted_deleterIPN5realm7SetBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev",
    "_ZNSt19_Sp_counted_deleterIPN5realm7SetBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev",
    DD_SETBASE,
    delete_virtual
);
sp_base!(
    "_ZNSt19_Sp_counted_deleterIPN5realm7LstBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv",
    "_ZNSt19_Sp_counted_deleterIPN5realm7LstBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv",
    "_ZNSt19_Sp_counted_deleterIPN5realm7LstBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info",
    "_ZNSt19_Sp_counted_deleterIPN5realm7LstBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev",
    "_ZNSt19_Sp_counted_deleterIPN5realm7LstBaseESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev",
    DD_LSTBASE,
    delete_virtual
);
sp_base!(
    "_ZNSt19_Sp_counted_deleterIPN5realm10DictionaryESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv",
    "_ZNSt19_Sp_counted_deleterIPN5realm10DictionaryESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv",
    "_ZNSt19_Sp_counted_deleterIPN5realm10DictionaryESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info",
    "_ZNSt19_Sp_counted_deleterIPN5realm10DictionaryESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev",
    "_ZNSt19_Sp_counted_deleterIPN5realm10DictionaryESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev",
    DD_DICTIONARY,
    delete_dictionary
);

// ---------------------------------------------------------------------------
// CollectionBaseImpl<SetBase>

/// Where the `CollectionBaseImpl` of a set is, after the vptr and the tree.
const SET_IMPL: usize = L::SetImpl_m_obj_mem - 8;

/// The [`CollectionBaseImpl`] of the `CollectionBaseImpl<SetBase>` at `this`.
///
/// # Safety
/// `this` must be constructed, and stay alive during `'a`.
unsafe fn set_impl<'a>(this: *const u8) -> &'a CollectionBaseImpl {
    // SAFETY: same contract.
    unsafe { &*this.add(SET_IMPL).cast() }
}

/// `UpdateStatus CollectionBaseImpl<SetBase>::get_update_status() const`
///
/// # Safety
/// `this` must be a constructed set.
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7SetBaseEE17get_update_statusEv"]
pub unsafe extern "C-unwind" fn cbi_get_update_status(this: *const u8) -> UpdateStatus {
    // SAFETY: same contract.
    unsafe { set_impl(this) }.update_status() // Throws
}

/// `bool CollectionBaseImpl<SetBase>::should_update() const`
///
/// # Safety
/// `this` must be a constructed set.
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7SetBaseEE13should_updateEv"]
pub unsafe extern "C-unwind" fn cbi_should_update(this: *const u8) -> bool {
    // SAFETY: same contract.
    unsafe { set_impl(this) }.should_update() // Throws
}

/// `CollectionBaseImpl<SetBase>::CollectionBaseImpl(const CollectionBaseImpl&)`
///
/// # Safety
/// `this` must be writable, and `other` a constructed set.
#[export_name = "_ZN5realm18CollectionBaseImplINS_7SetBaseEEC2ERKS2_"]
pub unsafe extern "C-unwind" fn cbi_set_copy_c2(this: *mut u8, other: *const u8) {
    // SAFETY: same contract. The vtable has these address points.
    unsafe {
        let vtable = (&raw const CBI_SET_VTABLE).cast::<u8>();
        this.cast::<*const u8>().write(vtable.add(0x10));
        this.add(L::SetBase_m_tree).cast::<*mut u8>().write(null_mut());
        CollectionBaseImpl::copy_construct(this.add(SET_IMPL).cast(), set_impl(other), vtable.add(0x168));
    }
}
