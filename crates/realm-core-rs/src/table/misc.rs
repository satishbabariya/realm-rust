//! Table lifecycle and refresh (detach, create_empty_table,
//! update_from_parent, refresh_accessor_tree), the table type, equality,
//! `LinkChain::add`, and the `WrappedAllocator` members whose comdats
//! table.o was the first definer of.

use super::columns::{is_tagged, make_tagged, tagged_int, top_get, vslot, CLUSTER_TREE_SIZE};
use super::index::{get_column_name, refresh_index_accessors, search_index_type};
use super::objects::{get_object_with_primary_key, obj_get_any, remove_object, size, tree_get};
use super::*;
use crate::abi::array::{create_static, destroy_deep_ref, StackArray};
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cluster_tree::{tree_init_from_parent, tree_traverse, tree_update_from_parent};
use crate::db::{p_bytes, p_callback, Printable};
use crate::spec::{spec_init_ref, spec_of_mut};


// Allocator layout and vtable slots.
const ALLOC_BASELINE: usize = L::Allocator_m_baseline;
const ALLOC_REF_TRANSLATION_PTR: usize = L::Allocator_m_ref_translation_ptr;
const ALLOC_STORAGE_VERSIONING: usize = L::Allocator_m_storage_versioning_counter;
const WA_ALLOC: usize = L::WrappedAllocator_m_alloc;
const WRAPPED_ALLOCATOR_SIZE: usize = 0x48;
// LinkChain: vector<ExtendedColumnKey> m_link_cols, ConstTableRef m_current_table, m_base_table.
const LINK_CHAIN_LINK_COLS: usize = 0;
const LINK_CHAIN_CURRENT_TABLE: usize = 0x18;
const VS_ALLOC_VERIFY: usize = 0x10;
const VS_ALLOC_DO_REALLOC: usize = 0x20;
const VS_ALLOC_DO_FREE: usize = 0x28;
const VS_ALLOC_XOVER: usize = 0x38;
const _: () = assert!(ALLOC_BASELINE == 8 && ALLOC_REF_TRANSLATION_PTR == 0x18 && ALLOC_STORAGE_VERSIONING == 0x28 && WA_ALLOC == 0x40);

// ---------------------------------------------------------------------------
// WrappedAllocator
// ---------------------------------------------------------------------------

/// `WrappedAllocator::~WrappedAllocator()` (D1/D2): nothing to do.
#[export_name = "_ZN5realm16WrappedAllocatorD1Ev"]
pub extern "C" fn wrapped_allocator_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm16WrappedAllocatorD2Ev"]
pub extern "C" fn wrapped_allocator_d2(_this: *mut u8) {}
/// `WrappedAllocator::~WrappedAllocator()` (D0)
#[export_name = "_ZN5realm16WrappedAllocatorD0Ev"]
pub unsafe extern "C" fn wrapped_allocator_d0(this: *mut u8) {
    operator_delete(this, WRAPPED_ALLOCATOR_SIZE);
}

/// After `m_alloc->do_alloc/do_realloc`: `bump_storage_version()`, then copy
/// the baseline (relaxed) and the ref translation pointer (seq_cst).
unsafe fn wa_sync(this: *mut u8) {
    let a: *mut u8 = rd(this, WA_ALLOC);
    (*(this.add(ALLOC_STORAGE_VERSIONING) as *const AtomicU64)).fetch_add(1, Ordering::AcqRel);
    let base = (*(a.add(ALLOC_BASELINE) as *const AtomicU64)).load(Ordering::Relaxed);
    (*(this.add(ALLOC_BASELINE) as *const AtomicU64)).store(base, Ordering::Relaxed);
    let rt = (*(a.add(ALLOC_REF_TRANSLATION_PTR) as *const AtomicU64)).load(Ordering::SeqCst);
    (*(this.add(ALLOC_REF_TRANSLATION_PTR) as *const AtomicU64)).store(rt, Ordering::SeqCst);
}

/// `MemRef WrappedAllocator::do_realloc(ref_type, char*, size_t, size_t)`
#[export_name = "_ZN5realm16WrappedAllocator10do_reallocEmPcmm"]
pub unsafe extern "C-unwind" fn wrapped_allocator_do_realloc(this: *mut u8, r: usize, addr: *mut u8, old_size: usize, new_size: usize) -> MemRef {
    let a: *mut u8 = rd(this, WA_ALLOC);
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, *mut u8, usize, usize) -> MemRef = vslot(a, VS_ALLOC_DO_REALLOC);
    let result = f(a, r, addr, old_size, new_size);
    wa_sync(this);
    result
}

/// `void WrappedAllocator::do_free(ref_type, char*) noexcept`
#[export_name = "_ZN5realm16WrappedAllocator7do_freeEmPc"]
pub unsafe extern "C" fn wrapped_allocator_do_free(this: *mut u8, r: usize, addr: *mut u8) {
    let a: *mut u8 = rd(this, WA_ALLOC);
    let f: unsafe extern "C" fn(*mut u8, usize, *mut u8) = vslot(a, VS_ALLOC_DO_FREE);
    f(a, r, addr)
}

/// `void WrappedAllocator::verify() const`
#[export_name = "_ZNK5realm16WrappedAllocator6verifyEv"]
pub unsafe extern "C-unwind" fn wrapped_allocator_verify(this: *const u8) {
    let a: *mut u8 = rd(this, WA_ALLOC);
    let f: unsafe extern "C-unwind" fn(*const u8) = vslot(a, VS_ALLOC_VERIFY);
    f(a)
}

/// `void WrappedAllocator::get_or_add_xover_mapping(RefTranslation&, size_t, size_t, size_t)`
#[export_name = "_ZN5realm16WrappedAllocator24get_or_add_xover_mappingERNS_9Allocator14RefTranslationEmmm"]
pub unsafe extern "C-unwind" fn wrapped_allocator_xover(this: *mut u8, txl: *mut u8, index: usize, offset: usize, size: usize) {
    let a: *mut u8 = rd(this, WA_ALLOC);
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize, usize, usize) = vslot(a, VS_ALLOC_XOVER);
    f(a, txl, index, offset, size)
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/// `void Table::detach(LifeCycleCookie) noexcept`
#[export_name = "_ZN5realm5Table6detachENS0_15LifeCycleCookieE"]
pub unsafe extern "C" fn detach(t: *mut u8, cookie: u32) {
    wr(t, COOKIE, cookie);
    // m_alloc.bump_instance_version()
    (*(t.add(L::Allocator_m_instance_versioning_counter) as *const AtomicU64)).fetch_add(1, Ordering::AcqRel);
}

/// `void Table::fully_detach() noexcept`
#[export_name = "_ZN5realm5Table12fully_detachEv"]
pub unsafe extern "C" fn fully_detach(t: *mut u8) {
    crate::spec::spec_detach(spec_of_mut(t));
    arr(t, TOP).detach();
    arr(t, INDEX_REFS).detach();
    arr(t, OPPOSITE_TABLE).detach();
    arr(t, OPPOSITE_COLUMN).detach();
    // m_index_accessors.clear()
    let v = &mut *vec::<*mut u8>(t, INDEX_ACCESSORS);
    let mut p = v.b;
    while p != v.e {
        if !(*p).is_null() {
            virtual_d0(*p);
        }
        p = p.add(1);
    }
    v.e = v.b;
}

/// `Spec::init_from_parent()`
unsafe fn spec_init_from_parent(t: *mut u8) {
    spec_init_ref(spec_of_mut(t), arr(t, SPEC_TOP).get_ref_from_parent());
}

/// `static ref_type Table::create_empty_table(Allocator&, TableKey)`
#[export_name = "_ZN5realm5Table18create_empty_tableERNS_9AllocatorENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn create_empty_table(a: *mut u8, k: u32) -> usize {
    let vt = (&raw const ARRAY_VTABLE).cast::<u8>();
    let mut top_buf = StackArray::new(vt.add(0x10), vt.add(0x50), a);
    let top = top_buf.ptr();
    // DeepArrayDestroyGuard dg(&top)
    struct DeepGuard(ArrayPtr, bool);
    impl Drop for DeepGuard {
        fn drop(&mut self) {
            if self.1 && unsafe { self.0.is_attached() } {
                unsafe { self.0.destroy_deep() }
            }
        }
    }
    // DeepArrayRefDestroyGuard dg_2(alloc)
    struct RefGuard(usize, *const u8);
    impl Drop for RefGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe { destroy_deep_ref(self.0, self.1) }
            }
        }
    }
    top.create(L::NodeHeader_type_HasRefs, false);
    let mut dg = DeepGuard(top, true);
    let mut dg_2 = RefGuard(0, a);
    let add_ref = |dg_2: &mut RefGuard, mem: MemRef| {
        dg_2.0 = mem.r#ref;
        top.add(mem.r#ref as i64);
        dg_2.0 = 0;
    };
    add_ref(&mut dg_2, crate::spec::create_empty_spec(a));
    top.add(0); // Old position for columns
    add_ref(&mut dg_2, crate::cluster::create_empty_cluster(a));
    top.add(make_tagged(k as u64) as i64);
    add_ref(&mut dg_2, create_static(L::NodeHeader_type_HasRefs, false, L::NodeHeader_wtype_Bits, 0, 0, a));
    top.add(make_tagged(0) as i64); // Column key
    top.add(make_tagged(0) as i64); // Version
    dg.1 = false;
    add_ref(&mut dg_2, create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, 0, 0, a));
    add_ref(&mut dg_2, create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, 0, 0, a));
    top.add(0); // Sequence number
    top.add(0); // Collision_map
    top.add(0); // pk col key
    top.add(0); // flags
    top.add(0); // tombstones
    drop(dg_2);
    drop(dg);
    top.r#ref()
}

/// `util::Logger* Table::get_logger() const noexcept`
#[export_name = "_ZNK5realm5Table10get_loggerEv"]
pub unsafe extern "C" fn get_logger(t: *const u8) -> *mut u8 {
    let repl = get_repl(t);
    if repl.is_null() {
        core::ptr::null_mut()
    } else {
        rd(repl, L::Replication_m_logger)
    }
}

/// `m_table_type` from the flags slot of `m_top`, or `TopLevel`.
unsafe fn read_table_type(t: *mut u8) -> u8 {
    if arr(t, TOP).size() > TOP_FLAGS {
        (tagged_int(top_get(t, TOP_FLAGS)) & TABLE_TYPE_MASK) as u8
    } else {
        TYPE_TOP_LEVEL
    }
}

/// `void Table::update_from_parent() noexcept`
#[export_name = "_ZN5realm5Table18update_from_parentEv"]
pub unsafe extern "C" fn update_from_parent(t: *mut u8) {
    if arr(t, TOP).is_attached() {
        arr(t, TOP).init_from_parent();
        spec_init_from_parent(t);
        tree_update_from_parent(t.add(CLUSTERS));
        arr(t, INDEX_REFS).init_from_parent();
        let v = *vec::<*mut u8>(t, INDEX_ACCESSORS);
        let mut p = v.b;
        while p != v.e {
            let index = *p;
            if !index.is_null() {
                // SearchIndex::update_from_parent: m_root_array->init_from_parent()
                ArrayPtr(rd::<*mut u8>(index, L::SearchIndex_m_root_array)).init_from_parent();
            }
            p = p.add(1);
        }
        arr(t, OPPOSITE_TABLE).init_from_parent();
        arr(t, OPPOSITE_COLUMN).init_from_parent();
        wr::<u8>(t, TABLE_TYPE, read_table_type(t));
        let tomb: *mut u8 = rd(t, TOMBSTONES);
        if !tomb.is_null() {
            tree_update_from_parent(tomb);
        }
        refresh_content_version(t);
        // m_has_any_embedded_objects.reset()
        wr::<u8>(t, HAS_ANY_EMBEDDED + 1, 0);
    }
    bump_storage_version(t);
}

/// `void Table::flush_for_commit()`
#[export_name = "_ZN5realm5Table16flush_for_commitEv"]
pub unsafe extern "C-unwind" fn flush_for_commit(t: *mut u8) {
    let top = arr(t, TOP);
    if top.is_attached() && top.size() >= TOP_VERSION && !top.is_read_only() {
        let v: *mut u64 = fld(t, IN_FILE_VERSION);
        *v += 1;
        top.set(TOP_VERSION, make_tagged(*v) as i64);
    }
}

/// `void Table::refresh_content_version()`
#[export_name = "_ZN5realm5Table23refresh_content_versionEv"]
pub unsafe extern "C" fn refresh_content_version(t: *mut u8) {
    if arr(t, TOP).size() >= TOP_VERSION {
        let rot = top_get(t, TOP_VERSION);
        let v = tagged_int(rot);
        if rd::<u64>(t, IN_FILE_VERSION) != v {
            wr(t, IN_FILE_VERSION, v);
            bump_content_version(t);
        }
    } else {
        bump_content_version(t);
    }
}

/// `void Table::refresh_accessor_tree()`
#[export_name = "_ZN5realm5Table21refresh_accessor_treeEv"]
pub unsafe extern "C-unwind" fn refresh_accessor_tree(t: *mut u8) {
    arr(t, TOP).init_from_parent();
    spec_init_from_parent(t);
    tree_init_from_parent(t.add(CLUSTERS));
    arr(t, INDEX_REFS).init_from_parent();
    arr(t, OPPOSITE_TABLE).init_from_parent();
    arr(t, OPPOSITE_COLUMN).init_from_parent();
    let rot_pk_key = top_get(t, TOP_PK_COL);
    wr::<i64>(t, PRIMARY_KEY_COL, if is_tagged(rot_pk_key) { tagged_int(rot_pk_key) as i64 } else { COLKEY_NULL });
    wr::<u8>(t, TABLE_TYPE, read_table_type(t));
    let top = arr(t, TOP);
    if top.size() > TOP_TOMBSTONES && top.get_as_ref(TOP_TOMBSTONES) != 0 {
        let mut tomb: *mut u8 = rd(t, TOMBSTONES);
        if tomb.is_null() {
            tomb = operator_new(CLUSTER_TREE_SIZE);
            let g = DeleteGuard::new(tomb, CLUSTER_TREE_SIZE);
            cluster_tree_c1(tomb, t, t, TOP_TOMBSTONES);
            g.release();
            wr(t, TOMBSTONES, tomb);
        }
        tree_init_from_parent(tomb);
    } else {
        let tomb: *mut u8 = rd(t, TOMBSTONES);
        wr::<*mut u8>(t, TOMBSTONES, core::ptr::null_mut());
        if !tomb.is_null() {
            virtual_d0(tomb);
        }
    }
    refresh_content_version(t);
    bump_storage_version(t);
    super::columns::build_column_mapping(t);
    refresh_index_accessors(t);
}

/// `bool Table::is_cross_table_link_target() const noexcept`
#[export_name = "_ZNK5realm5Table26is_cross_table_link_targetEv"]
pub unsafe extern "C" fn is_cross_table_link_target(t: *const u8) -> bool {
    // for_each_backlink_column: the backlink columns follow the public ones.
    let first = public_column_count(t);
    let last = spec_column_count(t);
    for spec_ndx in first..last {
        let col_key = spec_ndx2colkey(t, spec_ndx);
        if col_type(col_key) == COL_TYPE_BACKLINK && super::columns::get_opposite_table_key(t, col_key) != key(t) {
            return true;
        }
    }
    false
}

/// `void Table::migrate_col_keys()`
#[export_name = "_ZN5realm5Table16migrate_col_keysEv"]
pub unsafe extern "C-unwind" fn migrate_col_keys(t: *mut u8) {
    if crate::spec::migrate_column_keys(spec_of_mut(t)) {
        super::columns::build_column_mapping(t);
    }
    const COL_TYPE_LINK_LIST: i32 = 13;
    let oc = arr(t, OPPOSITE_COLUMN);
    let sz = oc.size();
    for n in 0..sz {
        let col_key = oc.get(n);
        if col_type(col_key) == COL_TYPE_LINK_LIST {
            let attrs = col_attrs(col_key) as i64;
            let new_key = (col_key & 0xffff) | ((COL_TYPE_LINK as i64) << 16) | (attrs << 22) | (col_key & !0x3fff_ffff);
            oc.set(n, new_key);
        }
    }
}

// ---------------------------------------------------------------------------
// Table type
// ---------------------------------------------------------------------------

/// `void Table::do_set_table_type(Type)`
#[export_name = "_ZN5realm5Table17do_set_table_typeENS0_4TypeE"]
pub unsafe extern "C-unwind" fn do_set_table_type(t: *mut u8, table_type: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let table_type: u8 = table_type as u8;
    let top = arr(t, TOP);
    while top.size() <= TOP_FLAGS {
        top.add(0);
    }
    let mut flags = tagged_int(top_get(t, TOP_FLAGS));
    flags &= !TABLE_TYPE_MASK;
    flags |= table_type as u64;
    top.set(TOP_FLAGS, make_tagged(flags) as i64);
    wr::<u8>(t, TABLE_TYPE, table_type);
}

unsafe extern "C-unwind" fn print_table_type_cb(os: *mut Ostream, p: *const u8) {
    table_type_out(os, (*p).into());
}
fn p_sd(s: StringData) -> Printable {
    unsafe { p_bytes(core::slice::from_raw_parts(s.data, s.size)) }
}
fn p_type(p: *const u8) -> Printable {
    unsafe { p_callback(p, core::mem::transmute(print_table_type_cb as unsafe extern "C-unwind" fn(*mut Ostream, *const u8))) }
}

/// `void Table::set_table_type(Type, bool)`
#[export_name = "_ZN5realm5Table14set_table_typeENS0_4TypeEb"]
pub unsafe extern "C-unwind" fn set_table_type(t: *mut u8, table_type: u32, handle_backlinks: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let table_type: u8 = table_type as u8;
    let handle_backlinks: bool = handle_backlinks as u8 != 0;
    let cur = super::objects::table_type(t);
    if table_type == cur {
        return;
    }
    if cur == TYPE_TOP_LEVEL_ASYMMETRIC || table_type == TYPE_TOP_LEVEL_ASYMMETRIC {
        let n = super::objects::get_class_name(t);
        let args = [p_sd(n), p_type(fld::<u8>(t, TABLE_TYPE)), p_type(&table_type)];
        super::objects::throw_logic_error_fmt(crate::error_codes::code::MigrationFailed, c"Cannot change '%1' from %2 to %3", &args);
    }
    set_embedded(t, (table_type == TYPE_EMBEDDED) as u32, (handle_backlinks) as u32);
}

struct EmbedCtx {
    t: *mut u8,
    leaf: *mut u8,
    handle_backlinks: bool,
    counts: Vec3<u8>,
    orphans: Vec3<i64>,
    multiple: Vec3<i64>,
}
const LC_NONE: u8 = 0;
const LC_ONE: u8 = 1;
const LC_MULTIPLE: u8 = 2;

unsafe extern "C-unwind" fn embed_cb(obj: *mut u8, cluster: *const u8) -> i32 {
    let c = &mut *(obj as *mut EmbedCtx);
    let t = c.t;
    let node_size: unsafe extern "C-unwind" fn(*const u8) -> usize = vslot(cluster, super::index::VS_NODE_SIZE);
    let size = node_size(cluster);
    // incoming_link_count.assign(size, None)
    c.counts.assign(size, LC_NONE);
    let first = public_column_count(t);
    let last = spec_column_count(t);
    for spec_ndx in first..last {
        let col = spec_ndx2colkey(t, spec_ndx);
        crate::cluster::cluster_init_leaf(cluster, col, c.leaf.add(L::Array_SIZE));
        let leaf = ArrayPtr(c.leaf);
        if leaf.width() == 0 {
            continue;
        }
        let n = leaf.size();
        for i in 0..n {
            let value = leaf.get(i);
            if !is_tagged(value) && value == 0 {
                continue;
            }
            if !is_tagged(value) {
                c.counts.set(i, LC_MULTIPLE);
            } else if c.counts.get(i) == LC_NONE {
                c.counts.set(i, LC_ONE);
            } else if c.counts.get(i) == LC_ONE {
                c.counts.set(i, LC_MULTIPLE);
            }
            let source_col = get_opposite_column(t, col);
            if col_type(source_col) == COL_TYPE_MIXED {
                let source_table = get_opposite_table(t, col);
                let st = source_table.table;
                // GCC evaluates the arguments right to left.
                let col_name = get_column_name(st, source_col);
                let src_class = super::objects::get_class_name(st);
                let class = super::objects::get_class_name(t);
                throw_illegal_operation_fmt(
                    c"Cannot convert '%1' to embedded: there is an incoming link from the Mixed property '%2.%3', which does not support linking to embedded objects.",
                    &[p_sd(class), p_sd(src_class), p_sd(col_name)],
                );
            }
        }
    }
    for i in 0..size {
        let cnt = c.counts.get(i);
        if cnt == LC_NONE {
            if !c.handle_backlinks {
                let n = super::objects::get_class_name(t);
                throw_illegal_operation_fmt(
                    c"Cannot convert '%1' to embedded: at least one object has no incoming links and would be deleted.",
                    &[p_sd(n)],
                );
            }
            c.orphans.push(crate::cluster::get_real_key(cluster, i));
        } else if cnt == LC_MULTIPLE {
            if !c.handle_backlinks {
                let n = super::objects::get_class_name(t);
                throw_illegal_operation_fmt(
                    c"Cannot convert '%1' to embedded: at least one object has more than one incoming link.",
                    &[p_sd(n)],
                );
            }
            c.multiple.push(crate::cluster::get_real_key(cluster, i));
        }
    }
    0
}

/// `void Table::set_embedded(bool, bool)`
#[export_name = "_ZN5realm5Table12set_embeddedEbb"]
pub unsafe extern "C-unwind" fn set_embedded(t: *mut u8, embedded: u32, handle_backlinks: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let embedded: bool = embedded as u8 != 0;
    let handle_backlinks: bool = handle_backlinks as u8 != 0;
    if !embedded {
        do_set_table_type(t, TYPE_TOP_LEVEL.into());
        return;
    }
    if rd::<i64>(t, PRIMARY_KEY_COL) != COLKEY_NULL {
        let n = super::objects::get_class_name(t);
        throw_illegal_operation_fmt(c"Cannot change '%1' to embedded when using a primary key.", &[p_sd(n)]);
    }
    if size(t) == 0 {
        do_set_table_type(t, TYPE_EMBEDDED.into());
        return;
    }
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(Kind::Int, t).p;
    // Destroyed in reverse order of declaration when the function exits.
    struct Vecs(*mut EmbedCtx);
    impl Drop for Vecs {
        fn drop(&mut self) {
            unsafe {
                (*self.0).multiple.free();
                (*self.0).orphans.free();
                (*self.0).counts.free();
            }
        }
    }
    let mut ctx = EmbedCtx {
        t,
        leaf,
        handle_backlinks,
        counts: Vec3::EMPTY,
        orphans: Vec3::EMPTY,
        multiple: Vec3::EMPTY,
    };
    let _vecs = Vecs(&mut ctx);
    tree_traverse(t.add(CLUSTERS), (&raw mut ctx).cast(), embed_cb as *const ());
    for i in 0..ctx.orphans.len() {
        remove_object(t, ctx.orphans.get(i));
    }
    for i in 0..ctx.multiple.len() {
        let mut obj = tree_get(t.add(CLUSTERS), ctx.multiple.get(i));
        crate::obj::backlinks::handle_multiple_backlinks_during_schema_migration(&mut obj);
        crate::obj::remove(&mut obj);
    }
    do_set_table_type(t, TYPE_EMBEDDED.into());
}

// ---------------------------------------------------------------------------
// Equality, LinkChain
// ---------------------------------------------------------------------------

/// A stack `ClusterTree::Iterator`; its destructor runs `~Cluster` on the leaf.
struct StackIter {
    buf: [u64; L::ClusterTreeIterator_SIZE / 8],
}
impl StackIter {
    /// Zeroed storage; `init` constructs the iterator in place. It points
    /// into itself (`m_leaf`), so it must not move once initialised.
    fn zeroed() -> StackIter {
        StackIter { buf: [0; L::ClusterTreeIterator_SIZE / 8] }
    }
    unsafe fn init(&mut self, tree: *const u8, ndx: usize) {
        crate::cluster_tree::iterator_c1(self.ptr(), tree.cast_mut(), ndx);
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    unsafe fn key(&mut self) -> i64 {
        rd(self.ptr(), L::ClusterTreeIterator_m_key)
    }
}
impl Drop for StackIter {
    fn drop(&mut self) {
        crate::cluster::cluster_d1(unsafe { self.ptr().add(L::ClusterTreeIterator_m_leaf) })
    }
}

/// `ColKey Table::get_column_key(StringData) const noexcept`
unsafe fn get_column_key(t: *const u8, name: StringData) -> i64 {
    let spec_ndx = crate::array_string_short::find_first(t.add(SPEC_NAMES), name, 0, usize::MAX);
    if spec_ndx == usize::MAX {
        return COLKEY_NULL;
    }
    spec_ndx2colkey(t, spec_ndx)
}

/// `bool Table::operator==(const Table&) const`
#[export_name = "_ZNK5realm5TableeqERKS0_"]
pub unsafe extern "C-unwind" fn table_eq(t: *const u8, other: *const u8) -> bool {
    if size(t) != size(other) {
        return false;
    }
    for i in 0..public_column_count(t) {
        let ck = spec_ndx2colkey(t, i);
        let name = get_column_name(t, ck);
        let other_ck = get_column_key(other, name);
        let attrs = col_attrs(ck);
        if search_index_type(t, ck) != search_index_type(other, other_ck) {
            return false;
        }
        if other_ck == COLKEY_NULL || col_attrs(other_ck) != attrs {
            return false;
        }
    }
    let pk_col: i64 = rd(t, PRIMARY_KEY_COL);
    let mut it = StackIter::zeroed();
    it.init(t.add(CLUSTERS), 0);
    let mut end = StackIter::zeroed();
    end.init(t.add(CLUSTERS), size(t));
    while it.key() != end.key() {
        let o = crate::cluster_tree::iterator_arrow(it.ptr()) as *const Obj;
        let mut other_o = Obj::null();
        if pk_col != COLKEY_NULL {
            let pk = obj_get_any(o, pk_col);
            get_object_with_primary_key(&mut other_o, other, pk);
        } else {
            other_o = tree_get(other.add(CLUSTERS), (*o).key);
        }
        if !(other_o.truthy() && crate::obj::compare::obj_eq(o, &other_o)) {
            return false;
        }
        crate::cluster_tree::iterator_inc(it.ptr());
    }
    true
}

/// `bool LinkChain::add(ColKey)`
#[export_name = "_ZN5realm9LinkChain3addENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn link_chain_add(this: *mut u8, ck: i64) -> bool {
    // type is Link (12) or BackLink (14)
    if (ck & 0x3d_0000) != 0xc_0000 {
        return false;
    }
    let cur = crate::table_ref::const_table_ref_arrow(fld(this, LINK_CHAIN_CURRENT_TABLE));
    let r = get_opposite_table(cur, ck);
    wr(this, LINK_CHAIN_CURRENT_TABLE, r);
    // m_link_cols.push_back(ExtendedColumnKey(ck))
    let mut eck = [0u64; L::ExtendedColumnKey_SIZE / 8];
    let e = eck.as_mut_ptr().cast::<u8>();
    wr::<i64>(e, 0, ck);
    wr::<i64>(e, L::ExtendedColumnKey_m_index + L::PathElement_int_val, -1);
    wr::<i32>(e, L::ExtendedColumnKey_m_index + L::PathElement_m_type, L::PathElement_Type_all);
    let v = fld::<Vec3<[u64; L::ExtendedColumnKey_SIZE / 8]>>(this, LINK_CHAIN_LINK_COLS);
    if (*v).e != (*v).c {
        core::ptr::copy_nonoverlapping(e, (*v).e.cast::<u8>(), L::ExtendedColumnKey_SIZE);
        (*v).e = (*v).e.add(1);
    } else {
        crate::sort_descriptor::veck_realloc_insert(v.cast(), (*v).e.cast(), e);
    }
    true
}

#[allow(dead_code)]
fn _unused(_: *const u8) -> *const u8 {
    let _ = vfn;
    core::ptr::null()
}
