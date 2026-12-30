//! `object-store/results.cpp`: `Results`, a lazily evaluated view over a
//! table, a query, a `TableView` or a collection.
//!
//! `Results` is the Rust struct below. Only Rust code builds, copies, moves
//! and destroys it: the C API handle `realm_results` holds one, and no C++
//! code reads its fields. C++ has an `m_object_schema` cache here as well;
//! nothing in the port fills it, so the struct has no such field.
//!
//! The pieces: `results/core_impl.rs` (construction, copy, move, destruction),
//! `results/access.rs` (size, element access and the `get`/`first`/`last`
//! templates), `results/ops.rs` (sort, distinct, filter, snapshot, freeze,
//! notifications) and `results/aggregate.rs`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod access;
pub(crate) mod aggregate;
pub(crate) mod core_impl;
pub(crate) mod helpers;
pub(crate) mod ops;
mod results_box;

pub(crate) use core_impl::*;
pub(crate) use results_box::ResultsBox;
pub(crate) use access::results_size;
pub(crate) use access::{
    results_get_any, results_get_nested, results_get_obj, results_get_table,
    results_index_of_mixed, results_index_of_obj, results_is_frozen, results_is_valid,
};
pub(crate) use aggregate::{results_average, results_max, results_min, results_sum, OptMixed};
pub(crate) use ops::results_add_notification_callback;
pub(crate) use ops::{
    results_apply_ordering, results_clear, results_filter, results_freeze, results_get_query, results_limit,
    results_snapshot,
};

use super::collection_notifier::{Notifier, NotifierHandle};
use core::mem::offset_of;
use helpers::{f, rd};
use crate::abi::layout as L;
use std::sync::Arc;
use crate::collection::base::{CollectionBase, CollectionPtr};
use crate::libstdcxx::StdVec;
use crate::query::q::Query;
use crate::shared_ptr::SharedPtr;
use crate::table_ref::TableRefRepr;
use crate::table_view::DescriptorOrdering;
use crate::table_view::TableView;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// `realm::Results`, as an ordinary Rust struct. Only Rust code builds,
/// reads and destroys it, so its layout is Rust's own (no C++ code sees it).
#[repr(C)]
pub(crate) struct Results {
    /// `std::shared_ptr<Realm> m_realm`
    pub(crate) realm: SharedPtr,
    /// `Query m_query`
    pub(crate) query: Query,
    /// `ConstTableRef m_table`
    pub(crate) table: TableRefRepr,
    /// `TableView m_table_view`
    pub(crate) table_view: TableView,
    /// `DescriptorOrdering m_descriptor_ordering`
    pub(crate) ordering: DescriptorOrdering,
    /// `std::shared_ptr<CollectionBase> m_collection`
    pub(crate) collection: Option<CollectionPtr>,
    /// `std::optional<std::vector<size_t>> m_list_indices`: the vector is
    /// live while `list_indices_engaged` is set.
    pub(crate) list_indices: StdVec<usize>,
    pub(crate) list_indices_engaged: bool,
    /// `CollectionNotifier::Handle m_notifier`
    pub(crate) notifier: Option<NotifierHandle>,
    /// `Mode m_mode`
    pub(crate) mode: u32,
    /// `UpdatePolicy m_update_policy`
    pub(crate) policy: u32,
    /// `uint_fast64_t m_last_collection_content_version`
    pub(crate) last_version: u64,
    /// `IteratorWrapper m_table_iterator`: an owned `Table::Iterator`, or null.
    pub(crate) iterator: *mut u8,
    /// `util::CheckedOptionalMutex m_mutex`: an owned `std::mutex`, set only for frozen Realms.
    pub(crate) mutex: *mut u8,
}
const _: () = assert!(offset_of!(Results, list_indices_engaged) == offset_of!(Results, list_indices) + 0x18);

/// A `Results*` as a pointer to its typed fields.
#[inline]
pub(crate) fn rp(r: *const u8) -> *mut Results {
    r.cast_mut().cast()
}

/// The address of a field of the `Results` at `r`, as a byte pointer for
/// the members that still take one. Used inside `unsafe` blocks whose
/// callers guarantee that `r` points to a `Results`.
macro_rules! field {
    ($r:expr, $f:ident) => {
        (&raw mut (*$crate::object_store::results::rp($r)).$f).cast::<u8>()
    };
}
pub(crate) use field;

/// `Results::Mode`
pub(crate) const MODE_EMPTY: u32 = 0;
pub(crate) const MODE_TABLE: u32 = 1;
pub(crate) const MODE_COLLECTION: u32 = 2;
pub(crate) const MODE_QUERY: u32 = 3;
pub(crate) const MODE_TABLE_VIEW: u32 = 4;

/// `Results::UpdatePolicy`
pub(crate) const POLICY_AUTO: u32 = 0;
pub(crate) const POLICY_ASYNC_ONLY: u32 = 1;
pub(crate) const POLICY_NEVER: u32 = 2;

/// `Results::EvaluateMode`
pub(crate) const EVALUATE_COUNT: u32 = 0;
pub(crate) const EVALUATE_SNAPSHOT: u32 = 1;
pub(crate) const EVALUATE_NORMAL: u32 = 2;

/// `PropertyType::Object`, and the flag bits (`Nullable`, collections).
pub(crate) const PT_OBJECT: u32 = 7;
pub(crate) const PT_FLAGS: u32 = 0x3c0;
pub(crate) const PT_COLLECTION: u32 = 0x380;

/// `sizeof(std::mutex)`
const MUTEX_SIZE: usize = 0x28;

/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn mode(r: *const u8) -> u32 {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        (*rp(r)).mode
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn set_mode(r: *mut u8, m: u32) {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        (*rp(r)).mode = m;
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn policy(r: *const u8) -> u32 {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        (*rp(r)).policy
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn realm(r: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        (*rp(r)).realm.0[0]
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn collection<'a>(r: *const u8) -> Option<&'a dyn CollectionBase> {
    // SAFETY: the caller guarantees `r`, which stays alive while the collection is used.
    unsafe { (*rp(r)).collection.as_deref() }
}
/// The collection of `Results` that are in the mode for one.
///
/// # Safety
/// As for [`collection`].
pub(crate) unsafe fn expect_collection<'a>(r: *const u8) -> &'a dyn CollectionBase {
    // SAFETY: same contract.
    unsafe { collection(r) }.expect("the results have a collection")
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn table_ref(r: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        (*rp(r)).table
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn has_list_indices(r: *const u8) -> bool {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        (*rp(r)).list_indices_engaged
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn notifier<'a>(r: *const u8) -> Option<&'a Arc<Notifier>> {
    // SAFETY: same contract. Null is `None`.
    unsafe { &(*rp(r)).notifier }.as_ref().map(NotifierHandle::notifier)
}

/// Replaces the notifier.
///
/// # Safety
///
/// `r` points to a live `Results`.
pub(crate) unsafe fn set_notifier(r: *mut u8, notifier: Option<NotifierHandle>) {
    // SAFETY: same contract. The old one is dropped when nothing uses the member.
    drop(unsafe { core::mem::replace(&mut (*rp(r)).notifier, notifier) })
}
