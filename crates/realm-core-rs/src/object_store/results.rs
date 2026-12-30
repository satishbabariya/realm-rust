//! `object-store/results.cpp`: `Results`, a lazily evaluated view over a
//! table, a query, a `TableView` or a collection.
//!
//! `Results` keeps its C++ layout (0x2d0 bytes), since C++ code, the C API and
//! the probe construct, move and destroy it:
//!
//! * `m_realm` (`shared_ptr<Realm>`) at 0, `m_object_schema` (an atomic
//!   pointer) at 0x10, `m_query` at 0x18, `m_table` (`ConstTableRef`) at 0xa0,
//!   `m_table_view` at 0xb0, `m_descriptor_ordering` at 0x230,
//!   `m_collection` (`shared_ptr<CollectionBase>`) at 0x270, `m_list_indices`
//!   (`optional<vector<size_t>>`, engaged flag at 0x298) at 0x280,
//!   `m_notifier` (in the first word an `Option<NotifierHandle>`) at
//!   0x2a0, `m_mode` at 0x2b0, `m_update_policy` at 0x2b4,
//!   `m_last_collection_content_version` at 0x2b8, `m_table_iterator`
//!   (`unique_ptr<Table::Iterator>`) at 0x2c0 and `m_mutex` (a
//!   `unique_ptr<std::mutex>`, set only for frozen Realms) at 0x2c8.
//!
//! The pieces: `results/core.rs` (construction, copy, move, destruction),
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

pub(crate) use core_impl::*;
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
use helpers::{f, rd};
use std::sync::Arc;
use crate::abi::layout as L;
use crate::table_ref::TableRefRepr;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

pub(crate) const R_REALM: usize = 0;
pub(crate) const R_OBJECT_SCHEMA: usize = 0x10;
pub(crate) const R_QUERY: usize = 0x18;
pub(crate) const R_TABLE: usize = 0xa0;
pub(crate) const R_TV: usize = 0xb0;
pub(crate) const R_ORDERING: usize = 0x230;
pub(crate) const R_COLLECTION: usize = 0x270;
pub(crate) const R_LIST_INDICES: usize = 0x280;
pub(crate) const R_LIST_INDICES_ENGAGED: usize = 0x298;
pub(crate) const R_NOTIFIER: usize = 0x2a0;
pub(crate) const R_MODE: usize = 0x2b0;
pub(crate) const R_POLICY: usize = 0x2b4;
pub(crate) const R_LAST_VERSION: usize = 0x2b8;
pub(crate) const R_ITERATOR: usize = 0x2c0;
pub(crate) const R_MUTEX: usize = 0x2c8;
pub(crate) const R_SIZE: usize = 0x2d0;
/// `Realm::m_schema`
pub(crate) const REALM_SCHEMA: usize = 0x1b0;
const _: () = assert!(R_QUERY + L::Query_SIZE == R_TABLE && R_TV + L::TableView_SIZE == R_ORDERING);
const _: () = assert!(R_ORDERING + L::DescriptorOrdering_SIZE == R_COLLECTION);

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

/// `sizeof(std::mutex)` and `sizeof(Table::Iterator)`.
const MUTEX_SIZE: usize = 0x28;
const ITERATOR_SIZE: usize = 0x150;
/// `Table::Iterator`'s `Cluster` leaf, destroyed before the iterator is freed.
const ITERATOR_LEAF: usize = 0x10;

/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn mode(r: *const u8) -> u32 {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        rd(r, R_MODE)
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn set_mode(r: *mut u8, m: u32) {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        *f::<u32>(r, R_MODE) = m;
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn policy(r: *const u8) -> u32 {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        rd(r, R_POLICY)
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn realm(r: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        rd(r, R_REALM)
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn collection(r: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        rd(r, R_COLLECTION)
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn table_ref(r: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        rd(r, R_TABLE)
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn has_list_indices(r: *const u8) -> bool {
    // SAFETY: the caller guarantees `r`.
    unsafe {
        rd::<u8>(r, R_LIST_INDICES_ENGAGED) != 0
    }
}
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn notifier<'a>(r: *const u8) -> Option<&'a Arc<Notifier>> {
    // SAFETY: same contract. Null is `None`.
    unsafe { &*r.add(R_NOTIFIER).cast::<Option<NotifierHandle>>() }.as_ref().map(NotifierHandle::notifier)
}

/// Replaces the notifier.
///
/// # Safety
///
/// `r` points to a live `Results`.
pub(crate) unsafe fn set_notifier(r: *mut u8, notifier: Option<NotifierHandle>) {
    // SAFETY: same contract. The old one is dropped when nothing uses the member.
    drop(unsafe { r.add(R_NOTIFIER).cast::<Option<NotifierHandle>>().replace(notifier) })
}
