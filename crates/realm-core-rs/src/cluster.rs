//! Port of `realm/cluster.cpp`: `FieldValues`, `ClusterNode` (the non-virtual
//! members and `IteratorState`) and `Cluster`, the leaf of the object B+-tree.
//!
//! A cluster is a `HasRefs` array: slot 0 holds either the key array (general
//! form) or the tagged row count (compact form, keys `0..n`), slot `1 + i` the
//! ref of column leaf `i`. The column leaves are built on the Rust stack exactly
//! as `cluster.cpp` builds them (see `cluster/leaf.rs`).
//!
//! cluster.o is the first archive member to define the `Cluster` vtable and
//! typeinfo, `ClusterNode`'s typeinfo, `FieldValues`, the inline
//! `ClusterTree::get(ObjKey)` and every `Cluster` member; all are defined here.
//! Inline templates that cluster.o merely emitted first and that a later
//! unported member also emits (`ArrayTypedLink`, `BPlusTree<ObjLink>`,
//! `Lst<Mixed>`, the `ClusterKeyArray` vtable) are reached through weak GOT
//! thunks so that taking them never pulls cluster.o back in.

use crate::abi::array::{translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_unsigned as au;
use crate::cxx::{operator_new, PendingException};
use crate::db::{p_bytes, p_int, p_uint, LocalString, Printable};

mod dump;
pub(crate) mod leaf;

use leaf::{Kind, LeafBuf};

#[inline(always)]
pub(crate) unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off).cast_mut().cast()
}

// --- Layout (shared with cluster_tree.rs) -----------------------------------
const CLUSTER_SIZE: usize = 192;
const PARENT_BASE: usize = L::Cluster_ARRAYPARENT_BASE;
const M_TREE_TOP: usize = 0x70;
const M_KEYS: usize = L::ClusterNode_m_keys;
const M_OFFSET: usize = L::ClusterNode_m_offset;
const _: () = assert!(M_KEYS == 0x78 && M_OFFSET == 0xb8 && PARENT_BASE == 0x38 && L::Array_SIZE == M_TREE_TOP);
const CT_M_OWNER: usize = 0x10;
const CT_M_ROOT: usize = L::ClusterTree_m_root;
const VS_INIT: usize = 0x68;
const VS_TRY_GET: usize = 0xa0;
const VS_NODE_SIZE: usize = 0x48;

const ST_MEM: usize = L::ClusterNodeState_mem;
const ST_INDEX: usize = L::ClusterNodeState_index;
const ST_SPLIT_KEY: usize = 0;

const S_FIRST_COL_INDEX: usize = 1;
const CLUSTER_NODE_SIZE: usize = 256;
const NPOS: usize = usize::MAX;
const NULL_KEY: i64 = -1;
const COL_NULL: i64 = L::ColKey_null_value;
const TABLE_KEY_NULL: u32 = 0x7fff_ffff;

// ColumnType / attributes.
const CT_INT: u64 = 0;
const CT_BOOL: u64 = 1;
const CT_STRING: u64 = 2;
const CT_BINARY: u64 = 4;
const CT_MIXED: u64 = 6;
const CT_TIMESTAMP: u64 = 8;
const CT_FLOAT: u64 = 9;
const CT_DOUBLE: u64 = 10;
const CT_DECIMAL: u64 = 11;
const CT_LINK: u64 = 12;
const CT_BACKLINK: u64 = 14;
const CT_OBJECTID: u64 = 15;
const CT_TYPEDLINK: u64 = 16;
const CT_UUID: u64 = 17;
const ATTR_NULLABLE: u64 = 16;
const ATTR_LIST: u64 = 32;
const ATTR_DICTIONARY: u64 = 64;
const ATTR_COLLECTION: u64 = 128 + 64 + 32;
// Mixed::m_type is DataType + 1.
const MT_TYPEDLINK: u32 = 17;
const MT_LIST: u32 = 20;
const MT_DICTIONARY: u32 = 22;

const TABLE_TYPE_EMBEDDED: u8 = 1;
const TABLE_TYPE_ASYMMETRIC: u8 = 2;
const CASCADE_MODE_ALL: i32 = L::CascadeState_Mode_All;
const CASCADE_MODE_STRONG: i32 = L::CascadeState_Mode_Strong;
const CASCADE_MODE_NONE: i32 = 2;

#[inline]
fn col_idx(c: i64) -> usize {
    (c as u64 & 0xffff) as usize
}
#[inline]
fn col_type(c: i64) -> u64 {
    ((c as u64) >> 16) & 0x3f
}
#[inline]
fn col_attrs(c: i64) -> u64 {
    ((c as u64) >> 22) & 0xff
}

// --- Node accessors ------------------------------------------------------------
#[inline]
unsafe fn arr(c: *const u8) -> ArrayPtr {
    ArrayPtr(c.cast_mut())
}
#[inline]
unsafe fn keys(c: *const u8) -> *mut u8 {
    c.add(M_KEYS).cast_mut()
}
#[inline]
unsafe fn keys_arr(c: *const u8) -> ArrayPtr {
    ArrayPtr(keys(c))
}
#[inline]
unsafe fn keys_attached(c: *const u8) -> bool {
    keys_arr(c).is_attached()
}
/// `ClusterKeyArray::get(ndx)`
#[inline]
unsafe fn keys_get(c: *const u8, ndx: usize) -> u64 {
    if keys_attached(c) {
        au::get(keys(c), ndx)
    } else {
        ndx as u64
    }
}
#[inline]
unsafe fn offset_of(c: *const u8) -> u64 {
    *fld::<u64>(c, M_OFFSET)
}
#[inline]
unsafe fn tree_top(c: *const u8) -> *const u8 {
    *fld::<*const u8>(c, M_TREE_TOP)
}
/// `ClusterNode::get_owning_table()` → `m_tree_top.get_owning_table()` (`m_owner`).
#[inline]
unsafe fn owning_table(c: *const u8) -> *mut u8 {
    *fld::<*mut u8>(tree_top(c), CT_M_OWNER)
}
#[inline]
unsafe fn alloc_of(c: *const u8) -> *const u8 {
    arr(c).alloc_ptr()
}
#[inline]
unsafe fn as_parent(c: *const u8) -> *mut u8 {
    c.add(PARENT_BASE).cast_mut()
}
#[inline]
pub(crate) unsafe fn get_real_key(c: *const u8, ndx: usize) -> i64 {
    keys_get(c, ndx).wrapping_add(offset_of(c)) as i64
}
/// `ClusterNode::get_offset()`
#[inline]
pub(crate) unsafe fn cluster_offset(c: *const u8) -> u64 {
    offset_of(c)
}
/// `Cluster::lower_bound_key(RowKey key)`
pub(crate) unsafe fn lower_bound_key(c: *const u8, key: u64) -> usize {
    if keys_attached(c) {
        return au::lower_bound(keys(c), key);
    }
    let sz = compact_size(c);
    if key > sz as u64 {
        sz
    } else {
        key as usize
    }
}
/// `size_t(Array::get(0)) >> 1`
#[inline]
unsafe fn compact_size(c: *const u8) -> usize {
    (arr(c).get(0) as usize) >> 1
}
/// `Node::copy_on_write(size_t min_size)`
#[inline]
unsafe fn copy_on_write_min(a: ArrayPtr, min: usize) {
    if a.is_read_only() {
        crate::node::node_do_copy_on_write(a.0, min);
    }
}
/// `Cluster::node_size()` reached through the vtable, as `node_size()` is from
/// inside the class.
#[inline]
unsafe fn v_node_size(c: *const u8) -> usize {
    let vp = *(c as *const *const u8);
    let f: unsafe extern "C" fn(*const u8) -> usize = core::mem::transmute(*(vp.add(VS_NODE_SIZE) as *const *const ()));
    f(c)
}

/// `table->for_each_and_every_column(f)`: `m_leaf_ndx2colkey`, begin/end read once.
unsafe fn for_each_column(table: *const u8, mut f: impl FnMut(i64)) {
    let v = table.add(L::Table_m_leaf_ndx2colkey);
    let mut p = *fld::<*const i64>(v, 0);
    let end = *fld::<*const i64>(v, 8);
    while p != end {
        let c = *p;
        if c != COL_NULL {
            f(c);
        }
        p = p.add(1);
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TRef {
    ptr: *mut u8,
    ver: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct StrRet {
    data: *const u8,
    size: usize,
}
impl StrRet {
    unsafe fn bytes<'a>(self) -> &'a [u8] {
        if self.data.is_null() {
            &[]
        } else {
            core::slice::from_raw_parts(self.data, self.size)
        }
    }
}

const _: () = assert!(core::mem::size_of::<TRef>() == L::TableRef_SIZE);
const _: () = assert!(core::mem::size_of::<StrRet>() == L::StringData_SIZE);

/// An `Obj` (64 bytes, trivially destructible).
#[repr(C, align(8))]
pub(crate) struct ObjBuf(pub(crate) [u64; L::Obj_SIZE / 8]);
const _: () = assert!(core::mem::size_of::<ObjBuf>() == L::Obj_SIZE);
impl ObjBuf {
    fn new() -> Self {
        ObjBuf([0; L::Obj_SIZE / 8])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    /// `Obj::get_table()` → the `TableRef` at offset 0.
    unsafe fn table(&mut self) -> TRef {
        *fld::<TRef>(self.ptr(), L::Obj_m_table)
    }
    unsafe fn key(&mut self) -> i64 {
        *fld::<i64>(self.ptr(), L::Obj_m_key)
    }
}

extern "C" {
    #[link_name = "_ZN5realm5Array3getEPKcm"]
    fn array_get_from_header(header: *const u8, ndx: usize) -> i64;
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_c1(this: *mut u8, t_ptr: *mut u8, t_ver: u64, mem_addr: *mut u8, mem_ref: usize, key: i64, ndx: usize);
    #[link_name = "_ZN5realm3Obj12add_backlinkENS_6ColKeyENS_6ObjKeyE"]
    fn obj_add_backlink(this: *mut u8, col: i64, origin: i64);
    #[link_name = "_ZN5realm3Obj19remove_one_backlinkENS_6ColKeyENS_6ObjKeyE"]
    fn obj_remove_one_backlink(this: *mut u8, col: i64, origin: i64) -> bool;
    #[link_name = "_ZNK5realm3Obj13has_backlinksEb"]
    fn obj_has_backlinks(this: *const u8, only_strong: bool) -> bool;
    #[link_name = "_ZNK5realm3Obj15remove_backlinkENS_6ColKeyENS_7ObjLinkERNS_12CascadeStateE"]
    fn obj_remove_backlink(this: *const u8, col: i64, link_key: i64, link_table: u64, state: *mut u8);

    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(this: *const TRef) -> *mut u8;
    #[link_name = "_ZNK5realm5Table19get_opposite_columnENS_6ColKeyE"]
    fn table_get_opposite_column(this: *const u8, col: i64) -> i64;
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    fn table_get_opposite_table(this: *const u8, col: i64) -> TRef;
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(this: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5Table27find_or_add_backlink_columnENS_6ColKeyENS_8TableKeyE"]
    fn table_find_or_add_backlink_column(this: *mut u8, col: i64, tk: u32) -> i64;
    #[link_name = "_ZNK5realm5Table20find_backlink_columnENS_6ColKeyENS_8TableKeyE"]
    fn table_find_backlink_column(this: *const u8, col: i64, tk: u32) -> i64;
    #[link_name = "_ZNK5realm5Table8get_nameEv"]
    fn table_get_name(this: *const u8) -> StrRet;
    #[link_name = "_ZNK5realm5Table14get_class_nameEv"]
    fn table_get_class_name(this: *const u8) -> StrRet;
    #[link_name = "_ZNK5realm5Table12check_columnENS_6ColKeyE"]
    fn table_check_column(this: *const u8, col: i64);

    #[link_name = "_ZNK5realm5Group9get_tableENS_8TableKeyE"]
    fn group_get_table(this: *const u8, tk: u32) -> TRef;
    #[link_name = "_ZN5realm5Group10get_objectENS_7ObjLinkE"]
    fn group_get_object(ret: *mut u8, this: *mut u8, link_key: i64, link_table: u64) -> *mut u8;

    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZN5realm10DictionaryC1ERKNS_3ObjENS_6ColKeyE"]
    fn dictionary_c1(this: *mut u8, obj: *const u8, col: i64);
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZNK5realm10Dictionary16remove_backlinksERNS_12CascadeStateE"]
    pub(crate) fn dictionary_remove_backlinks(this: *const u8, state: *mut u8) -> bool;
    #[link_name = "_ZNK5realm3LstINS_5MixedEE16remove_backlinksERNS_12CascadeStateE"]
    pub(crate) fn lst_mixed_remove_backlinks(this: *const u8, state: *mut u8) -> bool;

    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_init_from_ref(this: *mut u8, r#ref: usize);
    #[link_name = "_ZN5realm9BPlusTreeINS_6ObjKeyEED1Ev"]
    fn bptree_objkey_d1(this: *mut u8);

    // Weak thunks (see the global_asm! below).
    fn realm_rs_cl_lst_mixed_c1(this: *mut u8, obj: *const u8, col: i64);
    fn realm_rs_cl_lst_mixed_d1(this: *mut u8);
    fn realm_rs_cl_bpt_objlink_d1(this: *mut u8);
    fn realm_rs_cl_bpt_objlink_get_uncached(this: *const u8, n: usize) -> ObjLinkRet;
}
extern "C" {
    fn realm_rs_cl_vt_typed_link() -> *const u8;
    fn realm_rs_cl_vt_bpt_objlink() -> *const u8;
    fn realm_rs_cl_vt_bpt_objlink_leaf() -> *const u8;
    pub(crate) fn realm_rs_cl_vt_cluster_key_array() -> *const u8;
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEEE"]
    static BPT_OBJKEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeE"]
    static BPT_OBJKEY_LEAF_VTABLE: [*const u8; 0];
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ObjLinkRet {
    key: i64,
    table: u64,
}
// ObjLink {ObjKey, TableKey (padded)}: 16 bytes in rax:rdx.
const _: () = assert!(core::mem::size_of::<ObjLinkRet>() == 16);

// Weak references to inline templates whose first archive definer is
// cluster.o but which later, unported members also emit.
core::arch::global_asm!(
    ".pushsection .text.realm_rs_cluster_thunks,\"ax\",@progbits",
    ".weak _ZN5realm14ArrayTypedLinkD1Ev",
    ".weak _ZTVN5realm14ArrayTypedLinkE",
    // set.rs calls this inline getter directly; keep the reference weak so it
    // binds to a linked member's copy instead of extracting cluster.o.
    ".hidden realm_rs_cl_lst_mixed_c1",
    ".globl realm_rs_cl_lst_mixed_c1",
    "realm_rs_cl_lst_mixed_c1:",
    "    movq _ZN5realm3LstINS_5MixedEEC1ERKNS_3ObjENS_6ColKeyE@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_cl_lst_mixed_d1",
    ".globl realm_rs_cl_lst_mixed_d1",
    "realm_rs_cl_lst_mixed_d1:",
    "    movq _ZN5realm3LstINS_5MixedEED1Ev@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_cl_bpt_objlink_d1",
    ".globl realm_rs_cl_bpt_objlink_d1",
    "realm_rs_cl_bpt_objlink_d1:",
    "    movq _ZN5realm9BPlusTreeINS_7ObjLinkEED1Ev@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_cl_typed_link_d1",
    ".globl realm_rs_cl_typed_link_d1",
    "realm_rs_cl_typed_link_d1:",
    "    movq _ZN5realm14ArrayTypedLinkD1Ev@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_cl_bpt_objlink_get_uncached",
    ".globl realm_rs_cl_bpt_objlink_get_uncached",
    "realm_rs_cl_bpt_objlink_get_uncached:",
    "    movq _ZNK5realm9BPlusTreeINS_7ObjLinkEE12get_uncachedEm@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_cl_vt_typed_link",
    ".globl realm_rs_cl_vt_typed_link",
    "realm_rs_cl_vt_typed_link:",
    "    movq _ZTVN5realm14ArrayTypedLinkE@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    ret",
    ".hidden realm_rs_cl_vt_bpt_objlink",
    ".globl realm_rs_cl_vt_bpt_objlink",
    "realm_rs_cl_vt_bpt_objlink:",
    "    movq _ZTVN5realm9BPlusTreeINS_7ObjLinkEEE@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    ret",
    ".hidden realm_rs_cl_vt_bpt_objlink_leaf",
    ".globl realm_rs_cl_vt_bpt_objlink_leaf",
    "realm_rs_cl_vt_bpt_objlink_leaf:",
    "    movq _ZTVN5realm9BPlusTreeINS_7ObjLinkEE8LeafNodeE@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    ret",
    ".hidden realm_rs_cl_vt_cluster_key_array",
    ".globl realm_rs_cl_vt_cluster_key_array",
    "realm_rs_cl_vt_cluster_key_array:",
    "    leaq _ZTVN5realm11ClusterNode15ClusterKeyArrayE(%rip), %rax",
    "    ret",
    ".popsection",
    options(att_syntax)
);

pub(crate) unsafe fn vt_typed_link() -> *const u8 {
    realm_rs_cl_vt_typed_link()
}
pub(crate) unsafe fn vt_bpt_objlink() -> (*const u8, *const u8) {
    (realm_rs_cl_vt_bpt_objlink(), realm_rs_cl_vt_bpt_objlink_leaf())
}

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

unsafe fn throw_logic_as(code: i32, msg: &[u8], vtable: *const u8, ti: *const u8, d1: unsafe extern "C" fn(*mut u8)) -> ! {
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    crate::exceptions::logic_error_c1(e, code, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = vtable.wrapping_add(16);
    pe.throw(ti, d1)
}
/// `throw KeyNotFound(util::format(fmt, args...))`
unsafe fn throw_key_not_found(fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    use crate::exceptions::KeyNotFound as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let mut msg = LocalString::format(fmt, args);
    let m = msg.bytes();
    throw_logic_as(crate::error_codes::code::KeyNotFound, m, T::VTABLE.as_ptr().cast(), T::TI.as_ptr().cast(), d1)
}
/// `throw IllegalOperation(msg)`
unsafe fn throw_illegal_operation(msg: &[u8]) -> ! {
    use crate::exceptions::IllegalOperation as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    throw_logic_as(crate::error_codes::code::IllegalOperation, msg, T::VTABLE.as_ptr().cast(), T::TI.as_ptr().cast(), d1)
}
/// `throw KeyAlreadyUsed(util::format(fmt, args...))` (an `Exception`, not a
/// `LogicError`).
unsafe fn throw_key_already_used(fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    use crate::exceptions::KeyAlreadyUsed as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let mut msg = LocalString::format(fmt, args);
    let m = msg.bytes();
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    crate::exceptions::exception_c1(e, crate::error_codes::code::KeyAlreadyUsed, m.len(), m.as_ptr());
    *(e as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(T::TI.as_ptr().cast(), d1)
}

const CLUSTER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/cluster.cpp\0");

#[cold]
unsafe fn unreachable_code(line: i64) -> ! {
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unreachable code\0".as_ptr(), CLUSTER_CPP.as_ptr(), line, &mut empty)
}

// ---------------------------------------------------------------------------
// std::vector helpers (libstdc++ growth policy)
// ---------------------------------------------------------------------------

/// `std::vector<T>` with `ES`-byte trivially copyable elements, viewed in place.
#[repr(C)]
pub(crate) struct RawVec {
    begin: *mut u8,
    end: *mut u8,
    cap: *mut u8,
}
const _: () = assert!(core::mem::size_of::<RawVec>() == L::StdVector_SIZE);
impl RawVec {
    pub(crate) unsafe fn len(&self, es: usize) -> usize {
        (self.end as usize - self.begin as usize) / es
    }
    /// `_M_check_len(1, ...)`
    unsafe fn grow_len(&self, es: usize) -> usize {
        let size = self.len(es);
        let max = (isize::MAX as usize) / es;
        if max - size < 1 {
            throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let len = size + core::cmp::max(size, 1);
        if len < size || len > max {
            max
        } else {
            len
        }
    }
    /// `insert(begin() + pos, value)` / `emplace_back` / `push_back`.
    pub(crate) unsafe fn insert_at(&mut self, es: usize, pos: usize, v: *const u8) {
        let size = self.len(es);
        if self.end != self.cap {
            if pos == size {
                core::ptr::copy_nonoverlapping(v, self.end, es);
                self.end = self.end.add(es);
            } else {
                // _M_insert_aux: construct the last element one further, shift, assign.
                let mut tmp = [0u8; 64];
                core::ptr::copy_nonoverlapping(v, tmp.as_mut_ptr(), es);
                core::ptr::copy_nonoverlapping(self.end.sub(es), self.end, es);
                self.end = self.end.add(es);
                let p = self.begin.add(pos * es);
                core::ptr::copy(p, p.add(es), (size - 1 - pos) * es);
                core::ptr::copy_nonoverlapping(tmp.as_ptr(), p, es);
            }
            return;
        }
        let len = self.grow_len(es);
        let new_start = operator_new(len * es);
        core::ptr::copy_nonoverlapping(v, new_start.add(pos * es), es);
        if pos != 0 {
            core::ptr::copy_nonoverlapping(self.begin, new_start, pos * es);
        }
        if size != pos {
            core::ptr::copy_nonoverlapping(self.begin.add(pos * es), new_start.add((pos + 1) * es), (size - pos) * es);
        }
        if !self.begin.is_null() {
            operator_delete(self.begin, self.cap as usize - self.begin as usize);
        }
        self.begin = new_start;
        self.end = new_start.add((size + 1) * es);
        self.cap = new_start.add(len * es);
    }
}

/// An owned `std::vector` built on the Rust stack.
struct OwnedVec(RawVec);
impl OwnedVec {
    fn new() -> Self {
        OwnedVec(RawVec { begin: core::ptr::null_mut(), end: core::ptr::null_mut(), cap: core::ptr::null_mut() })
    }
    /// `std::vector<T>{v}`
    unsafe fn one(v: &[u8]) -> Self {
        let p = operator_new(v.len());
        core::ptr::copy_nonoverlapping(v.as_ptr(), p, v.len());
        OwnedVec(RawVec { begin: p, end: p.add(v.len()), cap: p.add(v.len()) })
    }
    fn ptr(&self) -> *const u8 {
        (&self.0 as *const RawVec).cast()
    }
}
impl Drop for OwnedVec {
    fn drop(&mut self) {
        if !self.0.begin.is_null() {
            unsafe { operator_delete(self.0.begin, self.0.cap as usize - self.0.begin as usize) }
        }
    }
}

// ---------------------------------------------------------------------------
// FieldValues
// ---------------------------------------------------------------------------

const FV_SIZE: usize = 0x28;
const FV_MAX: usize = (isize::MAX as usize) / FV_SIZE;

type Fv = [u8; FV_SIZE];

#[inline]
fn fv_idx(v: &Fv) -> u32 {
    (u64::from_ne_bytes(v[..8].try_into().unwrap()) & 0xffff) as u32
}

/// `FieldValues(std::initializer_list<FieldValue>)`: copy, then `std::sort` by
/// column index when there is more than one value. The libstdc++ introsort is
/// mirrored step by step so that equal keys land where the C++ puts them.
unsafe fn field_values_construct(this: *mut u8, init: *const u8, n: usize) {
    let v = &mut *(this as *mut RawVec);
    v.begin = core::ptr::null_mut();
    v.end = core::ptr::null_mut();
    v.cap = core::ptr::null_mut();
    if n > FV_MAX {
        throw_length_error(c"cannot create std::vector larger than max_size()".as_ptr().cast());
    }
    if n != 0 {
        let p = operator_new(n * FV_SIZE);
        core::ptr::copy_nonoverlapping(init, p, n * FV_SIZE);
        v.begin = p;
        v.end = p.add(n * FV_SIZE);
        v.cap = v.end;
    }
    if n > 1 {
        let s = core::slice::from_raw_parts_mut(v.begin as *mut Fv, n);
        introsort::sort(s, |a, b| fv_idx(a) < fv_idx(b));
    }
}

/// `std::vector<FieldValue>::~vector()`: `FieldValue` is trivially
/// destructible, so only the storage is freed. The c_api object unit was the
/// first archive definer of this header instantiation.
///
/// # Safety
/// `this` is a live `std::vector<FieldValue>`, destroyed once.
#[export_name = "_ZNSt6vectorIN5realm10FieldValueESaIS1_EED2Ev"]
pub unsafe extern "C" fn field_values_d2(this: *mut u8) {
    // SAFETY: the caller passes a live std::vector<FieldValue>, whose layout
    // is RawVec {begin, end, cap}.
    let v = unsafe { &*(this as *const RawVec) };
    if !v.begin.is_null() {
        // SAFETY: begin..cap is the vector's own operator-new storage, freed once.
        unsafe { operator_delete(v.begin, v.cap as usize - v.begin as usize) };
    }
}
/// # Safety
/// As for [`field_values_d2`].
#[export_name = "_ZNSt6vectorIN5realm10FieldValueESaIS1_EED1Ev"]
pub unsafe extern "C" fn field_values_d1(this: *mut u8) {
    // SAFETY: same contract as field_values_d2, forwarded from the caller.
    unsafe { field_values_d2(this) }
}

#[export_name = "_ZN5realm11FieldValuesC1ESt16initializer_listINS_10FieldValueEE"]
pub unsafe extern "C-unwind" fn field_values_c1(this: *mut u8, init: *const u8, n: usize) {
    field_values_construct(this, init, n)
}
#[export_name = "_ZN5realm11FieldValuesC2ESt16initializer_listINS_10FieldValueEE"]
pub unsafe extern "C-unwind" fn field_values_c2(this: *mut u8, init: *const u8, n: usize) {
    field_values_construct(this, init, n)
}

/// `void FieldValues::insert(ColKey k, Mixed val, bool is_default)`
#[export_name = "_ZN5realm11FieldValues6insertENS_6ColKeyENS_5MixedEb"]
pub unsafe extern "C-unwind" fn field_values_insert(this: *mut u8, k: i64, val: Mixed, is_default: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default: bool = is_default as u8 != 0;
    let v = &mut *(this as *mut RawVec);
    let mut fv: Fv = [0; FV_SIZE];
    fv[..8].copy_from_slice(&k.to_ne_bytes());
    core::ptr::copy_nonoverlapping((&raw const val).cast::<u8>(), fv.as_mut_ptr().add(8), L::Mixed_SIZE);
    fv[0x20] = is_default as u8;
    let n = v.len(FV_SIZE);
    if n == 0 {
        v.insert_at(FV_SIZE, 0, fv.as_ptr());
        return;
    }
    let idx = (k as u64 & 0xffff) as u32;
    // std::lower_bound
    let s = core::slice::from_raw_parts(v.begin as *const Fv, n);
    let mut first = 0usize;
    let mut len = n;
    while len > 0 {
        let half = len >> 1;
        let mid = first + half;
        if fv_idx(&s[mid]) < idx {
            first = mid + 1;
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    v.insert_at(FV_SIZE, first, fv.as_ptr());
}

pub(crate) mod introsort {
    //! libstdc++ `std::sort` (introsort + final insertion sort), element by element.

    const THRESHOLD: usize = 16;

    pub(crate) fn sort<T: Copy>(s: &mut [T], less: impl Fn(&T, &T) -> bool + Copy) {
        let n = s.len();
        if n == 0 {
            return;
        }
        let lg = 63 - (n as u64).leading_zeros() as usize;
        introsort_loop(s, 0, n, lg * 2, less);
        final_insertion_sort(s, 0, n, less);
    }

    fn introsort_loop<T: Copy>(s: &mut [T], first: usize, mut last: usize, mut depth: usize, less: impl Fn(&T, &T) -> bool + Copy) {
        while last - first > THRESHOLD {
            if depth == 0 {
                partial_sort_all(s, first, last, less);
                return;
            }
            depth -= 1;
            let cut = unguarded_partition_pivot(s, first, last, less);
            introsort_loop(s, cut, last, depth, less);
            last = cut;
        }
    }

    fn unguarded_partition_pivot<T: Copy>(s: &mut [T], first: usize, last: usize, less: impl Fn(&T, &T) -> bool + Copy) -> usize {
        let mid = first + (last - first) / 2;
        move_median_to_first(s, first, first + 1, mid, last - 1, less);
        unguarded_partition(s, first + 1, last, first, less)
    }

    fn move_median_to_first<T: Copy>(s: &mut [T], result: usize, a: usize, b: usize, c: usize, less: impl Fn(&T, &T) -> bool) {
        if less(&s[a], &s[b]) {
            if less(&s[b], &s[c]) {
                s.swap(result, b);
            } else if less(&s[a], &s[c]) {
                s.swap(result, c);
            } else {
                s.swap(result, a);
            }
        } else if less(&s[a], &s[c]) {
            s.swap(result, a);
        } else if less(&s[b], &s[c]) {
            s.swap(result, c);
        } else {
            s.swap(result, b);
        }
    }

    fn unguarded_partition<T: Copy>(s: &mut [T], mut first: usize, mut last: usize, pivot: usize, less: impl Fn(&T, &T) -> bool) -> usize {
        loop {
            while less(&s[first], &s[pivot]) {
                first += 1;
            }
            last -= 1;
            while less(&s[pivot], &s[last]) {
                last -= 1;
            }
            if first >= last {
                return first;
            }
            s.swap(first, last);
            first += 1;
        }
    }

    fn final_insertion_sort<T: Copy>(s: &mut [T], first: usize, last: usize, less: impl Fn(&T, &T) -> bool + Copy) {
        if last - first > THRESHOLD {
            insertion_sort(s, first, first + THRESHOLD, less);
            for i in first + THRESHOLD..last {
                unguarded_linear_insert(s, i, less);
            }
        } else {
            insertion_sort(s, first, last, less);
        }
    }

    fn insertion_sort<T: Copy>(s: &mut [T], first: usize, last: usize, less: impl Fn(&T, &T) -> bool + Copy) {
        if first == last {
            return;
        }
        for i in first + 1..last {
            if less(&s[i], &s[first]) {
                let val = s[i];
                s.copy_within(first..i, first + 1);
                s[first] = val;
            } else {
                unguarded_linear_insert(s, i, less);
            }
        }
    }

    fn unguarded_linear_insert<T: Copy>(s: &mut [T], mut last: usize, less: impl Fn(&T, &T) -> bool) {
        let val = s[last];
        let mut next = last - 1;
        while less(&val, &s[next]) {
            s[last] = s[next];
            last = next;
            next -= 1;
        }
        s[last] = val;
    }

    /// `__partial_sort(first, last, last)`: make_heap, then sort_heap.
    fn partial_sort_all<T: Copy>(s: &mut [T], first: usize, last: usize, less: impl Fn(&T, &T) -> bool + Copy) {
        let len = last - first;
        if len >= 2 {
            let mut parent = (len - 2) / 2;
            loop {
                let value = s[first + parent];
                adjust_heap(s, first, parent, len, value, less);
                if parent == 0 {
                    break;
                }
                parent -= 1;
            }
        }
        let mut l = last;
        while l - first > 1 {
            l -= 1;
            let value = s[l];
            s[l] = s[first];
            adjust_heap(s, first, 0, l - first, value, less);
        }
    }

    fn adjust_heap<T: Copy>(s: &mut [T], first: usize, mut hole: usize, len: usize, value: T, less: impl Fn(&T, &T) -> bool) {
        let top = hole;
        let mut second = hole;
        while second < (len - 1) / 2 {
            second = 2 * (second + 1);
            if less(&s[first + second], &s[first + second - 1]) {
                second -= 1;
            }
            s[first + hole] = s[first + second];
            hole = second;
        }
        if len & 1 == 0 && second == (len - 2) / 2 {
            second = 2 * (second + 1);
            s[first + hole] = s[first + second - 1];
            hole = second - 1;
        }
        // __push_heap
        let mut parent = hole.wrapping_sub(1) / 2;
        while hole > top && less(&s[first + parent], &value) {
            s[first + hole] = s[first + parent];
            hole = parent;
            parent = hole.wrapping_sub(1) / 2;
        }
        s[first + hole] = value;
    }
}

// ---------------------------------------------------------------------------
// ClusterNode
// ---------------------------------------------------------------------------

/// `void ClusterNode::IteratorState::clear()`
#[export_name = "_ZN5realm11ClusterNode13IteratorState5clearEv"]
pub unsafe extern "C" fn iterator_state_clear(this: *mut u8) {
    let leaf = *fld::<*mut u8>(this, 0);
    arr(leaf).detach();
    *fld::<i64>(this, 8) = 0;
    *fld::<usize>(this, 16) = usize::MAX;
}

/// `void ClusterNode::IteratorState::init(State&, ObjKey)`
#[export_name = "_ZN5realm11ClusterNode13IteratorState4initERNS0_5StateENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn iterator_state_init(this: *mut u8, s: *mut u8, key: i64) {
    let leaf = *fld::<*mut u8>(this, 0);
    let vp = *(leaf as *const *const u8);
    let f: unsafe extern "C-unwind" fn(*mut u8, MemRef) = core::mem::transmute(*(vp.add(VS_INIT) as *const *const ()));
    f(leaf, *fld::<MemRef>(s, ST_MEM));
    let index = *fld::<usize>(s, ST_INDEX);
    *fld::<usize>(this, 16) = index;
    let off = key.wrapping_sub(keys_get(leaf, index) as i64);
    *fld::<i64>(this, 8) = off;
    *fld::<i64>(leaf, M_OFFSET) = off;
}

/// `const Table* ClusterNode::get_owning_table() const noexcept`
#[export_name = "_ZNK5realm11ClusterNode16get_owning_tableEv"]
pub unsafe extern "C" fn cluster_node_get_owning_table(this: *const u8) -> *mut u8 {
    owning_table(this)
}

/// `void ClusterNode::get(ObjKey k, State& state) const`
#[export_name = "_ZNK5realm11ClusterNode3getENS_6ObjKeyERNS0_5StateE"]
pub unsafe extern "C-unwind" fn cluster_node_get(this: *const u8, k: i64, state: *mut u8) {
    let found = k != NULL_KEY && {
        let vp = *(this as *const *const u8);
        let f: unsafe extern "C" fn(*const u8, u64, *mut u8) -> bool =
            core::mem::transmute(*(vp.add(VS_TRY_GET) as *const *const ()));
        f(this, k as u64, state)
    };
    if !found {
        let name = table_get_name(owning_table(this));
        throw_key_not_found(c"No object with key '%1' in '%2'", &[p_int(k), p_bytes(name.bytes())]);
    }
}

/// `Obj ClusterTree::get(ObjKey) const` (inline in cluster_tree.hpp; cluster.o
/// emits it first).
#[export_name = "_ZNK5realm11ClusterTree3getENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn cluster_tree_get(ret: *mut u8, tree: *const u8, k: i64) -> *mut u8 {
    let mut state = [0u64; 4];
    state[3] = NPOS as u64;
    let st = state.as_mut_ptr().cast::<u8>();
    let root = *fld::<*const u8>(tree, CT_M_ROOT);
    cluster_node_get(root, k, st);
    // ClusterTree::get_table_ref() (cluster_tree.rs); TableRef is {Table*, version}.
    let t: TRef = core::mem::transmute(crate::cluster_tree::tree_get_table_ref(tree));
    let mem = *fld::<MemRef>(st, ST_MEM);
    obj_c1(ret, t.ptr, t.ver, mem.addr, mem.r#ref, k, *fld::<usize>(st, ST_INDEX));
    ret
}

/// `table->get_object(key)` → `m_clusters.get(key)`.
unsafe fn table_get_object(out: &mut ObjBuf, table: *const u8, key: i64) {
    cluster_tree_get(out.ptr(), table.add(L::Table_m_clusters), key);
}

// ---------------------------------------------------------------------------
// Cluster: construction, attach
// ---------------------------------------------------------------------------

/// `static MemRef Cluster::create_empty_cluster(Allocator&)`
#[export_name = "_ZN5realm7Cluster20create_empty_clusterERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn create_empty_cluster(alloc: *const u8) -> MemRef {
    let mut a = crate::abi::array::stack_array(alloc);
    let p = a.ptr();
    p.create(L::NodeHeader_type_HasRefs, false);
    p.add(1); // RefOrTagged::make_tagged(0): compact form
    p.get_mem()
}

/// Column leaf kind for `do_create`/`do_move` (string enum columns are integer
/// leaves) and for the other per-row operations (`string_enum == false`).
unsafe fn leaf_kind(c: *const u8, col: i64, string_enum: bool) -> Kind {
    let attr = col_attrs(col);
    match col_type(col) {
        CT_INT => {
            if attr & ATTR_NULLABLE != 0 {
                Kind::IntNull
            } else {
                Kind::Int
            }
        }
        CT_BOOL => Kind::BoolNull,
        CT_FLOAT => Kind::Float,
        CT_DOUBLE => Kind::Double,
        CT_STRING => {
            if string_enum && crate::cluster_tree::tree_is_string_enum_type(tree_top(c), col_idx(col) as u32) {
                Kind::Int
            } else {
                Kind::String
            }
        }
        CT_BINARY => Kind::Binary,
        CT_MIXED => Kind::Mixed,
        CT_TIMESTAMP => Kind::Timestamp,
        CT_DECIMAL => Kind::Decimal,
        CT_OBJECTID => Kind::ObjectIdNull,
        CT_UUID => Kind::UuidNull,
        CT_LINK => Kind::Key,
        CT_TYPEDLINK => Kind::TypedLink,
        CT_BACKLINK => Kind::Backlink,
        _ => Kind::Ref, // not a valid column type; callers check first
    }
}
#[inline]
fn valid_type(t: u64) -> bool {
    matches!(
        t,
        CT_INT | CT_BOOL | CT_FLOAT | CT_DOUBLE | CT_STRING | CT_BINARY | CT_MIXED | CT_TIMESTAMP | CT_DECIMAL
            | CT_OBJECTID | CT_UUID | CT_LINK | CT_TYPEDLINK | CT_BACKLINK
    )
}

/// `void Cluster::create()`
#[export_name = "_ZN5realm7Cluster6createEv"]
pub unsafe extern "C-unwind" fn cluster_create(this: *mut u8) {
    let a = arr(this);
    a.create_sized(L::NodeHeader_type_HasRefs, false, S_FIRST_COL_INDEX, 0);
    a.set(0, 1); // Size = 0
    let alloc = alloc_of(this);
    for_each_column(owning_table(this), |col| {
        let ndx = col_idx(col);
        while a.size() <= ndx + 1 {
            a.add(0);
        }
        let kind = if col_attrs(col) & ATTR_COLLECTION != 0 {
            Kind::Ref
        } else {
            if !valid_type(col_type(col)) {
                unreachable_code(193);
            }
            leaf_kind(this, col, true)
        };
        // do_create<T>(col)
        let mut b = LeafBuf::new();
        let l = b.construct(kind, alloc);
        l.create();
        l.set_parent(as_parent(this), ndx + S_FIRST_COL_INDEX);
        l.update_parent();
    });
    // ensure_size(m_size * 8), then clear_missing_parent_update().
    let min = a.size() * 8;
    if crate::node::get_capacity_from_header(a.header()) < min {
        crate::node::node_do_copy_on_write(this, min);
    }
    *fld::<bool>(this, L::Array_m_missing_parent_update) = false;
}

/// `ClusterKeyArray::init_from_ref(ref)` → `ArrayUnsigned::init_from_mem`.
unsafe fn keys_init_from_ref(c: *const u8, r: usize) {
    let k = keys_arr(c);
    let header = translate(k.alloc_ptr(), r);
    leaf::node_init_from_mem(k, header, r);
    au::set_width(k.0, (crate::node::get_width_from_header(header) as u8).into());
}

/// `void Cluster::init(MemRef)`
#[export_name = "_ZN5realm7Cluster4initENS_6MemRefE"]
pub unsafe extern "C" fn cluster_init(this: *mut u8, mem: MemRef) {
    arr(this).init_from_mem(mem);
    let rot = arr(this).get(0);
    if rot & 1 != 0 {
        keys_arr(this).detach();
    } else {
        keys_init_from_ref(this, rot as usize);
    }
}

/// `void Cluster::update_from_parent() noexcept`
#[export_name = "_ZN5realm7Cluster18update_from_parentEv"]
pub unsafe extern "C" fn cluster_update_from_parent(this: *mut u8) {
    arr(this).init_from_parent();
    let rot = arr(this).get(0);
    if rot & 1 == 0 {
        au::update_from_parent(keys(this));
    }
}

/// `MemRef Cluster::ensure_writeable(RowKey)`
#[export_name = "_ZN5realm7Cluster16ensure_writeableENS_11ClusterNode6RowKeyE"]
pub unsafe extern "C-unwind" fn cluster_ensure_writeable(this: *mut u8, _k: u64) -> MemRef {
    copy_on_write_min(arr(this), 8 * arr(this).size());
    arr(this).get_mem()
}

/// `void Cluster::update_ref_in_parent(RowKey, ref_type)`
#[export_name = "_ZN5realm7Cluster20update_ref_in_parentENS_11ClusterNode6RowKeyEm"]
pub unsafe extern "C" fn cluster_update_ref_in_parent(_this: *mut u8, _k: u64, _r: usize) {
    unreachable_code(239)
}

/// `static size_t Cluster::node_size_from_header(Allocator&, const char*)`
#[export_name = "_ZN5realm7Cluster21node_size_from_headerERNS_9AllocatorEPKc"]
pub unsafe extern "C" fn cluster_node_size_from_header(alloc: *const u8, header: *const u8) -> usize {
    let rot = array_get_from_header(header, 0);
    if rot & 1 != 0 {
        (rot >> 1) as usize
    } else {
        crate::abi::array::get_size_from_header(translate(alloc, rot as usize))
    }
}

// --- the small inline virtuals ------------------------------------------------

#[export_name = "_ZNK5realm7Cluster7is_leafEv"]
pub extern "C" fn cluster_is_leaf(_this: *const u8) -> bool {
    true
}
#[export_name = "_ZNK5realm7Cluster18get_sub_tree_depthEv"]
pub extern "C" fn cluster_get_sub_tree_depth(_this: *const u8) -> i32 {
    0
}
/// `size_t Cluster::node_size() const`
#[export_name = "_ZNK5realm7Cluster9node_sizeEv"]
pub unsafe extern "C" fn cluster_node_size(this: *const u8) -> usize {
    if !arr(this).is_attached() {
        return 0;
    }
    if keys_attached(this) {
        keys_arr(this).size()
    } else {
        compact_size(this)
    }
}
#[export_name = "_ZNK5realm7Cluster13get_tree_sizeEv"]
pub unsafe extern "C" fn cluster_get_tree_size(this: *const u8) -> usize {
    v_node_size(this)
}
#[export_name = "_ZNK5realm7Cluster18get_last_key_valueEv"]
pub unsafe extern "C" fn cluster_get_last_key_value(this: *const u8) -> i64 {
    let sz = v_node_size(this);
    if sz != 0 {
        keys_get(this, sz - 1) as i64
    } else {
        -1
    }
}
#[export_name = "_ZNK5realm7Cluster10nb_columnsEv"]
pub unsafe extern "C" fn cluster_nb_columns(this: *const u8) -> usize {
    arr(this).size() - S_FIRST_COL_INDEX
}

/// `ColKey Cluster::get_col_key(size_t ndx_in_parent) const`
#[export_name = "_ZNK5realm7Cluster11get_col_keyEm"]
pub unsafe extern "C" fn cluster_get_col_key(this: *const u8, ndx_in_parent: usize) -> i64 {
    let idx = (ndx_in_parent as u32).wrapping_sub(1) as usize;
    leaf_ndx2colkey(owning_table(this), idx)
}
/// `ColKey Table::leaf_ndx2colkey(ColKey::Idx) const` (inline)
unsafe fn leaf_ndx2colkey(t: *const u8, idx: usize) -> i64 {
    let sv = t.add(L::Table_m_leaf_ndx2spec_ndx);
    let n = (*fld::<usize>(sv, 8) - *fld::<usize>(sv, 0)) / 8;
    if idx < n {
        *(*fld::<*const i64>(t, L::Table_m_leaf_ndx2colkey)).add(idx)
    } else {
        COL_NULL
    }
}

/// `void Cluster::ensure_general_form()`
#[export_name = "_ZN5realm7Cluster19ensure_general_formEv"]
pub unsafe extern "C-unwind" fn cluster_ensure_general_form(this: *mut u8) {
    if !keys_attached(this) {
        let current_size = compact_size(this);
        au::create(keys(this), current_size, 255);
        keys_arr(this).update_parent();
        for i in 0..current_size {
            au::set(keys(this), i, i as u64);
        }
    }
}

// ---------------------------------------------------------------------------
// Cluster: columns
// ---------------------------------------------------------------------------

/// `void Cluster::insert_column(ColKey)` (with `do_insert_column<T>`).
#[export_name = "_ZN5realm7Cluster13insert_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn cluster_insert_column(this: *mut u8, col: i64) {
    let a = arr(this);
    let attr = col_attrs(col);
    let idx = col_idx(col) + S_FIRST_COL_INDEX;
    let alloc = alloc_of(this);
    if attr & ATTR_COLLECTION != 0 {
        let sz = v_node_size(this);
        let mut b = LeafBuf::new();
        let l = b.construct(Kind::Ref, alloc);
        l.base().create_sized(L::NodeHeader_type_HasRefs, false, sz, 0);
        if idx == a.size() {
            a.insert(idx, l.get_ref() as i64);
        } else {
            a.set(idx, l.get_ref() as i64);
        }
        return;
    }
    if !valid_type(col_type(col)) {
        unreachable_code(649);
    }
    let nullable = attr & ATTR_NULLABLE != 0;
    let kind = leaf_kind(this, col, false);
    let sz = v_node_size(this);
    let mut b = LeafBuf::new();
    let l = b.construct(kind, alloc);
    l.create();
    for _ in 0..sz {
        l.add_default(nullable);
    }
    while a.size() < idx {
        a.add(0);
    }
    if idx == a.size() {
        a.insert(idx, l.get_ref() as i64);
    } else {
        a.set(idx, l.get_ref() as i64);
    }
}

/// `void Cluster::remove_column(ColKey)`
#[export_name = "_ZN5realm7Cluster13remove_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn cluster_remove_column(this: *mut u8, col: i64) {
    let a = arr(this);
    let idx = col_idx(col) + S_FIRST_COL_INDEX;
    let r = a.get(idx) as usize;
    if r != 0 {
        crate::abi::array::destroy_deep_ref(r, alloc_of(this));
    }
    if idx == a.size() - 1 {
        a.erase(idx);
    } else {
        a.set(idx, 0);
    }
}

/// `void Cluster::add_leaf(ColKey, ref_type)`
#[export_name = "_ZN5realm7Cluster8add_leafENS_6ColKeyEm"]
pub unsafe extern "C-unwind" fn cluster_add_leaf(this: *mut u8, col: i64, r: usize) {
    arr(this).insert(col_idx(col) + 1, r as i64);
}

/// `void Cluster::init_leaf(ColKey, ArrayPayload*) const`
#[export_name = "_ZNK5realm7Cluster9init_leafENS_6ColKeyEPNS_12ArrayPayloadE"]
pub unsafe extern "C-unwind" fn cluster_init_leaf(this: *const u8, col: i64, leaf: *mut u8) {
    let t = owning_table(this);
    if !t.is_null() {
        table_check_column(t, col);
    }
    let ndx = col_idx(col);
    let r = arr(this).get(ndx + 1) as usize;
    let vp = *(leaf as *const *const u8);
    let need_spec: unsafe extern "C" fn(*const u8) -> bool = core::mem::transmute(*(vp.add(0x28) as *const *const ()));
    if need_spec(leaf) {
        crate::cluster_tree::tree_set_spec(tree_top(this), leaf, ndx as u32);
    }
    let vp = *(leaf as *const *const u8);
    let init_from_ref: unsafe extern "C" fn(*mut u8, usize) = core::mem::transmute(*(vp.add(0x10) as *const *const ()));
    init_from_ref(leaf, r);
    let vp = *(leaf as *const *const u8);
    let set_parent: unsafe extern "C" fn(*mut u8, *mut u8, usize) = core::mem::transmute(*(vp.add(0x18) as *const *const ()));
    set_parent(leaf, as_parent(this), ndx + 1);
}

/// `void Cluster::upgrade_string_to_enum(ColKey, ArrayString& keys)`
#[export_name = "_ZN5realm7Cluster22upgrade_string_to_enumENS_6ColKeyERNS_11ArrayStringE"]
pub unsafe extern "C-unwind" fn cluster_upgrade_string_to_enum(this: *mut u8, col: i64, enum_keys: *mut u8) {
    let alloc = alloc_of(this);
    let idx = col_idx(col) + S_FIRST_COL_INDEX;
    let mut ib = crate::abi::array::stack_array(alloc);
    let indexes = ib.ptr();
    indexes.create(L::NodeHeader_type_Normal, false);
    let mut vb = LeafBuf::new();
    let values = vb.construct(Kind::String, alloc);
    let r = arr(this).get(idx) as usize;
    values.init_from_ref(r);
    let sz = crate::array_string::size(values.p);
    for i in 0..sz {
        let v = crate::array_string::get(values.p, i);
        let pos = crate::array_string::lower_bound(enum_keys, v);
        indexes.add(pos as i64);
    }
    arr(this).set(idx, indexes.r#ref() as i64);
    crate::abi::array::destroy_deep_ref(r, alloc);
}

// ---------------------------------------------------------------------------
// Cluster: rows
// ---------------------------------------------------------------------------

/// `void Cluster::insert_row(size_t ndx, RowKey, const FieldValues&)`
#[export_name = "_ZN5realm7Cluster10insert_rowEmNS_11ClusterNode6RowKeyERKNS_11FieldValuesE"]
pub unsafe extern "C-unwind" fn cluster_insert_row(this: *mut u8, ndx: usize, row_key: u64, init_values: *const u8) {
    let a = arr(this);
    copy_on_write_min(a, a.size() * 8);
    if keys_attached(this) {
        au::insert(keys(this), ndx, row_key);
    } else {
        a.set(0, a.get(0) + 2);
    }
    let fvs = &*(init_values as *const RawVec);
    let mut val = fvs.begin as *const u8;
    let alloc = alloc_of(this);
    for_each_column(owning_table(this), |col| {
        let cndx = col_idx(col);
        let attr = col_attrs(col);
        let mut init = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
        if val != fvs.end as *const u8 && (*fld::<u64>(val, 0) & 0xffff) as usize == cndx {
            init = core::ptr::read(val.add(8) as *const Mixed);
            val = val.add(FV_SIZE);
        }
        if attr & ATTR_COLLECTION != 0 {
            let mut b = LeafBuf::new();
            let l = b.construct(Kind::Ref, alloc);
            l.set_parent(as_parent(this), cndx + S_FIRST_COL_INDEX);
            l.init_from_parent();
            l.base().insert(ndx, 0);
            return;
        }
        let nullable = attr & ATTR_NULLABLE != 0;
        let obj_key = row_key.wrapping_add(offset_of(this)) as i64;
        match col_type(col) {
            CT_MIXED => do_insert_mixed(this, ndx, col, &init, obj_key),
            CT_LINK => do_insert_key(this, ndx, col, &init, obj_key),
            CT_TYPEDLINK => do_insert_link(this, ndx, col, &init, obj_key),
            t if valid_type(t) => {
                // do_insert_row<T> (and the BackLink case: insert(ndx, 0))
                let kind = leaf_kind(this, col, false);
                let mut b = LeafBuf::new();
                let l = b.construct(kind, alloc);
                l.set_parent(as_parent(this), cndx + S_FIRST_COL_INDEX);
                l.set_spec(tree_top(this), cndx as u32);
                l.init_from_parent();
                l.insert_value(ndx, &init, nullable);
            }
            _ => {} // REALM_ASSERT(false), compiled out
        }
    });
}

unsafe fn do_insert_key(this: *mut u8, ndx: usize, col: i64, init: &Mixed, origin_key: i64) {
    let target_key = if init.m_type == 0 { NULL_KEY } else { init.w[0] as i64 };
    let mut b = LeafBuf::new();
    let l = b.construct(Kind::Key, alloc_of(this));
    l.set_parent(as_parent(this), col_idx(col) + S_FIRST_COL_INDEX);
    l.init_from_parent();
    l.base().insert(ndx, target_key.wrapping_add(1));
    if target_key != NULL_KEY {
        let origin_table = owning_table(this);
        let opp_col = table_get_opposite_column(origin_table, col);
        let opp_table = table_get_opposite_table(origin_table, col);
        let mut target = ObjBuf::new();
        table_get_object(&mut target, table_ref_arrow(&opp_table), target_key);
        obj_add_backlink(target.ptr(), opp_col, origin_key);
    }
}

unsafe fn do_insert_mixed(this: *mut u8, ndx: usize, col: i64, init: &Mixed, origin_key: i64) {
    let mut b = LeafBuf::new();
    let l = b.construct(Kind::Mixed, alloc_of(this));
    l.set_parent(as_parent(this), col_idx(col) + S_FIRST_COL_INDEX);
    l.init_from_parent();
    crate::array_mixed::insert(l.p, ndx, *init);
    if init.m_type == MT_TYPEDLINK {
        let origin_table = owning_table(this);
        if !origin_table.is_null() {
            if *fld::<u8>(origin_table, L::Table_m_table_type) == TABLE_TYPE_ASYMMETRIC {
                throw_illegal_operation(b"Object value not supported in asymmetric table");
            }
            let (lkey, ltk) = (init.w[0] as i64, init.w[1] as u32);
            let group = table_get_parent_group(origin_table);
            let target_table = group_get_table(group, ltk);
            if *fld::<u8>(table_ref_arrow(&target_table), L::Table_m_table_type) == TABLE_TYPE_ASYMMETRIC {
                throw_illegal_operation(b"Ephemeral object value not supported");
            }
            let origin_tk = *fld::<u32>(origin_table, L::Table_m_key);
            let backlink_col = table_find_or_add_backlink_column(table_ref_arrow(&target_table), col, origin_tk);
            let mut target = ObjBuf::new();
            table_get_object(&mut target, table_ref_arrow(&target_table), lkey);
            obj_add_backlink(target.ptr(), backlink_col, origin_key);
        }
    }
}

unsafe fn do_insert_link(this: *mut u8, ndx: usize, col: i64, init: &Mixed, origin_key: i64) {
    let (lkey, ltk) = if init.m_type == 0 { (NULL_KEY, TABLE_KEY_NULL) } else { (init.w[0] as i64, init.w[1] as u32) };
    let mut b = LeafBuf::new();
    let l = b.construct(Kind::TypedLink, alloc_of(this));
    l.set_parent(as_parent(this), col_idx(col) + S_FIRST_COL_INDEX);
    l.init_from_parent();
    // ArrayTypedLink::insert (inline)
    let a = l.base();
    let n = ndx << 1;
    let tk = (ltk.wrapping_add(1) & 0x7fff_ffff) as i64;
    a.insert(n, tk);
    a.insert(n + 1, lkey.wrapping_add(1));
    if ltk != TABLE_KEY_NULL && lkey != NULL_KEY {
        let origin_table = owning_table(this);
        let group = table_get_parent_group(origin_table);
        let target_table = group_get_table(group, ltk);
        let origin_tk = *fld::<u32>(origin_table, L::Table_m_key);
        let backlink_col = table_find_or_add_backlink_column(table_ref_arrow(&target_table), col, origin_tk);
        let mut target = ObjBuf::new();
        table_get_object(&mut target, table_ref_arrow(&target_table), lkey);
        obj_add_backlink(target.ptr(), backlink_col, origin_key);
    }
}

/// `void Cluster::move(size_t ndx, ClusterNode* new_node, int64_t offset)`
#[export_name = "_ZN5realm7Cluster4moveEmPNS_11ClusterNodeEl"]
pub unsafe extern "C-unwind" fn cluster_move(this: *mut u8, ndx: usize, new_leaf: *mut u8, offset: i64) {
    let alloc = alloc_of(this);
    for_each_column(owning_table(this), |col| {
        let kind = if col_attrs(col) & ATTR_COLLECTION != 0 {
            Kind::Ref
        } else if valid_type(col_type(col)) {
            leaf_kind(this, col, true)
        } else {
            return; // REALM_ASSERT(false), compiled out
        };
        // do_move<T>
        let cndx = col_idx(col) + S_FIRST_COL_INDEX;
        let mut sb = LeafBuf::new();
        let src = sb.construct(kind, alloc);
        src.set_parent(as_parent(this), cndx);
        src.init_from_parent();
        let mut db = LeafBuf::new();
        let dst = db.construct(kind, alloc);
        dst.set_parent(as_parent(new_leaf), cndx);
        dst.init_from_parent();
        src.move_to(dst, ndx);
    });
    let mut i = ndx;
    while i < keys_arr(this).size() {
        let nk = keys(new_leaf);
        au::insert(nk, ArrayPtr(nk).size(), keys_get(this, i).wrapping_sub(offset as u64));
        i += 1;
    }
    au::truncate(keys(this), ndx);
}

/// `ref_type Cluster::insert(RowKey, const FieldValues&, State&)`
#[export_name = "_ZN5realm7Cluster6insertENS_11ClusterNode6RowKeyERKNS_11FieldValuesERNS1_5StateE"]
pub unsafe extern "C-unwind" fn cluster_insert(this: *mut u8, row_key: u64, init_values: *const u8, state: *mut u8) -> usize {
    let mut current_key_value: i64 = -1;
    let sz;
    let ndx;
    let on_error = || {
        let name = table_get_name(owning_table(this));
        throw_key_already_used(c"When inserting key '%1' in '%2'", &[p_uint(row_key), p_bytes(name.bytes())]);
    };
    if keys_attached(this) {
        sz = keys_arr(this).size();
        ndx = au::lower_bound(keys(this), row_key);
        if ndx < sz {
            current_key_value = au::get(keys(this), ndx) as i64;
            if row_key == current_key_value as u64 {
                on_error();
            }
        }
    } else {
        sz = compact_size(this);
        if row_key < sz as u64 {
            on_error();
        }
        ndx = sz;
        if row_key > sz as u64 && sz < CLUSTER_NODE_SIZE {
            cluster_ensure_general_form(this);
        }
    }
    if sz < CLUSTER_NODE_SIZE {
        cluster_insert_row(this, ndx, row_key, init_values);
        *fld::<MemRef>(state, ST_MEM) = arr(this).get_mem();
        *fld::<usize>(state, ST_INDEX) = ndx;
        return 0;
    }
    // Split leaf node
    let mut node = crate::cluster_tree::StackNode::new();
    let new_leaf = node.cluster(0, alloc_of(this), tree_top(this));
    cluster_create(new_leaf);
    if ndx == sz {
        cluster_insert_row(new_leaf, 0, 0, init_values);
        *fld::<i64>(state, ST_SPLIT_KEY) = row_key as i64;
        *fld::<MemRef>(state, ST_MEM) = arr(new_leaf).get_mem();
        *fld::<usize>(state, ST_INDEX) = 0;
    } else {
        cluster_ensure_general_form(new_leaf);
        cluster_move(this, ndx, new_leaf, current_key_value);
        cluster_insert_row(this, ndx, row_key, init_values);
        *fld::<MemRef>(state, ST_MEM) = arr(this).get_mem();
        *fld::<i64>(state, ST_SPLIT_KEY) = current_key_value;
        *fld::<usize>(state, ST_INDEX) = ndx;
    }
    arr(new_leaf).r#ref()
}

/// `bool Cluster::try_get(RowKey, State&) const noexcept`
#[export_name = "_ZNK5realm7Cluster7try_getENS_11ClusterNode6RowKeyERNS1_5StateE"]
pub unsafe extern "C" fn cluster_try_get(this: *const u8, k: u64, state: *mut u8) -> bool {
    *fld::<MemRef>(state, ST_MEM) = arr(this).get_mem();
    if keys_attached(this) {
        let index = au::lower_bound(keys(this), k);
        *fld::<usize>(state, ST_INDEX) = index;
        index != keys_arr(this).size() && keys_get(this, index) == k
    } else if k < (arr(this).get(0) >> 1) as u64 {
        *fld::<usize>(state, ST_INDEX) = k as usize;
        true
    } else {
        false
    }
}

/// `ObjKey Cluster::get(size_t, State&) const`
#[export_name = "_ZNK5realm7Cluster3getEmRNS_11ClusterNode5StateE"]
pub unsafe extern "C" fn cluster_get(this: *const u8, ndx: usize, state: *mut u8) -> i64 {
    *fld::<usize>(state, ST_INDEX) = ndx;
    *fld::<MemRef>(state, ST_MEM) = arr(this).get_mem();
    get_real_key(this, ndx)
}

/// `size_t Cluster::get_ndx(RowKey, size_t) const noexcept`
#[export_name = "_ZNK5realm7Cluster7get_ndxENS_11ClusterNode6RowKeyEm"]
pub unsafe extern "C" fn cluster_get_ndx(this: *const u8, k: u64, ndx: usize) -> usize {
    let index;
    if keys_attached(this) {
        index = au::lower_bound(keys(this), k);
        if index == keys_arr(this).size() || keys_get(this, index) != k {
            return NPOS;
        }
    } else {
        index = k as usize;
        if index >= (arr(this).get(0) >> 1) as usize {
            return NPOS;
        }
    }
    index.wrapping_add(ndx)
}

// ---------------------------------------------------------------------------
// Cluster: erase
// ---------------------------------------------------------------------------

/// `do_erase<T>(ndx, col)`
unsafe fn do_erase(this: *mut u8, kind: Kind, ndx: usize, col: i64) {
    let cndx = col_idx(col);
    let mut b = LeafBuf::new();
    let l = b.construct(kind, alloc_of(this));
    l.set_parent(as_parent(this), cndx + S_FIRST_COL_INDEX);
    l.set_spec(tree_top(this), cndx as u32);
    l.init_from_parent();
    if kind == Kind::TypedLink {
        let a = l.base();
        let n = ndx << 1;
        let tk = (a.get(n).wrapping_sub(1) as u32) & 0x7fff_ffff;
        let key = a.get(n + 1).wrapping_sub(1);
        if tk != TABLE_KEY_NULL && key != NULL_KEY {
            let origin_table = owning_table(this);
            if !origin_table.is_null() {
                let mut target = ObjBuf::new();
                group_get_object(target.ptr(), table_get_parent_group(origin_table), key, tk as u64);
                let tt = target.table();
                let origin_tk = *fld::<u32>(origin_table, L::Table_m_key);
                let backlink_col = table_find_backlink_column(table_ref_arrow(&tt), col, origin_tk);
                obj_remove_one_backlink(target.ptr(), backlink_col, get_real_key(this, ndx));
            }
        }
    }
    l.erase(ndx);
}

/// `Obj obj(origin_table->m_own_ref, get_mem(), key, ndx);`
unsafe fn make_obj(out: &mut ObjBuf, this: *const u8, origin_table: *const u8, key: i64, ndx: usize) {
    let t = *fld::<TRef>(origin_table, L::Table_m_own_ref);
    let mem = arr(this).get_mem();
    obj_c1(out.ptr(), t.ptr, t.ver, mem.addr, mem.r#ref, key, ndx);
}

/// `Dictionary dict(obj, col); dict.remove_backlinks(state);`
unsafe fn dictionary_remove(obj: &mut ObjBuf, col: i64, state: *mut u8) {
    struct D([u64; L::Dictionary_SIZE / 8]);
    impl Drop for D {
        fn drop(&mut self) {
            unsafe { dictionary_d1(self.0.as_mut_ptr().cast()) }
        }
    }
    let mut d = core::mem::MaybeUninit::<[u64; L::Dictionary_SIZE / 8]>::zeroed();
    dictionary_c1(d.as_mut_ptr().cast(), obj.ptr(), col);
    let mut d = D(d.assume_init());
    // The object is not moved after construction: `D` is constructed by value
    // from the MaybeUninit, so re-point nothing — Dictionary holds no pointer to
    // itself (its leaf is reached through a unique_ptr/cache set up lazily).
    dictionary_remove_backlinks(d.0.as_mut_ptr().cast(), state);
}

/// `Lst<Mixed> list(obj, col); list.remove_backlinks(state);`
unsafe fn lst_mixed_remove(obj: &mut ObjBuf, col: i64, state: *mut u8) {
    let mut buf = [0u64; L::LstMixed_SIZE / 8];
    let p = buf.as_mut_ptr().cast::<u8>();
    realm_rs_cl_lst_mixed_c1(p, obj.ptr(), col);
    struct G(*mut u8);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { realm_rs_cl_lst_mixed_d1(self.0) }
        }
    }
    let _g = G(p);
    lst_mixed_remove_backlinks(p, state);
}

unsafe fn do_erase_mixed(this: *mut u8, ndx: usize, col: i64, state: *mut u8) {
    let origin_table = owning_table(this);
    let mut b = LeafBuf::new();
    let l = b.construct(Kind::Mixed, alloc_of(this));
    l.set_parent(as_parent(this), col_idx(col) + S_FIRST_COL_INDEX);
    l.init_from_parent();
    let mut value = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
    crate::array_mixed::get(&mut value, l.p, ndx);
    if value.m_type == MT_TYPEDLINK {
        let mut obj = ObjBuf::new();
        make_obj(&mut obj, this, origin_table, get_real_key(this, ndx), ndx);
        obj_remove_backlink(obj.ptr(), col, value.w[0] as i64, value.w[1] & 0xffff_ffff, state);
    }
    if value.m_type == MT_LIST {
        let mut obj = ObjBuf::new();
        make_obj(&mut obj, this, origin_table, get_real_key(this, ndx), ndx);
        lst_mixed_remove(&mut obj, col, state);
    }
    if value.m_type == MT_DICTIONARY {
        let mut obj = ObjBuf::new();
        make_obj(&mut obj, this, origin_table, get_real_key(this, ndx), ndx);
        dictionary_remove(&mut obj, col, state);
    }
    l.erase(ndx);
}

unsafe fn do_erase_key(this: *mut u8, ndx: usize, col: i64, state: *mut u8) {
    let mut b = LeafBuf::new();
    let l = b.construct(Kind::Key, alloc_of(this));
    l.set_parent(as_parent(this), col_idx(col) + S_FIRST_COL_INDEX);
    l.init_from_parent();
    let key = l.base().get(ndx).wrapping_sub(1);
    if key != NULL_KEY {
        let v = OwnedVec::one(&key.to_ne_bytes());
        cluster_remove_backlinks_keys(owning_table(this), get_real_key(this, ndx), col, v.ptr(), state);
    }
    l.erase(ndx);
}

/// The collection branch of the erase lambda.
unsafe fn erase_collection(this: *mut u8, ndx: usize, col: i64, real_key: i64, state: *mut u8) {
    let alloc = alloc_of(this);
    let ct = col_type(col);
    let mut b = LeafBuf::new();
    let values = b.construct(Kind::Ref, alloc);
    values.set_parent(as_parent(this), col_idx(col) + S_FIRST_COL_INDEX);
    values.init_from_parent();
    let r = values.base().get(ndx) as usize;
    if r != 0 {
        let origin_table = owning_table(this);
        if col_attrs(col) & ATTR_DICTIONARY != 0 {
            if ct == CT_MIXED || ct == CT_LINK {
                let mut obj = ObjBuf::new();
                make_obj(&mut obj, this, origin_table, real_key, ndx);
                dictionary_remove(&mut obj, col, state);
            }
        } else if ct == CT_LINK {
            use crate::cluster_tree::links as lk;
            let mut tb = [0u64; lk::BPT_SIZE / 8];
            let links = tb.as_mut_ptr().cast::<u8>();
            lk::construct_bptree(links, (&raw const BPT_OBJKEY_VTABLE).cast(), (&raw const BPT_OBJKEY_LEAF_VTABLE).cast(), alloc);
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    unsafe { bptree_objkey_d1(self.0) }
                }
            }
            let _g = G(links);
            bptree_init_from_ref(links, r);
            if lk::bptree_size(links) > 0 {
                let all = lk::bptree_get_all_objkey(links);
                cluster_remove_backlinks_keys(origin_table, real_key, col, all.ptr(), state);
            }
        } else if ct == CT_TYPEDLINK {
            use crate::cluster_tree::links as lk;
            let mut tb = [0u64; lk::BPT_SIZE / 8];
            let links = tb.as_mut_ptr().cast::<u8>();
            let (vt, lvt) = vt_bpt_objlink();
            lk::construct_bptree(links, vt, lvt, alloc);
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    unsafe { realm_rs_cl_bpt_objlink_d1(self.0) }
                }
            }
            let _g = G(links);
            bptree_init_from_ref(links, r);
            let mut i = 0;
            while i < lk::bptree_size(links) {
                let link = bptree_objlink_get(links, i);
                let mut target = ObjBuf::new();
                group_get_object(target.ptr(), table_get_parent_group(origin_table), link.key, link.table);
                let tt = target.table();
                let origin_tk = *fld::<u32>(origin_table, L::Table_m_key);
                let backlink_col = table_find_backlink_column(table_ref_arrow(&tt), col, origin_tk);
                obj_remove_one_backlink(target.ptr(), backlink_col, real_key);
                i += 1;
            }
        } else if ct == CT_MIXED {
            let mut obj = ObjBuf::new();
            make_obj(&mut obj, this, origin_table, real_key, ndx);
            lst_mixed_remove(&mut obj, col, state);
        }
        crate::abi::array::destroy_deep_ref(r, alloc);
    }
    values.erase(ndx);
}

/// `BPlusTree<ObjLink>::get(n)` (inline): the cached leaf when `n` is in it.
unsafe fn bptree_objlink_get(t: *const u8, n: usize) -> ObjLinkRet {
    let begin = *fld::<usize>(t, L::BPlusTreeBase_m_cached_leaf_begin);
    let end = *fld::<usize>(t, L::BPlusTreeBase_m_cached_leaf_end);
    if begin <= n && n < end {
        let a = ArrayPtr(t.add(crate::cluster_tree::links::LEAF_CACHE + 24).cast_mut());
        let m = (n - begin) << 1;
        let tk = (a.get(m).wrapping_sub(1) as u32) & 0x7fff_ffff;
        ObjLinkRet { key: a.get(m + 1).wrapping_sub(1), table: tk as u64 }
    } else {
        realm_rs_cl_bpt_objlink_get_uncached(t, n)
    }
}

/// `size_t Cluster::erase(RowKey, CascadeState&)`
#[export_name = "_ZN5realm7Cluster5eraseENS_11ClusterNode6RowKeyERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn cluster_erase(this: *mut u8, row_key: u64, state: *mut u8) -> usize {
    let ndx = cluster_get_ndx(this, row_key, 0);
    if ndx == NPOS {
        let name = table_get_name(owning_table(this));
        throw_key_not_found(
            c"When erasing key '%1' (offset '%2') in '%3'",
            &[p_uint(row_key), p_uint(offset_of(this)), p_bytes(name.bytes())],
        );
    }
    let real_key = get_real_key(this, ndx);
    let mut backlink_column_keys = OwnedVec::new();
    for_each_column(owning_table(this), |col| {
        if col_attrs(col) & ATTR_COLLECTION != 0 {
            erase_collection(this, ndx, col, real_key, state);
            return;
        }
        match col_type(col) {
            CT_MIXED => do_erase_mixed(this, ndx, col, state),
            CT_LINK => do_erase_key(this, ndx, col, state),
            CT_BACKLINK => {
                if *fld::<i32>(state, L::CascadeState_m_mode) == CASCADE_MODE_NONE {
                    do_erase(this, Kind::Backlink, ndx, col);
                } else {
                    let v = &mut backlink_column_keys.0;
                    v.insert_at(8, v.len(8), (&raw const col).cast());
                }
            }
            t if valid_type(t) => do_erase(this, leaf_kind(this, col, false), ndx, col),
            _ => {} // REALM_ASSERT(false), compiled out
        }
    });
    let v = &backlink_column_keys.0;
    for i in 0..v.len(8) {
        let k = *(v.begin as *const i64).add(i);
        do_erase(this, Kind::Backlink, ndx, k);
    }
    if keys_attached(this) {
        au::erase(keys(this), ndx);
    } else {
        let current_size = compact_size(this);
        if ndx == current_size - 1 {
            arr(this).set(0, (((current_size - 1) as i64) << 1) | 1);
        } else {
            cluster_ensure_general_form(this);
            au::erase(keys(this), ndx);
        }
    }
    v_node_size(this)
}

/// `void Cluster::nullify_incoming_links(RowKey, CascadeState&)`
#[export_name = "_ZN5realm7Cluster22nullify_incoming_linksENS_11ClusterNode6RowKeyERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn cluster_nullify_incoming_links(this: *mut u8, key: u64, state: *mut u8) {
    let ndx = cluster_get_ndx(this, key, 0);
    if ndx == NPOS {
        let name = table_get_class_name(owning_table(this));
        throw_key_not_found(
            c"Key '%1' not found in '%2' when nullifying incoming links",
            &[p_uint(key), p_bytes(name.bytes())],
        );
    }
    let alloc = alloc_of(this);
    for_each_column(owning_table(this), |col| {
        if col_type(col) != CT_BACKLINK {
            return;
        }
        let mut b = LeafBuf::new();
        let values = b.construct(Kind::Backlink, alloc);
        values.set_parent(as_parent(this), col_idx(col) + S_FIRST_COL_INDEX);
        values.init_from_parent();
        values.base().copy_on_write();
        crate::array_backlink::nullify_fwd_links(values.p, ndx, state);
    });
}

// ---------------------------------------------------------------------------
// remove_backlinks
// ---------------------------------------------------------------------------

/// `CascadeState::enqueue_for_cascade(target_obj, link_is_strong, last_removed)`
pub(crate) unsafe fn enqueue_for_cascade(state: *mut u8, target: &mut ObjBuf, strong: bool, last_removed: bool) -> bool {
    let mode = *fld::<i32>(state, L::CascadeState_m_mode);
    if mode == CASCADE_MODE_NONE || !last_removed {
        return false;
    }
    if mode == CASCADE_MODE_ALL || strong {
        if !obj_has_backlinks(target.ptr(), mode == CASCADE_MODE_STRONG) {
            let tt = target.table();
            let tk = *fld::<u32>(table_ref_arrow(&tt), L::Table_m_key);
            let mut e = [0u8; 16];
            e[..4].copy_from_slice(&tk.to_ne_bytes());
            e[8..].copy_from_slice(&target.key().to_ne_bytes());
            let v = &mut *(state.add(L::CascadeState_m_to_be_deleted) as *mut RawVec);
            v.insert_at(16, v.len(16), e.as_ptr());
            return true;
        }
    }
    false
}

/// `table->m_tombstones` (`std::unique_ptr<TableClusterTree>`)
#[inline]
unsafe fn tombstones(t: *const u8) -> *mut u8 {
    *fld::<*mut u8>(t, L::Table_m_tombstones)
}

/// `static void Cluster::remove_backlinks(const Table*, ObjKey, ColKey,
/// const std::vector<ObjKey>&, CascadeState&)`
#[export_name = "_ZN5realm7Cluster16remove_backlinksEPKNS_5TableENS_6ObjKeyENS_6ColKeyERKSt6vectorIS4_SaIS4_EERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn cluster_remove_backlinks_keys(
    origin_table: *const u8,
    origin_key: i64,
    origin_col: i64,
    keys_vec: *const u8,
    state: *mut u8,
) {
    let target_table = table_get_opposite_table(origin_table, origin_col);
    let backlink_col = table_get_opposite_column(origin_table, origin_col);
    let strong = *fld::<u8>(table_ref_arrow(&target_table), L::Table_m_table_type) == TABLE_TYPE_EMBEDDED;
    let v = &*(keys_vec as *const RawVec);
    let mut p = v.begin as *const i64;
    let end = v.end as *const i64;
    while p != end {
        let key = *p;
        p = p.add(1);
        if key == NULL_KEY {
            continue;
        }
        let is_unres = key <= -2;
        let mut target = ObjBuf::new();
        if is_unres {
            cluster_tree_get(target.ptr(), tombstones(table_ref_arrow(&target_table)), key);
        } else {
            table_get_object(&mut target, table_ref_arrow(&target_table), key);
        }
        let last_removed = obj_remove_one_backlink(target.ptr(), backlink_col, origin_key);
        if is_unres {
            if last_removed && !obj_has_backlinks(target.ptr(), false) {
                crate::cluster_tree::tree_erase(tombstones(table_ref_arrow(&target_table)), key, state);
            }
        } else {
            enqueue_for_cascade(state, &mut target, strong, last_removed);
        }
    }
}

/// `static void Cluster::remove_backlinks(const Table*, ObjKey, ColKey,
/// const std::vector<ObjLink>&, CascadeState&)`
#[export_name = "_ZN5realm7Cluster16remove_backlinksEPKNS_5TableENS_6ObjKeyENS_6ColKeyERKSt6vectorINS_7ObjLinkESaIS7_EERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn cluster_remove_backlinks_links(
    origin_table: *const u8,
    origin_key: i64,
    origin_col: i64,
    links: *const u8,
    state: *mut u8,
) {
    let group = table_get_parent_group(origin_table);
    let origin_tk = *fld::<u32>(origin_table, L::Table_m_key);
    let v = &*(links as *const RawVec);
    let mut p = v.begin as *const u8;
    let end = v.end as *const u8;
    while p != end {
        let key = *(p as *const i64);
        let tk = *(p.add(8) as *const u32);
        p = p.add(16);
        if tk == TABLE_KEY_NULL || key == NULL_KEY {
            continue;
        }
        let is_unres = key <= -2;
        let mut target = ObjBuf::new();
        group_get_object(target.ptr(), group, key, tk as u64);
        let target_table = target.table();
        let backlink_col = table_find_or_add_backlink_column(table_ref_arrow(&target_table), origin_col, origin_tk);
        let last_removed = obj_remove_one_backlink(target.ptr(), backlink_col, origin_key);
        if is_unres {
            if last_removed && !obj_has_backlinks(target.ptr(), false) {
                crate::cluster_tree::tree_erase(tombstones(table_ref_arrow(&target_table)), key, state);
            }
        } else {
            enqueue_for_cascade(state, &mut target, false, last_removed);
        }
    }
}

/// `void Cluster::verify() const` — empty without REALM_DEBUG.
#[export_name = "_ZNK5realm7Cluster6verifyEv"]
pub extern "C" fn cluster_verify(_this: *const u8) {}

// ---------------------------------------------------------------------------
// Destructors, vtable, typeinfo
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm7ClusterD2Ev"]
pub extern "C" fn cluster_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm7ClusterD1Ev"]
pub extern "C" fn cluster_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm7ClusterD0Ev"]
pub unsafe extern "C" fn cluster_d0(this: *mut u8) {
    operator_delete(this, CLUSTER_SIZE);
}
#[export_name = "_ZThn56_N5realm7ClusterD1Ev"]
pub extern "C" fn cluster_thunk_d1(_this: *mut u8) {}
#[export_name = "_ZThn56_N5realm7ClusterD0Ev"]
pub unsafe extern "C" fn cluster_thunk_d0(this: *mut u8) {
    cluster_d0(this.sub(PARENT_BASE))
}

core::arch::global_asm!(
    ".pushsection .rodata._ZTSN5realm7ClusterE,\"a\"",
    ".globl _ZTSN5realm7ClusterE",
    "_ZTSN5realm7ClusterE:",
    ".asciz \"N5realm7ClusterE\"",
    ".popsection",
    ".pushsection .rodata._ZTSN5realm11ClusterNodeE,\"a\"",
    ".globl _ZTSN5realm11ClusterNodeE",
    "_ZTSN5realm11ClusterNodeE:",
    ".asciz \"N5realm11ClusterNodeE\"",
    ".popsection",
    ".pushsection .data.rel.ro._ZTIN5realm11ClusterNodeE,\"aw\"",
    ".p2align 3",
    ".globl _ZTIN5realm11ClusterNodeE",
    "_ZTIN5realm11ClusterNodeE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm11ClusterNodeE",
    ".quad _ZTIN5realm5ArrayE",
    ".popsection",
    ".pushsection .data.rel.ro._ZTIN5realm7ClusterE,\"aw\"",
    ".p2align 3",
    ".globl _ZTIN5realm7ClusterE",
    "_ZTIN5realm7ClusterE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm7ClusterE",
    ".quad _ZTIN5realm11ClusterNodeE",
    ".popsection",
    ".pushsection .data.rel.ro._ZTVN5realm7ClusterE,\"aw\"",
    ".p2align 3",
    ".globl _ZTVN5realm7ClusterE",
    "_ZTVN5realm7ClusterE:",
    ".quad 0",
    ".quad _ZTIN5realm7ClusterE",
    ".quad _ZN5realm7ClusterD1Ev",
    ".quad _ZN5realm7ClusterD0Ev",
    ".quad _ZNK5realm4Node13calc_byte_lenEmm",
    ".quad _ZNK5realm4Node15calc_item_countEmm",
    ".quad _ZN5realm5Array16update_child_refEmm",
    ".quad _ZNK5realm5Array13get_child_refEm",
    ".quad _ZN5realm7Cluster18update_from_parentEv",
    ".quad _ZNK5realm7Cluster7is_leafEv",
    ".quad _ZNK5realm7Cluster18get_sub_tree_depthEv",
    ".quad _ZNK5realm7Cluster9node_sizeEv",
    ".quad _ZNK5realm7Cluster13get_tree_sizeEv",
    ".quad _ZNK5realm7Cluster18get_last_key_valueEv",
    ".quad _ZN5realm7Cluster19ensure_general_formEv",
    ".quad _ZN5realm7Cluster4initENS_6MemRefE",
    ".quad _ZN5realm7Cluster16ensure_writeableENS_11ClusterNode6RowKeyE",
    ".quad _ZN5realm7Cluster20update_ref_in_parentENS_11ClusterNode6RowKeyEm",
    ".quad _ZN5realm7Cluster13insert_columnENS_6ColKeyE",
    ".quad _ZN5realm7Cluster13remove_columnENS_6ColKeyE",
    ".quad _ZNK5realm7Cluster10nb_columnsEv",
    ".quad _ZN5realm7Cluster6insertENS_11ClusterNode6RowKeyERKNS_11FieldValuesERNS1_5StateE",
    ".quad _ZNK5realm7Cluster7try_getENS_11ClusterNode6RowKeyERNS1_5StateE",
    ".quad _ZNK5realm7Cluster3getEmRNS_11ClusterNode5StateE",
    ".quad _ZNK5realm7Cluster7get_ndxENS_11ClusterNode6RowKeyEm",
    ".quad _ZN5realm7Cluster5eraseENS_11ClusterNode6RowKeyERNS_12CascadeStateE",
    ".quad _ZN5realm7Cluster22nullify_incoming_linksENS_11ClusterNode6RowKeyERNS_12CascadeStateE",
    ".quad _ZN5realm7Cluster4moveEmPNS_11ClusterNodeEl",
    ".quad _ZNK5realm7Cluster12dump_objectsElNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE",
    ".quad -56",
    ".quad _ZTIN5realm7ClusterE",
    ".quad _ZThn56_N5realm7ClusterD1Ev",
    ".quad _ZThn56_N5realm7ClusterD0Ev",
    ".quad _ZThn56_NK5realm5Array13get_child_refEm",
    ".quad _ZThn56_N5realm5Array16update_child_refEmm",
    ".size _ZTVN5realm7ClusterE, 0x118",
    ".popsection",
    options(att_syntax)
);

// ---------------------------------------------------------------------------
// ClusterNode::ClusterKeyArray: vtable, typeinfo and destructors. cluster.o,
// cluster_tree.o and query_engine.o were its only definers; all are ported.
// ---------------------------------------------------------------------------

core::arch::global_asm!(
    ".pushsection .data.rel.ro._ZTVN5realm11ClusterNode15ClusterKeyArrayE,\"aw\"",
    ".p2align 3",
    ".globl _ZTVN5realm11ClusterNode15ClusterKeyArrayE",
    ".type _ZTVN5realm11ClusterNode15ClusterKeyArrayE,@object",
    "_ZTVN5realm11ClusterNode15ClusterKeyArrayE:",
    ".quad 0",
    ".quad _ZTIN5realm11ClusterNode15ClusterKeyArrayE",
    ".quad _ZN5realm11ClusterNode15ClusterKeyArrayD1Ev",
    ".quad _ZN5realm11ClusterNode15ClusterKeyArrayD0Ev",
    ".quad _ZNK5realm4Node13calc_byte_lenEmm",
    ".quad _ZNK5realm4Node15calc_item_countEmm",
    ".size _ZTVN5realm11ClusterNode15ClusterKeyArrayE, 0x30",
    ".popsection",
    ".pushsection .data.rel.ro._ZTIN5realm11ClusterNode15ClusterKeyArrayE,\"aw\"",
    ".p2align 3",
    ".globl _ZTIN5realm11ClusterNode15ClusterKeyArrayE",
    ".type _ZTIN5realm11ClusterNode15ClusterKeyArrayE,@object",
    "_ZTIN5realm11ClusterNode15ClusterKeyArrayE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm11ClusterNode15ClusterKeyArrayE",
    ".quad _ZTIN5realm13ArrayUnsignedE",
    ".size _ZTIN5realm11ClusterNode15ClusterKeyArrayE, 0x18",
    ".popsection",
    ".pushsection .rodata._ZTSN5realm11ClusterNode15ClusterKeyArrayE,\"a\"",
    ".globl _ZTSN5realm11ClusterNode15ClusterKeyArrayE",
    ".type _ZTSN5realm11ClusterNode15ClusterKeyArrayE,@object",
    "_ZTSN5realm11ClusterNode15ClusterKeyArrayE:",
    ".asciz \"N5realm11ClusterNode15ClusterKeyArrayE\"",
    ".popsection",
    options(att_syntax)
);

/// `~ClusterKeyArray()` (D2/D1): trivial.
#[export_name = "_ZN5realm11ClusterNode15ClusterKeyArrayD2Ev"]
pub extern "C" fn cluster_key_array_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm11ClusterNode15ClusterKeyArrayD1Ev"]
pub extern "C" fn cluster_key_array_d1(_this: *mut u8) {}
/// Deleting destructor: `operator delete(this, sizeof(ClusterKeyArray))`.
#[export_name = "_ZN5realm11ClusterNode15ClusterKeyArrayD0Ev"]
pub unsafe extern "C" fn cluster_key_array_d0(this: *mut u8) {
    crate::cxx::operator_delete(this, L::ArrayUnsigned_SIZE);
}
