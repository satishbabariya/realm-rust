//! `min`, `max`, `sum` and `average`, the libstdc++ / control-block members
//! whose only definer in the archive was results.o, and the RTTI hookup.

use super::access::{from_core_type, is_object_type, results_do_get_type, results_ensure_up_to_date, results_validate_read};
use super::ops::results_do_get_query;
use super::*;
use crate::cxx::operator_delete;
use crate::db::p_bytes;
use crate::object_store::schema::string_for_property_type;
use crate::string_data::StringData;
use core::mem::MaybeUninit;

core::arch::global_asm!(include_str!("../results_rtti.s"));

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
    #[link_name = "_ZNK5realm13ConstTableRefdeEv"]
    fn const_table_ref_deref(t: *const TableRefRepr) -> *mut u8;
    #[link_name = "_ZNK5realm5Table3maxENS_6ColKeyEPNS_6ObjKeyE"]
    fn table_max(ret: *mut OptMixed, t: *const u8, col: i64, key: *mut i64) -> *mut OptMixed;
    #[link_name = "_ZNK5realm5Table3minENS_6ColKeyEPNS_6ObjKeyE"]
    fn table_min(ret: *mut OptMixed, t: *const u8, col: i64, key: *mut i64) -> *mut OptMixed;
    #[link_name = "_ZNK5realm5Table3sumENS_6ColKeyE"]
    fn table_sum(ret: *mut OptMixed, t: *const u8, col: i64) -> *mut OptMixed;
    #[link_name = "_ZNK5realm5Table3avgENS_6ColKeyEPm"]
    fn table_avg(ret: *mut OptMixed, t: *const u8, col: i64, cnt: *mut usize) -> *mut OptMixed;
    #[link_name = "_ZNK5realm5Query3maxENS_6ColKeyEPNS_6ObjKeyE"]
    fn query_max(ret: *mut OptMixed, q: *const u8, col: i64, key: *mut i64) -> *mut OptMixed;
    #[link_name = "_ZNK5realm5Query3minENS_6ColKeyEPNS_6ObjKeyE"]
    fn query_min(ret: *mut OptMixed, q: *const u8, col: i64, key: *mut i64) -> *mut OptMixed;
    #[link_name = "_ZNK5realm5Query3sumENS_6ColKeyE"]
    fn query_sum(ret: *mut OptMixed, q: *const u8, col: i64) -> *mut OptMixed;
    #[link_name = "_ZNK5realm5Query3avgENS_6ColKeyEPm"]
    fn query_avg(ret: *mut OptMixed, q: *const u8, col: i64, cnt: *mut usize) -> *mut OptMixed;
    #[link_name = "_ZNK5realm9TableView3maxENS_6ColKeyEPNS_6ObjKeyE"]
    fn tv_max(ret: *mut OptMixed, tv: *const u8, col: i64, key: *mut i64) -> *mut OptMixed;
    #[link_name = "_ZNK5realm9TableView3minENS_6ColKeyEPNS_6ObjKeyE"]
    fn tv_min(ret: *mut OptMixed, tv: *const u8, col: i64, key: *mut i64) -> *mut OptMixed;
    #[link_name = "_ZNK5realm9TableView3sumENS_6ColKeyE"]
    fn tv_sum(ret: *mut OptMixed, tv: *const u8, col: i64) -> *mut OptMixed;
    #[link_name = "_ZNK5realm9TableView3avgENS_6ColKeyEPm"]
    fn tv_avg(ret: *mut OptMixed, tv: *const u8, col: i64, cnt: *mut usize) -> *mut OptMixed;
    #[link_name = "_ZNK5realm5Table14get_class_nameEv"]
    fn table_get_class_name(table: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table19get_collection_typeENS_6ColKeyE"]
    fn table_get_collection_type(t: *const u8, col: i64) -> i32;
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;
}
extern "C" {
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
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

unsafe fn on_table(ret: *mut OptMixed, t: *const u8, col: i64, a: Agg) {
    match a {
        Agg::Min => table_min(ret, t, col, core::ptr::null_mut()),
        Agg::Max => table_max(ret, t, col, core::ptr::null_mut()),
        Agg::Sum => table_sum(ret, t, col),
        Agg::Avg => table_avg(ret, t, col, core::ptr::null_mut()),
    };
}
unsafe fn on_query(ret: *mut OptMixed, q: *const u8, col: i64, a: Agg) {
    match a {
        Agg::Min => query_min(ret, q, col, core::ptr::null_mut()),
        Agg::Max => query_max(ret, q, col, core::ptr::null_mut()),
        Agg::Sum => query_sum(ret, q, col),
        Agg::Avg => query_avg(ret, q, col, core::ptr::null_mut()),
    };
}
unsafe fn on_table_view(ret: *mut OptMixed, tv: *const u8, col: i64, a: Agg) {
    match a {
        Agg::Min => tv_min(ret, tv, col, core::ptr::null_mut()),
        Agg::Max => tv_max(ret, tv, col, core::ptr::null_mut()),
        Agg::Sum => tv_sum(ret, tv, col),
        Agg::Avg => tv_avg(ret, tv, col, core::ptr::null_mut()),
    };
}

/// `[[noreturn]] static void unsupported_operation(ColKey, Table const&, const char*)`
#[cold]
unsafe fn unsupported_operation(col: i64, table: *const u8, operation: &[u8]) -> ! {
    let ty = from_core_type(col);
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
    let class_name = table_get_class_name(table);
    let column_name = crate::replication::table_get_column_name(table, col);
    let column_name = StringData { data: column_name.data, size: column_name.size };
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

/// `template <typename AggregateFunction> util::Optional<Mixed>
/// Results::aggregate(ColKey, const char*, AggregateFunction&&)`
unsafe fn aggregate(ret: *mut OptMixed, r: *mut u8, col: i64, a: Agg) -> *mut OptMixed {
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

#[export_name = "_ZN5realm7Results3maxENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn results_max(ret: *mut OptMixed, r: *mut u8, col: i64) -> *mut OptMixed {
    aggregate(ret, r, col, Agg::Max)
}
#[export_name = "_ZN5realm7Results3minENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn results_min(ret: *mut OptMixed, r: *mut u8, col: i64) -> *mut OptMixed {
    aggregate(ret, r, col, Agg::Min)
}
#[export_name = "_ZN5realm7Results3sumENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn results_sum(ret: *mut OptMixed, r: *mut u8, col: i64) -> *mut OptMixed {
    aggregate(ret, r, col, Agg::Sum)
}
#[export_name = "_ZN5realm7Results7averageENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn results_average(ret: *mut OptMixed, r: *mut u8, col: i64) -> *mut OptMixed {
    aggregate(ret, r, col, Agg::Avg)
}

// ---------------------------------------------------------------------------
// Out-of-line members whose archive definer was results.o
// ---------------------------------------------------------------------------

/// `std::string Property::type_string() const`
#[export_name = "_ZNK5realm8Property11type_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn property_type_string(ret: *mut u8, p: *const u8) -> *mut u8 {
    crate::object_store::object_schema::type_string(ret, p);
    ret
}

/// `void std::unique_lock<std::mutex>::unlock()`
#[export_name = "_ZNSt11unique_lockISt5mutexE6unlockEv"]
pub unsafe extern "C-unwind" fn unique_lock_unlock(this: *mut u8) {
    if rd::<u8>(this, 8) == 0 {
        throw_system_error(1); // EPERM
    }
    let m: *mut u8 = rd(this, 0);
    if !m.is_null() {
        pthread_mutex_unlock(m);
        *f::<u8>(this, 8) = 0;
    }
}

/// `std::unique_ptr<ClusterTree::Iterator>::~unique_ptr()`
#[export_name = "_ZNSt10unique_ptrIN5realm11ClusterTree8IteratorESt14default_deleteIS2_EED1Ev"]
pub unsafe extern "C-unwind" fn iterator_uptr_d1(this: *mut *mut u8) {
    if !(*this).is_null() {
        iterator_delete(*this);
    }
}
#[export_name = "_ZNSt10unique_ptrIN5realm11ClusterTree8IteratorESt14default_deleteIS2_EED2Ev"]
pub unsafe extern "C-unwind" fn iterator_uptr_d2(this: *mut *mut u8) {
    iterator_uptr_d1(this)
}

/// `~vector()` of a trivially destructible element type.
unsafe fn trivial_vec_d1(v: *mut [usize; 3]) {
    let b = (*v)[0];
    if b != 0 {
        operator_delete(b as *mut u8, (*v)[2] - b);
    }
}
#[export_name = "_ZNSt6vectorISt4pairIN5realm8TableKeyEmESaIS3_EED1Ev"]
pub unsafe extern "C-unwind" fn vec_table_key_pair_d1(v: *mut [usize; 3]) {
    trivial_vec_d1(v)
}
#[export_name = "_ZNSt6vectorISt4pairIN5realm8TableKeyEmESaIS3_EED2Ev"]
pub unsafe extern "C-unwind" fn vec_table_key_pair_d2(v: *mut [usize; 3]) {
    trivial_vec_d1(v)
}
#[export_name = "_ZNSt6vectorImSaImEED1Ev"]
pub unsafe extern "C-unwind" fn vec_size_t_d1(v: *mut [usize; 3]) {
    trivial_vec_d1(v)
}
#[export_name = "_ZNSt6vectorImSaImEED2Ev"]
pub unsafe extern "C-unwind" fn vec_size_t_d2(v: *mut [usize; 3]) {
    trivial_vec_d1(v)
}

/// The `_Sp_counted_ptr_inplace<ResultsNotifier / ListResultsNotifier>`
/// members: destructors, `_M_dispose` (the notifier's virtual destructor,
/// slot 0), `_M_destroy` and `_M_get_deleter`.
macro_rules! sp_inplace {
    ($name:literal, $size:expr, $d2:ident, $d1:ident, $d0:ident, $dispose:ident, $destroy:ident, $deleter:ident) => {
        #[export_name = concat!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl", $name, "ESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev")]
        pub unsafe extern "C" fn $d2(_this: *mut u8) {}
        #[export_name = concat!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl", $name, "ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev")]
        pub unsafe extern "C" fn $d1(_this: *mut u8) {}
        #[export_name = concat!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl", $name, "ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev")]
        pub unsafe extern "C" fn $d0(this: *mut u8) {
            operator_delete(this, $size);
        }
        #[export_name = concat!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl", $name, "ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv")]
        pub unsafe extern "C-unwind" fn $dispose(this: *mut u8) {
            let obj = this.add(16);
            let d: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(obj, 0));
            d(obj)
        }
        #[export_name = concat!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl", $name, "ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv")]
        pub unsafe extern "C" fn $destroy(this: *mut u8) {
            operator_delete(this, $size);
        }
        #[export_name = concat!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl", $name, "ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info")]
        pub unsafe extern "C" fn $deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
            crate::object_store::scheduler::realm_rs_sched_sp_get_deleter(this, ti)
        }
    };
}
sp_inplace!("15ResultsNotifier", 0x478, sp_rn_d2, sp_rn_d1, sp_rn_d0, sp_rn_dispose, sp_rn_destroy, sp_rn_get_deleter);
sp_inplace!("19ListResultsNotifier", 0x2f8, sp_lrn_d2, sp_lrn_d1, sp_lrn_d0, sp_lrn_dispose, sp_lrn_destroy, sp_lrn_get_deleter);
