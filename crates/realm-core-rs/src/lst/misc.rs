//! Out-of-line helpers whose first definer in the archive was a ported
//! object and whose next definer was list.o: `CollectionBaseImpl<DictionaryBase>`,
//! `DummyParent`, the `make_shared<Dictionary>` control block,
//! `BPlusTreeMixed`'s destructors and a few libstdc++ instantiations.
//! Each mirrors list.o's copy instruction for instruction (see the oracle
//! disassembly notes in JOURNAL unit 101).

#![allow(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::collection_parent::{rd, vfn, wr};
use crate::cxx::operator_delete;
use crate::dictionary as dict;

const CT_DICTIONARY: u32 = L::CollectionType_Dictionary;
const _: () = assert!(CT_DICTIONARY == 21);

// The `CollectionBaseImpl<DictionaryBase>` layout is the `Lst<T>` one.
use super::raw::{ALLOC, CONTENT_VERSION, COL_KEY, COL_PARENT, INDEX, LAST_CONTENT_VERSION, OBJ, PARENT};
const _: () = assert!(L::Dictionary_m_obj_mem == super::raw::OCP && L::Dictionary_m_parent == PARENT);
const _: () = assert!(L::Dictionary_m_col_parent == COL_PARENT && L::Dictionary_m_index == INDEX);
const _: () = assert!(L::Dictionary_m_alloc == ALLOC && L::Dictionary_m_last_content_version == LAST_CONTENT_VERSION);

/// `CollectionBaseImpl::update_if_needed()` in the `CollectionBaseImpl<DictionaryBase>` vtable
/// (list.o calls it through slot 0x118 in `has_changed`).
const CBI_UPDATE_IF_NEEDED_VSLOT: usize = 0x118;

/// Bytes of `Obj` copied by its (trivial) copy assignment: the trailing
/// padding after the last `bool` is not written.
const OBJ_COPY: usize = 0x3d;

extern "C" {
    #[link_name = "_ZZNSt19_Sp_make_shared_tag5_S_tiEvE5__tag"]
    static MAKE_SHARED_TAG_TI: u8;
    #[link_name = "_ZTSSt19_Sp_make_shared_tag"]
    static MAKE_SHARED_TAG_NAME: u8;
    fn strcmp(a: *const u8, b: *const u8) -> i32;
    #[link_name = "_ZTVN5realm11DummyParentE"]
    static DUMMY_PARENT_VTABLE: [*const u8; 0];
}
extern "C-unwind" {
    #[link_name = "_ZN5realm9BPlusTreeINS_5MixedEED1Ev"]
    fn bptree_mixed_base_d1(this: *mut u8);
}

/// `_Sp_counted_ptr_inplace<T, allocator<void>>::_M_get_deleter(ti)`: the
/// `make_shared` tag (by address or by name) yields the object at +0x10.
pub(crate) unsafe fn inplace_get_deleter(cb: *mut u8, ti: *const u8) -> *mut u8 {
    let obj = cb.add(0x10);
    if ti == &raw const MAKE_SHARED_TAG_TI {
        return obj;
    }
    let name: *const u8 = rd(ti, 8);
    if name == &raw const MAKE_SHARED_TAG_NAME {
        return obj;
    }
    if *name == b'*' {
        return core::ptr::null_mut();
    }
    if strcmp(name, &raw const MAKE_SHARED_TAG_NAME) == 0 {
        obj
    } else {
        core::ptr::null_mut()
    }
}

// ---------------------------------------------------------------------------
// CollectionBaseImpl<DictionaryBase>
// ---------------------------------------------------------------------------

/// `CollectionBaseImpl::is_attached()` for a collection of type `ct`.
pub(crate) unsafe fn cbi_is_attached(this: *mut u8, ct: u32) -> bool {
    let p: *mut u8 = rd(this, PARENT);
    if p.is_null() {
        return false;
    }
    let mut result = false;
    crate::cxx::try_catch_all(|| {
        let f: unsafe extern "C-unwind" fn(*mut u8) -> i32 =
            core::mem::transmute(vfn(p, L::CollectionParent_update_if_needed_VSLOT));
        let s = f(p);
        if s == super::raw::UPDATED || s == super::raw::NO_CHANGE {
            if s == super::raw::UPDATED {
                // Make sure to update next time around
                wr::<u64>(this, CONTENT_VERSION, 0);
            }
            let c: unsafe extern "C-unwind" fn(*mut u8, u64, u32) -> bool =
                core::mem::transmute(vfn(p, L::CollectionParent_check_collection_ref_VSLOT));
            result = c(p, rd(this, INDEX), ct);
        }
    });
    result
}

#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE11is_attachedEv"]
pub unsafe extern "C-unwind" fn dict_is_attached(this: *mut u8) -> bool {
    cbi_is_attached(this, CT_DICTIONARY)
}

/// `bool has_changed() const noexcept`: `update_if_needed()` (vslot) in a
/// catch-all that answers `false`, then compare the content versions.
#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE11has_changedEv"]
pub unsafe extern "C-unwind" fn dict_has_changed(this: *mut u8) -> bool {
    let ok = crate::cxx::try_catch_all(|| {
        let f: unsafe extern "C-unwind" fn(*mut u8) -> i32 =
            core::mem::transmute(vfn(this, CBI_UPDATE_IF_NEEDED_VSLOT));
        f(this);
    });
    if !ok {
        return false;
    }
    let cv: u64 = rd(this, CONTENT_VERSION);
    if cv != rd::<u64>(this, LAST_CONTENT_VERSION) {
        wr(this, LAST_CONTENT_VERSION, cv);
        return true;
    }
    false
}

#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE11get_col_keyEv"]
pub unsafe extern "C" fn dict_get_col_key(this: *const u8) -> i64 {
    rd(this, COL_KEY)
}

#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE19get_collection_typeEv"]
pub extern "C" fn dict_get_collection_type(_this: *const u8) -> u32 {
    CT_DICTIONARY
}

#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE7get_objEv"]
pub unsafe extern "C" fn dict_get_obj(this: *const u8) -> *const u8 {
    this.add(OBJ)
}

#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE13get_child_refEm"]
pub unsafe extern "C-unwind" fn dict_get_child_ref(this: *const u8, _ndx: usize) -> usize {
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*mut u8, u64, u32) -> usize =
        core::mem::transmute(vfn(p, L::CollectionParent_get_collection_ref_VSLOT));
    f(p, rd(this, INDEX), CT_DICTIONARY)
}

#[export_name = "_ZThn8_NK5realm18CollectionBaseImplINS_14DictionaryBaseEE13get_child_refEm"]
pub unsafe extern "C-unwind" fn dict_get_child_ref_thunk(this: *const u8, ndx: usize) -> usize {
    dict_get_child_ref(this.sub(8), ndx)
}

#[export_name = "_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEE16update_child_refEmm"]
pub unsafe extern "C-unwind" fn dict_update_child_ref(this: *mut u8, _ndx: usize, r: usize) {
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*mut u8, u64, usize, u32) =
        core::mem::transmute(vfn(p, L::CollectionParent_set_collection_ref_VSLOT));
    f(p, rd(this, INDEX), r, CT_DICTIONARY)
}

#[export_name = "_ZThn8_N5realm18CollectionBaseImplINS_14DictionaryBaseEE16update_child_refEmm"]
pub unsafe extern "C-unwind" fn dict_update_child_ref_thunk(this: *mut u8, ndx: usize, r: usize) {
    dict_update_child_ref(this.sub(8), ndx, r)
}

#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE8get_pathEv"]
pub unsafe extern "C-unwind" fn dict_get_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    crate::dictionary::nested::get_path(ret, this)
}

#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE14get_short_pathEv"]
pub unsafe extern "C-unwind" fn dict_get_short_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    crate::dictionary::nested::get_short_path(ret, this)
}

#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE15get_stable_pathEv"]
pub unsafe extern "C-unwind" fn dict_get_stable_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    crate::dictionary::nested::get_stable_path(ret, this)
}

unsafe fn copy_obj(this: *mut u8, obj: *const u8) {
    core::ptr::copy_nonoverlapping(obj, this.add(OBJ), OBJ_COPY);
}

/// `void set_owner(const Obj& obj, ColKey ck)`: copy the Obj, the parent is
/// the embedded `ObjCollectionParent`, index from `build_index`, and the
/// allocator only when the Obj has a table. The column key is not stored.
#[export_name = "_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEE9set_ownerERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn dict_set_owner_obj(this: *mut u8, obj: *const u8, ck: i64) {
    copy_obj(this, obj);
    wr(this, PARENT, this.add(super::raw::OCP));
    wr(this, INDEX, dict::obj_build_index(obj.cast(), ck));
    if rd::<u64>(obj, 0) != 0 || rd::<u64>(obj, 8) != 0 {
        wr(this, ALLOC, dict::obj_get_alloc(obj.cast()));
    }
}

/// `void set_owner(std::shared_ptr<CollectionParent> parent, StableIndex index)`
#[export_name = "_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEE9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE"]
pub unsafe extern "C-unwind" fn dict_set_owner_parent(this: *mut u8, parent: *mut [*mut u8; 2], index: u64) {
    let p = (*parent)[0];
    let f: unsafe extern "C-unwind" fn(*mut u8) -> *const u8 =
        core::mem::transmute(vfn(p, L::CollectionParent_get_object_VSLOT));
    copy_obj(this, f(p));
    // m_col_parent = std::move(parent)
    let moved = *parent;
    *parent = [core::ptr::null_mut(); 2];
    let old: *mut u8 = rd(this, COL_PARENT + 8);
    wr(this, COL_PARENT, moved);
    if !old.is_null() {
        crate::db::sp_release(old);
    }
    wr(this, INDEX, index);
    wr(this, PARENT, rd::<*mut u8>(this, COL_PARENT));
    if rd::<u64>(this, OBJ) != 0 || rd::<u64>(this, OBJ + 8) != 0 {
        let a = dict::obj_get_alloc(this.add(OBJ).cast());
        wr::<u64>(this, CONTENT_VERSION, 0);
        wr(this, ALLOC, a);
    } else {
        wr::<u64>(this, CONTENT_VERSION, 0);
    }
}

// ---------------------------------------------------------------------------
// DummyParent
// ---------------------------------------------------------------------------

const DP_SIZE: usize = L::DummyParent_SIZE;
const DP_OBJ: usize = L::DummyParent_m_obj;
const DP_REF: usize = L::DummyParent_m_ref;
const _: () = assert!(DP_SIZE == 0x68 && DP_OBJ == 0x20 && DP_REF == 0x60);

#[export_name = "_ZN5realm11DummyParentD1Ev"]
pub unsafe extern "C-unwind" fn dp_d1(this: *mut u8) {
    wr(this, 0, (&raw const DUMMY_PARENT_VTABLE).cast::<u8>().add(0x10));
    dict::collection_parent_d2(this)
}
#[export_name = "_ZN5realm11DummyParentD2Ev"]
pub unsafe extern "C-unwind" fn dp_d2(this: *mut u8) {
    dp_d1(this)
}
#[export_name = "_ZN5realm11DummyParentD0Ev"]
pub unsafe extern "C-unwind" fn dp_d0(this: *mut u8) {
    dp_d1(this);
    operator_delete(this, DP_SIZE)
}
#[export_name = "_ZN5realm11DummyParent18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE"]
pub extern "C" fn dp_set_collection_ref(_this: *mut u8, _i: u64, _r: usize, _ct: u32) {}
#[export_name = "_ZNK5realm11DummyParent10find_indexERKNS_11StableIndexE"]
pub extern "C" fn dp_find_index(_this: *const u8, _i: *const u64) -> usize {
    usize::MAX
}
#[export_name = "_ZNK5realm11DummyParent10get_objectEv"]
pub unsafe extern "C" fn dp_get_object(this: *const u8) -> *const u8 {
    this.add(DP_OBJ)
}
#[export_name = "_ZNK5realm11DummyParent11get_col_keyEv"]
pub extern "C" fn dp_get_col_key(_this: *const u8) -> i64 {
    L::ColKey_null_value
}
/// `Path get_short_path() const` / `StablePath get_stable_path() const`:
/// an empty vector.
#[export_name = "_ZNK5realm11DummyParent14get_short_pathEv"]
pub unsafe extern "C" fn dp_get_short_path(ret: *mut u8, _this: *const u8) -> *mut u8 {
    core::ptr::write_bytes(ret, 0, 24);
    ret
}
#[export_name = "_ZNK5realm11DummyParent15get_stable_pathEv"]
pub unsafe extern "C" fn dp_get_stable_path(ret: *mut u8, _this: *const u8) -> *mut u8 {
    core::ptr::write_bytes(ret, 0, 24);
    ret
}
#[export_name = "_ZNK5realm11DummyParent14parent_versionEv"]
pub extern "C" fn dp_parent_version(_this: *const u8) -> u32 {
    0
}
#[export_name = "_ZNK5realm11DummyParent16update_if_neededEv"]
pub extern "C" fn dp_update_if_needed(_this: *const u8) -> i32 {
    super::raw::UPDATED
}
#[export_name = "_ZNK5realm11DummyParent18get_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub unsafe extern "C" fn dp_get_collection_ref(this: *const u8, _i: u64, _ct: u32) -> usize {
    rd(this, DP_REF)
}
#[export_name = "_ZNK5realm11DummyParent22update_content_versionEv"]
pub extern "C" fn dp_update_content_version(_this: *const u8) {}
/// `FullPath get_path() const`: `{TableKey(), ObjKey(), {}}`.
#[export_name = "_ZNK5realm11DummyParent8get_pathEv"]
pub unsafe extern "C" fn dp_get_path(ret: *mut u8, _this: *const u8) -> *mut u8 {
    core::ptr::write_bytes(ret, 0, 0x28);
    wr::<u32>(ret, 0, 0x7fff_ffff);
    wr::<i64>(ret, 8, -1);
    ret
}
#[export_name = "_ZNK5realm11DummyParent9add_indexERSt6vectorINS_11PathElementESaIS2_EERKNS_11StableIndexE"]
pub extern "C" fn dp_add_index(_this: *const u8, _path: *mut u8, _i: *const u64) {}
#[export_name = "_ZNK5realm11DummyParent9get_tableEv"]
pub unsafe extern "C" fn dp_get_table(this: *const u8) -> dict::TableRef {
    rd(this, DP_OBJ)
}

/// `bool CollectionParent::check_collection_ref(StableIndex, CollectionType) const noexcept`
#[export_name = "_ZNK5realm16CollectionParent20check_collection_refENS_11StableIndexENS_14CollectionTypeE"]
pub extern "C" fn cp_check_collection_ref(_this: *const u8, _i: u64, _ct: u32) -> bool {
    true
}

// ---------------------------------------------------------------------------
// _Sp_counted_ptr_inplace<Dictionary> (std::make_shared<Dictionary>)
// ---------------------------------------------------------------------------

const INPLACE_DICT_SIZE: usize = 0x10 + L::Dictionary_SIZE;
const _: () = assert!(INPLACE_DICT_SIZE == 0x108);

#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C-unwind" fn inplace_dict_destroy(this: *mut u8) {
    operator_delete(this, INPLACE_DICT_SIZE)
}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C-unwind" fn inplace_dict_d0(this: *mut u8) {
    operator_delete(this, INPLACE_DICT_SIZE)
}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn inplace_dict_dispose(this: *mut u8) {
    crate::dictionary::d1(this.add(0x10))
}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C-unwind" fn inplace_dict_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    inplace_get_deleter(this, ti)
}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn inplace_dict_d1(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn inplace_dict_d2(_this: *mut u8) {}

// ---------------------------------------------------------------------------
// BPlusTreeMixed
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm14BPlusTreeMixedD1Ev"]
pub unsafe extern "C-unwind" fn bptree_mixed_d1(this: *mut u8) {
    bptree_mixed_base_d1(this)
}
#[export_name = "_ZN5realm14BPlusTreeMixedD2Ev"]
pub unsafe extern "C-unwind" fn bptree_mixed_d2(this: *mut u8) {
    bptree_mixed_base_d1(this)
}
#[export_name = "_ZN5realm14BPlusTreeMixedD0Ev"]
pub unsafe extern "C-unwind" fn bptree_mixed_d0(this: *mut u8) {
    bptree_mixed_base_d1(this);
    operator_delete(this, L::BPlusTreeMixed_SIZE)
}
const _: () = assert!(L::BPlusTreeMixed_SIZE == 0x488);

// ---------------------------------------------------------------------------
// libstdc++ instantiations
// ---------------------------------------------------------------------------

/// `std::vector<size_t>::_M_erase(first, last)`
#[export_name = "_ZNSt6vectorImSaImEE8_M_eraseEN9__gnu_cxx17__normal_iteratorIPmS1_EES5_"]
pub unsafe extern "C" fn vec_usize_erase(v: *mut u8, first: *mut u64, last: *mut u64) -> *mut u64 {
    vec_usize_erase_impl(v, first, last)
}
pub(crate) unsafe fn vec_usize_erase_impl(v: *mut u8, first: *mut u64, last: *mut u64) -> *mut u64 {
    if first == last {
        return first;
    }
    let end: *mut u64 = rd(v, 8);
    if last != end {
        let n = end.offset_from(last) as usize;
        if n > 1 {
            core::ptr::copy(last, first, n);
        } else {
            *first = *last;
        }
    }
    let new_end = first.add(end.offset_from(last) as usize);
    if new_end != end {
        wr(v, 8, new_end);
    }
    first
}

/// `~vector()` of a trivially destructible element type.
unsafe fn vec_trivial_d1(v: *mut u8) {
    let b: *mut u8 = rd(v, 0);
    if !b.is_null() {
        let cap: *mut u8 = rd(v, 16);
        operator_delete(b, cap as usize - b as usize)
    }
}
#[export_name = "_ZNSt6vectorIN5realm12CascadeState4LinkESaIS2_EED1Ev"]
pub unsafe extern "C" fn vec_cascade_link_d1(v: *mut u8) {
    vec_trivial_d1(v)
}
#[export_name = "_ZNSt6vectorIN5realm12CascadeState4LinkESaIS2_EED2Ev"]
pub unsafe extern "C" fn vec_cascade_link_d2(v: *mut u8) {
    vec_trivial_d1(v)
}
#[export_name = "_ZNSt6vectorISt4pairIN5realm8TableKeyENS1_6ObjKeyEESaIS4_EED1Ev"]
pub unsafe extern "C" fn vec_tk_ok_d1(v: *mut u8) {
    vec_trivial_d1(v)
}
#[export_name = "_ZNSt6vectorISt4pairIN5realm8TableKeyENS1_6ObjKeyEESaIS4_EED2Ev"]
pub unsafe extern "C" fn vec_tk_ok_d2(v: *mut u8) {
    vec_trivial_d1(v)
}

/// `_Sp_counted_base<_S_atomic>::_M_weak_release()`
#[export_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE15_M_weak_releaseEv"]
pub unsafe extern "C-unwind" fn sp_weak_release(cb: *mut u8) {
    crate::db::sp_weak_release(cb)
}
