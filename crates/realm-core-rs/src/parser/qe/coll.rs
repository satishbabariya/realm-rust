//! `ColumnsCollection<T>` and the classes built on it (`Columns<Lst<T>>`,
//! `Columns<Set<T>>`, `ColumnListSize<T>`, `ColumnListElementLength<T>`,
//! `Columns<Lst<Mixed>>`) for the element types driver.o instantiates.
//!
//! The layout does not depend on `T`: every class here is the
//! `ColumnsCollection<Mixed>` layout that query_expression/columns.rs
//! mirrors, so the members that do not depend on `T` either are the
//! `ColumnsCollection<Mixed>` functions there. What changes with `T` is the
//! vtable and the `BPlusTree<StorageType>` that holds each list.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::bplustree::TreeRef;
use crate::table::Table;
use super::elem::*;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::bpt::Bpt;
use crate::collection_parent::elem as ce;
use crate::cxx::operator_delete;
use crate::query_engine::{rd, wr, CxxVec, LocalString, StringGuard, TableRef};
use crate::query_expression::columns::{
    arrow, cc_alloc, cc_clb, cc_copy_construct, cc_destroy_members, cc_lm, column_list_base_description,
    column_list_base_get_lists, idx_initialize, idx_next, idx_row, idx_set_size, key_at, make_aggregate_with,
    make_element_length_with, plus_strings, printable_path_fun, size_operator_construct, to_string_callback,
    vec_reserve, columns_collection_evaluate_mixed, columns_collection_set_base_table, CC_COL,
    CC_INDEX, CC_INDEX_ENGAGED, CC_LIST_REFS, CC_SIZE, ELL_LIST, ELL_SIZE,
};
use crate::query_expression::dictionary::{matches_clear, matches_copy, matches_vec, path_copy, path_destroy, path_vec, PathGuard};
use crate::query_expression::{
    link_map_get_origin_objkeys, lm_target_table, local_value_int, vb_from_list, vb_get_int, vb_init, vb_set_int,
    vb_set_mixed, vb_size, KeyVec, NewGuard, NPOS, SECONDARY_VPTR, VAL_BASE,
};
use super::sub::LocalVb;
use crate::bplustree::base_init_from_ref as bptree_init_from_ref;
use crate::table::columns::get_parent_group as table_get_parent_group;

/// The vptr pair of a `ColumnsCollection<T>`-derived class from its primary
/// vptr (vtable + 16): the `ColumnListBase` vptr follows the same number of
/// slots in every one of them.
#[inline]
pub(crate) fn vptrs(vp: *const u8) -> (*const u8, *const u8) {
    (vp, vp.wrapping_add(SECONDARY_VPTR - 16))
}

// ---------------------------------------------------------------------------
// Per element type
// ---------------------------------------------------------------------------

/// The `BPlusTree<StorageType>` element types of a `ColumnsCollection<T>`:
/// `util::Optional<T>` for nullable ObjectId, Int, Bool and UUID columns.
pub(crate) trait CollT {
    type Plain: Bpt;
    type Opt: Bpt;
    const HAS_OPT: bool;
}
macro_rules! coll_t {
    ($e:ty, $p:ty, $o:ty, $has:expr) => {
        impl CollT for $e {
            type Plain = $p;
            type Opt = $o;
            const HAS_OPT: bool = $has;
        }
    };
}
coll_t!(EInt, ce::I64, ce::OptI64E, true);
coll_t!(EBool, ce::Bool, ce::OptBoolE, true);
coll_t!(EObjectId, ce::OidE, ce::OptOidE, true);
coll_t!(EUuid, ce::UuidE, ce::OptUuidE, true);
coll_t!(EFloat, ce::F32, ce::F32, false);
coll_t!(EDouble, ce::F64, ce::F64, false);
coll_t!(EString, ce::StrE, ce::StrE, false);
coll_t!(EBinary, ce::BinE, ce::BinE, false);
coll_t!(ETimestamp, ce::TsE, ce::TsE, false);
coll_t!(EDecimal, ce::Dec, ce::Dec, false);

/// Storage for a `BPlusTree<T>` local (`BPlusTree<Mixed>` is the largest).
#[repr(C, align(16))]
struct TreeBuf([u8; L::BPlusTreeMixed_SIZE]);
struct TreeGuard(*mut u8);
impl Drop for TreeGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is made right after the tree is constructed.
        unsafe { crate::bpt::tree_d1(self.0) }
    }
}
/// `BPlusTree<E> list(alloc); list.init_from_ref(r);` then `f(list)`.
///
/// # Safety
///
/// `alloc` is the column's allocator and `r` a valid ref to a `BPlusTree<E>` root in it.
unsafe fn with_tree<E: Bpt, R>(alloc: *mut u8, r: usize, f: impl FnOnce(*mut u8) -> R) -> R {
    // SAFETY: the tree is built in storage large enough for any `BPlusTree<E>` (asserted),
    // initialized from the caller's ref and destroyed by the guard after `f`.
    unsafe {
        assert!(E::TREE_SIZE <= L::BPlusTreeMixed_SIZE);
        let mut t = TreeBuf([0; L::BPlusTreeMixed_SIZE]);
        let tp = t.0.as_mut_ptr();
        crate::collection_parent::set_t::construct_tree::<E>(tp, alloc);
        let _g = TreeGuard(tp);
        bptree_init_from_ref(TreeRef::from_ptr(tp), r);
        f(tp)
    }
}
/// # Safety
///
/// `t` is a constructed `BPlusTree`.
#[inline]
unsafe fn tree_size(t: *const u8) -> usize {
    // SAFETY: the caller's contract; the size is at `m_size`.
    unsafe {
        rd(t, L::BPlusTreeBase_m_size)
    }
}
/// `Mixed(list.get(j))`
///
/// # Safety
///
/// `t` is a constructed `BPlusTree<E>` and `j` is less than its size.
#[inline]
unsafe fn tree_get<E: Bpt>(t: *mut u8, j: usize) -> Mixed {
    // SAFETY: the caller's contract; `to_mixed` returns the shared `Mixed`
    // type.
    unsafe {
        E::to_mixed(crate::bpt::get::<E>(t, j))
    }
}
/// # Safety
///
/// `this` is a live `ColumnsCollection`.
#[inline]
unsafe fn nullable_storage(this: *const u8) -> bool {
    // SAFETY: the caller's contract; the flag is at `CC_NULLABLE`.
    unsafe {
        rd::<u8>(this, crate::query_expression::columns::CC_NULLABLE) != 0
    }
}

// ---------------------------------------------------------------------------
// ColumnsCollection<T>
// ---------------------------------------------------------------------------

/// `template <typename StorageType> void evaluate(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` is a live `ColumnsCollection` whose lists hold `E`, `index` a live
/// `Subexpr::Index` and `dest` a constructed `ValueBase`.
pub(crate) unsafe fn evaluate_storage<E: Bpt>(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract; list refs live in the `Value<int64_t>` at
    // `CC_LIST_REFS` and every non-zero ref is a list root in the column's allocator.
    unsafe {
        vb_init(dest, true, 0);
        let refs = this.add(CC_LIST_REFS);
        if idx_initialize(index) {
            column_list_base_get_lists(cc_clb(this), idx_row(index), refs);
            if !idx_set_size(index, vb_size(refs.add(VAL_BASE))) {
                return;
            }
        }
        let r = vb_get_int(refs.add(VAL_BASE), idx_next(index)) as usize;
        if r != 0 {
            with_tree::<E, _>(cc_alloc(this), r, |list| {
                let s = tree_size(list);
                if s != 0 {
                    if rd::<u8>(this, CC_INDEX_ENGAGED) != 0 {
                        vb_init(dest, true, 1);
                        let ix: usize = rd(this, CC_INDEX);
                        if ix < s {
                            let m = tree_get::<E>(list, ix);
                            vb_set_mixed(dest, 0, (&raw const m).cast());
                        } else if ix == NPOS {
                            let m = tree_get::<E>(list, s - 1);
                            vb_set_mixed(dest, 0, (&raw const m).cast());
                        }
                    } else {
                        vb_init(dest, true, s);
                        for j in 0..s {
                            let m = tree_get::<E>(list, j);
                            vb_set_mixed(dest, j, (&raw const m).cast());
                        }
                    }
                }
            });
        }
    }
}
/// # Safety
///
/// As [`evaluate_storage`], for any storage type of `T`.
pub(crate) unsafe fn evaluate<T: CollT>(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract, with the storage type picked by `CC_NULLABLE`.
    unsafe {
        if T::HAS_OPT && nullable_storage(this) {
            evaluate_storage::<T::Opt>(this, index, dest)
        } else {
            evaluate_storage::<T::Plain>(this, index, dest)
        }
    }
}

/// `new C(*this)` for `C` = `ColumnsCollection<T>` or a class derived from
/// it with no members of its own; `vp` is `C`'s primary vptr.
///
/// # Safety
///
/// `ret` is writable, `this` a live `ColumnsCollection` and `vp` the primary
/// vptr of a class with that layout.
pub(crate) unsafe fn clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    // SAFETY: the copy is built in a fresh `CC_SIZE` block that the guard frees if it
    // throws; `ret` is written only after it is complete.
    unsafe {
        let g = NewGuard::new(CC_SIZE);
        cc_copy_construct(g.p, this, vptrs(vp));
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `this` is a live `ColumnsCollection`, not used again.
pub(crate) unsafe fn d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        cc_destroy_members(this);
    }
}
/// # Safety
///
/// `this` is a live heap `ColumnsCollection` from `operator new(CC_SIZE)`, not
/// used again.
pub(crate) unsafe fn d0(this: *mut u8) {
    // SAFETY: the caller's contract: the members are destroyed, then the block freed.
    unsafe {
        cc_destroy_members(this);
        operator_delete(this, CC_SIZE);
    }
}
/// `SizeOperator<int64_t>(std::unique_ptr<Subexpr>(new ColumnListSize<T>(*this)))`;
/// `vp` is `ColumnListSize<T>`'s vptr.
///
/// # Safety
///
/// `ret` is writable `SizeOperator` storage, `this` a live `ColumnsCollection`
/// and `vp` `ColumnListSize<T>`'s vptr.
pub(crate) unsafe fn size(ret: *mut u8, this: *mut u8, vp: *const u8) -> *mut u8 {
    // SAFETY: as [`clone`]: the copy is complete before the operator takes ownership.
    unsafe {
        let g = NewGuard::new(CC_SIZE);
        cc_copy_construct(g.p, this, vptrs(vp));
        size_operator_construct(ret, g.release());
        ret
    }
}
/// `max_of()` etc. of the aggregatable types: `Op().clone()`; `agg` is the
/// aggregate's vptr, `cc` `ColumnsCollection<T>`'s.
///
/// # Safety
///
/// `ret` is writable, `this` a live `ColumnsCollection` and `agg`/`cc` the
/// vptrs of the aggregate and the collection class.
pub(crate) unsafe fn aggregate(ret: *mut *mut u8, this: *const u8, agg: *const u8, cc: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract, forwarded.
    unsafe {
        make_aggregate_with(ret, this, agg, vptrs(cc))
    }
}
/// `element_lengths().clone()`; `ell` is `ColumnListElementLength<T>`'s vptr.
///
/// # Safety
///
/// `ret` is writable, `this` a live `ColumnsCollection` and `ell`/`cc` the
/// vptrs of `ColumnListElementLength<T>` and the collection class.
pub(crate) unsafe fn element_length(ret: *mut *mut u8, this: *const u8, ell: *const u8, cc: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract, forwarded.
    unsafe {
        make_element_length_with(ret, this, ell, vptrs(cc))
    }
}
/// An empty `std::unique_ptr<Subexpr>`.
///
/// # Safety
///
/// `ret` is writable `std::unique_ptr` storage.
pub(crate) unsafe fn null_subexpr(ret: *mut *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract.
    unsafe {
        *ret = core::ptr::null_mut();
        ret
    }
}

// ---------------------------------------------------------------------------
// ColumnListSize<T>
// ---------------------------------------------------------------------------

/// `ColumnListSize<T>::evaluate<StorageType>(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// As [`evaluate_storage`], for a `ColumnListSize<T>`.
pub(crate) unsafe fn list_size_storage<E: Bpt>(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract; the refs local is initialized before use and
    // destroyed at the end of the block.
    unsafe {
        let alloc = cc_alloc(this);
        let mut refs = local_value_int();
        refs.init();
        column_list_base_get_lists(cc_clb(this), idx_row(index), refs.ptr());
        let rv = refs.vb();
        vb_init(dest, vb_from_list(rv), vb_size(rv));
        for i in 0..vb_size(rv) {
            let r = vb_get_int(rv, i) as usize;
            if r != 0 {
                let s = with_tree::<E, _>(alloc, r, |list| tree_size(list));
                vb_set_int(dest, i, s as i64);
            } else {
                vb_set_int(dest, i, 0);
            }
        }
    }
}
/// # Safety
///
/// As [`list_size_storage`], for any storage type of `T`.
pub(crate) unsafe fn list_size<T: CollT>(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract, with the storage type picked by `CC_NULLABLE`.
    unsafe {
        if T::HAS_OPT && nullable_storage(this) {
            list_size_storage::<T::Opt>(this, index, dest)
        } else {
            list_size_storage::<T::Plain>(this, index, dest)
        }
    }
}

// ---------------------------------------------------------------------------
// ColumnListElementLength<StringData | BinaryData>
// ---------------------------------------------------------------------------

/// `void ColumnListElementLength<T>::evaluate(Subexpr::Index&, ValueBase&)`:
/// `list.get(j).size()` of every element of every list.
///
/// # Safety
///
/// `this` is a live `ColumnListElementLength<T>`, `index` a live
/// `Subexpr::Index` and `dest` a constructed `ValueBase`.
pub(crate) unsafe fn element_length_evaluate<T: CollT>(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract; the list is at `ELL_LIST` and every non-zero ref is
    // a list root in its allocator; `sizes` holds `n` 8-byte entries.
    unsafe {
        let list = this.add(ELL_LIST);
        let alloc = cc_alloc(list);
        let mut refs = local_value_int();
        refs.init();
        column_list_base_get_lists(cc_clb(list), idx_row(index), refs.ptr());
        let rv = refs.vb();
        let mut sizes = KeyVec(CxxVec::new());
        for i in 0..vb_size(rv) {
            let r = vb_get_int(rv, i) as usize;
            if r != 0 {
                with_tree::<T::Plain, _>(alloc, r, |t| {
                    let n = tree_size(t);
                    let want = sizes.0.len() + n;
                    vec_reserve(&mut sizes.0, want);
                    for j in 0..n {
                        // StringData/BinaryData::size(): 0 for null.
                        let v = tree_get::<T::Plain>(t, j);
                        let sz = if v.m_type == 0 { 0 } else { v.w[1] as i64 };
                        sizes.0.push(&sz.to_ne_bytes());
                    }
                });
            }
        }
        let n = sizes.0.len();
        vb_init(dest, true, n);
        for i in 0..n {
            vb_set_int(dest, i, rd(sizes.0.begin, i * 8));
        }
    }
}
/// `new ColumnListElementLength<T>(*this)`
///
/// # Safety
///
/// `ret` is writable, `this` a live `ColumnListElementLength<T>` and `vp`/`cc`
/// the vptrs of that class and its embedded collection.
pub(crate) unsafe fn element_length_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8, cc: *const u8) -> *mut *mut u8 {
    // SAFETY: the copy is built in a fresh `ELL_SIZE` block that the guard frees if it
    // throws; `ret` is written only after it is complete.
    unsafe {
        let g = NewGuard::new(ELL_SIZE);
        let p = g.p;
        wr::<*const u8>(p, 0, vp);
        cc_copy_construct(p.add(ELL_LIST), this.add(ELL_LIST), vptrs(cc));
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `this` is a live `ColumnListElementLength<T>`, not used again.
pub(crate) unsafe fn element_length_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        cc_destroy_members(this.add(ELL_LIST));
    }
}
/// # Safety
///
/// `this` is a live heap `ColumnListElementLength<T>` from
/// `operator new(ELL_SIZE)`, not used again.
pub(crate) unsafe fn element_length_d0(this: *mut u8) {
    // SAFETY: the caller's contract: the members are destroyed, then the block freed.
    unsafe {
        cc_destroy_members(this.add(ELL_LIST));
        operator_delete(this, ELL_SIZE);
    }
}

// ---------------------------------------------------------------------------
// Columns<Lst<StringData>>
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` is a live `Columns<Lst<StringData>>`.
pub(crate) unsafe fn lst_string_has_search_index(this: *const u8) -> bool {
    // SAFETY: the caller's contract; the target table outlives the call.
    unsafe {
        let t = lm_target_table(cc_lm(this));
        crate::table::index::search_index_type(Table::from_ptr(arrow(&t)), rd(this, CC_COL)) == 1
    }
}
/// `std::vector<ObjKey> find_all(Mixed value) const`
///
/// # Safety
///
/// `ret` is writable vector storage and `this` a live `Columns<Lst<StringData>>`
/// whose column has a search index.
pub(crate) unsafe fn lst_string_find_all(ret: *mut CxxVec<8>, this: *const u8, value: Mixed) -> *mut CxxVec<8> {
    // SAFETY: the caller's contract; `find_all` is slot 0x28 of `StringIndex`'s vtable
    // with that signature, and `ret` is freed by the guard if a later call throws.
    unsafe {
        ret.write(CxxVec::new());
        struct G(*mut CxxVec<8>);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: `ret` was written with an empty vector before the guard.
                unsafe { (*self.0).free_storage() }
            }
        }
        let gr = G(ret);
        let mut result = KeyVec(CxxVec::new());
        let t = lm_target_table(cc_lm(this));
        let index = crate::table::index::get_string_index(Table::from_ptr(arrow(&t)), rd(this, CC_COL));
        // StringIndex::find_all(std::vector<ObjKey>&, Mixed, bool case_insensitive = false)
        let vt: *const u8 = rd(index, 0);
        let f: unsafe extern "C-unwind" fn(*const u8, *mut CxxVec<8>, Mixed, bool) = core::mem::transmute(rd::<*const u8>(vt, 0x28));
        f(index, &mut result.0, value, false);
        for i in 0..result.0.len() {
            let mut ndxs = KeyVec(CxxVec::new());
            link_map_get_origin_objkeys(&mut ndxs.0, cc_lm(this), key_at(&result, i), 0);
            (*ret).append_range(ndxs.0.begin, ndxs.0.end);
        }
        core::mem::forget(gr);
        ret
    }
}

// ---------------------------------------------------------------------------
// Columns<Lst<Mixed>>: ColumnsCollection<Mixed>, a QueryCtrlBlock and an
// Index.
// ---------------------------------------------------------------------------

pub(crate) const LM_CTRL: usize = CC_SIZE;
pub(crate) const LM_PATH: usize = LM_CTRL + L::QueryCtrlBlock_path;
const LM_MATCHES: usize = LM_CTRL + L::QueryCtrlBlock_matches;
const LM_UNARY_KEYS: usize = LM_CTRL + L::QueryCtrlBlock_path_only_unary_keys;
const LM_ALLOC: usize = LM_CTRL + L::QueryCtrlBlock_alloc;
const LM_GROUP: usize = LM_CTRL + L::QueryCtrlBlock_group;
const LM_SUB_INDEX: usize = LM_CTRL + L::QueryCtrlBlock_SIZE;
const LM_SIZE: usize = LM_SUB_INDEX + 24;
const _: () = assert!(LM_CTRL == 0x268 && LM_SUB_INDEX == 0x2b0 && LM_SIZE == 0x2c8);

/// `make_subexpr<Columns<Lst<Mixed>>>(*this)`
///
/// # Safety
///
/// `ret` is writable, `this` a live `Columns<Lst<Mixed>>` and `vp` its vptr.
pub(crate) unsafe fn lst_mixed_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    // SAFETY: the copy is built member by member in a fresh `LM_SIZE` block; each guard
    // undoes what is built if a later copy throws, and `ret` is written last.
    unsafe {
        let g = NewGuard::new(LM_SIZE);
        let p = g.p;
        cc_copy_construct(p, this, vptrs(vp));
        let gc = crate::query_expression::columns::CcGuard(p);
        path_copy(p.add(LM_PATH), this.add(LM_PATH));
        let gp = PathGuard(p.add(LM_PATH));
        matches_copy(p.add(LM_MATCHES), this.add(LM_MATCHES));
        core::mem::forget(gp);
        wr::<u8>(p, LM_UNARY_KEYS, rd(this, LM_UNARY_KEYS));
        wr::<*mut u8>(p, LM_ALLOC, rd(this, LM_ALLOC));
        wr::<*mut u8>(p, LM_GROUP, rd(this, LM_GROUP));
        core::ptr::copy_nonoverlapping(this.add(LM_SUB_INDEX), p.add(LM_SUB_INDEX), 24);
        core::mem::forget(gc);
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `this` is a live `Columns<Lst<Mixed>>`, not used again.
pub(crate) unsafe fn lst_mixed_d1(this: *mut u8) {
    // SAFETY: the caller's contract: members are destroyed in reverse order.
    unsafe {
        let m = matches_vec(this.add(LM_MATCHES));
        matches_clear(m);
        m.free_storage();
        path_destroy(path_vec(this.add(LM_PATH)));
        cc_destroy_members(this);
    }
}
/// # Safety
///
/// `this` is a live heap `Columns<Lst<Mixed>>` from `operator new(LM_SIZE)`,
/// not used again.
pub(crate) unsafe fn lst_mixed_d0(this: *mut u8) {
    // SAFETY: the caller's contract: the members are destroyed, then the block freed.
    unsafe {
        lst_mixed_d1(this);
        operator_delete(this, LM_SIZE);
    }
}
/// `ColumnListBase::description(state) + util::to_string(m_ctrl.path)`
///
/// # Safety
///
/// `ret` is writable string storage, `this` a live `Columns<Lst<Mixed>>` and
/// `state` a live `SerialisationState`.
pub(crate) unsafe fn lst_mixed_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract; both strings are local and `b` is guarded until
    // `plus_strings` takes both.
    unsafe {
        // GCC evaluates the right operand first.
        let mut b = LocalString::new();
        to_string_callback(b.ptr(), this.add(LM_PATH), printable_path_fun);
        let gb = StringGuard(b.ptr());
        let mut a = LocalString::new();
        column_list_base_description(a.ptr(), cc_clb(this), state);
        core::mem::forget(gb);
        plus_strings(ret, &mut a, &mut b);
        ret
    }
}
/// # Safety
///
/// `this` is a live `Columns<Lst<Mixed>>` and `table` a valid table.
pub(crate) unsafe fn lst_mixed_set_base_table(this: *mut u8, table: TableRef) {
    // SAFETY: the caller's contract; the allocator and group pointers are written at
    // their `QueryCtrlBlock` offsets.
    unsafe {
        columns_collection_set_base_table(this, table);
        let target = lm_target_table(cc_lm(this));
        wr::<*mut u8>(this, LM_ALLOC, arrow(&target));
        wr::<*mut u8>(this, LM_GROUP, table_get_parent_group(Table::from_ptr(arrow(&table))));
    }
}
/// # Safety
///
/// `this` is a live `Columns<Lst<Mixed>>`, `index` a live `Subexpr::Index` and
/// `dest` a constructed `ValueBase`.
pub(crate) unsafe fn lst_mixed_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract; `m_sub_index` is a 24-byte `Index` copy, every
    // entry of `m_matches` is a `vector<Mixed>`, and values read from `dv` are
    // within its size.
    unsafe {
        if path_vec(this.add(LM_PATH)).len() <= 1 {
            columns_collection_evaluate_mixed(this, index, dest);
            return;
        }
        let matches = matches_vec(this.add(LM_MATCHES));
        if idx_initialize(index) {
            let sub = this.add(LM_SUB_INDEX);
            core::ptr::copy_nonoverlapping(index, sub, 24);
            matches_clear(matches);
            loop {
                let mut d = LocalVb::new();
                let dv = d.init();
                columns_collection_evaluate_mixed(this, sub, dv);
                for i in 0..vb_size(dv) {
                    let m = *(crate::query_expression::vb_at(dv, i) as *const crate::collection::MixedV);
                    crate::collection::get_any(this.add(LM_CTRL), m, 1);
                }
                drop(d);
                // m_sub_index.more()
                if rd::<usize>(sub, 8) >= rd::<usize>(sub, 16) {
                    break;
                }
            }
            if !idx_set_size(index, matches.len()) {
                vb_init(dest, true, 0);
                return;
            }
        }
        let m = &*(matches.begin.add(idx_next(index) * 24) as *const CxxVec<24>);
        let sz = m.len();
        vb_init(dest, rd::<u8>(this, LM_UNARY_KEYS) == 0 || sz == 0, sz);
        for i in 0..sz {
            vb_set_mixed(dest, i, m.begin.add(i * 24));
        }
    }
}
