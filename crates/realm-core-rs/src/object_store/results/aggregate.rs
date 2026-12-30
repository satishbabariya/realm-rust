//! `min`, `max`, `sum` and `average`, the libstdc++ / control-block members
//! whose only definer in the archive was results.o, and the RTTI hookup.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use super::access::{is_object_type, results_do_get_type, results_ensure_up_to_date, results_validate_read};
use super::ops::results_do_get_query;
use super::*;
use crate::db::p_bytes;
use crate::object_store::schema::string_for_property_type;
use crate::string_data::StringData;
use core::mem::MaybeUninit;
use crate::table_ref::const_table_ref_deref;
use crate::table_view::{avg as tv_avg, max as tv_max, min as tv_min, sum as tv_sum, TableView};
use crate::table::columns::get_collection_type as table_get_collection_type;
use crate::table::objects::get_class_name as table_get_class_name;


/// `std::optional<Mixed>`: the 24-byte `Mixed` (type word first, 0 = null),
/// then the engaged flag.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptMixed {
    mixed: [u64; 3],
    engaged: u8,
}
const _: () = assert!(core::mem::size_of::<OptMixed>() == 32 && L::Mixed_SIZE == 24);
impl OptMixed {
    /// An unengaged optional, as storage for a by-value return.
    pub(crate) const NONE: OptMixed = OptMixed { mixed: [0; 3], engaged: 0 };
    /// The value, if engaged.
    pub(crate) fn get(&self) -> Option<crate::collection_parent::M> {
        if self.engaged == 0 {
            return None;
        }
        // SAFETY: `M` is the same 24-byte `Mixed` (type word, then two value words).
        Some(unsafe { core::mem::transmute::<[u64; 3], crate::collection_parent::M>(self.mixed) })
    }
}

extern "C-unwind" {
}
extern "C" {
}

#[derive(Clone, Copy, PartialEq)]
enum Agg {
    Min,
    Max,
    Sum,
    Avg,
}
impl Agg {
    /// `CollectionBase::min/max/sum/avg(size_t* = nullptr)` vtable offsets.
    fn collection_slot(self) -> usize {
        match self {
            Agg::Min => 0x68,
            Agg::Max => 0x70,
            Agg::Sum => 0x78,
            Agg::Avg => 0x80,
        }
    }
    fn name(self) -> &'static [u8] {
        match self {
            Agg::Min => b"min",
            Agg::Max => b"max",
            Agg::Sum => b"sum",
            Agg::Avg => b"average",
        }
    }
}

/// # Safety
///
/// `ret` points to writable `std::optional<Mixed>` storage; `t` points to a live `Table`.
unsafe fn on_table(ret: *mut OptMixed, t: *const u8, col: i64, a: Agg) {
    // SAFETY: the caller guarantees both.
    unsafe {
        match a {
            Agg::Min => ret.cast::<crate::types::OptMixed>().write(crate::table::aggregates::min(Table::from_ptr(t), col, None)),
            Agg::Max => ret.cast::<crate::types::OptMixed>().write(crate::table::aggregates::max(Table::from_ptr(t), col, None)),
            Agg::Sum => ret.cast::<crate::types::OptMixed>().write(crate::table::aggregates::sum(Table::from_ptr(t), col)),
            Agg::Avg => ret.cast::<crate::types::OptMixed>().write(crate::table::aggregates::avg(Table::from_ptr(t), col, None)),
        };
    }
}
/// # Safety
///
/// `ret` points to writable `std::optional<Mixed>` storage; `q` points to a live `Query`.
unsafe fn on_query(ret: *mut OptMixed, q: *const u8, col: i64, a: Agg) {
    // SAFETY: the caller guarantees both.
    unsafe {
        match a {
            Agg::Min => ret.cast::<crate::types::OptMixed>().write(crate::query::q_exec::min(q, col, None)),
            Agg::Max => ret.cast::<crate::types::OptMixed>().write(crate::query::q_exec::max(q, col, None)),
            Agg::Sum => ret.cast::<crate::types::OptMixed>().write(crate::query::q_exec::sum(q, col)),
            Agg::Avg => ret.cast::<crate::types::OptMixed>().write(crate::query::q_exec::avg(q, col, None)),
        };
    }
}
/// # Safety
///
/// `ret` points to writable `std::optional<Mixed>` storage; `tv` points to a live `TableView`.
unsafe fn on_table_view(ret: *mut OptMixed, tv: *const u8, col: i64, a: Agg) {
    // SAFETY: the caller guarantees both.
    unsafe {
        let view = TableView::from_ptr(tv);
        ret.cast::<crate::types::OptMixed>().write(match a {
            Agg::Min => tv_min(view, col, None),
            Agg::Max => tv_max(view, col, None),
            Agg::Sum => tv_sum(view, col),
            Agg::Avg => tv_avg(view, col, None),
        });
    }
}

/// `[[noreturn]] static void unsupported_operation(ColKey, Table const&, const char*)`
///
/// # Safety
///
/// `table` points to a live `Table` that has column `col`.
#[cold]
unsafe fn unsupported_operation(col: i64, table: *const u8, operation: &[u8]) -> ! {
    // SAFETY: the caller guarantees the table and column; each StringData is null with
    // size 0 or points to `size` bytes.
    unsafe {
        let ty = u32::from(crate::object_store::object_schema::from_core_type_col(col));
        let collection_type: &[u8] = if col & 0x3800_0000 != 0 {
            match table_get_collection_type(table, col) {
                19 => b"list",
                20 => b"set",
                21 => b"dictionary",
                _ => b"",
            }
        } else {
            b"property"
        };
        let column_type = string_for_property_type((ty & !PT_COLLECTION) as u16);
        let nullable: &[u8] = if col & 0x400_0000 != 0 { b"?" } else { b"" };
        let class_name = table_get_class_name(Table::from_ptr(table));
        let column_name = Table::from_ptr(table).column_name(col);
        let sd = |s: StringData| if s.size == 0 { &[][..] } else { core::slice::from_raw_parts(s.data, s.size) };
        crate::obj::throw_illegal_operation_fmt(
            c"Operation '%1' not supported for %2%3 %4 '%5.%6'",
            &[
                p_bytes(operation),
                p_bytes(column_type),
                p_bytes(nullable),
                p_bytes(collection_type),
                p_bytes(sd(class_name)),
                p_bytes(sd(column_name)),
            ],
        )
    }
}

/// `template <typename AggregateFunction> util::Optional<Mixed>
/// Results::aggregate(ColKey, const char*, AggregateFunction&&)`
///
/// # Safety
///
/// `ret` points to writable `std::optional<Mixed>` storage; `r` points to a live `Results`.
unsafe fn aggregate(ret: *mut OptMixed, r: *mut u8, col: i64, a: Agg) -> *mut OptMixed {
    // SAFETY: the caller guarantees both; the Results lock is held throughout and the
    // collection's vtable slot is the matching aggregate.
    unsafe {
        let _lock = ResultsLock::new(r);
        results_validate_read(r);
        if !const_table_ref_bool(r.add(R_TABLE).cast()) && collection(r).is_null() {
            (*ret).engaged = 0;
            return ret;
        }
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        let mut res = MaybeUninit::<OptMixed>::uninit();
        let rp = res.as_mut_ptr();
        match mode(r) {
            MODE_TABLE => on_table(rp, const_table_ref_deref(r.add(R_TABLE).cast()), col, a),
            MODE_QUERY => on_query(rp, r.add(R_QUERY), col, a),
            MODE_COLLECTION => {
                if !is_object_type(results_do_get_type(r)) {
                    let coll = collection(r);
                    let agg: unsafe extern "C-unwind" fn(*mut OptMixed, *const u8, *mut usize) -> *mut OptMixed =
                        core::mem::transmute(vfn(coll, a.collection_slot()));
                    agg(rp, coll, core::ptr::null_mut());
                } else {
                    let mut q = MaybeUninit::<[u64; L::Query_SIZE / 8]>::uninit();
                    let qp = q.as_mut_ptr().cast::<u8>();
                    results_do_get_query(qp, r);
                    struct Q(*mut u8);
                    impl Drop for Q {
                        fn drop(&mut self) {
                            // SAFETY: `do_get_query` built the Query in place before the guard.
                            unsafe { query_d1(self.0) }
                        }
                    }
                    let q = Q(qp);
                    on_query(rp, q.0, col, a);
                }
            }
            _ => on_table_view(rp, r.add(R_TV), col, a),
        }
        // A disengaged result writes only `engaged`.
        if (*rp).engaged != 0 {
            let res = res.assume_init();
            // some(null) means there was nothing to aggregate
            if res.mixed[0] as u32 == 0 {
                (*ret).engaged = 0;
            } else {
                *ret = res;
                (*ret).engaged = 1;
            }
            return ret;
        }
        // Report the column and table actually aggregated: the collection's own
        // unless it is a link collection.
        if mode(r) == MODE_COLLECTION && !is_object_type(results_do_get_type(r)) {
            let coll = collection(r);
            let tr: TableRefRepr = rd(coll_obj(coll), 0);
            let table = const_table_ref_deref(&tr);
            unsupported_operation(coll_col_key(coll), table, a.name())
        } else {
            unsupported_operation(col, const_table_ref_deref(r.add(R_TABLE).cast()), a.name())
        }
    }
}

/// # Safety
///
/// As [`aggregate`].
#[export_name = "_ZN5realm7Results3maxENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn results_max(ret: *mut OptMixed, r: *mut u8, col: i64) -> *mut OptMixed {
    // SAFETY: same contract.
    unsafe {
        aggregate(ret, r, col, Agg::Max)
    }
}
/// # Safety
///
/// As [`aggregate`].
#[export_name = "_ZN5realm7Results3minENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn results_min(ret: *mut OptMixed, r: *mut u8, col: i64) -> *mut OptMixed {
    // SAFETY: same contract.
    unsafe {
        aggregate(ret, r, col, Agg::Min)
    }
}
/// # Safety
///
/// As [`aggregate`].
#[export_name = "_ZN5realm7Results3sumENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn results_sum(ret: *mut OptMixed, r: *mut u8, col: i64) -> *mut OptMixed {
    // SAFETY: same contract.
    unsafe {
        aggregate(ret, r, col, Agg::Sum)
    }
}
/// # Safety
///
/// As [`aggregate`].
#[export_name = "_ZN5realm7Results7averageENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn results_average(ret: *mut OptMixed, r: *mut u8, col: i64) -> *mut OptMixed {
    // SAFETY: same contract.
    unsafe {
        aggregate(ret, r, col, Agg::Avg)
    }
}

// ---------------------------------------------------------------------------
// Out-of-line members whose archive definer was results.o
// ---------------------------------------------------------------------------




