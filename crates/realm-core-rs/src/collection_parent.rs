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

pub(crate) mod elem;
pub(crate) mod set_t;

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new, PendingException};
use crate::to_string::{insert_char, ostream_insert, ostream_insert_long, ostream_insert_ulong, Ostream};

core::arch::global_asm!(include_str!("collection_parent/rtti.s"), options(att_syntax));

mod exports {
    use super::elem::*;
    use super::set_t::{self, set_fn, sp_fn, vt_impl, Vt};
    use super::{OptM, M};
    include!("collection_parent/exports.rs");
}

/// `Mixed` as it crosses the ABI (24 bytes, passed in memory).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct M {
    pub m_type: u32,
    pub _pad: u32,
    pub w: [u64; 2],
}
impl M {
    pub(crate) const NULL: M = M { m_type: 0, _pad: 0, w: [0; 2] };
}
/// `std::optional<Mixed>` (returned through a hidden pointer).
#[repr(C)]
pub(crate) struct OptM {
    pub m: M,
    pub e: bool,
    pub _pad: [u8; 7],
}
const _: () = assert!(core::mem::size_of::<M>() == L::Mixed_SIZE && L::Mixed_m_type == 0);
const _: () = assert!(core::mem::size_of::<OptM>() == 32 && core::mem::offset_of!(OptM, e) == 24);

#[inline]
pub(crate) unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    (p.add(off) as *const T).read()
}
#[inline]
pub(crate) unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    (p.add(off) as *mut T).write(v)
}
#[inline]
pub(crate) unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    let vt: *const u8 = rd(obj, 0);
    rd(vt, slot)
}
#[inline]
unsafe fn vt(table: *const [*const u8; 0], off: usize) -> *const u8 {
    table.cast::<u8>().add(off)
}
pub(crate) unsafe fn operator_delete_sized(p: *mut u8, n: usize) {
    operator_delete(p, n)
}

extern "C" {
    #[link_name = "_ZTVN5realm18CollectionBaseImplINS_7SetBaseEEE"]
    static CBI_SET_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19ObjCollectionParentE"]
    static OCP_VTABLE: [*const u8; 0];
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
    // The vtables of the `Set<T>` the set factory builds.
    #[link_name = "_ZTVN5realm3SetIlEE"]
    static SET_L: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetIbEE"]
    static SET_B: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetIfEE"]
    static SET_F: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetIdEE"]
    static SET_D: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_9TimestampEEE"]
    static SET_TS: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_8ObjectIdEEE"]
    static SET_OID: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_10Decimal128EEE"]
    static SET_DEC: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_4UUIDEEE"]
    static SET_UUID: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_7ObjLinkEEE"]
    static SET_LINK: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetISt8optionalIlEEE"]
    static SET_OL: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetISt8optionalIbEEE"]
    static SET_OB: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetISt8optionalIfEEE"]
    static SET_OF: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetISt8optionalIdEEE"]
    static SET_OD: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetISt8optionalINS_8ObjectIdEEEE"]
    static SET_OOID: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetISt8optionalINS_4UUIDEEEE"]
    static SET_OUUID: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_10StringDataEEE"]
    static SET_STRING: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_10BinaryDataEEE"]
    static SET_BINARY: [*const u8; 0];
}

extern "C" {
    fn strcmp(a: *const u8, b: *const u8) -> i32;
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
}
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    fn alloc_content_version(a: *mut u8) -> u64;
}

// Lst<T>(ColKey) for the element types that create_collection<LstBase>
// builds out of line.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm3LstIlEC1ENS_6ColKeyE"]
    fn lst_l(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstIbEC1ENS_6ColKeyE"]
    fn lst_b(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstIfEC1ENS_6ColKeyE"]
    fn lst_f(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstIdEC1ENS_6ColKeyE"]
    fn lst_d(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstISt8optionalIlEEC1ENS_6ColKeyE"]
    fn lst_ol(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstISt8optionalIbEEC1ENS_6ColKeyE"]
    fn lst_ob(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstISt8optionalIfEEC1ENS_6ColKeyE"]
    fn lst_of(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstISt8optionalIdEEC1ENS_6ColKeyE"]
    fn lst_od(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstINS_10StringDataEEC1ENS_6ColKeyE"]
    fn lst_string(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstINS_10BinaryDataEEC1ENS_6ColKeyE"]
    fn lst_binary(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstINS_9TimestampEEC1ENS_6ColKeyE"]
    fn lst_ts(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstINS_10Decimal128EEC1ENS_6ColKeyE"]
    fn lst_dec(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstINS_8ObjectIdEEC1ENS_6ColKeyE"]
    fn lst_oid(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstISt8optionalINS_8ObjectIdEEEC1ENS_6ColKeyE"]
    fn lst_ooid(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstINS_4UUIDEEC1ENS_6ColKeyE"]
    fn lst_uuid(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstISt8optionalINS_4UUIDEEEC1ENS_6ColKeyE"]
    fn lst_ouuid(p: *mut u8, col: i64);
    #[link_name = "_ZN5realm3LstINS_7ObjLinkEEC1ENS_6ColKeyE"]
    fn lst_link(p: *mut u8, col: i64);
}

// ---------------------------------------------------------------------------
// ColKey

const COL_ATTR_LIST: i64 = 1 << 27;
const COL_ATTR_DICTIONARY: i64 = 1 << 28;
const COL_ATTR_SET: i64 = 1 << 29;
const COL_NULLABLE: i64 = 1 << 26;
const COL_NULL: i64 = L::ColKey_null_value;
const _: () = assert!(COL_NULL == i64::MAX);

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

#[inline]
fn col_type(col: i64) -> i64 {
    (col >> 16) & 0x3f
}

// ---------------------------------------------------------------------------
// Exceptions

/// `throw InvalidColumnKey()`
#[cold]
pub(crate) unsafe fn throw_invalid_column_key() -> ! {
    use crate::link_translator as lt;
    let e = PendingException::new(L::InvalidArgument_SIZE);
    let msg = b"Invalid column key";
    lt::invalid_argument_c1(e.ptr(), crate::error_codes::code::InvalidProperty, msg.len(), msg.as_ptr());
    wr(e.ptr(), 0, vt(&raw const lt::INVALID_COLUMN_KEY_VTABLE, 0x10));
    e.throw(&raw const lt::TI_INVALID_COLUMN_KEY, lt::invalid_column_key_d1)
}

/// `throw LogicError(ErrorCodes::LimitExceeded, "Max nesting level reached")`
#[cold]
unsafe fn throw_max_nesting() -> ! {
    use crate::exceptions::LogicError;
    let pe = PendingException::new(L::Exception_SIZE);
    let msg = b"Max nesting level reached";
    crate::exceptions::logic_error_c1(pe.ptr(), crate::error_codes::code::LimitExceeded, msg.len(), msg.as_ptr());
    pe.throw(LogicError::TI.as_ptr().cast(), logic_error_d1)
}
unsafe extern "C" fn logic_error_d1(this: *mut u8) {
    crate::exceptions::LogicError::d1(this)
}

/// `CollectionBaseImpl<SetBase>::check_alloc()`: `Allocator not set`.
pub(crate) unsafe fn check_alloc(alloc: *mut u8) {
    if alloc.is_null() {
        crate::cluster_tree::throw_stale_accessor(b"Allocator not set");
    }
}

// ---------------------------------------------------------------------------
// PathElement / Path / StablePath

const PE_SIZE: usize = 40;
const PE_TYPE: usize = 0x20;
const _: () = assert!(L::PathElement_SIZE == PE_SIZE);

/// The inline `ostr << PathElement` body, on the stream `os`.
unsafe fn insert_path_element(os: *mut Ostream, e: *const u8) {
    match rd::<u32>(e, PE_TYPE) {
        // index
        2 => {
            let ndx: usize = rd(e, 0);
            if ndx == 0 {
                ostream_insert(os, b"FIRST".as_ptr(), 5);
            } else if ndx == usize::MAX {
                ostream_insert(os, b"LAST".as_ptr(), 4);
            } else {
                ostream_insert_ulong(os, ndx as u64);
            }
        }
        // column: operator<<(ostream&, ColKey)
        0 => {
            let col: i64 = rd(e, 0);
            ostream_insert(os, b"ColKey(".as_ptr(), 7);
            let r = ostream_insert_long(os, col);
            ostream_insert(r, b")".as_ptr(), 1);
        }
        // key
        1 => {
            ostream_insert(os, b"'".as_ptr(), 1);
            let r = ostream_insert(os, rd(e, 0), rd::<isize>(e, 8));
            ostream_insert(r, b"'".as_ptr(), 1);
        }
        // all
        3 => {
            insert_char(os, b'*');
        }
        _ => {}
    }
}

/// `std::ostream& operator<<(std::ostream&, const PathElement&)`
#[export_name = "_ZN5realmlsERSoRKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn ostream_path_element(os: *mut u8, e: *const u8) -> *mut u8 {
    insert_path_element(os, e);
    os
}

/// `std::ostream& operator<<(std::ostream&, const Path&)`
#[export_name = "_ZN5realmlsERSoRKSt6vectorINS_11PathElementESaIS2_EE"]
pub unsafe extern "C-unwind" fn ostream_path(os: *mut u8, path: *const u8) -> *mut u8 {
    let mut e: *const u8 = rd(path, 0);
    let end: *const u8 = rd(path, 8);
    while e != end {
        let r = insert_char(os, b'[');
        insert_path_element(r, e);
        insert_char(r, b']');
        e = e.add(PE_SIZE);
    }
    os
}

/// `bool StablePath::is_prefix_of(const StablePath&) const noexcept`:
/// `StableIndex` equality compares the 16-bit index when the first byte is
/// set, the 32-bit salt otherwise.
#[export_name = "_ZNK5realm10StablePath12is_prefix_ofERKS0_"]
pub unsafe extern "C" fn stable_path_is_prefix_of(this: *const u8, other: *const u8) -> bool {
    let mut a: *const u8 = rd(this, 0);
    let a_end: *const u8 = rd(this, 8);
    let mut b: *const u8 = rd(other, 0);
    let b_end: *const u8 = rd(other, 8);
    if (a_end as usize - a as usize) > (b_end as usize - b as usize) {
        return false;
    }
    while a != a_end {
        let eq = if rd::<u8>(a, 0) != 0 { rd::<u16>(a, 2) == rd::<u16>(b, 2) } else { rd::<i32>(a, 4) == rd::<i32>(b, 4) };
        if !eq {
            return false;
        }
        a = a.add(8);
        b = b.add(8);
    }
    true
}

// ---------------------------------------------------------------------------
// CollectionParent

/// `CollectionParent::~CollectionParent()`: the `enable_shared_from_this`
/// weak reference is released.
#[export_name = "_ZN5realm16CollectionParentD2Ev"]
pub unsafe extern "C-unwind" fn collection_parent_d2(this: *mut u8) {
    wr(this, 0, vt(&raw const CP_VTABLE, 0x10));
    let cb: *mut u8 = rd(this, 0x10);
    if !cb.is_null() {
        sp_weak_release(cb);
    }
}

/// `_Sp_counted_base::_M_weak_release()`
unsafe fn sp_weak_release(cb: *mut u8) {
    let weak = &*(cb.add(0xc) as *const core::sync::atomic::AtomicI32);
    if weak.fetch_sub(1, core::sync::atomic::Ordering::AcqRel) == 1 {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(cb, 0x18));
        f(cb);
    }
}

/// `void CollectionParent::check_level() const`
#[export_name = "_ZNK5realm16CollectionParent11check_levelEv"]
pub unsafe extern "C-unwind" fn check_level(this: *const u8) {
    if rd::<u8>(this, L::CollectionParent_m_level) as usize + 1 > 100 {
        throw_max_nesting();
    }
}

/// `std::mt19937`
#[repr(C)]
pub struct Mt {
    x: [u64; 624],
    p: usize,
}
const _: () = assert!(core::mem::size_of::<Mt>() == 0x1388);

const fn mt_seeded(seed: u64) -> Mt {
    let mut x = [0u64; 624];
    x[0] = seed;
    let mut i = 1;
    while i < 624 {
        let prev = x[i - 1];
        x[i] = (1812433253u64.wrapping_mul(prev ^ (prev >> 30)).wrapping_add(i as u64)) & 0xffff_ffff;
        i += 1;
    }
    Mt { x, p: 624 }
}

/// `std::mersenne_twister_engine<uint_fast32_t, ...>::_M_gen_rand()`
#[export_name = "_ZNSt23mersenne_twister_engineImLm32ELm624ELm397ELm31ELm2567483615ELm11ELm4294967295ELm7ELm2636928640ELm15ELm4022730752ELm18ELm1812433253EE11_M_gen_randEv"]
pub unsafe extern "C" fn mt_gen_rand(this: *mut Mt) {
    const N: usize = 624;
    const M: usize = 397;
    const UPPER: u64 = !0u64 << 31;
    const LOWER: u64 = !UPPER;
    const A: u64 = 0x9908_b0df;
    let x = &mut (*this).x;
    let mut k = 0;
    while k < N - M {
        let y = (x[k] & UPPER) | (x[k + 1] & LOWER);
        x[k] = x[k + M] ^ (y >> 1) ^ if y & 1 != 0 { A } else { 0 };
        k += 1;
    }
    while k < N - 1 {
        let y = (x[k] & UPPER) | (x[k + 1] & LOWER);
        x[k] = x[k + M - N] ^ (y >> 1) ^ if y & 1 != 0 { A } else { 0 };
        k += 1;
    }
    let y = (x[N - 1] & UPPER) | (x[0] & LOWER);
    x[N - 1] = x[M - 1] ^ (y >> 1) ^ if y & 1 != 0 { A } else { 0 };
    (*this).p = 0;
}

unsafe fn mt_next(g: *mut Mt) -> u64 {
    if (*g).p >= 624 {
        mt_gen_rand(g);
    }
    let mut z = (*g).x[(*g).p];
    (*g).p += 1;
    z ^= (z >> 11) & 0xffff_ffff;
    z ^= (z << 7) & 0x9d2c_5680;
    z ^= (z << 15) & 0xefc6_0000;
    z ^= z >> 18;
    z
}

/// The function-local statics of `generate_key`: the engine (its default
/// seed, 5489, is applied at compile time; the oracle's guarded first-call
/// initialisation produces the same state) and the mutex.
static mut GEN32: Mt = mt_seeded(5489);
static mut GEN_MUTEX: [u64; 5] = [0; 5];
const _: () = assert!(core::mem::size_of::<[u64; 5]>() == 40);

/// `int64_t CollectionParent::generate_key(size_t sz)`
#[export_name = "_ZN5realm16CollectionParent12generate_keyEm"]
pub unsafe extern "C-unwind" fn generate_key(sz: usize) -> i64 {
    let m = (&raw mut GEN_MUTEX).cast::<u8>();
    let r = pthread_mutex_lock(m);
    if r != 0 {
        throw_system_error(r);
    }
    let g = &raw mut GEN32;
    let key = loop {
        let v = mt_next(g);
        let key = if sz < 0x10 {
            v as i8 as i64
        } else if sz < 0x1000 {
            v as i16 as i64
        } else {
            v as i32 as i64
        };
        if key != 0 {
            break key;
        }
    };
    pthread_mutex_unlock(m);
    key
}

const SET_KEY_FUN: &str = "_ZZN5realm4util11FunctionRefIFvPNS_13BPlusTreeNodeEmEEC4IRZNKS_14BPlusTreeMixed7set_keyEmlEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESC_S3_m";

/// The `FunctionRef` trampoline of `BPlusTreeMixed::set_key`'s lambda
/// (`[key]`): `LeafNode::set_key(ndx, key)`, the `ArrayMixed` base at +0x10.
#[export_name = "_ZZN5realm4util11FunctionRefIFvPNS_13BPlusTreeNodeEmEEC4IRZNKS_14BPlusTreeMixed7set_keyEmlEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESC_S3_m"]
pub unsafe extern "C-unwind" fn set_key_fun(obj: *mut u8, node: *mut u8, ndx: usize) {
    crate::array_mixed::set_key(node.add(0x10), ndx, rd(obj, 0))
}
const _: () = assert!(SET_KEY_FUN.len() > 0);

/// `void CollectionParent::set_key(BPlusTreeMixed& tree, size_t index)`
#[export_name = "_ZN5realm16CollectionParent7set_keyERNS_14BPlusTreeMixedEm"]
pub unsafe extern "C-unwind" fn set_key(tree: *mut u8, index: usize) {
    let mut key = generate_key(rd(tree, L::BPlusTreeBase_m_size));
    while crate::dictionary::tree::mixed_find_key(tree, key) != usize::MAX {
        key += 1;
    }
    // BPlusTreeMixed::set_key(index, key): m_root->bptree_access(n, func)
    let mut lambda = key;
    let root: *mut u8 = rd(tree, L::BPlusTreeBase_m_root);
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, *mut u8, *const u8) =
        core::mem::transmute(vfn(root, BPTREE_ACCESS_VSLOT));
    f(root, index, (&raw mut lambda).cast(), set_key_fun as *const u8);
}
const BPTREE_ACCESS_VSLOT: usize = 0x58;

// ---------------------------------------------------------------------------
// The collection factories

/// `check_column_type<Mixed>(ColKey)`
#[export_name = "_ZN5realm17check_column_typeINS_5MixedEEEvNS_6ColKeyE"]
pub unsafe extern "C-unwind" fn check_column_type_mixed(col: i64) {
    if col != COL_NULL && col_type(col) != CT_MIXED {
        throw_invalid_column_key();
    }
}

/// `check_column_type<ObjKey>(ColKey)`
#[export_name = "_ZN5realm17check_column_typeINS_6ObjKeyEEEvNS_6ColKeyE"]
pub unsafe extern "C-unwind" fn check_column_type_objkey(col: i64) {
    if col != COL_NULL && !(col & (COL_ATTR_LIST | COL_ATTR_SET) != 0 && col_type(col) == CT_LINK) {
        let e = PendingException::new(L::InvalidArgument_SIZE);
        let msg = b"Property not a list or set";
        crate::link_translator::invalid_argument_c1(e.ptr(), crate::error_codes::code::TypeMismatch, msg.len(), msg.as_ptr());
        e.throw(&raw const crate::link_translator::TI_INVALID_ARGUMENT, crate::link_translator::invalid_argument_d1)
    }
}

/// Frees a half-built heap object if the code after it unwinds.
struct FreeOnUnwind(*mut u8, usize);
impl Drop for FreeOnUnwind {
    fn drop(&mut self) {
        unsafe { operator_delete(self.0, self.1) }
    }
}

/// `std::make_unique<Set<T>>(col_key)` with the inlined constructor: the
/// stores, then `col_key.is_set()` and `check_column_type<T>`. When either
/// throws, the base is destroyed and the storage freed.
unsafe fn new_set(vtable: *const [*const u8; 0], col: i64, ct: i64) -> *mut u8 {
    let p = operator_new(set_t::SET_SIZE);
    core::ptr::write_bytes(p, 0, set_t::SET_SIZE);
    crate::link_translator::set_init_at(p, vtable, col);
    let g = FreeOnUnwind(p, set_t::SET_SIZE);
    struct Base(*mut u8);
    impl Drop for Base {
        fn drop(&mut self) {
            unsafe { set_t::cbi_set_d2(self.0) }
        }
    }
    let base = Base(p);
    if col & COL_ATTR_SET == 0 {
        crate::link_translator::throw_property_not_a_set();
    }
    if ct == CT_MIXED {
        check_column_type_mixed(col);
    } else if col != COL_NULL && col_type(col) != ct {
        throw_invalid_column_key();
    }
    core::mem::forget(base);
    core::mem::forget(g);
    p
}

/// `std::make_unique<LnkSet>(col_key)`
unsafe fn new_lnkset(col: i64) -> *mut u8 {
    use crate::link_translator as lt;
    const SIZE: usize = 0xf0;
    const LS_SET: usize = 0x30;
    let p = operator_new(SIZE);
    core::ptr::write_bytes(p, 0, SIZE);
    wr(p, 0, vt(&raw const lt::LNKSET_VTABLE, 0x10));
    wr(p, 0x10, vt(&raw const lt::LNKSET_VTABLE, 0x1b0));
    let s = p.add(LS_SET);
    lt::set_init_at(s, &raw const lt::SET_OBJKEY_VTABLE, col);
    let g = FreeOnUnwind(p, SIZE);
    struct Base(*mut u8);
    impl Drop for Base {
        fn drop(&mut self) {
            // ~Set<ObjKey> m_set's base, then ~ObjCollectionBase<SetBase>.
            unsafe {
                set_t::cbi_set_d2(self.0.add(LS_SET));
                lt::ocb_set_d2(self.0);
            }
        }
    }
    let base = Base(p);
    if col & COL_ATTR_SET == 0 {
        lt::throw_property_not_a_set();
    }
    check_column_type_objkey(rd(s, set_t::COL_KEY));
    core::mem::forget(base);
    core::mem::forget(g);
    p
}

/// `std::unique_ptr<SetBase> create_collection<SetBase, Set, LnkSet>(ColKey, uint8_t)`
#[export_name = "_ZN5realm17create_collectionINS_7SetBaseENS_3SetENS_6LnkSetEEESt10unique_ptrIT_St14default_deleteIS5_EENS_6ColKeyEh"]
pub unsafe extern "C-unwind" fn create_collection_set(ret: *mut *mut u8, col: i64, _level: u32) -> *mut *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let _level: u8 = _level as u8;
    let nullable = col & COL_NULLABLE != 0;
    let lt_mixed = &raw const crate::link_translator::SET_MIXED_VTABLE;
    let (vtable, ct) = match col_type(col) {
        CT_INT => (if nullable { &raw const SET_OL } else { &raw const SET_L }, CT_INT),
        CT_BOOL => (if nullable { &raw const SET_OB } else { &raw const SET_B }, CT_BOOL),
        CT_FLOAT => (if nullable { &raw const SET_OF } else { &raw const SET_F }, CT_FLOAT),
        CT_DOUBLE => (if nullable { &raw const SET_OD } else { &raw const SET_D }, CT_DOUBLE),
        CT_STRING => (&raw const SET_STRING, CT_STRING),
        CT_BINARY => (&raw const SET_BINARY, CT_BINARY),
        CT_TIMESTAMP => (&raw const SET_TS, CT_TIMESTAMP),
        CT_DECIMAL => (&raw const SET_DEC, CT_DECIMAL),
        CT_OBJECTID => (if nullable { &raw const SET_OOID } else { &raw const SET_OID }, CT_OBJECTID),
        CT_UUID => (if nullable { &raw const SET_OUUID } else { &raw const SET_UUID }, CT_UUID),
        CT_TYPEDLINK => (&raw const SET_LINK, CT_TYPEDLINK),
        // Set<Mixed>(col_key, level + 1): the level is not stored by sets.
        CT_MIXED => (lt_mixed, CT_MIXED),
        CT_LINK => {
            *ret = new_lnkset(col);
            return ret;
        }
        _ => unsupported_column_type(),
    };
    *ret = new_set(vtable, col, ct);
    ret
}

#[cold]
unsafe fn unsupported_column_type() -> ! {
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/collection_parent.cpp\0");
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unsupported column type.\0".as_ptr(), FILE.as_ptr(), 127, &mut empty)
}

/// `std::make_unique<Lst<T>>(col_key)` for an out-of-line constructor.
unsafe fn new_lst(ctor: unsafe extern "C-unwind" fn(*mut u8, i64), col: i64) -> *mut u8 {
    const SIZE: usize = 0xc0;
    let p = operator_new(SIZE);
    let g = FreeOnUnwind(p, SIZE);
    ctor(p, col);
    core::mem::forget(g);
    p
}

/// `std::unique_ptr<LstBase> create_collection<LstBase, Lst, LnkLst>(ColKey, uint8_t)`
#[export_name = "_ZN5realm17create_collectionINS_7LstBaseENS_3LstENS_6LnkLstEEESt10unique_ptrIT_St14default_deleteIS5_EENS_6ColKeyEh"]
pub unsafe extern "C-unwind" fn create_collection_lst(ret: *mut *mut u8, col: i64, level: u32) -> *mut *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let level: u8 = level as u8;
    let nullable = col & COL_NULLABLE != 0;
    let p = match col_type(col) {
        CT_INT => new_lst(if nullable { lst_ol } else { lst_l }, col),
        CT_BOOL => new_lst(if nullable { lst_ob } else { lst_b }, col),
        CT_FLOAT => new_lst(if nullable { lst_of } else { lst_f }, col),
        CT_DOUBLE => new_lst(if nullable { lst_od } else { lst_d }, col),
        CT_STRING => new_lst(lst_string, col),
        CT_BINARY => new_lst(lst_binary, col),
        CT_TIMESTAMP => new_lst(lst_ts, col),
        CT_DECIMAL => new_lst(lst_dec, col),
        CT_OBJECTID => new_lst(if nullable { lst_ooid } else { lst_oid }, col),
        CT_UUID => new_lst(if nullable { lst_ouuid } else { lst_uuid }, col),
        CT_TYPEDLINK => new_lst(lst_link, col),
        CT_MIXED => {
            // Lst<Mixed>(col_key, level + 1), inlined.
            const SIZE: usize = 0xe0;
            const LEVEL: usize = 0xd0;
            let p = operator_new(SIZE);
            core::ptr::write_bytes(p, 0, SIZE);
            let g = FreeOnUnwind(p, SIZE);
            crate::link_translator::lst_mixed_init_colkey(p, col);
            wr::<u8>(p, LEVEL, level.wrapping_add(1));
            core::mem::forget(g);
            p
        }
        CT_LINK => {
            // LnkLst(col_key): the base, then Lst<ObjKey> m_list(col_key).
            use crate::link_translator as lt;
            const SIZE: usize = 0xe8;
            const LL_LIST: usize = 0x28;
            let p = operator_new(SIZE);
            core::ptr::write_bytes(p, 0, SIZE);
            wr(p, 0, vt(&raw const lt::LNKLST_VTABLE, 0x10));
            wr(p, 8, vt(&raw const lt::LNKLST_VTABLE, 0x1d8));
            let g = FreeOnUnwind(p, SIZE);
            struct Base(*mut u8);
            impl Drop for Base {
                fn drop(&mut self) {
                    unsafe { lt::realm_rs_lt_ocb_lst_d2(self.0) }
                }
            }
            let base = Base(p);
            lt::lst_objkey_c1(p.add(LL_LIST), col);
            core::mem::forget(base);
            core::mem::forget(g);
            p
        }
        _ => unsupported_column_type(),
    };
    *ret = p;
    ret
}

/// `LstBasePtr CollectionParent::get_listbase_ptr(ColKey, uint8_t)`
#[export_name = "_ZN5realm16CollectionParent16get_listbase_ptrENS_6ColKeyEh"]
pub unsafe extern "C-unwind" fn get_listbase_ptr(ret: *mut *mut u8, col: i64, level: u32) -> *mut *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let level: u8 = level as u8;
    create_collection_lst(ret, col, level.into())
}

/// `SetBasePtr CollectionParent::get_setbase_ptr(ColKey, uint8_t)`
#[export_name = "_ZN5realm16CollectionParent15get_setbase_ptrENS_6ColKeyEh"]
pub unsafe extern "C-unwind" fn get_setbase_ptr(ret: *mut *mut u8, col: i64, level: u32) -> *mut *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let level: u8 = level as u8;
    create_collection_set(ret, col, level.into())
}

/// The control block of `shared_ptr<T>(unique_ptr<T>&&)`: use and weak
/// counts both 1.
pub(crate) const SP_DELETER_SIZE: usize = 0x18;
pub(crate) unsafe fn new_sp_deleter(sp_vtable: *const u8, p: *mut u8) -> *mut u8 {
    let cb = operator_new(SP_DELETER_SIZE);
    wr(cb, 0, sp_vtable.add(0x10));
    wr::<u64>(cb, 8, 0x0000_0001_0000_0001);
    wr(cb, 0x10, p);
    cb
}

/// `CollectionBasePtr CollectionParent::get_collection_ptr(ColKey, uint8_t)`
#[export_name = "_ZN5realm16CollectionParent18get_collection_ptrENS_6ColKeyEh"]
pub unsafe extern "C-unwind" fn get_collection_ptr(ret: *mut [*mut u8; 2], col: i64, level: u32) -> *mut [*mut u8; 2] {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let level: u8 = level as u8;
    let made = if col & COL_ATTR_LIST != 0 {
        let mut p = core::ptr::null_mut();
        create_collection_lst(&mut p, col, level.into());
        Some((p, (&raw const SP_LSTBASE_VTABLE).cast::<u8>()))
    } else if col & COL_ATTR_SET != 0 {
        let mut p = core::ptr::null_mut();
        create_collection_set(&mut p, col, level.into());
        Some((p, (&raw const SP_SETBASE_VTABLE).cast::<u8>()))
    } else {
        None
    };
    if let Some((p, spvt)) = made {
        (*ret)[0] = p;
        (*ret)[1] = core::ptr::null_mut();
        if !p.is_null() {
            // If the control block cannot be allocated the collection is
            // deleted through its virtual destructor.
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    unsafe {
                        let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(self.0, 8));
                        d0(self.0)
                    }
                }
            }
            let g = G(p);
            let cb = new_sp_deleter(spvt, p);
            core::mem::forget(g);
            (*ret)[1] = cb;
        }
        return ret;
    }
    if col & COL_ATTR_DICTIONARY != 0 {
        // std::make_unique<Dictionary>(col_key, level + 1), then the
        // shared_ptr and its enable_shared_from_this<CollectionParent> hookup.
        const SIZE: usize = L::Dictionary_SIZE;
        const CP: usize = 0xb8;
        let d = operator_new(SIZE);
        {
            let g = FreeOnUnwind(d, SIZE);
            crate::dictionary::ctor_colkey(d, col, level.wrapping_add(1).into());
            core::mem::forget(g);
        }
        (*ret)[0] = d;
        (*ret)[1] = core::ptr::null_mut();
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                unsafe { crate::dictionary::d0(self.0) }
            }
        }
        let g = G(d);
        let cb = new_sp_deleter((&raw const SP_DICTIONARY_VTABLE).cast(), d);
        core::mem::forget(g);
        (*ret)[1] = cb;
        // _M_enable_shared_from_this_with: only if the weak_ptr has expired.
        let old: *mut u8 = rd(d, CP + 0x10);
        if old.is_null() || rd::<i32>(old, 8) == 0 {
            wr(d, CP + 8, d.add(CP));
            let weak = &*(cb.add(0xc) as *const core::sync::atomic::AtomicI32);
            weak.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            if !old.is_null() {
                sp_weak_release(old);
            }
            wr(d, CP + 0x10, cb);
        }
        return ret;
    }
    (*ret)[0] = core::ptr::null_mut();
    (*ret)[1] = core::ptr::null_mut();
    ret
}
const _: () = assert!(L::Dictionary_SIZE == 0xf8);

// ---------------------------------------------------------------------------
// _Sp_counted_deleter<SetBase*|LstBase*|Dictionary*>

/// `_M_get_deleter(const std::type_info&)`: the `default_delete` is at +0x10.
pub(crate) unsafe fn sp_get_deleter(this: *mut u8, ti: *const u8, dd_name: *const u8) -> *mut u8 {
    let name: *const u8 = rd(ti, 8);
    if name == dd_name {
        return this.add(0x10);
    }
    if *name == b'*' {
        return core::ptr::null_mut();
    }
    if strcmp(name, dd_name) == 0 {
        this.add(0x10)
    } else {
        core::ptr::null_mut()
    }
}

macro_rules! sp_base {
    ($dispose:literal, $destroy:literal, $get:literal, $d1:literal, $d0:literal, $dd:ident, $virtual:expr) => {
        const _: () = {
            #[export_name = $dispose]
            unsafe extern "C-unwind" fn dispose(this: *mut u8) {
                let p: *mut u8 = rd(this, 0x10);
                if !p.is_null() {
                    let f: unsafe fn(*mut u8) = $virtual;
                    f(p)
                }
            }
            #[export_name = $destroy]
            unsafe extern "C-unwind" fn destroy(this: *mut u8) {
                operator_delete(this, SP_DELETER_SIZE)
            }
            #[export_name = $get]
            unsafe extern "C-unwind" fn get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
                sp_get_deleter(this, ti, (&raw const $dd).cast())
            }
            #[export_name = $d1]
            unsafe extern "C-unwind" fn d1(_this: *mut u8) {}
            #[export_name = $d0]
            unsafe extern "C-unwind" fn d0(this: *mut u8) {
                operator_delete(this, SP_DELETER_SIZE)
            }
        };
    };
}

unsafe fn delete_virtual(p: *mut u8) {
    let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(p, 8));
    d0(p)
}
unsafe fn delete_dictionary(p: *mut u8) {
    crate::dictionary::d0(p)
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

/// `UpdateStatus CollectionBaseImpl<SetBase>::get_update_status() const`
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7SetBaseEE17get_update_statusEv"]
pub unsafe extern "C-unwind" fn cbi_get_update_status(this: *mut u8) -> i32 {
    let p: *mut u8 = rd(this, set_t::PARENT);
    if p.is_null() {
        return set_t::DETACHED;
    }
    let f: unsafe extern "C-unwind" fn(*mut u8) -> i32 =
        core::mem::transmute(vfn(p, L::CollectionParent_update_if_needed_VSLOT));
    let status = f(p);
    if status == set_t::DETACHED {
        return set_t::DETACHED;
    }
    let cv = alloc_content_version(rd(this, set_t::ALLOC));
    let p: *mut u8 = rd(this, set_t::PARENT);
    let g: unsafe extern "C-unwind" fn(*mut u8) -> u32 =
        core::mem::transmute(vfn(p, L::CollectionParent_parent_version_VSLOT));
    let pv = g(p);
    if rd::<u64>(this, set_t::CONTENT_VERSION) != cv || rd::<u32>(this, set_t::PARENT_VERSION) != pv {
        wr(this, set_t::PARENT_VERSION, pv);
        wr(this, set_t::CONTENT_VERSION, cv);
        return set_t::UPDATED;
    }
    status
}

/// `bool CollectionBaseImpl<SetBase>::should_update() const`
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7SetBaseEE13should_updateEv"]
pub unsafe extern "C-unwind" fn cbi_should_update(this: *mut u8) -> bool {
    if rd::<*mut u8>(this, set_t::PARENT).is_null() {
        crate::cluster_tree::throw_stale_accessor(b"Collection has no owner");
    }
    let st = cbi_get_update_status(this);
    if st == set_t::DETACHED {
        crate::cluster_tree::throw_stale_accessor(b"Parent no longer exists");
    }
    st == set_t::UPDATED
}

/// `CollectionBaseImpl<SetBase>::CollectionBaseImpl(const CollectionBaseImpl&)`
#[export_name = "_ZN5realm18CollectionBaseImplINS_7SetBaseEEC2ERKS2_"]
pub unsafe extern "C-unwind" fn cbi_set_copy_c2(this: *mut u8, other: *const u8) {
    wr(this, 0, vt(&raw const CBI_SET_VTABLE, 0x10));
    wr(this, set_t::AP, vt(&raw const CBI_SET_VTABLE, 0x168));
    wr::<u64>(this, set_t::TREE, 0);
    // ObjCollectionParent m_obj_mem: the Obj copied, the CollectionParent
    // base (level only) rebuilt.
    core::ptr::copy_nonoverlapping(other.add(0x38), this.add(0x38), 0x3d);
    wr::<u64>(this, 0x20, 0);
    wr::<u64>(this, 0x28, 0);
    wr::<u8>(this, 0x30, rd(other, 0x30));
    wr(this, set_t::OCP, vt(&raw const OCP_VTABLE, 0x10));
    // std::shared_ptr<CollectionParent> m_col_parent
    let cp: *mut u8 = rd(other, set_t::COL_PARENT);
    let cb: *mut u8 = rd(other, set_t::COL_PARENT + 8);
    wr(this, set_t::COL_PARENT, cp);
    wr(this, set_t::COL_PARENT + 8, cb);
    if !cb.is_null() {
        let use_count = &*(cb.add(8) as *const core::sync::atomic::AtomicI32);
        use_count.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    wr::<u32>(this, set_t::PARENT_VERSION, 0);
    wr::<u64>(this, set_t::CONTENT_VERSION, 0);
    wr::<u64>(this, set_t::CONTENT_VERSION + 8, 0);
    wr::<u64>(this, set_t::INDEX, rd(other, set_t::INDEX));
    wr::<i64>(this, set_t::COL_KEY, rd(other, set_t::COL_KEY));
    wr::<u8>(this, set_t::NULLABLE, rd(other, set_t::NULLABLE));
    let parent = if cp.is_null() { this.add(set_t::OCP) } else { cp };
    wr(this, set_t::PARENT, parent);
    wr::<*mut u8>(this, set_t::ALLOC, rd(other, set_t::ALLOC));
}
crate::narrow_identity!(M);
