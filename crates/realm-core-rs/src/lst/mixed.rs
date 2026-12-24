//! `Lst<Mixed>`: a list that is also a `CollectionParent` (nested lists and
//! dictionaries hang off its values, found by the keys `BPlusTreeMixed`
//! keeps beside them), with a typed-link backlink per value.
//!
//! The layout is `Lst<T>`'s up to `m_alloc`; then the `CollectionParent`
//! base at 0xb8 (vptr, the `enable_shared_from_this` weak pointer, the
//! level at 0xd0) and the tree at 0xd8. The `CollectionParent` virtuals
//! reached through the second vptr have `ThN184` thunks.

use super::{
    agg, cbi_bump_both_versions, cbi_copy_c2, cbi_d2, cbi_get_replication, cbi_should_update, repl_clear, repl_erase,
    repl_insert, repl_move, repl_set, swap_repl, validate_index, AP, COL_KEY, DETACHED, MSG_GET, MSG_INSERT, MSG_MOVE,
    MSG_REMOVE, MSG_SET, MSG_SWAP, NO_CHANGE, NPOS, UPDATED,
};
use crate::abi::layout as L;
use crate::bpt;
use crate::collection_parent::elem::{Elem, MixE};
use crate::collection_parent::set_t::OptBoolArg;
use crate::collection_parent::{rd, vfn, wr, OptM, M};
use crate::cxx::{operator_delete, operator_new};
use crate::db::SharedPtr;
use crate::dictionary::{self as dict, nested, tree as dtree, Cascade, ObjLink};

pub(crate) const SIZE: usize = nested::LST_SIZE;
pub(crate) const CP: usize = 0xb8;
pub(crate) const LEVEL: usize = CP + L::CollectionParent_m_level;
pub(crate) const TREE: usize = 0xd8;
const _: () = assert!(SIZE == 0xe0 && LEVEL == 0xd0 && L::CollectionParent_SIZE == 0x20);

/// The address points of the `Lst<Mixed>` vtable.
const VT_MAIN: usize = 0x10;
const VT_AP: usize = 0x1d8;
const VT_CP: usize = 0x208;

const MT_LINK: u32 = L::DataType_Link as u32 + 1;
const MT_TYPED_LINK: u32 = L::DataType_TypedLink as u32 + 1;
const MT_LIST: u32 = L::DataType_List as u32 + 1;
const MT_DICTIONARY: u32 = L::DataType_Dictionary as u32 + 1;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm16CollectionParentD2Ev"]
    fn collection_parent_d2(p: *mut u8);
    #[link_name = "_ZN5realm5Table16remove_recursiveERNS_12CascadeStateE"]
    fn table_remove_recursive(t: *mut u8, state: *mut u8);
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(t: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm5Group8validateENS_7ObjLinkE"]
    fn group_validate(g: *mut u8, link: ObjLink);
    #[link_name = "_ZNK5realm3Obj12set_backlinkENS_6ColKeyENS_7ObjLinkE"]
    fn obj_set_backlink(obj: *const u8, col: i64, link: ObjLink);
    #[link_name = "_ZNK5realm5Mixed7to_jsonERSoNS_14JSONOutputModeE"]
    fn mixed_to_json(this: *const M, out: *mut crate::to_string::Ostream, mode: i32);
    #[link_name = "_ZNK5realm10Dictionary7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
    fn dictionary_to_json(d: *mut u8, out: *mut crate::to_string::Ostream, mode: i32, f: FunctionRef);
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(d: *mut u8);
    #[link_name = "_ZNK5realm10Dictionary16remove_backlinksERNS_12CascadeStateE"]
    fn dictionary_remove_backlinks(d: *mut u8, state: *mut u8) -> bool;
    #[link_name = "_ZN5realm10Dictionary7nullifyENS_7ObjLinkE"]
    fn dictionary_nullify(d: *mut u8, link: ObjLink) -> bool;
    #[link_name = "_ZN5realm10Dictionary12replace_linkENS_7ObjLinkES1_"]
    fn dictionary_replace_link(d: *mut u8, old: ObjLink, new: ObjLink) -> bool;
}

extern "C" {
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DELETER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_INPLACE_VTABLE: [*const u8; 0];
}

use crate::dictionary::json::FunctionRef;

#[inline]
unsafe fn tree(this: *const u8) -> *mut u8 {
    rd(this, TREE)
}
#[inline]
unsafe fn col_key(this: *const u8) -> i64 {
    rd(this, COL_KEY)
}
#[inline]
fn is(m: &M, mt: u32) -> bool {
    m.m_type == mt
}
#[inline]
fn link_of(m: &M) -> ObjLink {
    ObjLink { key: m.w[0] as i64, table: m.w[1] as u32, _pad: (m.w[1] >> 32) as u32 }
}
/// `Mixed(ObjLink)`: null unless both keys are set.
fn m_link(l: ObjLink) -> M {
    if l.truthy() {
        M { m_type: MT_TYPED_LINK, _pad: 0, w: [l.key as u64, (l.table as u64) | ((l._pad as u64) << 32)] }
    } else {
        M::NULL
    }
}
/// `Mixed(ref, CollectionType)`
fn m_ref(r: usize, ct: u32) -> M {
    M { m_type: ct + 1, _pad: 0, w: [r as u64, 0] }
}
/// `Mixed::is_unresolved_link()`
fn is_unresolved_link(m: &M) -> bool {
    (m.m_type == MT_TYPED_LINK || m.m_type == MT_LINK) && (m.w[0] as i64) <= -2
}
/// `unresolved_to_null(value)`
fn unresolved_to_null(m: M) -> M {
    if is_unresolved_link(&m) {
        M::NULL
    } else {
        m
    }
}
#[inline]
unsafe fn tree_size(t: *const u8) -> usize {
    rd(t, L::BPlusTreeBase_m_size)
}
#[inline]
unsafe fn tree_get(t: *mut u8, n: usize) -> M {
    bpt::get::<MixE>(t, n)
}

// ---------------------------------------------------------------------------
// Construction and destruction

/// `Lst<Mixed>::~Lst()` at `this`.
pub(crate) unsafe fn d1(this: *mut u8) {
    let vt = nested::vt_lst_mixed();
    wr(this, 0, vt.add(VT_MAIN));
    wr(this, AP, vt.add(VT_AP));
    wr(this, CP, vt.add(VT_CP));
    let t = tree(this);
    if !t.is_null() {
        dtree::delete(t);
    }
    collection_parent_d2(this.add(CP));
    cbi_d2(this);
}

#[export_name = "_ZN5realm3LstINS_5MixedEED1Ev"]
pub unsafe extern "C-unwind" fn lst_mixed_d1(this: *mut u8) {
    d1(this)
}
#[export_name = "_ZN5realm3LstINS_5MixedEED0Ev"]
pub unsafe extern "C-unwind" fn lst_mixed_d0(this: *mut u8) {
    d1(this);
    operator_delete(this, SIZE)
}
#[export_name = "_ZThn8_N5realm3LstINS_5MixedEED1Ev"]
pub unsafe extern "C-unwind" fn lst_mixed_d1_n8(this: *mut u8) {
    d1(this.sub(AP))
}
#[export_name = "_ZThn8_N5realm3LstINS_5MixedEED0Ev"]
pub unsafe extern "C-unwind" fn lst_mixed_d0_n8(this: *mut u8) {
    lst_mixed_d0(this.sub(AP))
}
#[export_name = "_ZThn184_N5realm3LstINS_5MixedEED1Ev"]
pub unsafe extern "C-unwind" fn lst_mixed_d1_n184(this: *mut u8) {
    d1(this.sub(CP))
}
#[export_name = "_ZThn184_N5realm3LstINS_5MixedEED0Ev"]
pub unsafe extern "C-unwind" fn lst_mixed_d0_n184(this: *mut u8) {
    lst_mixed_d0(this.sub(CP))
}

/// `Lst(const Lst& other)`: `Base(other)`, `CollectionParent(other.get_level())`,
/// no tree.
pub(crate) unsafe fn copy_construct(p: *mut u8, other: *const u8) {
    cbi_copy_c2(p, other);
    wr::<u64>(p, CP + 8, 0);
    wr::<u8>(p, LEVEL, rd(other, LEVEL));
    let vt = nested::vt_lst_mixed();
    wr::<u64>(p, CP + 16, 0);
    wr(p, CP, vt.add(VT_CP));
    wr::<u64>(p, TREE, 0);
    wr(p, 0, vt.add(VT_MAIN));
    wr(p, AP, vt.add(VT_AP));
}

/// `std::make_unique<Lst<Mixed>>(*this)`
unsafe fn make_unique_copy(this: *const u8) -> *mut u8 {
    let p = operator_new(SIZE);
    struct Free(*mut u8);
    impl Drop for Free {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, SIZE) }
        }
    }
    let g = Free(p);
    copy_construct(p, this);
    core::mem::forget(g);
    p
}

/// `LstBasePtr Lst<Mixed>::clone() const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE5cloneEv"]
pub unsafe extern "C-unwind" fn clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    *ret = make_unique_copy(this);
    ret
}

/// `CollectionBasePtr Lst<Mixed>::clone_collection() const`: the
/// `unique_ptr` turned into a `shared_ptr` (a `_Sp_counted_deleter`), then
/// `enable_shared_from_this`.
#[export_name = "_ZNK5realm3LstINS_5MixedEE16clone_collectionEv"]
pub unsafe extern "C-unwind" fn clone_collection(ret: *mut [*mut u8; 2], this: *const u8) -> *mut [*mut u8; 2] {
    let p = make_unique_copy(this);
    (*ret)[0] = p;
    (*ret)[1] = core::ptr::null_mut();
    struct G(*mut u8);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { lst_mixed_d0(self.0) }
        }
    }
    let g = G(p);
    let cb = operator_new(24);
    core::mem::forget(g);
    wr(cb, 0, (&raw const SP_DELETER_VTABLE).cast::<u8>().add(0x10));
    wr::<u64>(cb, 8, nested::COUNTS_ONE_ONE);
    wr(cb, 16, p);
    (*ret)[1] = cb;
    nested::enable_shared_from_this(p.add(CP), cb);
    ret
}

/// `std::make_shared<Lst<Mixed>>(*this)` as a `shared_ptr<CollectionParent>`.
unsafe fn make_shared_copy(this: *const u8) -> [*mut u8; 2] {
    let cb = operator_new(nested::INPLACE_OBJ + SIZE);
    wr(cb, 0, (&raw const SP_INPLACE_VTABLE).cast::<u8>().add(0x10));
    wr::<u64>(cb, 8, nested::COUNTS_ONE_ONE);
    let obj = cb.add(nested::INPLACE_OBJ);
    struct Undo(*mut u8);
    impl Drop for Undo {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, nested::INPLACE_OBJ + SIZE) }
        }
    }
    let g = Undo(cb);
    copy_construct(obj, this);
    core::mem::forget(g);
    nested::enable_shared_from_this(obj.add(CP), cb);
    [obj.add(CP), cb]
}

// ---------------------------------------------------------------------------
// Accessor state

/// `UpdateStatus Lst<Mixed>::init_from_parent(bool) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE16init_from_parentEb"]
pub unsafe extern "C-unwind" fn init_from_parent(this: *mut u8, allow_create: u32) -> i32 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let allow_create: bool = allow_create as u8 != 0;
    dict::base_update_content_version(this);
    if tree(this).is_null() {
        let p = operator_new(L::BPlusTreeMixed_SIZE);
        struct Free(*mut u8);
        impl Drop for Free {
            fn drop(&mut self) {
                unsafe { operator_delete(self.0, L::BPlusTreeMixed_SIZE) }
            }
        }
        let g = Free(p);
        let a = dict::alloc(this);
        core::mem::forget(g);
        dtree::construct_mixed(p, a);
        let old = tree(this);
        wr(this, TREE, p);
        if !old.is_null() {
            dtree::delete(old);
        }
        dtree::set_parent(tree(this), this.add(AP), 0);
    }
    // catch (...) { m_tree->detach(); throw; }
    struct Detach(*mut u8);
    impl Drop for Detach {
        fn drop(&mut self) {
            unsafe {
                let t = tree(self.0);
                let root: *mut u8 = rd(t, L::BPlusTreeBase_m_root);
                wr::<usize>(t, L::BPlusTreeBase_m_root, 0);
                if !root.is_null() {
                    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(root, 8));
                    f(root);
                }
            }
        }
    }
    let g = Detach(this);
    let r = super::get_collection_ref(this);
    let st = super::do_init_from_parent(tree(this), r, allow_create);
    core::mem::forget(g);
    st
}

/// `UpdateStatus Lst<Mixed>::update_if_needed() const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE16update_if_neededEv"]
pub unsafe extern "C-unwind" fn update_if_needed(this: *mut u8) -> i32 {
    match dict::get_update_status(this) {
        DETACHED => {
            let t = tree(this);
            wr::<u64>(this, TREE, 0);
            if !t.is_null() {
                dtree::delete(t);
            }
            DETACHED
        }
        NO_CHANGE => {
            let t = tree(this);
            if !t.is_null() && rd::<usize>(t, L::BPlusTreeBase_m_root) != 0 {
                return NO_CHANGE;
            }
            init_from_parent(this, (false) as u32)
        }
        UPDATED => init_from_parent(this, (false) as u32),
        _ => super::unreachable_list_hpp(205),
    }
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE16update_if_neededEv"]
pub unsafe extern "C-unwind" fn update_if_needed_n184(this: *mut u8) -> i32 {
    update_if_needed(this.sub(CP))
}

#[inline]
unsafe fn update(this: *mut u8) -> bool {
    update_if_needed(this) != DETACHED
}

/// `void ensure_created()`
unsafe fn ensure_created(this: *mut u8) {
    if cbi_should_update(this) || {
        let t = tree(this);
        t.is_null() || rd::<usize>(t, L::BPlusTreeBase_m_root) == 0
    } {
        init_from_parent(this, (true) as u32);
    }
}

/// `size_t Lst<Mixed>::size() const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE4sizeEv"]
pub unsafe extern "C-unwind" fn size(this: *mut u8) -> usize {
    if update(this) {
        tree_size(tree(this))
    } else {
        0
    }
}

/// `Mixed Lst<Mixed>::do_get(size_t, const char*) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE6do_getEmPKc"]
pub unsafe extern "C-unwind" fn do_get_c(ret: *mut M, this: *mut u8, ndx: usize, msg: *const u8) -> *mut M {
    let sz = size(this);
    if ndx >= sz {
        super::out_of_bounds(this, msg, ndx, sz);
    }
    ret.write(unresolved_to_null(tree_get(tree(this), ndx)));
    ret
}
unsafe fn do_get(this: *mut u8, ndx: usize, msg: &'static [u8]) -> M {
    let sz = size(this);
    validate_index(this, msg, ndx, sz);
    unresolved_to_null(tree_get(tree(this), ndx))
}

#[export_name = "_ZNK5realm3LstINS_5MixedEE7get_anyEm"]
pub unsafe extern "C-unwind" fn get_any(ret: *mut M, this: *mut u8, ndx: usize) -> *mut M {
    ret.write(do_get(this, ndx, MSG_GET));
    ret
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE7is_nullEm"]
pub unsafe extern "C-unwind" fn is_null(this: *mut u8, ndx: usize) -> bool {
    do_get(this, ndx, MSG_GET).m_type == 0
}

/// `size_t Lst<Mixed>::find_first(const Mixed&) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE10find_firstERKS1_"]
pub unsafe extern "C-unwind" fn find_first(this: *mut u8, value: *const M) -> usize {
    if !update(this) {
        return NPOS;
    }
    let value = *value;
    let t = tree(this);
    if value.m_type == 0 {
        let ndx = bpt::find_first::<MixE>(t, value);
        let n = if ndx == NPOS { tree_size(t) } else { ndx };
        for i in 0..n {
            if is_unresolved_link(&tree_get(t, i)) {
                return i;
            }
        }
        return ndx;
    }
    bpt::find_first::<MixE>(t, value)
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE8find_anyES1_"]
pub unsafe extern "C-unwind" fn find_any(this: *mut u8, value: M) -> usize {
    find_first(this, &value)
}

// ---------------------------------------------------------------------------
// Modification

/// `Mixed Lst<Mixed>::set(size_t, Mixed)`
#[export_name = "_ZN5realm3LstINS_5MixedEE3setEmS1_"]
pub unsafe extern "C-unwind" fn set(ret: *mut M, this: *mut u8, ndx: usize, value: M) -> *mut M {
    let old = do_get(this, ndx, MSG_SET);
    let repl = cbi_get_replication(this);
    if !repl.is_null() {
        repl_set(repl, this, ndx, value);
    }
    if value.m_type != old.m_type || !MixE::eq(&value, &old) {
        do_set(this, ndx, value);
        if is(&value, MT_DICTIONARY) || is(&value, MT_LIST) {
            dtree::mixed_ensure_keys(tree(this));
            dict::collection_parent_set_key(tree(this), ndx);
        }
        dict::bump_content_version(this);
    }
    ret.write(old);
    ret
}
unsafe fn set_v(this: *mut u8, ndx: usize, value: M) {
    let mut old = M::NULL;
    set(&mut old, this, ndx, value);
}
#[export_name = "_ZN5realm3LstINS_5MixedEE8set_nullEm"]
pub unsafe extern "C-unwind" fn set_null(this: *mut u8, ndx: usize) {
    set_v(this, ndx, M::NULL)
}
#[export_name = "_ZN5realm3LstINS_5MixedEE7set_anyEmS1_"]
pub unsafe extern "C-unwind" fn set_any(this: *mut u8, ndx: usize, value: M) {
    set_v(this, ndx, value)
}

/// `void Lst<Mixed>::insert(size_t, Mixed)`
#[export_name = "_ZN5realm3LstINS_5MixedEE6insertEmS1_"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: M) {
    ensure_created(this);
    let sz = size(this);
    validate_index(this, MSG_INSERT, ndx, sz + 1);
    if is(&value, MT_TYPED_LINK) {
        let t = dict::cp_get_table(dict::parent(this));
        group_validate(table_get_parent_group(dict::table_ref_arrow(&t)), link_of(&value));
    }
    let repl = cbi_get_replication(this);
    if !repl.is_null() {
        repl_insert(repl, this, ndx, value, sz);
    }
    do_insert(this, ndx, value);
    if is(&value, MT_DICTIONARY) || is(&value, MT_LIST) {
        dtree::mixed_ensure_keys(tree(this));
        dict::collection_parent_set_key(tree(this), ndx);
    }
    dict::bump_content_version(this);
}
#[export_name = "_ZN5realm3LstINS_5MixedEE11insert_nullEm"]
pub unsafe extern "C-unwind" fn insert_null(this: *mut u8, ndx: usize) {
    insert(this, ndx, M::NULL)
}
#[export_name = "_ZN5realm3LstINS_5MixedEE10insert_anyEmS1_"]
pub unsafe extern "C-unwind" fn insert_any(this: *mut u8, ndx: usize, value: M) {
    insert(this, ndx, value)
}

/// `void Lst<Mixed>::resize(size_t)`
#[export_name = "_ZN5realm3LstINS_5MixedEE6resizeEm"]
pub unsafe extern "C-unwind" fn resize(this: *mut u8, new_size: usize) {
    let mut current_size = size(this);
    if new_size != current_size {
        while new_size > current_size {
            insert_null(this, current_size);
            current_size += 1;
        }
        remove_range(this, new_size, current_size);
        cbi_bump_both_versions(this);
    }
}

/// `Mixed Lst<Mixed>::remove(size_t)`
#[export_name = "_ZN5realm3LstINS_5MixedEE6removeEm"]
pub unsafe extern "C-unwind" fn remove(ret: *mut M, this: *mut u8, ndx: usize) -> *mut M {
    let old = do_get(this, ndx, MSG_REMOVE);
    let repl = cbi_get_replication(this);
    if !repl.is_null() {
        repl_erase(repl, this, ndx);
    }
    do_remove(this, ndx);
    dict::bump_content_version(this);
    ret.write(old);
    ret
}

/// `void Lst<Mixed>::remove(size_t from, size_t to)`
#[export_name = "_ZN5realm3LstINS_5MixedEE6removeEmm"]
pub unsafe extern "C-unwind" fn remove_range(this: *mut u8, from: usize, mut to: usize) {
    while from < to {
        to -= 1;
        let mut old = M::NULL;
        remove(&mut old, this, to);
    }
}

/// `void Lst<Mixed>::clear()`
#[export_name = "_ZN5realm3LstINS_5MixedEE5clearEv"]
pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
    let sz = size(this);
    let repl = cbi_get_replication(this);
    let is_collection = col_key(this) as u64 & L::ColKey_collection_mask != 0;
    if !repl.is_null() && (sz > 0 || !is_collection || rd::<u8>(this, LEVEL) > 1) {
        repl_clear(repl, this);
    }
    if sz > 0 {
        let mut state = Cascade::with_mode(L::CascadeState_Mode_Strong as u32);
        let recurse = remove_backlinks(this, state.ptr());
        bpt::clear::<MixE>(tree(this));
        if recurse {
            table_remove_recursive(dict::get_table_unchecked(this), state.ptr());
        }
        dict::bump_content_version(this);
    }
}

/// `void Lst<Mixed>::move(size_t from, size_t to)`
#[export_name = "_ZN5realm3LstINS_5MixedEE4moveEmm"]
pub unsafe extern "C-unwind" fn move_(this: *mut u8, mut from: usize, mut to: usize) {
    let sz = size(this);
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
        bpt::insert::<MixE>(t, to, M::NULL);
        <MixE as bpt::Bpt>::swap(t, from, to);
        bpt::erase::<MixE>(t, from);
        dict::bump_content_version(this);
    }
}

/// `void Lst<Mixed>::swap(size_t, size_t)`
#[export_name = "_ZN5realm3LstINS_5MixedEE4swapEmm"]
pub unsafe extern "C-unwind" fn swap(this: *mut u8, ndx1: usize, ndx2: usize) {
    let sz = size(this);
    validate_index(this, MSG_SWAP, ndx1, sz);
    validate_index(this, MSG_SWAP, ndx2, sz);
    if ndx1 != ndx2 {
        let repl = cbi_get_replication(this);
        if !repl.is_null() {
            swap_repl(this, repl, ndx1, ndx2);
        }
        <MixE as bpt::Bpt>::swap(tree(this), ndx1, ndx2);
        dict::bump_content_version(this);
    }
}

/// `void Lst<Mixed>::do_set(size_t, Mixed)`
#[export_name = "_ZN5realm3LstINS_5MixedEE6do_setEmS1_"]
pub unsafe extern "C-unwind" fn do_set(this: *mut u8, ndx: usize, value: M) {
    let mut old_link = ObjLink::NULL;
    let mut target_link = ObjLink::NULL;
    let old_value = tree_get(tree(this), ndx);
    if is(&old_value, MT_TYPED_LINK) {
        old_link = link_of(&old_value);
    }
    if is(&value, MT_TYPED_LINK) {
        target_link = link_of(&value);
        group_validate(table_get_parent_group(dict::get_table_unchecked(this)), target_link);
    }
    let mode = if old_link.key <= -2 { L::CascadeState_Mode_All } else { L::CascadeState_Mode_Strong };
    let mut state = Cascade::with_mode(mode as u32);
    let recurse = dict::replace_backlink(this, old_link, target_link, state.ptr());
    bpt::set::<MixE>(tree(this), ndx, value);
    if recurse {
        table_remove_recursive(dict::get_table_unchecked(this), state.ptr());
    }
}

/// `void Lst<Mixed>::do_insert(size_t, Mixed)`
#[export_name = "_ZN5realm3LstINS_5MixedEE9do_insertEmS1_"]
pub unsafe extern "C-unwind" fn do_insert(this: *mut u8, ndx: usize, value: M) {
    if is(&value, MT_TYPED_LINK) {
        let o = dict::cp_get_object(dict::parent(this));
        obj_set_backlink(o, col_key(this), link_of(&value));
    }
    bpt::insert::<MixE>(tree(this), ndx, value);
}

/// `void Lst<Mixed>::do_remove(size_t)`
#[export_name = "_ZN5realm3LstINS_5MixedEE9do_removeEm"]
pub unsafe extern "C-unwind" fn do_remove(this: *mut u8, ndx: usize) {
    let mut state = Cascade::with_mode(L::CascadeState_Mode_Strong as u32);
    let recurse = clear_backlink(this, ndx, state.ptr());
    bpt::erase::<MixE>(tree(this), ndx);
    if recurse {
        table_remove_recursive(dict::get_table_unchecked(this), state.ptr());
    }
}

// ---------------------------------------------------------------------------
// Nested collections

/// `void Lst<Mixed>::insert_collection(const PathElement&, CollectionType)`
#[export_name = "_ZN5realm3LstINS_5MixedEE17insert_collectionERKNS_11PathElementENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn insert_collection(this: *mut u8, path_elem: *const u8, ct: u32) {
    if ct == L::CollectionType_Set {
        dict::throw(dict::Exc::IllegalOperation, 0, b"Set nested in List<Mixed> is not supported");
    }
    dict::collection_parent_check_level(this.add(CP));
    insert(this, rd(path_elem, 0), m_ref(0, ct));
}

/// `void Lst<Mixed>::set_collection(const PathElement&, CollectionType)`
#[export_name = "_ZN5realm3LstINS_5MixedEE14set_collectionERKNS_11PathElementENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn set_collection(this: *mut u8, path_elem: *const u8, ct: u32) {
    if ct == L::CollectionType_Set {
        dict::throw(dict::Exc::IllegalOperation, 0, b"Set nested in List<Mixed> is not supported");
    }
    dict::collection_parent_check_level(this.add(CP));
    set_v(this, rd(path_elem, 0), m_ref(0, ct));
}

/// `do_get_collection<T>(path_elem)` with the element's index.
unsafe fn get_nested(ret: *mut [*mut u8; 2], this: *mut u8, ndx: usize, is_dict: bool) {
    update(this);
    let shared = nested::get_shared_with(this, make_shared_copy);
    let lvl = rd::<u8>(this, LEVEL).wrapping_add(1);
    nested::make_nested(ret, shared, col_key(this), lvl, is_dict, || {
        nested::stable_index(dtree::mixed_get_key(tree(this), ndx))
    });
}

#[export_name = "_ZN5realm3LstINS_5MixedEE17do_get_collectionINS_10DictionaryEEESt10shared_ptrIT_ERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn do_get_collection_dict(ret: *mut [*mut u8; 2], this: *mut u8, path_elem: *const u8) -> *mut [*mut u8; 2] {
    get_nested(ret, this, rd(path_elem, 0), true);
    ret
}
#[export_name = "_ZN5realm3LstINS_5MixedEE17do_get_collectionIS2_EESt10shared_ptrIT_ERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn do_get_collection_list(ret: *mut [*mut u8; 2], this: *mut u8, path_elem: *const u8) -> *mut [*mut u8; 2] {
    get_nested(ret, this, rd(path_elem, 0), false);
    ret
}
/// `DictionaryPtr Lst<Mixed>::get_dictionary(const PathElement&) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE14get_dictionaryERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn get_dictionary(ret: *mut [*mut u8; 2], this: *mut u8, path_elem: *const u8) -> *mut [*mut u8; 2] {
    do_get_collection_dict(ret, this, path_elem)
}
/// `std::shared_ptr<Lst<Mixed>> Lst<Mixed>::get_list(const PathElement&) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE8get_listERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn get_list(ret: *mut [*mut u8; 2], this: *mut u8, path_elem: *const u8) -> *mut [*mut u8; 2] {
    do_get_collection_list(ret, this, path_elem)
}

/// `get_dictionary(ndx)` / `get_list(ndx)` with a `PathElement(size_t)`.
unsafe fn nested_at(this: *mut u8, ndx: usize, is_dict: bool) -> SharedPtr {
    let mut ret = [core::ptr::null_mut(); 2];
    get_nested(&mut ret, this, ndx, is_dict);
    SharedPtr(ret)
}

// ---------------------------------------------------------------------------
// CollectionParent overrides

/// `ref_type Lst<Mixed>::get_collection_ref(Index, CollectionType) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE18get_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn get_collection_ref(this: *mut u8, index: u64, ct: u32) -> usize {
    let ndx = dtree::mixed_find_key(tree(this), nested::salt_of(index));
    if ndx != NPOS {
        let val = do_get(this, ndx, MSG_GET);
        if val.m_type == ct + 1 {
            return val.w[0] as usize;
        }
        nested::throw_not_a(ct);
    }
    dict::throw(dict::Exc::StaleAccessor, 0, b"This collection is no more")
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE18get_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn get_collection_ref_n184(this: *mut u8, index: u64, ct: u32) -> usize {
    get_collection_ref(this.sub(CP), index, ct)
}

/// `bool Lst<Mixed>::check_collection_ref(Index, CollectionType) const noexcept`
#[export_name = "_ZNK5realm3LstINS_5MixedEE20check_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn check_collection_ref(this: *mut u8, index: u64, ct: u32) -> bool {
    crate::cxx::noexcept(|| {
        let ndx = dtree::mixed_find_key(tree(this), nested::salt_of(index));
        if ndx != NPOS {
            return do_get(this, ndx, MSG_GET).m_type == ct + 1;
        }
        false
    })
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE20check_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn check_collection_ref_n184(this: *mut u8, index: u64, ct: u32) -> bool {
    check_collection_ref(this.sub(CP), index, ct)
}

/// `void Lst<Mixed>::set_collection_ref(Index, ref_type, CollectionType)`
#[export_name = "_ZN5realm3LstINS_5MixedEE18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn set_collection_ref(this: *mut u8, index: u64, r: usize, ct: u32) {
    let ndx = dtree::mixed_find_key(tree(this), nested::salt_of(index));
    if ndx == NPOS {
        dict::throw(dict::Exc::StaleAccessor, 0, b"Collection has been deleted");
    }
    bpt::set::<MixE>(tree(this), ndx, m_ref(r, ct));
}
#[export_name = "_ZThn184_N5realm3LstINS_5MixedEE18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn set_collection_ref_n184(this: *mut u8, index: u64, r: usize, ct: u32) {
    set_collection_ref(this.sub(CP), index, r, ct)
}

/// `void Lst<Mixed>::add_index(Path&, const Index&) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE9add_indexERSt6vectorINS_11PathElementESaIS4_EERKNS_11StableIndexE"]
pub unsafe extern "C-unwind" fn add_index(this: *mut u8, path: *mut u8, index: *const u64) {
    let ndx = dtree::mixed_find_key(tree(this), nested::salt_of(*index));
    nested::path_emplace_back_index(path, ndx);
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE9add_indexERSt6vectorINS_11PathElementESaIS4_EERKNS_11StableIndexE"]
pub unsafe extern "C-unwind" fn add_index_n184(this: *mut u8, path: *mut u8, index: *const u64) {
    add_index(this.sub(CP), path, index)
}

/// `size_t Lst<Mixed>::find_index(const Index&) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE10find_indexERKNS_11StableIndexE"]
pub unsafe extern "C-unwind" fn find_index(this: *mut u8, index: *const u64) -> usize {
    update(this);
    dtree::mixed_find_key(tree(this), nested::salt_of(*index))
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE10find_indexERKNS_11StableIndexE"]
pub unsafe extern "C-unwind" fn find_index_n184(this: *mut u8, index: *const u64) -> usize {
    find_index(this.sub(CP), index)
}

/// `FullPath get_path() const` = `Base::get_path()`
#[export_name = "_ZNK5realm3LstINS_5MixedEE8get_pathEv"]
pub unsafe extern "C-unwind" fn get_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    nested::get_path(ret, this)
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE8get_pathEv"]
pub unsafe extern "C-unwind" fn get_path_n184(ret: *mut u8, this: *const u8) -> *mut u8 {
    nested::get_path(ret, this.sub(CP))
}
/// `Path get_short_path() const`: `update()`, then `Base::get_short_path()`.
#[export_name = "_ZNK5realm3LstINS_5MixedEE14get_short_pathEv"]
pub unsafe extern "C-unwind" fn get_short_path(ret: *mut u8, this: *mut u8) -> *mut u8 {
    update(this);
    nested::get_short_path(ret, this)
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE14get_short_pathEv"]
pub unsafe extern "C-unwind" fn get_short_path_n184(ret: *mut u8, this: *mut u8) -> *mut u8 {
    get_short_path(ret, this.sub(CP))
}
/// `StablePath get_stable_path() const` = `Base::get_stable_path()`
#[export_name = "_ZNK5realm3LstINS_5MixedEE15get_stable_pathEv"]
pub unsafe extern "C-unwind" fn get_stable_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    nested::get_stable_path(ret, this)
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE15get_stable_pathEv"]
pub unsafe extern "C-unwind" fn get_stable_path_n184(ret: *mut u8, this: *const u8) -> *mut u8 {
    nested::get_stable_path(ret, this.sub(CP))
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE11get_col_keyEv"]
pub unsafe extern "C" fn get_col_key(this: *const u8) -> i64 {
    col_key(this)
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE11get_col_keyEv"]
pub unsafe extern "C" fn get_col_key_n184(this: *const u8) -> i64 {
    col_key(this.sub(CP))
}
/// `TableRef get_table() const noexcept` = `get_obj().get_table()`
#[export_name = "_ZNK5realm3LstINS_5MixedEE9get_tableEv"]
pub unsafe extern "C" fn get_table(this: *const u8) -> crate::obj::TRef {
    rd(this, super::OBJ + L::Obj_m_table)
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE9get_tableEv"]
pub unsafe extern "C" fn get_table_n184(this: *const u8) -> crate::obj::TRef {
    get_table(this.sub(CP))
}
/// `const Obj& get_object() const noexcept`
#[export_name = "_ZNK5realm3LstINS_5MixedEE10get_objectEv"]
pub unsafe extern "C" fn get_object(this: *const u8) -> *const u8 {
    this.add(super::OBJ)
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE10get_objectEv"]
pub unsafe extern "C" fn get_object_n184(this: *const u8) -> *const u8 {
    this.sub(CP).add(super::OBJ)
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE14parent_versionEv"]
pub unsafe extern "C" fn parent_version(this: *const u8) -> u32 {
    rd(this, super::PARENT_VERSION)
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE14parent_versionEv"]
pub unsafe extern "C" fn parent_version_n184(this: *const u8) -> u32 {
    parent_version(this.sub(CP))
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE22update_content_versionEv"]
pub unsafe extern "C-unwind" fn update_content_version(this: *mut u8) {
    dict::base_update_content_version(this)
}
#[export_name = "_ZThn184_NK5realm3LstINS_5MixedEE22update_content_versionEv"]
pub unsafe extern "C-unwind" fn update_content_version_n184(this: *mut u8) {
    dict::base_update_content_version(this.sub(CP))
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE13get_data_typeEv"]
pub extern "C" fn get_data_type(_this: *const u8) -> i32 {
    L::DataType_Mixed
}

// ---------------------------------------------------------------------------
// Links

/// `bool Lst<Mixed>::clear_backlink(size_t, CascadeState&) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE14clear_backlinkEmRNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn clear_backlink(this: *mut u8, ndx: usize, state: *mut u8) -> bool {
    let value = tree_get(tree(this), ndx);
    if is(&value, MT_TYPED_LINK) {
        return dict::remove_backlink(this, link_of(&value), state);
    }
    if is(&value, MT_LIST) {
        let key = dtree::mixed_get_key(tree(this), ndx);
        let mut l = [0u64; SIZE / 8];
        let lp = l.as_mut_ptr().cast::<u8>();
        nested::lst_ctor_parent(lp, this.add(CP), nested::stable_index(key));
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                unsafe { d1(self.0) }
            }
        }
        let g = G(lp);
        let r = remove_backlinks(lp, state);
        drop(g);
        return r;
    }
    if is(&value, MT_DICTIONARY) {
        let key = dtree::mixed_get_key(tree(this), ndx);
        let mut d = [0u64; dict::SIZE / 8];
        let dp = d.as_mut_ptr().cast::<u8>();
        nested::ctor_parent(dp, this.add(CP), nested::stable_index(key));
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                unsafe { dictionary_d1(self.0) }
            }
        }
        let g = G(dp);
        let r = dictionary_remove_backlinks(dp, state);
        drop(g);
        return r;
    }
    false
}

/// `bool Lst<Mixed>::remove_backlinks(CascadeState&) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE16remove_backlinksERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn remove_backlinks(this: *mut u8, state: *mut u8) -> bool {
    let sz = size(this);
    let mut recurse = false;
    for ndx in 0..sz {
        if clear_backlink(this, ndx, state) {
            recurse = true;
        }
    }
    recurse
}

/// The nested-collection search of `nullify` and `replace_link`.
unsafe fn in_nested(this: *mut u8, mut f_dict: impl FnMut(*mut u8) -> bool, mut f_list: impl FnMut(*mut u8) -> bool) -> bool {
    let sz = size(this);
    for ndx in 0..sz {
        let val = tree_get(tree(this), ndx);
        if is(&val, MT_DICTIONARY) {
            let d = nested_at(this, ndx, true);
            if f_dict(d.get()) {
                return true;
            }
        }
        if is(&val, MT_LIST) {
            let l = nested_at(this, ndx, false);
            if f_list(l.get()) {
                return true;
            }
        }
    }
    false
}

/// `bool Lst<Mixed>::nullify(ObjLink)`
#[export_name = "_ZN5realm3LstINS_5MixedEE7nullifyENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn nullify(this: *mut u8, link: ObjLink) -> bool {
    let m = m_link(link);
    let ndx = find_first(this, &m);
    if ndx != NPOS {
        let repl = cbi_get_replication(this);
        if !repl.is_null() {
            repl_erase(repl, this, ndx);
        }
        bpt::erase::<MixE>(tree(this), ndx);
        return true;
    }
    in_nested(this, |d| dictionary_nullify(d, link), |l| nullify(l, link))
}

/// `bool Lst<Mixed>::replace_link(ObjLink, ObjLink)`
#[export_name = "_ZN5realm3LstINS_5MixedEE12replace_linkENS_7ObjLinkES3_"]
pub unsafe extern "C-unwind" fn replace_link(this: *mut u8, old_link: ObjLink, new_link: ObjLink) -> bool {
    let m = m_link(old_link);
    let ndx = find_first(this, &m);
    if ndx != NPOS {
        set_v(this, ndx, m_link(new_link));
        return true;
    }
    in_nested(this, |d| dictionary_replace_link(d, old_link, new_link), |l| replace_link(l, old_link, new_link))
}

// ---------------------------------------------------------------------------
// Aggregates and sorting

#[inline]
unsafe fn tree_or_null(this: *mut u8) -> *mut u8 {
    if update(this) {
        tree(this)
    } else {
        core::ptr::null_mut()
    }
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE3minEPm"]
pub unsafe extern "C-unwind" fn min(ret: *mut OptM, this: *mut u8, ret_ndx: *mut usize) -> *mut OptM {
    agg::min_max::<MixE>(ret, tree_or_null(this), ret_ndx, false)
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE3maxEPm"]
pub unsafe extern "C-unwind" fn max(ret: *mut OptM, this: *mut u8, ret_ndx: *mut usize) -> *mut OptM {
    agg::min_max::<MixE>(ret, tree_or_null(this), ret_ndx, true)
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE3sumEPm"]
pub unsafe extern "C-unwind" fn sum(ret: *mut OptM, this: *mut u8, ret_cnt: *mut usize) -> *mut OptM {
    agg::sum::<MixE>(ret, tree_or_null(this), ret_cnt)
}
#[export_name = "_ZNK5realm3LstINS_5MixedEE3avgEPm"]
pub unsafe extern "C-unwind" fn avg(ret: *mut OptM, this: *mut u8, ret_cnt: *mut usize) -> *mut OptM {
    agg::avg::<MixE>(ret, tree_or_null(this), ret_cnt)
}

/// `void Lst<Mixed>::sort(std::vector<size_t>&, bool) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE4sortERSt6vectorImSaImEEb"]
pub unsafe extern "C-unwind" fn sort(this: *mut u8, indices: *mut u8, ascending: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let ascending: bool = ascending as u8 != 0;
    update(this);
    let t = tree(this);
    let sz = size(this);
    if ascending {
        agg::do_sort(indices, sz, &mut |i1, i2| {
            MixE::lt(&unresolved_to_null(tree_get(t, i1)), &unresolved_to_null(tree_get(t, i2)))
        });
    } else {
        agg::do_sort(indices, sz, &mut |i1, i2| {
            MixE::lt(&unresolved_to_null(tree_get(t, i2)), &unresolved_to_null(tree_get(t, i1)))
        });
    }
}

/// `void Lst<Mixed>::distinct(std::vector<size_t>&, util::Optional<bool>) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE8distinctERSt6vectorImSaImEESt8optionalIbE"]
pub unsafe extern "C-unwind" fn distinct(this: *mut u8, indices: *mut u8, order: OptBoolArg) {
    wr::<*mut u8>(indices, 8, rd(indices, 0));
    sort(this, indices, (!order.e || order.v != 0) as u32);
    let t = tree(this);
    agg::distinct_tail(indices, order.e, &mut |i1, i2| {
        MixE::eq(&unresolved_to_null(tree_get(t, i1)), &unresolved_to_null(tree_get(t, i2)))
    });
}

// ---------------------------------------------------------------------------
// JSON

/// `void Lst<Mixed>::to_json(std::ostream&, JSONOutputMode, FunctionRef<void(const Mixed&)>) const`
#[export_name = "_ZNK5realm3LstINS_5MixedEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKS1_EEE"]
pub unsafe extern "C-unwind" fn to_json(this: *mut u8, out: *mut crate::to_string::Ostream, mode: i32, f: FunctionRef) {
    use crate::dictionary::json::DummyParent;
    use crate::to_string::ostream_insert;
    let put = |s: &[u8]| {
        ostream_insert(out, s.as_ptr(), s.len() as isize);
    };
    put(b"[");
    let sz = size(this);
    for i in 0..sz {
        if i > 0 {
            put(b",");
        }
        let val = tree_get(tree(this), i);
        if is(&val, MT_TYPED_LINK) {
            let call: unsafe extern "C-unwind" fn(*mut u8, *const M) = core::mem::transmute(f.call);
            call(f.obj, &val);
        } else if is(&val, MT_DICTIONARY) {
            let mut parent = DummyParent::new(table_ref(get_table(this)), val.w[0] as usize);
            let mut d = [0u64; dict::SIZE / 8];
            let dp = d.as_mut_ptr().cast::<u8>();
            nested::ctor_parent(dp, parent.ptr(), nested::stable_index(i as i64));
            struct D(*mut u8);
            impl Drop for D {
                fn drop(&mut self) {
                    unsafe { dictionary_d1(self.0) }
                }
            }
            let g = D(dp);
            dictionary_to_json(dp, out, mode, f);
            drop(g);
            drop(parent);
        } else if is(&val, MT_LIST) {
            let mut parent = DummyParent::new(table_ref(get_table(this)), val.w[0] as usize);
            let mut l = [0u64; SIZE / 8];
            let lp = l.as_mut_ptr().cast::<u8>();
            nested::lst_ctor_parent(lp, parent.ptr(), nested::stable_index(i as i64));
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    unsafe { d1(self.0) }
                }
            }
            let g = G(lp);
            to_json(lp, out, mode, f);
            drop(g);
            drop(parent);
        } else {
            mixed_to_json(&val, out, mode);
        }
    }
    put(b"]");
}

// ---------------------------------------------------------------------------
// The shared_ptr control blocks

extern "C" {
    #[link_name = "_ZTSSt14default_deleteIN5realm3LstINS0_5MixedEEEE"]
    static DD_NAME: [u8; 0];
}

/// `_Sp_counted_deleter<Lst<Mixed>*, default_delete>::_M_dispose()`: `delete ptr`.
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn spd_dispose(cb: *mut u8) {
    let p: *mut u8 = rd(cb, 16);
    if !p.is_null() {
        lst_mixed_d0(p);
    }
}
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn spd_destroy(cb: *mut u8) {
    operator_delete(cb, 24)
}
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn spd_d2(_cb: *mut u8) {}
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn spd_d1(_cb: *mut u8) {}
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn spd_d0(cb: *mut u8) {
    operator_delete(cb, 24)
}
/// `_M_get_deleter(const type_info&)`: the deleter for its own type.
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn spd_get_deleter(cb: *mut u8, ti: *const u8) -> *mut u8 {
    crate::collection_parent::sp_get_deleter(cb, ti, (&raw const DD_NAME).cast())
}

/// `_Sp_counted_ptr_inplace<Lst<Mixed>>::_M_dispose()`: `~Lst()` in place.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn spi_dispose(cb: *mut u8) {
    d1(cb.add(nested::INPLACE_OBJ))
}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn spi_destroy(cb: *mut u8) {
    operator_delete(cb, nested::INPLACE_OBJ + SIZE)
}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn spi_d2(_cb: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn spi_d1(_cb: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn spi_d0(cb: *mut u8) {
    operator_delete(cb, nested::INPLACE_OBJ + SIZE)
}
/// `_M_get_deleter(ti)`: the object for the make_shared tag, else null.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn spi_get_deleter(cb: *mut u8, ti: *const u8) -> *mut u8 {
    super::misc::inplace_get_deleter(cb, ti)
}

fn table_ref(t: crate::obj::TRef) -> dict::TableRef {
    dict::TableRef { ptr: t.ptr, ver: t.ver }
}

// ---------------------------------------------------------------------------
// Assignment

/// `CollectionBaseImpl<LstBase>& operator=(const CollectionBaseImpl&)` (the
/// body list.o outlines as `.part.0`, after the self-assignment check): the
/// Obj and the embedded parent's level, the shared parent, then parent,
/// allocator, index, column key and nullability. Content versions stay.
pub(crate) unsafe fn cbi_assign(this: *mut u8, other: *const u8) {
    use super::{ALLOC, COL_KEY, COL_PARENT, INDEX, NULLABLE, OBJ, OCP, PARENT};
    core::ptr::copy_nonoverlapping(other.add(OBJ), this.add(OBJ), 0x3d);
    wr::<u8>(this, OCP + L::CollectionParent_m_level, rd(other, OCP + L::CollectionParent_m_level));
    wr::<*mut u8>(this, COL_PARENT, rd(other, COL_PARENT));
    // __shared_count::operator=
    let ncb: *mut u8 = rd(other, COL_PARENT + 8);
    let ocb: *mut u8 = rd(this, COL_PARENT + 8);
    if ncb != ocb {
        if !ncb.is_null() {
            crate::db::sp_add_ref(ncb);
        }
        if !ocb.is_null() {
            crate::db::sp_release(ocb);
        }
        wr(this, COL_PARENT + 8, ncb);
    }
    let cp: *mut u8 = rd(this, COL_PARENT);
    wr(this, PARENT, if cp.is_null() { this.add(OCP) } else { cp });
    wr::<u64>(this, ALLOC, rd(other, ALLOC));
    wr::<u64>(this, INDEX, rd(other, INDEX));
    wr::<i64>(this, COL_KEY, rd(other, COL_KEY));
    wr::<u8>(this, NULLABLE, rd(other, NULLABLE));
}

/// `Lst<Mixed>& Lst<Mixed>::operator=(const Lst<Mixed>& other)`
#[export_name = "_ZN5realm3LstINS_5MixedEEaSERKS2_"]
pub unsafe extern "C-unwind" fn assign_copy(this: *mut u8, other: *const u8) -> *mut u8 {
    if this as *const u8 != other {
        cbi_assign(this, other);
        wr::<u8>(this, LEVEL, rd(other, LEVEL));
        // m_tree.reset(); reset_content_version()
        let t: *mut u8 = rd(this, TREE);
        wr::<u64>(this, TREE, 0);
        if !t.is_null() {
            dtree::delete(t);
        }
        wr::<u64>(this, super::CONTENT_VERSION, 0);
    }
    this
}

/// `Lst<Mixed>& Lst<Mixed>::operator=(Lst<Mixed>&& other) noexcept`: the
/// bases are copy-assigned (they declare no move assignment), the tree moves.
#[export_name = "_ZN5realm3LstINS_5MixedEEaSEOS2_"]
pub unsafe extern "C-unwind" fn assign_move(this: *mut u8, other: *mut u8) -> *mut u8 {
    if this != other {
        cbi_assign(this, other);
        wr::<u8>(this, LEVEL, rd(other, LEVEL));
        let nt: *mut u8 = rd(other, TREE);
        wr::<u64>(other, TREE, 0);
        let t: *mut u8 = rd(this, TREE);
        wr(this, TREE, nt);
        if !t.is_null() {
            dtree::delete(t);
        }
        let t: *mut u8 = rd(this, TREE);
        if !t.is_null() {
            super::tree_set_parent(t, this.add(super::AP));
        }
    }
    this
}
