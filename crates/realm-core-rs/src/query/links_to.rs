//! `LinksToNodeBase`'s inline members and `LinksToNode<Equal|NotEqual>`'s
//! (their `find_first_local` is query_engine.o's, in query_engine/links.rs).

use crate::table::Table;
use super::cond::*;
use super::node::{clone_with, desc, describe_col, v_describe_condition, Vt};
use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::query_engine::*;
use crate::serializer::{s_append, s_bytes, s_move_construct};
use crate::node::array_payload_d2;
use crate::table::columns::get_parent_group as table_get_parent_group;
use crate::table::columns::get_opposite_table as table_get_opposite_table;

const LT_TARGET_KEYS: usize = L::LinksToNodeBase_m_target_keys;
const LT_LIST: usize = L::LinksToNodeBase_m_list;
const LT_LINKLIST: usize = L::LinksToNodeBase_m_linklist;
const LT_LEAF: usize = L::LinksToNodeBase_m_leaf;
pub(crate) const LT_SIZE: usize = L::LinksToNodeBase_SIZE;
/// `ArrayKey` / `ArrayList`: `ArrayPayload` vptr, then the `Array`.
const PAYLOAD_LEAF_SIZE: usize = 8 + L::Array_SIZE;
const LT_LIST_ENGAGED: usize = LT_LIST + PAYLOAD_LEAF_SIZE;
const LT_LINKLIST_ENGAGED: usize = LT_LINKLIST + PAYLOAD_LEAF_SIZE;
const _: () = assert!(LT_TARGET_KEYS == 112 && LT_LIST == 136 && LT_LINKLIST == 264 && LT_LEAF == 392 && LT_SIZE == 400);
const _: () = assert!(LT_LIST_ENGAGED == 0x100 && LT_LINKLIST_ENGAGED == 0x180);
const _: () = assert!(L::LinksToEq_SIZE == LT_SIZE);

extern "C" {
    #[link_name = "_ZTVN5realm15LinksToNodeBaseE"]
    static LINKS_TO_NODE_BASE_VTABLE: [usize; 0];
    #[link_name = "_ZTVN5realm9ArrayListE"]
    static ARRAY_LIST_VTABLE: [usize; 0];
}
#[inline]
fn base_vt() -> *const u8 {
    (&raw const LINKS_TO_NODE_BASE_VTABLE).cast::<u8>().wrapping_add(16)
}

/// # Safety
///
/// `this` points to a live `LinksToNodeBase`, not otherwise borrowed for `'a`.
#[inline]
unsafe fn target_keys<'a>(this: *mut u8) -> &'a mut CxxVec<8> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        &mut *this.add(LT_TARGET_KEYS).cast::<CxxVec<8>>()
    }
}
/// `std::vector<ObjKey>(other)`: exactly `size()` elements.
///
/// # Safety
///
/// `dst` is storage for a `std::vector<ObjKey>`.
unsafe fn copy_keys(dst: *mut CxxVec<8>, src: &CxxVec<8>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = src.len();
        let p = if n != 0 { operator_new(n * 8) } else { core::ptr::null_mut() };
        if n != 0 {
            core::ptr::copy_nonoverlapping(src.begin, p, n * 8);
        }
        (*dst).begin = p;
        (*dst).end = p.add(n * 8);
        (*dst).cap = p.add(n * 8);
    }
}

/// `m_list.reset()` / `m_linklist.reset()`
///
/// # Safety
///
/// `this` points to a live `LinksToNodeBase`; `off` and `engaged` are one of its optional leaves and that leaf's flag.
unsafe fn reset_leaf(this: *mut u8, off: usize, engaged: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<u8>(this, engaged) != 0 {
            wr::<u8>(this, engaged, 0);
            array_payload_d2(this.add(off));
        }
    }
}
/// # Safety
///
/// `this` points to a live `LinksToNodeBase`, not used again.
unsafe fn lt_members_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        reset_leaf(this, LT_LINKLIST, LT_LINKLIST_ENGAGED);
        reset_leaf(this, LT_LIST, LT_LIST_ENGAGED);
        target_keys(this).free_storage();
        parent_destroy(this);
    }
}

/// `LinksToNodeBase(ColKey, ObjKey)`: delegates with the temporary
/// `std::vector<ObjKey>{target_key}`, which `m_target_keys` copies.
///
/// # Safety
///
/// `this` is storage for a `LinksToNodeBase`.
#[export_name = "_ZN5realm15LinksToNodeBaseC2ENS_6ColKeyENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn links_to_node_base_c2(this: *mut u8, col: i64, key: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tmp = operator_new(8);
        *(tmp as *mut i64) = key;
        let hg = HeapGuard(tmp, 8);
        let tv = CxxVec::<8> { begin: tmp, end: tmp.add(8), cap: tmp.add(8) };
        lt_construct(this, col, &tv);
        drop(hg);
    }
}
/// `LinksToNodeBase(ColKey, const std::vector<ObjKey>&)`: leaves the base vptr.
///
/// # Safety
///
/// `this` is storage for a `LinksToNodeBase`.
pub(crate) unsafe fn lt_construct(this: *mut u8, col: i64, keys: &CxxVec<8>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        let g = CtorGuard { this, dtor: parent_destroy };
        copy_keys(target_keys(this), keys);
        g.disarm();
        wr::<u8>(this, LT_LIST_ENGAGED, 0);
        wr::<u8>(this, LT_LINKLIST_ENGAGED, 0);
        wr::<usize>(this, LT_LEAF, 0);
        wr(this, 0, base_vt());
        (*pn(this)).dt = 50.0f64;
        (*pn(this)).condition_column_key = col;
    }
}
/// # Safety
///
/// `this` is storage for a `LinksToNode` of this instantiation.
pub(crate) unsafe fn lt_construct_vt<V: Vt>(this: *mut u8, col: i64, keys: &CxxVec<8>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        lt_construct(this, col, keys);
        wr(this, 0, V::vt());
    }
}

/// # Safety
///
/// `this` points to a live `LinksToNodeBase` with a cluster set.
#[export_name = "_ZN5realm15LinksToNodeBase15cluster_changedEv"]
pub unsafe extern "C-unwind" fn links_to_node_base_cluster_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let alloc = table_alloc(table_ptr(this));
        let leaf = if cond_col(this) & ATTR_COLLECTION != 0 {
            reset_leaf(this, LT_LINKLIST, LT_LINKLIST_ENGAGED);
            crate::cluster::leaf::payload_first(this.add(LT_LINKLIST), (&raw const ARRAY_LIST_VTABLE).cast(), 0x58, 0x98, alloc);
            wr::<u8>(this, LT_LINKLIST_ENGAGED, 1);
            this.add(LT_LINKLIST)
        } else {
            reset_leaf(this, LT_LIST, LT_LIST_ENGAGED);
            crate::cluster::leaf::construct_at(this.add(LT_LIST), crate::cluster::leaf::Kind::Key, alloc);
            wr::<u8>(this, LT_LIST_ENGAGED, 1);
            this.add(LT_LIST)
        };
        wr(this, LT_LEAF, leaf);
        crate::cluster::Cluster::from_ptr(cluster_of(this)).init_leaf(cond_col(this), leaf);
    }
}

/// ```text
/// std::string links = m_target_keys.size() > 1 ? "{" : "";
/// for each key: (cnt++ ? links += "," : ...); links += print_value(ObjLink(target, key), g);
/// if (size > 1) links += "}";
/// return col + " " + describe_condition() + " " + links;
/// ```
///
/// # Safety
///
/// `ret` is storage for a `std::string`. `this` points to a live `LinksToNodeBase`; `state` to a live `util::serializer::SerialisationState`.
#[export_name = "_ZNK5realm15LinksToNodeBase8describeB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn links_to_node_base_describe(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let keys = target_keys(this.cast_mut());
        let n = keys.len();
        let mut links = LocalString::new();
        crate::unicode::std_string_from_bytes(links.ptr(), if n > 1 { b"{" } else { b"" });
        let gl = StringGuard(links.ptr());
        let g = table_get_parent_group(Table::from_ptr(const_table_ref_arrow((&raw mut (*pn(this)).table).cast())));
        let opp = table_get_opposite_table(Table::from_ptr(const_table_ref_arrow((&raw mut (*pn(this)).table).cast())), cond_col(this));
        let target = crate::table_ref::table_ref_arrow((&raw const opp).cast());
        let target_key = rd::<u32>(target, L::Table_m_key);
        for i in 0..n {
            let key: i64 = rd(keys.begin, i * 8);
            if i != 0 {
                s_append(links.ptr(), b",");
            }
            let mut t = LocalString::new();
            crate::serializer::print_value_obj_link(t.ptr(), key, target_key as u64, g);
            let gt = StringGuard(t.ptr());
            s_append(links.ptr(), s_bytes(t.ptr()));
            drop(gt);
        }
        if n > 1 {
            s_append(links.ptr(), b"}");
        }
        let mut c = LocalString::new();
        v_describe_condition(c.ptr(), this);
        let gc = StringGuard(c.ptr());
        let mut k = LocalString::new();
        describe_col(k.ptr(), this, state);
        let gk = StringGuard(k.ptr());
        s_append(k.ptr(), b" ");
        let mut t1 = LocalString::new();
        s_move_construct(t1.ptr(), k.ptr());
        let g1 = StringGuard(t1.ptr());
        let mut t2 = LocalString::new();
        crate::query_expression::s_plus_rr(t2.ptr(), t1.ptr(), c.ptr());
        let g2 = StringGuard(t2.ptr());
        s_append(t2.ptr(), b" ");
        let mut t3 = LocalString::new();
        s_move_construct(t3.ptr(), t2.ptr());
        let g3 = StringGuard(t3.ptr());
        s_append(t3.ptr(), s_bytes(links.ptr()));
        s_move_construct(ret, t3.ptr());
        drop(g3);
        drop(g2);
        drop(g1);
        drop(gk);
        drop(gc);
        drop(gl);
        ret
    }
}

/// # Safety
///
/// `this` points to a live `LinksToNode` of this instantiation, not used again.
unsafe fn ln_destroy<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        lt_members_destroy(this);
    }
}
/// # Safety
///
/// `this` points to a live `LinksToNode` of this instantiation, not used again.
pub(crate) unsafe fn ln_d1<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ln_destroy::<V>(this)
    }
}
/// # Safety
///
/// `this` points to a live, `operator new`-allocated `LinksToNode` of this instantiation, not used again.
pub(crate) unsafe fn ln_d0<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ln_destroy::<V>(this);
        operator_delete(this, LT_SIZE);
    }
}
/// # Safety
///
/// `ret` is storage for a `std::string`.
pub(crate) unsafe fn ln_describe_condition<C: Cond>(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        desc::<C>(ret)
    }
}
/// `LinksToNodeBase(const LinksToNodeBase&)`: the keys only.
///
/// # Safety
///
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `LinksToNode` of this instantiation.
pub(crate) unsafe fn ln_clone<V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, LT_SIZE, |p| {
            parent_node_c1(p, this);
            let g = CtorGuard { this: p, dtor: parent_destroy };
            copy_keys(target_keys(p), target_keys(this.cast_mut()));
            g.disarm();
            wr::<u8>(p, LT_LIST_ENGAGED, 0);
            wr::<u8>(p, LT_LINKLIST_ENGAGED, 0);
            wr::<usize>(p, LT_LEAF, 0);
            wr(p, 0, V::vt());
        })
    }
}
