//! Port of `realm/collection.cpp`: the `_impl` unresolved-link index helpers,
//! `get_collection_size_from_ref`, `Collection::get_any` (path queries into
//! nested Mixed collections), `CollectionBase::do_init_from_parent`,
//! `CollectionBase::out_of_bounds`, and `Collection`'s destructor, vtable and
//! RTTI.
//!
//! collection.cpp.o is the first archive member defining the vtables, RTTI and
//! several weak members of `BPlusTree<StringData>` / `BPlusTree<Mixed>`. Other
//! linked members define identical copies, but a plain reference from Rust
//! would still extract collection.cpp.o. So those symbols are reached through
//! weak-reference thunks (`global_asm!` below): a weak undefined symbol never
//! extracts an archive member, and resolves to the copy that is linked anyway.

#![allow(clashing_extern_declarations)]

use crate::abi::array::{stack_array, ArrayPtr};
use crate::abi::layout as L;
use crate::cxx::{operator_new, PendingException};
use crate::table_view::throw_length_error;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

const NPOS: usize = usize::MAX;
const MIXED: usize = L::Mixed_SIZE;
const VEC: usize = L::StdVector_SIZE;
const PE: usize = L::PathElement_SIZE;

const _: () = assert!(
    L::Mixed_SIZE == 24
        && L::Mixed_m_type == 0
        && L::PathElement_SIZE == 40
        && L::PathElement_int_val == 0
        && L::PathElement_m_type == 32
        && L::StdVector_SIZE == 24
        && L::Collection_SIZE == 8
        && L::QueryCtrlBlock_path == 0
        && L::BPlusTreeObjKey_LeafNode_NODE_BASE == 0
        && L::BPlusTreeString_LeafNode_NODE_BASE == 0
        && L::Obj_m_table == 0
        && L::TableRef_SIZE == 16
);

// Virtual slots (byte offsets from the address point), checked against the
// oracle's object code: `get_collection_type` is the `call *0x28(%rax)` and
// `get_short_path` the `call *0x48(%rax)` in `out_of_bounds`.
const VS_GET_COLLECTION_TYPE: usize = 40;
const VS_GET_SHORT_PATH: usize = 72;
const VS_NODE_D0: usize = 8;
const _: () = assert!(L::CollectionBase_get_short_path_VSLOT == VS_GET_SHORT_PATH);

const COLLECTION_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/collection.cpp\0");

#[inline]
unsafe fn fld<T>(p: *const u8, off: usize) -> *mut T {
    (p as *mut u8).add(off) as *mut T
}

#[inline]
unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    let vt = *(obj as *const *const u8);
    *(vt.add(slot) as *const *const u8)
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MixedV([u64; 3]);
const _: () = assert!(core::mem::size_of::<MixedV>() == L::Mixed_SIZE);

impl MixedV {
    const NULL: MixedV = MixedV([0; 3]);
    #[inline]
    fn type_is(&self, dt: i32) -> bool {
        self.0[0] as u32 == (dt + 1) as u32
    }
    #[inline]
    fn int_val(&self) -> i64 {
        self.0[1] as i64
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TableRef {
    ptr: *mut u8,
    ver: u64,
}
const _: () = assert!(core::mem::size_of::<TableRef>() == 16);

#[repr(C)]
#[derive(Clone, Copy)]
struct StringData {
    data: *const u8,
    size: usize,
}
const _: () = assert!(core::mem::size_of::<StringData>() == L::StringData_SIZE);

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "__cxa_pure_virtual"]
    fn cxa_pure_virtual();
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm11OutOfBoundsE"]
    static TI_OUT_OF_BOUNDS: u8;
    #[link_name = "_ZN5realm11OutOfBoundsD1Ev"]
    fn out_of_bounds_d1(p: *mut u8);
}

extern "C-unwind" {
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
    #[link_name = "_ZNK5realm13BPlusTreeNode16get_context_flagEv"]
    fn node_get_context_flag(node: *const u8) -> bool;
    #[link_name = "_ZN5realm13BPlusTreeNode16set_context_flagEb"]
    fn node_set_context_flag(node: *mut u8, cf: bool);
    #[link_name = "_ZNK5realm9BPlusTreeINS_6ObjKeyEE12get_uncachedEm"]
    fn bptree_objkey_get_uncached(tree: *const u8, n: usize) -> i64;
    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_base_init_from_ref(tree: *mut u8, r: usize);
    #[link_name = "_ZN5realm13BPlusTreeBase6createEv"]
    fn bptree_base_create(tree: *mut u8);
    #[link_name = "_ZNK5realm11ArrayString10find_firstENS_10StringDataEmm"]
    fn array_string_find_first(this: *const u8, value: StringData, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm11ArrayString3getEm"]
    fn array_string_get(this: *const u8, ndx: usize) -> StringData;
    #[link_name = "_ZN5realm5Group10get_objectENS_7ObjLinkE"]
    fn group_get_object(ret: *mut u8, group: *mut u8, key: i64, table: u32) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRefptEv"]
    fn const_table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm5Table14get_column_keyENS_10StringDataE"]
    fn table_get_column_key(table: *const u8, name: StringData) -> i64;
    #[link_name = "_ZNK5realm5Table14get_class_nameEv"]
    fn table_get_class_name(table: *const u8) -> StringData;
    #[link_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
    fn obj_get_any(ret: *mut MixedV, obj: *const u8, col: i64) -> *mut MixedV;
    #[link_name = "_ZNK5realm3Obj16get_target_tableENS_6ColKeyE"]
    fn obj_get_target_table(obj: *const u8, col: i64) -> TableRef;
    #[link_name = "_ZNK5realm14CollectionBase17get_property_nameEv"]
    fn collection_get_property_name(this: *const u8) -> StringData;
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(ret: *mut u8, fmt: *const u8, args: *const u8, n: usize) -> *mut u8;
    #[link_name = "_ZN5realm11OutOfBoundsC1ESt17basic_string_viewIcSt11char_traitsIcEEmm"]
    fn out_of_bounds_ctor(this: *mut u8, len: usize, data: *const u8, idx: usize, sz: usize);
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE9_M_assignERKS4_"]
    fn std_string_assign(dst: *mut u8, src: *const u8);
    #[link_name = "_ZN5realmlsERSoRKSt6vectorINS_11PathElementESaIS2_EE"]
    fn ostream_insert_path(os: *mut u8, path: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm10Collection7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
    fn collection_to_json();
    #[link_name = "_ZN5realm10Collection17insert_collectionERKNS_11PathElementENS_14CollectionTypeE"]
    fn collection_insert_collection();
    #[link_name = "_ZN5realm10Collection14set_collectionERKNS_11PathElementENS_14CollectionTypeE"]
    fn collection_set_collection();
}

// ---------------------------------------------------------------------------
// Weak-reference thunks for symbols whose first archive definer is
// collection.cpp.o (see the module comment).
// ---------------------------------------------------------------------------

core::arch::global_asm!(
    ".pushsection .text.realm_rs_collection_thunks,\"ax\",@progbits",
    ".weak _ZN5realm9BPlusTreeINS_10StringDataEEC1ERNS_9AllocatorE",
    ".weak _ZN5realm9BPlusTreeINS_10StringDataEED1Ev",
    ".weak _ZNK5realm9BPlusTreeINS_10StringDataEE3getEm",
    ".weak _ZN5realm9BPlusTreeINS_5MixedEEC1ERNS_9AllocatorE",
    ".weak _ZN5realm9BPlusTreeINS_5MixedEED1Ev",
    ".weak _ZNK5realm9BPlusTreeINS_5MixedEE3getEm",
    ".hidden realm_rs_bpt_string_c1",
    ".globl realm_rs_bpt_string_c1",
    "realm_rs_bpt_string_c1:",
    "    movq _ZN5realm9BPlusTreeINS_10StringDataEEC1ERNS_9AllocatorE@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_bpt_string_d1",
    ".globl realm_rs_bpt_string_d1",
    "realm_rs_bpt_string_d1:",
    "    movq _ZN5realm9BPlusTreeINS_10StringDataEED1Ev@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_bpt_mixed_c1",
    ".globl realm_rs_bpt_mixed_c1",
    "realm_rs_bpt_mixed_c1:",
    "    movq _ZN5realm9BPlusTreeINS_5MixedEEC1ERNS_9AllocatorE@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_bpt_mixed_d1",
    ".globl realm_rs_bpt_mixed_d1",
    "realm_rs_bpt_mixed_d1:",
    "    movq _ZN5realm9BPlusTreeINS_5MixedEED1Ev@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".hidden realm_rs_bpt_mixed_get",
    ".globl realm_rs_bpt_mixed_get",
    "realm_rs_bpt_mixed_get:",
    "    movq _ZNK5realm9BPlusTreeINS_5MixedEE3getEm@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_collection_weak_missing",
    "    jmp *%rax",
    ".popsection",
    options(att_syntax)
);

/// Reached from a thunk whose weak target was not linked. The C++ would have
/// had the definition in collection.cpp.o; fail loudly instead of jumping to 0.
#[no_mangle]
pub extern "C" fn realm_rs_collection_weak_missing() -> ! {
    let msg = b"realm-core-rs: collection.rs weak thunk target is not linked\n";
    unsafe {
        write(2, msg.as_ptr(), msg.len());
        abort()
    }
}

extern "C" {
    fn write(fd: i32, buf: *const u8, n: usize) -> isize;
    fn abort() -> !;
}

extern "C-unwind" {
    fn realm_rs_bpt_string_c1(this: *mut u8, alloc: *const u8);
    fn realm_rs_bpt_string_d1(this: *mut u8);
    fn realm_rs_bpt_mixed_c1(this: *mut u8, alloc: *const u8);
    fn realm_rs_bpt_mixed_d1(this: *mut u8);
    fn realm_rs_bpt_mixed_get(ret: *mut MixedV, this: *const u8, n: usize) -> *mut MixedV;
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

#[cold]
unsafe fn assert_failed(line: i64, msg: &'static [u8]) -> ! {
    let mut empty: [usize; 2] = [0, 0];
    util_terminate(msg.as_ptr(), COLLECTION_CPP.as_ptr(), line, &mut empty)
}

#[inline]
unsafe fn vbegin(v: *const u8) -> *mut u8 {
    *fld::<*mut u8>(v, L::StdVector_start)
}
#[inline]
unsafe fn vend(v: *const u8) -> *mut u8 {
    *fld::<*mut u8>(v, L::StdVector_finish)
}
#[inline]
unsafe fn vcap(v: *const u8) -> *mut u8 {
    *fld::<*mut u8>(v, L::StdVector_end_of_storage)
}

/// `std::vector<T>::emplace_back` / `push_back` of a trivially relocatable
/// `es`-byte element (`_M_realloc_append` when full): the new buffer is
/// `size + max(size, 1)` elements, the new element is written first, the old
/// ones relocated, then the old buffer freed. Returns the new element.
pub(crate) unsafe fn vec_append(v: *mut u8, es: usize, elem: *const u8) -> *mut u8 {
    let end = vend(v);
    if end != vcap(v) {
        core::ptr::copy_nonoverlapping(elem, end, es);
        *fld::<*mut u8>(v, L::StdVector_finish) = end.add(es);
        return end;
    }
    let begin = vbegin(v);
    let size = (end as usize - begin as usize) / es;
    let max = (isize::MAX as usize) / es;
    if size == max {
        throw_length_error(b"vector::_M_realloc_append\0");
    }
    let mut len = size + size.max(1);
    if len < size || len > max {
        len = max;
    }
    let nb = operator_new(len * es);
    let slot = nb.add(size * es);
    core::ptr::copy_nonoverlapping(elem, slot, es);
    if size != 0 {
        core::ptr::copy_nonoverlapping(begin, nb, size * es);
    }
    if !begin.is_null() {
        operator_delete(begin, vcap(v) as usize - begin as usize);
    }
    *fld::<*mut u8>(v, L::StdVector_start) = nb;
    *fld::<*mut u8>(v, L::StdVector_finish) = slot.add(es);
    *fld::<*mut u8>(v, L::StdVector_end_of_storage) = nb.add(len * es);
    slot
}

/// `ctrl.matches.back().push_back(val)`
unsafe fn push_match(ctrl: *mut u8, val: &MixedV) {
    let matches = ctrl.add(L::QueryCtrlBlock_matches);
    let back = vend(matches).sub(VEC);
    vec_append(back, MIXED, (val as *const MixedV).cast());
}

/// `Mixed(StringData)`: null data gives a null Mixed.
#[inline]
fn mixed_from_string(s: StringData) -> MixedV {
    if s.data.is_null() {
        MixedV::NULL
    } else {
        MixedV([(L::DataType_String + 1) as u64, s.data as u64, s.size as u64])
    }
}

/// `Mixed(ObjLink(table_key, obj_key))`: an ObjLink is falsy (null Mixed)
/// unless both keys are set.
#[inline]
fn mixed_from_link(table: u32, key: i64) -> MixedV {
    if table != L::TableKey_null_value && key != -1 {
        MixedV([(L::DataType_TypedLink + 1) as u64, key as u64, table as u64])
    } else {
        MixedV::NULL
    }
}

// ---------------------------------------------------------------------------
// _impl helpers
// ---------------------------------------------------------------------------

/// `size_t _impl::virtual2real(const std::vector<size_t>&, size_t) noexcept`
#[export_name = "_ZN5realm5_impl12virtual2realERKSt6vectorImSaImEEm"]
pub unsafe extern "C" fn virtual2real_vec(vec: *const u8, mut ndx: usize) -> usize {
    let mut p = vbegin(vec) as *const usize;
    let e = vend(vec) as *const usize;
    while p != e {
        if *p > ndx {
            break;
        }
        ndx = ndx.wrapping_add(1);
        p = p.add(1);
    }
    ndx
}

/// `BPlusTree<ObjKey>::LeafNode` as its `Array` base, given the node pointer.
#[inline]
unsafe fn objkey_leaf(node: *mut u8) -> ArrayPtr {
    ArrayPtr(node.add(L::BPlusTreeObjKey_LeafNode_ARRAY_BASE))
}

/// `ArrayKey::get(i)`: keys are stored plus one.
#[inline]
unsafe fn objkey_leaf_get(leaf: ArrayPtr, i: usize) -> i64 {
    leaf.get(i).wrapping_sub(1)
}

#[inline]
fn is_unresolved(key: i64) -> bool {
    key <= -2
}

/// `m_root->bptree_traverse(func)` with a Rust callback for the lambda.
unsafe fn traverse(tree: *const u8, obj: *mut u8, cb: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> u32) {
    let root = *fld::<*mut u8>(tree, L::BPlusTreeBase_m_root);
    let f: unsafe extern "C-unwind" fn(
        *mut u8,
        *mut u8,
        unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> u32,
    ) -> bool = core::mem::transmute(vfn(root, L::BPlusTreeNode_bptree_traverse_VSLOT));
    f(root, obj, cb);
}

#[repr(C)]
struct V2R {
    adjust: usize,
    ndx: usize,
}

/// The lambda in `virtual2real(const BPlusTree<ObjKey>*, size_t)`.
unsafe extern "C-unwind" fn virtual2real_cb(obj: *mut u8, node: *mut u8, offset: usize) -> u32 {
    let cap = &mut *(obj as *mut V2R);
    let leaf = objkey_leaf(node);
    let sz = leaf.size();
    for i in 0..sz {
        if i.wrapping_add(offset) == cap.ndx {
            return 1; // IteratorControl::Stop
        }
        if is_unresolved(objkey_leaf_get(leaf, i)) {
            cap.adjust += 1;
        }
    }
    0 // IteratorControl::AdvanceToNext
}

/// `size_t _impl::virtual2real(const BPlusTree<ObjKey>*, size_t) noexcept`
#[export_name = "_ZN5realm5_impl12virtual2realEPKNS_9BPlusTreeINS_6ObjKeyEEEm"]
pub unsafe extern "C-unwind" fn virtual2real_tree(tree: *const u8, ndx: usize) -> usize {
    let root = *fld::<*const u8>(tree, L::BPlusTreeBase_m_root);
    if node_get_context_flag(root) {
        let mut cap = V2R { adjust: 0, ndx };
        traverse(tree, (&mut cap as *mut V2R).cast(), virtual2real_cb);
        return ndx.wrapping_sub(cap.adjust);
    }
    ndx
}

/// `size_t _impl::real2virtual(const std::vector<size_t>&, size_t) noexcept`
#[export_name = "_ZN5realm5_impl12real2virtualERKSt6vectorImSaImEEm"]
pub unsafe extern "C" fn real2virtual(vec: *const u8, ndx: usize) -> usize {
    // std::lower_bound
    let first = vbegin(vec) as *const usize;
    let mut lo = first;
    let mut len = (vend(vec) as usize - first as usize) / 8;
    while len > 0 {
        let half = len >> 1;
        let mid = lo.add(half);
        if *mid < ndx {
            lo = mid.add(1);
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    let n = (lo as usize - first as usize) / 8;
    ndx.wrapping_sub(n)
}

/// The lambda in `update_unresolved`: `vec.push_back(i + offset)`.
unsafe extern "C-unwind" fn update_unresolved_cb(vec: *mut u8, node: *mut u8, offset: usize) -> u32 {
    let leaf = objkey_leaf(node);
    let sz = leaf.size();
    for i in 0..sz {
        if is_unresolved(objkey_leaf_get(leaf, i)) {
            let v = i.wrapping_add(offset);
            vec_append(vec, 8, (&v as *const usize).cast());
        }
    }
    0
}

/// `void _impl::update_unresolved(std::vector<size_t>&, const BPlusTree<ObjKey>*)`
#[export_name = "_ZN5realm5_impl17update_unresolvedERSt6vectorImSaImEEPKNS_9BPlusTreeINS_6ObjKeyEEE"]
pub unsafe extern "C-unwind" fn update_unresolved(vec: *mut u8, tree: *const u8) {
    *fld::<*mut u8>(vec, L::StdVector_finish) = vbegin(vec);
    if !tree.is_null() {
        let root = *fld::<*const u8>(tree, L::BPlusTreeBase_m_root);
        if !root.is_null() && node_get_context_flag(root) {
            traverse(tree, vec, update_unresolved_cb);
        }
    }
}

/// Inline `BPlusTree<ObjKey>::get(n)`: the cached leaf if it covers `n`.
unsafe fn objkey_tree_get(tree: *const u8, n: usize) -> i64 {
    let b = *fld::<usize>(tree, L::BPlusTreeBase_m_cached_leaf_begin);
    let e = *fld::<usize>(tree, L::BPlusTreeBase_m_cached_leaf_end);
    if b <= n && n < e {
        let leaf = ArrayPtr((tree as *mut u8).add(L::BPlusTreeObjKey_m_leaf_cache + L::BPlusTreeObjKey_LeafNode_ARRAY_BASE));
        return objkey_leaf_get(leaf, n - b);
    }
    bptree_objkey_get_uncached(tree, n)
}

/// `void _impl::check_for_last_unresolved(BPlusTree<ObjKey>*)`
#[export_name = "_ZN5realm5_impl25check_for_last_unresolvedEPNS_9BPlusTreeINS_6ObjKeyEEE"]
pub unsafe extern "C-unwind" fn check_for_last_unresolved(tree: *mut u8) {
    if tree.is_null() {
        return;
    }
    let sz = *fld::<usize>(tree, L::BPlusTreeBase_m_size);
    for n in 0..sz {
        if is_unresolved(objkey_tree_get(tree, n)) {
            return;
        }
    }
    node_set_context_flag(*fld::<*mut u8>(tree, L::BPlusTreeBase_m_root), false);
}

/// `size_t _impl::get_collection_size_from_ref(ref_type, Allocator&)`
#[export_name = "_ZN5realm5_impl28get_collection_size_from_refEmRNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn get_collection_size_from_ref(r: usize, alloc: *const u8) -> usize {
    if r == 0 {
        return 0;
    }
    let mut arr = stack_array(alloc);
    let a = arr.ptr();
    a.init_from_ref(r);
    if *fld::<bool>(a.0, L::Array_m_is_inner_bptree_node) {
        // This is a BPlusTree: arr.back() >> 1
        (a.get(a.size() - 1) as usize) >> 1
    } else if a.has_refs() {
        // This is a dictionary
        let key_ref = a.get_as_ref(0);
        get_collection_size_from_ref(key_ref, alloc)
    } else {
        a.size()
    }
}

// ---------------------------------------------------------------------------
// Collection
// ---------------------------------------------------------------------------

/// `Collection::~Collection()` (D2 / D1: nothing to do)
#[export_name = "_ZN5realm10CollectionD2Ev"]
pub extern "C" fn collection_d2(_this: *mut u8) {}
/// `Collection::~Collection()` (D1)
#[export_name = "_ZN5realm10CollectionD1Ev"]
pub extern "C" fn collection_d1(_this: *mut u8) {}
/// `Collection::~Collection()` (D0, deleting)
#[export_name = "_ZN5realm10CollectionD0Ev"]
pub unsafe extern "C" fn collection_d0(this: *mut u8) {
    operator_delete(this, L::Collection_SIZE);
}

/// A `BPlusTree<StringData>` / `BPlusTree<Mixed>` local, destroyed on scope
/// exit and on unwind.
struct LocalTree<const N: usize> {
    buf: [u64; N],
    d1: unsafe extern "C-unwind" fn(*mut u8),
}
impl<const N: usize> LocalTree<N> {
    #[inline]
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    /// Inline `BPlusTreeBase::set_parent(parent, ndx)` on a detached tree,
    /// then `init_from_parent()`.
    unsafe fn attach_to(&mut self, parent: ArrayPtr, ndx: usize) {
        let t = self.ptr();
        *fld::<*mut u8>(t, L::BPlusTreeBase_m_parent) = parent.as_array_parent();
        *fld::<usize>(t, L::BPlusTreeBase_m_ndx_in_parent) = ndx;
        let r = parent.get_as_ref(ndx);
        if r != 0 {
            bptree_base_init_from_ref(t, r);
        }
    }
    unsafe fn size(&mut self) -> usize {
        *fld::<usize>(self.ptr(), L::BPlusTreeBase_m_size)
    }
}
impl<const N: usize> Drop for LocalTree<N> {
    fn drop(&mut self) {
        unsafe { (self.d1)(self.buf.as_mut_ptr().cast()) }
    }
}

const BTS_WORDS: usize = L::BPlusTreeString_SIZE / 8;
const BTM_WORDS: usize = L::BPlusTreeMixed_SIZE / 8;

/// The `BPlusTree<StringData>` local itself must not move after
/// construction (its leaf cache points into it), so it is built in place.
macro_rules! local_tree {
    ($name:ident, $words:expr, $c1:ident, $d1:ident, $alloc:expr) => {
        let mut $name = LocalTree::<$words> { buf: [0; $words], d1: $d1 };
        $c1($name.ptr(), $alloc);
    };
}

#[repr(C)]
struct FindFirstStr {
    result: usize,
    value: StringData,
}

/// The lambda in `BPlusTree<StringData>::find_first(value)`.
unsafe extern "C-unwind" fn find_first_str_cb(obj: *mut u8, node: *mut u8, offset: usize) -> u32 {
    let cap = &mut *(obj as *mut FindFirstStr);
    let leaf = node.add(L::BPlusTreeString_LeafNode_ARRAY_BASE);
    let sz = crate::array_string::size(leaf);
    let i = array_string_find_first(leaf, cap.value, 0, sz);
    if i < sz {
        cap.result = i + offset;
        return 1;
    }
    0
}

/// The lambda in `BPlusTree<StringData>::for_all(callback)` with the
/// `ctrl.matches.back().push_back(k)` callback of `get_any`.
unsafe extern "C-unwind" fn for_all_keys_cb(ctrl: *mut u8, node: *mut u8, _offset: usize) -> u32 {
    let leaf = node.add(L::BPlusTreeString_LeafNode_ARRAY_BASE);
    let sz = crate::array_string::size(leaf);
    for i in 0..sz {
        let k = array_string_get(leaf, i);
        push_match(ctrl, &mixed_from_string(k));
    }
    0
}

/// `pe.get_key() == "@keys"`
unsafe fn key_is_at_keys(pe: *const u8) -> bool {
    let len = *fld::<usize>(pe, L::StdString_len);
    let data = *fld::<*const u8>(pe, L::StdString_ptr);
    len == 5 && core::slice::from_raw_parts(data, 5) == b"@keys"
}

#[inline]
unsafe fn pe_type(pe: *const u8) -> i32 {
    *fld::<i32>(pe, L::PathElement_m_type)
}

#[inline]
unsafe fn pe_key(pe: *const u8) -> StringData {
    StringData { data: *fld::<*const u8>(pe, L::StdString_ptr), size: *fld::<usize>(pe, L::StdString_len) }
}

/// `static void Collection::get_any(QueryCtrlBlock&, Mixed, size_t)`
#[export_name = "_ZN5realm10Collection7get_anyERNS0_14QueryCtrlBlockENS_5MixedEm"]
pub unsafe extern "C-unwind" fn get_any(ctrl: *mut u8, val_in: MixedV, index: usize) {
    // Mixed is trivially copyable: passed by value, in memory.
    let mut val = val_in;
    let path = ctrl.add(L::QueryCtrlBlock_path);
    let path_size = ((vend(path) as usize - vbegin(path) as usize) / PE).wrapping_sub(index);
    let pe = vbegin(path).add(index * PE);
    let end_of_path = path_size == 1;
    let alloc = *fld::<*const u8>(ctrl, L::QueryCtrlBlock_alloc);

    if end_of_path {
        let empty = [0u64; 3];
        vec_append(ctrl.add(L::QueryCtrlBlock_matches), VEC, empty.as_ptr().cast());
    }

    let t = pe_type(pe);
    let is_key = t == L::PathElement_Type_key;
    let is_all = t == L::PathElement_Type_all;
    let is_ndx = t == L::PathElement_Type_index;

    if val.type_is(L::DataType_Dictionary) && (is_key || is_all) {
        let r = val.int_val() as usize;
        if r == 0 {
            return;
        }
        let mut top = stack_array(alloc);
        let top = top.ptr();
        top.init_from_ref(r);

        local_tree!(keys, BTS_WORDS, realm_rs_bpt_string_c1, realm_rs_bpt_string_d1, alloc);
        keys.attach_to(top, 0);
        let mut start = 0usize;
        let mut finish = keys.size();
        if finish != 0 {
            if is_key {
                let mut cap = FindFirstStr { result: NPOS, value: pe_key(pe) };
                traverse(keys.ptr(), (&mut cap as *mut FindFirstStr).cast(), find_first_str_cb);
                start = cap.result;
                if start == NPOS {
                    if key_is_at_keys(pe) {
                        *fld::<bool>(ctrl, L::QueryCtrlBlock_path_only_unary_keys) = false;
                        if !end_of_path {
                            assert_failed(166, b"Assertion failed: end_of_path\0");
                        }
                        traverse(keys.ptr(), ctrl, for_all_keys_cb);
                    } else if end_of_path {
                        push_match(ctrl, &MixedV::NULL);
                    }
                    return;
                }
                finish = start + 1;
            }
            local_tree!(values, BTM_WORDS, realm_rs_bpt_mixed_c1, realm_rs_bpt_mixed_d1, alloc);
            values.attach_to(top, 1);
            while start < finish {
                realm_rs_bpt_mixed_get(&mut val, values.ptr(), start);
                if end_of_path {
                    push_match(ctrl, &val);
                } else {
                    get_any(ctrl, val, index + 1);
                }
                start += 1;
            }
        }
    } else if val.type_is(L::DataType_List) && (is_ndx || is_all) {
        let r = val.int_val() as usize;
        if r == 0 {
            return;
        }
        local_tree!(list, BTM_WORDS, realm_rs_bpt_mixed_c1, realm_rs_bpt_mixed_d1, alloc);
        bptree_base_init_from_ref(list.ptr(), r);
        let sz = list.size();
        if sz != 0 {
            let mut start = 0usize;
            let mut finish = sz;
            if is_ndx {
                start = *fld::<i64>(pe, L::PathElement_int_val) as usize;
                if start == usize::MAX {
                    start = sz - 1;
                }
                if start < sz {
                    finish = start + 1;
                }
            }
            while start < finish {
                realm_rs_bpt_mixed_get(&mut val, list.ptr(), start);
                if end_of_path {
                    push_match(ctrl, &val);
                } else {
                    get_any(ctrl, val, index + 1);
                }
                start += 1;
            }
        }
    } else if val.type_is(L::DataType_TypedLink) && is_key {
        let group = *fld::<*mut u8>(ctrl, L::QueryCtrlBlock_group);
        let mut obj = [0u64; L::Obj_SIZE / 8];
        let o = obj.as_mut_ptr() as *mut u8;
        group_get_object(o, group, val.0[1] as i64, val.0[2] as u32);
        let table = *fld::<TableRef>(o, L::Obj_m_table);
        let col = table_get_column_key(table_ref_arrow(&table), pe_key(pe));
        if col != L::ColKey_null_value {
            obj_get_any(&mut val, o, col);
            if end_of_path {
                push_match(ctrl, &val);
            } else {
                if val.type_is(L::DataType_Link) {
                    let key = val.int_val();
                    let target = obj_get_target_table(o, col);
                    let tk = *fld::<u32>(table_ref_arrow(&target), L::Table_m_key);
                    val = mixed_from_link(tk, key);
                }
                get_any(ctrl, val, index + 1);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// CollectionBase
// ---------------------------------------------------------------------------

/// `UpdateStatus CollectionBase::do_init_from_parent(BPlusTreeBase*, ref_type, bool)`
#[export_name = "_ZN5realm14CollectionBase19do_init_from_parentEPNS_13BPlusTreeBaseEmb"]
pub unsafe extern "C-unwind" fn do_init_from_parent(tree: *mut u8, r: usize, allow_create: bool) -> i32 {
    if r != 0 {
        bptree_base_init_from_ref(tree, r);
    } else {
        if !allow_create {
            // tree->detach(): m_root = nullptr
            let root = core::mem::replace(&mut *fld::<*mut u8>(tree, L::BPlusTreeBase_m_root), core::ptr::null_mut());
            if !root.is_null() {
                let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(root, VS_NODE_D0));
                d0(root);
            }
            return L::UpdateStatus_Detached;
        }
        // The ref in the column was NULL, create the tree in place.
        bptree_base_create(tree);
        if (*fld::<*mut u8>(tree, L::BPlusTreeBase_m_root)).is_null() {
            assert_failed(252, b"Assertion failed: tree->is_attached()\0");
        }
    }
    L::UpdateStatus_Updated
}

/// `std::vector<PathElement>` local, destroyed on scope exit and on unwind.
struct PathVec([u64; 3]);
impl PathVec {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for PathVec {
    fn drop(&mut self) {
        unsafe {
            let v = self.ptr();
            let mut p = vbegin(v);
            while p != vend(v) {
                pe_destroy(p);
                p = p.add(PE);
            }
            let b = vbegin(v);
            if !b.is_null() {
                operator_delete(b, vcap(v) as usize - b as usize);
            }
        }
    }
}

/// `PathElement::~PathElement()`
unsafe fn pe_destroy(p: *mut u8) {
    if pe_type(p) == L::PathElement_Type_key {
        std_string_dispose(p);
    }
}

/// `PathElement& PathElement::operator=(const PathElement&)`. PathElement has
/// no move assignment (the user-declared copy assignment suppresses it), so
/// `vector::erase` copies.
unsafe fn pe_copy_assign(dst: *mut u8, src: *const u8) {
    let dst_key = pe_type(dst) == L::PathElement_Type_key;
    let src_key = pe_type(src) == L::PathElement_Type_key;
    if dst_key && !src_key {
        std_string_dispose(dst);
    }
    if src_key {
        if dst_key {
            std_string_assign(dst, src);
        } else {
            let k = pe_key(src);
            std_string_from_bytes(dst, core::slice::from_raw_parts(k.data, k.size));
        }
    } else {
        *fld::<i64>(dst, L::PathElement_int_val) = *fld::<i64>(src, L::PathElement_int_val);
    }
    *fld::<i32>(dst, L::PathElement_m_type) = pe_type(src);
}

/// `std::vector<PathElement>::erase(begin())` (`_M_erase`)
unsafe fn path_erase_front(v: *mut u8) {
    let b = vbegin(v);
    let e = vend(v);
    let mut p = b;
    while p.add(PE) != e {
        pe_copy_assign(p, p.add(PE));
        p = p.add(PE);
    }
    let last = e.sub(PE);
    *fld::<*mut u8>(v, L::StdVector_finish) = last;
    pe_destroy(last);
}

/// `std::string` local, disposed on scope exit and on unwind.
struct LocalString([u64; L::StdString_SIZE / 8]);
impl LocalString {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalString {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.0.as_mut_ptr().cast()) }
    }
}

/// `util::Printable` (24 bytes): type, then the value.
#[repr(C)]
struct Printable {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
}
const _: () = assert!(
    core::mem::size_of::<Printable>() == L::Printable_SIZE
        && L::Printable_m_string_len == 8
        && L::Printable_m_callback_data == 8
        && L::Printable_m_callback_fn == 16
        && L::StringView_len_then_ptr
);

fn p_string(data: *const u8, len: usize) -> Printable {
    Printable { kind: L::Printable_Type_String, _pad: 0, a: len as u64, b: data as u64 }
}

/// The callback of `Printable(const std::vector<PathElement>&)`:
/// `out << *static_cast<const Path*>(obj)`.
unsafe extern "C-unwind" fn print_path(out: *mut u8, obj: *const u8) {
    ostream_insert_path(out, obj);
}

/// `inline std::string_view collection_type_name(CollectionType, bool = false)`
fn collection_type_name(t: i32) -> &'static [u8] {
    match t as u32 {
        L::CollectionType_List => b"list",
        L::CollectionType_Set => b"set",
        L::CollectionType_Dictionary => b"dictionary",
        _ => b"",
    }
}

/// `void CollectionBase::out_of_bounds(const char*, size_t, size_t) const`
#[export_name = "_ZNK5realm14CollectionBase13out_of_boundsEPKcmm"]
pub unsafe extern "C-unwind" fn out_of_bounds(this: *const u8, msg: *const u8, index: usize, size: usize) -> ! {
    // auto path = get_short_path();
    let mut path = PathVec([0; 3]);
    let gsp: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 = core::mem::transmute(vfn(this, VS_GET_SHORT_PATH));
    gsp(path.ptr(), this);
    path_erase_front(path.ptr());

    let pe = PendingException::new(L::OutOfBounds_SIZE);
    // Arguments are evaluated right to left.
    let prop = collection_get_property_name(this);
    let get_obj: unsafe extern "C-unwind" fn(*const u8) -> *const u8 =
        core::mem::transmute(vfn(this, L::CollectionBase_get_obj_VSLOT));
    let table = *fld::<TableRef>(get_obj(this), L::Obj_m_table);
    let class_name = table_get_class_name(const_table_ref_arrow(&table));
    let gct: unsafe extern "C-unwind" fn(*const u8) -> i32 = core::mem::transmute(vfn(this, VS_GET_COLLECTION_TYPE));
    let type_name = collection_type_name(gct(this));
    let msg_len = libc_strlen(msg);
    let args = [
        p_string(msg, msg_len),
        p_string(type_name.as_ptr(), type_name.len()),
        p_string(class_name.data, class_name.size),
        p_string(prop.data, prop.size),
        Printable {
            kind: L::Printable_Type_Callback,
            _pad: 0,
            a: path.ptr() as u64,
            b: print_path as *const () as usize as u64,
        },
    ];
    let mut s = LocalString([0; L::StdString_SIZE / 8]);
    util_format(s.ptr(), b"%1 on %2 '%3.%4%5'\0".as_ptr(), args.as_ptr().cast(), args.len());
    out_of_bounds_ctor(pe.ptr(), *fld::<usize>(s.ptr(), L::StdString_len), *fld::<*const u8>(s.ptr(), L::StdString_ptr), index, size);
    drop(s);
    pe.throw(&raw const TI_OUT_OF_BOUNDS, out_of_bounds_d1)
}

extern "C" {
    #[link_name = "strlen"]
    fn libc_strlen(s: *const u8) -> usize;
}

// ---------------------------------------------------------------------------
// Collection vtable and RTTI
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct Slot(*const u8);
const _: () = assert!(core::mem::size_of::<Slot>() == 8);
unsafe impl Sync for Slot {}

#[export_name = "_ZTSN5realm10CollectionE"]
pub static TS_COLLECTION: [u8; 21] = *b"N5realm10CollectionE\0";

#[export_name = "_ZTIN5realm10CollectionE"]
pub static TI_COLLECTION: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_COLLECTION.as_ptr()),
];

/// The abstract class's vtable, as the oracle emits it: the destructor slots
/// are null and the pure virtuals point at `__cxa_pure_virtual`.
#[export_name = "_ZTVN5realm10CollectionE"]
pub static VTABLE_COLLECTION: [Slot; 13] = [
    Slot(core::ptr::null()),
    Slot((&raw const TI_COLLECTION).cast()),
    Slot(core::ptr::null()),
    Slot(core::ptr::null()),
    Slot(cxa_pure_virtual as *const u8),
    Slot(cxa_pure_virtual as *const u8),
    Slot(collection_to_json as *const u8),
    Slot(cxa_pure_virtual as *const u8),
    Slot(collection_insert_collection as *const u8),
    Slot(collection_set_collection as *const u8),
    Slot(cxa_pure_virtual as *const u8),
    Slot(cxa_pure_virtual as *const u8),
    Slot(cxa_pure_virtual as *const u8),
];
