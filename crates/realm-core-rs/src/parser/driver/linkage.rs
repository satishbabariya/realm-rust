//! Header-inline functions, vtables and typeinfo that only `driver.o`
//! emitted among the objects still linked once it is dropped: lld would
//! otherwise pull a ported object (`query.o`, `query_expression.o`,
//! `exceptions.o`, `query_bison.o`) back in for them.
//!
//! - `FalseExpression` (query_expression.hpp): its vtable is `query.o`'s
//!   (query/rtti.s), its members were driver.o's.
//! - `Expression::collect_dependencies` and
//!   `CollectionColumnAggregate<Mixed, *>::collect_dependencies`.
//! - `std::string`'s `~basic_string()` (D1).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::cxx::{operator_delete, operator_new};
use crate::libstdcxx::StdString;
use crate::query_engine::{std_string_from_bytes, CxxVec, TableRef};
use crate::query_expression::link_map::link_map_collect_dependencies;

// ---------------------------------------------------------------------------
// Expression / FalseExpression / CollectionColumnAggregate<Mixed, *>
// ---------------------------------------------------------------------------

/// `virtual void Expression::collect_dependencies(std::vector<TableKey>&) const {}`
#[export_name = "_ZNK5realm10Expression20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
extern "C" fn expression_collect_dependencies(_this: *const u8, _tables: *mut u8) {}

extern "C" {
    #[link_name = "_ZTVN5realm15FalseExpressionE"]
    static FALSE_EXPRESSION_VT: [*const u8; 0];
}

/// `size_t FalseExpression::find_first(size_t, size_t) const`: `not_found`.
#[export_name = "_ZNK5realm15FalseExpression10find_firstEmm"]
extern "C" fn fe_find_first(_this: *const u8, _start: usize, _end: usize) -> usize {
    usize::MAX
}
#[export_name = "_ZN5realm15FalseExpression14set_base_tableENS_13ConstTableRefE"]
extern "C" fn fe_set_base_table(_this: *mut u8, _ptr: *mut u8, _ver: u64) {}
#[export_name = "_ZN5realm15FalseExpression11set_clusterEPKNS_7ClusterE"]
extern "C" fn fe_set_cluster(_this: *mut u8, _cluster: *const u8) {}
#[export_name = "_ZNK5realm15FalseExpression14get_base_tableEv"]
extern "C" fn fe_get_base_table(_this: *const u8) -> TableRef {
    TableRef { table: core::ptr::null_mut(), version: 0 }
}
/// `std::string FalseExpression::description(SerialisationState&) const`
///
/// # Safety
///
/// `ret` is storage for the returned `std::string`.
#[export_name = "_ZNK5realm15FalseExpression11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
unsafe extern "C-unwind" fn fe_description(ret: *mut u8, _this: *const u8, _state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe { std_string_from_bytes(ret, b"FALSEPREDICATE") };
    ret
}
/// `std::unique_ptr<Expression> FalseExpression::clone() const`
///
/// # Safety
///
/// `ret` is writable storage for the returned pointer.
#[export_name = "_ZNK5realm15FalseExpression5cloneEv"]
unsafe extern "C-unwind" fn fe_clone(ret: *mut *mut u8, _this: *const u8) -> *mut *mut u8 {
    // SAFETY: the fresh 8-byte block gets the vptr; `ret` is the caller's.
    unsafe {
        let p = operator_new(8);
        *(p as *mut *const u8) = (&raw const FALSE_EXPRESSION_VT).cast::<u8>().add(16);
        *ret = p;
    }
    ret
}
#[export_name = "_ZN5realm15FalseExpressionD1Ev"]
extern "C" fn fe_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` was allocated by `new` as a `FalseExpression` and is not used
/// afterwards.
#[export_name = "_ZN5realm15FalseExpressionD0Ev"]
unsafe extern "C" fn fe_d0(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { operator_delete(this, 8) }
}

/// `CollectionColumnAggregate<T, Op>::m_link_map`
const CCA_LINK_MAP: usize = 0x20;

macro_rules! cca_mixed_collect_dependencies {
    ($name:ident, $sym:literal) => {
        /// # Safety
        ///
        /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>` and
        /// `tables` to a live `std::vector<TableKey>`.
        #[export_name = $sym]
        unsafe extern "C-unwind" fn $name(this: *const u8, tables: *mut CxxVec<4>) {
            // SAFETY: the caller's contract; the link map is at `CCA_LINK_MAP`.
            unsafe { link_map_collect_dependencies(this.add(CCA_LINK_MAP), tables) }
        }
    };
}
cca_mixed_collect_dependencies!(cca_avg, "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS7_EE");
cca_mixed_collect_dependencies!(cca_sum, "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS7_EE");
cca_mixed_collect_dependencies!(cca_min, "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS7_EE");
cca_mixed_collect_dependencies!(cca_max, "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS7_EE");

// ---------------------------------------------------------------------------
// std::string
// ---------------------------------------------------------------------------

/// `std::string::~basic_string()` (D1): `_M_dispose()`.
///
/// # Safety
///
/// `this` points to a live `std::string` that is not used afterwards.
#[export_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEED1Ev"]
unsafe extern "C" fn string_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { StdString::destroy(this.cast()) }
}
