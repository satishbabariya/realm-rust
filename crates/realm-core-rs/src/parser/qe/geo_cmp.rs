//! `GeoWithinCompare` (query_expression.hpp) and `Columns<Link>::geo_within`,
//! the GEOWITHIN predicate over links to embedded GeoPoint objects.
//!
//! Layout (0x140 bytes): vptr, `LinkMap` 8, `Geospatial m_bounds` 0xd8,
//! `GeoRegion m_region` 0x118, `ColKey m_type_col` 0x128,
//! `ColKey m_coords_col` 0x130, `optional<ExpressionComparisonType>` 0x138
//! (value byte, engaged byte at 0x139).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use crate::abi::layout as L;
use crate::cxx::{PendingException, StdStringObj};
use crate::query_engine::{rd, s_bytes, wr, CxxVec, TableRef};
use crate::query_expression::columns::arrow;
use crate::query_expression::{
    describe_columns, describe_expression_type, link_map_collect_dependencies, link_map_copy_c1,
    link_map_map_links_row, link_map_set_base_table, link_map_set_cluster, lm_base_table, lm_target_table, s_plus_rr,
    LinkFn, LocalObj, NewGuard,
};
use crate::query_engine::strings::link_map_destroy;
use crate::to_string::{
    destroy_stringstream, release_stringstream_buf, stringstream_ctor, stringstream_str, OStream, Ostream, STRINGSTREAM_WORDS,
};
use crate::unicode::std_string_dispose;
use crate::exceptions::invalid_argument_c1;
use crate::geospatial::{
    Geospatial,
    geo_region_c1, geo_region_contains, geo_region_d1,
    geo_region_get_conversion_status, geospatial_ostream_insert, geospatial_point_from_obj,
};
use crate::query::q::query_c1_expr as query_from_expression;
use crate::to_string::{format as util_format, printable_ctor_c1 as printable_from_string_data};
use crate::table::objects::get_class_name as table_get_class_name;

const GWC_LM: usize = 8;
const GWC_GEO: usize = 0xd8;
const GWC_REGION: usize = 0x118;
const GWC_TYPE_COL: usize = 0x128;
const GWC_COORDS_COL: usize = 0x130;
const GWC_CMP: usize = 0x138;
const GWC_SIZE: usize = 0x140;
/// `Columns<Link>`: `LinkMap` at 8, comparison type at 0xd8.
const CL_LM: usize = 8;
const CL_CMP: usize = 0xd8;

const _: () = assert!(
    L::Geospatial_SIZE == 64
        && L::GeoRegion_SIZE == 16
        && L::LinkMap_SIZE == 0xd0
        && GWC_LM + L::LinkMap_SIZE == GWC_GEO
        && GWC_GEO + L::Geospatial_SIZE == GWC_REGION
        && GWC_REGION + L::GeoRegion_SIZE == GWC_TYPE_COL
        && L::StatusErrorInfo_m_reason == 8
        && L::InvalidArgument_SIZE <= 0x40
);

const NO_COL: i64 = i64::MAX;
const COL_TYPE_MASK: i64 = 0x3f0000;
const COL_TYPE_STRING: i64 = 2 << 16;
const COL_TYPE_DOUBLE: i64 = 10 << 16;
const COL_ATTR_LIST: i64 = 0x8000000;
const COL_ATTR_COLLECTION: i64 = 0x38000000;
const TABLE_TYPE_EMBEDDED: u8 = 1;
/// `Expression::description`'s vtable offset.
const EXPR_DESCRIPTION_VSLOT: usize = 0x40;
const ECT_ALL: u8 = 1;
const ECT_NONE: u8 = 2;

use crate::types::Printable;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZTVN5realm16GeoWithinCompareE"]
    static GWC_VTABLE: [usize; 2];
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static TYPEINFO_INVALID_ARGUMENT: u8;
    #[link_name = "_ZTISt13runtime_error"]
    static TYPEINFO_STD_RUNTIME_ERROR: u8;
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_c1(this: *mut u8, what: *const u8);
}

extern "C" {
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_d1(this: *mut u8);
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn std_runtime_error_d1(this: *mut u8);
}

/// Runs `f` on scope exit unless disarmed.
struct Guard<F: FnMut()>(F, bool);
impl<F: FnMut()> Guard<F> {
    fn new(f: F) -> Self {
        Guard(f, true)
    }
    fn disarm(&mut self) {
        self.1 = false;
    }
}
impl<F: FnMut()> Drop for Guard<F> {
    fn drop(&mut self) {
        if self.1 {
            (self.0)()
        }
    }
}

/// `GeoWithinCompare`'s vptr: its vtable + 16.
#[inline]
fn vptr() -> *const u8 {
    (&raw const GWC_VTABLE).cast::<u8>().wrapping_add(16)
}
/// `&m_link_map` (address arithmetic only).
#[inline]
fn lm(this: *const u8) -> *mut u8 {
    this.wrapping_add(GWC_LM).cast_mut()
}

/// `Geospatial(Geospatial&&)`: the variant's move (only `GeoPolygon`'s
/// vector owns memory and is stolen), then `m_region` is taken.
///
/// # Safety
///
/// `this` is writable `Geospatial` storage and `other` a constructed
/// `Geospatial`. Afterwards `other` is still valid and destructible: its
/// region pointer is null, a polygon's vector is emptied, and any other
/// alternative keeps its (trivially copied) value.
unsafe fn geospatial_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller's contract; the variant index is at `m_index`, each alternative is
    // moved by its size, and the polygon vector (24 bytes) is stolen by zeroing
    // its words in `other`.
    unsafe {
        let ix: u32 = rd(other, L::Geospatial_m_index);
        *this = 0;
        wr::<u32>(this, L::Geospatial_m_index, u32::MAX);
        if ix != u32::MAX {
            let n = match ix {
                1 => L::GeoPoint_SIZE,
                2 => L::GeoBox_SIZE,
                3 => 24,
                4 => L::GeoCircle_SIZE,
                _ => 0,
            };
            core::ptr::copy_nonoverlapping(other, this, n);
            if ix == 3 {
                core::ptr::write_bytes(other, 0, 24);
            }
            wr::<u32>(this, L::Geospatial_m_index, ix);
        }
        let region: *mut u8 = rd(other, L::Geospatial_m_region);
        wr::<*mut u8>(other, L::Geospatial_m_region, core::ptr::null_mut());
        wr::<*mut u8>(this, L::Geospatial_m_region, region);
    }
}

/// `util::Printable(const std::string&)`
fn p_string(s: &[u8]) -> Printable<'_> {
    Printable::bytes(s)
}

/// The `Printable(const Geospatial&)` callback: `os << geo`.
///
/// # Safety
///
/// `os` is a live ostream and `p` a constructed `Geospatial`.
#[export_name = "_ZZN5realm4util9PrintableC4INS_10GeospatialEvEERKT_ENUlRSoPKvE_4_FUNES7_S9_"]
pub unsafe extern "C-unwind" fn printable_geospatial_fun(os: *mut Ostream, p: *const u8) {
    // SAFETY: the caller's contract.
    unsafe {
        geospatial_ostream_insert(OStream::from_raw(os), &*p.cast());
    }
}

/// The `GeoWithinCompare` constructor's status check: throws
/// `InvalidArgument(status.code(), format("Invalid region ... '%1': '%2'",
/// m_bounds, status.reason()))` when the region did not convert.
///
/// # Safety
///
/// `this` is a `GeoWithinCompare` whose `m_bounds` and `m_region` are constructed.
unsafe fn check_conversion(this: *const u8) {
    // SAFETY: the caller's contract; the status is released by its guard, the exception
    // is built in its own pending storage, and the message is destroyed before the
    // throw.
    unsafe {
        let mut status: *mut u8 = core::ptr::null_mut();
        geo_region_get_conversion_status((&raw mut status).cast(), &*this.add(GWC_REGION).cast());
        if status.is_null() {
            return;
        }
        let _sg = Guard::new(|| crate::status::error_info_unbind_ptr(status.cast()));
        let pe = PendingException::new(L::InvalidArgument_SIZE);
        let reason = s_bytes(status.add(L::StatusErrorInfo_m_reason));
        let args = [
            Printable::with(&*this.add(GWC_GEO).cast::<Geospatial>(), |out, geo| {
                geospatial_ostream_insert(out, geo);
            }),
            p_string(reason),
        ];
        let mut msg = StdStringObj::new();
        util_format(msg.ptr(), c"Invalid region in GEOWITHIN query for parameter '%1': '%2'".as_ptr().cast(), args.as_ptr().cast(), 2);
        msg.constructed(std_string_dispose);
        let m = s_bytes(msg.ptr());
        invalid_argument_c1(pe.ptr(), rd::<i32>(status, 4), m.len(), m.as_ptr());
        msg.destroy();
        pe.throw(&raw const TYPEINFO_INVALID_ARGUMENT, invalid_argument_d1)
    }
}

/// `Query Columns<Link>::geo_within(Geospatial bounds) const`:
/// `make_expression<GeoWithinCompare>(m_link_map, std::move(bounds), m_comparison_type)`.
///
/// # Safety
///
/// `ret` is writable `Query` storage, `this` a live `Columns<Link>` and
/// `bounds` a constructed `Geospatial` that is moved from.
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE10geo_withinENS_10GeospatialE"]
pub unsafe extern "C-unwind" fn columns_link_geo_within(ret: *mut u8, this: *const u8, bounds: *mut u8) -> *mut u8 {
    // SAFETY: the object is built member by member in a fresh `GWC_SIZE` block; each
    // guard undoes what is built if a later step throws. The finished expression
    // is destroyed through its vtable's deleting destructor (slot 1) unless the
    // `Query` constructor took it.
    unsafe {
        let cmp: u16 = rd(this, CL_CMP);
        let g = NewGuard::new(GWC_SIZE);
        let p = g.p;
        wr::<*const u8>(p, 0, vptr());
        link_map_copy_c1(lm(p), this.add(CL_LM));
        let mut lg = Guard::new(|| link_map_destroy(lm(p)));
        geospatial_move(p.add(GWC_GEO), bounds);
        let mut geo_g = Guard::new(|| crate::geospatial::geospatial_destroy(p.add(GWC_GEO)));
        geo_region_c1(p.add(GWC_REGION).cast(), &*p.add(GWC_GEO).cast());
        wr::<u16>(p, GWC_CMP, cmp);
        wr::<i64>(p, GWC_TYPE_COL, NO_COL);
        wr::<i64>(p, GWC_COORDS_COL, NO_COL);
        {
            let _rg = Guard::new(|| geo_region_d1(p.add(GWC_REGION).cast()));
            check_conversion(p);
            core::mem::forget(_rg);
        }
        geo_g.disarm();
        lg.disarm();
        let mut expr = g.release();
        let ep = &raw mut expr;
        let _eg = Guard::new(|| {
            let e = *ep;
            if !e.is_null() {
                let vt: *const usize = rd(e, 0);
                let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(*vt.add(1));
                d0(e);
            }
        });
        query_from_expression(ret, ep);
        ret
    }
}

/// `GeoWithinCompare(const GeoWithinCompare&)` into fresh storage.
///
/// # Safety
///
/// `ret` is writable and `this` a live `GeoWithinCompare`.
#[export_name = "_ZNK5realm16GeoWithinCompare5cloneEv"]
pub unsafe extern "C-unwind" fn gwc_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: as [`columns_link_geo_within`]: built member by member in a fresh block
    // with guards, `ret` written last.
    unsafe {
        let g = NewGuard::new(GWC_SIZE);
        let p = g.p;
        wr::<*const u8>(p, 0, vptr());
        link_map_copy_c1(lm(p), lm(this));
        let mut lg = Guard::new(|| link_map_destroy(lm(p)));
        super::geo::geospatial_copy(p.add(GWC_GEO), this.add(GWC_GEO));
        let mut geo_g = Guard::new(|| crate::geospatial::geospatial_destroy(p.add(GWC_GEO)));
        geo_region_c1(p.add(GWC_REGION).cast(), &*p.add(GWC_GEO).cast());
        geo_g.disarm();
        lg.disarm();
        wr::<u16>(p, GWC_CMP, rd::<u16>(this, GWC_CMP));
        wr::<i64>(p, GWC_TYPE_COL, NO_COL);
        wr::<i64>(p, GWC_COORDS_COL, NO_COL);
        *ret = g.release();
        ret
    }
}

/// `m_link_map.get_target_table()->get_column_key(name)`
///
/// # Safety
///
/// `this` is a live `GeoWithinCompare` with a base table.
unsafe fn target_column_key(this: *const u8, name: &[u8]) -> i64 {
    // SAFETY: the caller's contract; the target table outlives the call.
    unsafe {
        let t = lm_target_table(lm(this));
        let sd = crate::array_string_short::StringData { data: name.as_ptr(), size: name.len() };
        crate::geospatial::table_get_column_key(arrow(&t), sd)
    }
}

/// # Safety
///
/// `this` is a live `GeoWithinCompare` and `table` a valid table.
#[export_name = "_ZN5realm16GeoWithinCompare14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn gwc_set_base_table(this: *mut u8, table: TableRef) {
    // SAFETY: the caller's contract. `description` is slot `EXPR_DESCRIPTION_VSLOT` of
    // the object's vtable with that signature; each exception is built in its own
    // pending storage and its message destroyed before the throw.
    unsafe {
        link_map_set_base_table(lm(this), table);
        let coords = target_column_key(this, b"coordinates");
        wr::<i64>(this, GWC_COORDS_COL, coords);
        let ty = target_column_key(this, b"type");
        wr::<i64>(this, GWC_TYPE_COL, ty);
        if coords == NO_COL
            || ty == NO_COL
            || coords & COL_ATTR_LIST == 0
            || coords & COL_TYPE_MASK != COL_TYPE_DOUBLE
            || ty & COL_TYPE_MASK != COL_TYPE_STRING
            || ty & COL_ATTR_COLLECTION != 0
        {
            // SerialisationState none;
            let mut none = super::sca::StateGuard([0u64; L::SerialisationState_SIZE / 8]);
            let pe = PendingException::new(L::StdRuntimeError_SIZE);
            let mut desc = StdStringObj::new();
            let vt: *const usize = rd(this, 0);
            let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, *mut u8) -> *mut u8 =
                core::mem::transmute(*vt.add(EXPR_DESCRIPTION_VSLOT / 8));
            f(desc.ptr(), this, none.0.as_mut_ptr().cast());
            desc.constructed(std_string_dispose);
            let args = [p_string(s_bytes(desc.ptr()))];
            let mut msg = StdStringObj::new();
            util_format(msg.ptr(), c"Query '%1' links to data in the wrong format for a geoWithin query".as_ptr().cast(), args.as_ptr().cast(), 1);
            msg.constructed(std_string_dispose);
            std_runtime_error_c1(pe.ptr(), msg.ptr());
            msg.destroy();
            desc.destroy();
            pe.throw(&raw const TYPEINFO_STD_RUNTIME_ERROR, std_runtime_error_d1)
        }
        let t = lm_target_table(lm(this));
        if *arrow(&t).add(L::Table_m_table_type) != TABLE_TYPE_EMBEDDED {
            let pe = PendingException::new(L::StdRuntimeError_SIZE);
            let t = lm_target_table(lm(this));
            let name = table_get_class_name(Table::from_ptr(arrow(&t)));
            let mut arg = Printable::EMPTY;
            printable_from_string_data((&raw mut arg).cast(), name.data, name.size);
            let mut msg = StdStringObj::new();
            util_format(
                msg.ptr(),
                c"A GEOWITHIN query can only operate on a link to an embedded class but '%1' is at the top level"
                    .as_ptr()
                    .cast(),
                (&raw const arg).cast(),
                1,
            );
            msg.constructed(std_string_dispose);
            std_runtime_error_c1(pe.ptr(), msg.ptr());
            msg.destroy();
            pe.throw(&raw const TYPEINFO_STD_RUNTIME_ERROR, std_runtime_error_d1)
        }
    }
}

/// # Safety
///
/// `this` is a live `GeoWithinCompare` and `cluster` a cluster of its base table.
#[export_name = "_ZN5realm16GeoWithinCompare11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn gwc_set_cluster(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract.
    unsafe {
        link_map_set_cluster(lm(this), cluster)
    }
}

/// # Safety
///
/// `this` is a live `GeoWithinCompare` and `tables` a live vector.
#[export_name = "_ZNK5realm16GeoWithinCompare20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn gwc_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    // SAFETY: the caller's contract.
    unsafe {
        link_map_collect_dependencies(lm(this), tables)
    }
}

/// # Safety
///
/// `this` is a live `GeoWithinCompare`.
#[export_name = "_ZNK5realm16GeoWithinCompare14get_base_tableEv"]
pub unsafe extern "C-unwind" fn gwc_get_base_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract.
    unsafe {
        lm_base_table(lm(this))
    }
}

/// The lambdas' captures: `bool& found`, `this`, `ConstTableRef& table`.
#[repr(C)]
struct Capture {
    found: *mut bool,
    this: *const u8,
    table: *const TableRef,
}

/// `found = m_region.contains(Geospatial::point_from_obj(table->get_object(key),
/// m_type_col, m_coords_col))`
///
/// # Safety
///
/// `cap` is a live [`Capture`] whose pointers are valid and `key` is an object
/// of the target table.
unsafe fn lambda_body(cap: *mut u8, key: i64) -> bool {
    // SAFETY: the caller's contract; `point` is GeoPoint-sized (32 bytes) storage.
    unsafe {
        let c = &*(cap as *const Capture);
        let t = arrow(&*c.table);
        let o = LocalObj::get(t, key);
        let mut point = [0u64; 4];
        geospatial_point_from_obj(
            point.as_mut_ptr().cast(),
            &*o.ptr().cast(),
            rd(c.this, GWC_TYPE_COL),
            rd(c.this, GWC_COORDS_COL),
        );
        let found = geo_region_contains(&*c.this.add(GWC_REGION).cast(), &*point.as_ptr().cast());
        *c.found = found;
        found
    }
}

/// `ExpressionComparisonType::Any`: stop on the first match.
///
/// # Safety
///
/// As [`lambda_body`].
#[export_name = "_ZZN5realm4util11FunctionRefIFbNS_6ObjKeyEEEC4IZNKS_16GeoWithinCompare10find_firstEmmEUlS2_E_EEOT_ENUlPvS2_E_4_FUNESA_S2_"]
pub unsafe extern "C-unwind" fn gwc_any_fun(cap: *mut u8, key: i64) -> bool {
    // SAFETY: the same contract.
    unsafe {
        !lambda_body(cap, key)
    }
}
/// `ExpressionComparisonType::All`: stop on the first non-match.
///
/// # Safety
///
/// As [`lambda_body`].
#[export_name = "_ZZN5realm4util11FunctionRefIFbNS_6ObjKeyEEEC4IZNKS_16GeoWithinCompare10find_firstEmmEUlS2_E0_EEOT_ENUlPvS2_E_4_FUNESA_S2_"]
pub unsafe extern "C-unwind" fn gwc_all_fun(cap: *mut u8, key: i64) -> bool {
    // SAFETY: the same contract.
    unsafe {
        lambda_body(cap, key)
    }
}
/// `ExpressionComparisonType::None`: stop on the first match.
///
/// # Safety
///
/// As [`lambda_body`].
#[export_name = "_ZZN5realm4util11FunctionRefIFbNS_6ObjKeyEEEC4IZNKS_16GeoWithinCompare10find_firstEmmEUlS2_E1_EEOT_ENUlPvS2_E_4_FUNESA_S2_"]
pub unsafe extern "C-unwind" fn gwc_none_fun(cap: *mut u8, key: i64) -> bool {
    // SAFETY: the same contract.
    unsafe {
        !lambda_body(cap, key)
    }
}

/// # Safety
///
/// `this` is a live `GeoWithinCompare` with its cluster set.
#[export_name = "_ZNK5realm16GeoWithinCompare10find_firstEmm"]
pub unsafe extern "C-unwind" fn gwc_find_first(this: *const u8, mut start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract; the capture points at locals that outlive the call.
    unsafe {
        let table: TableRef = lm_target_table(lm(this));
        let engaged = *this.add(GWC_CMP + 1) != 0;
        let cmp = if engaged { *this.add(GWC_CMP) } else { 0 };
        while start < end {
            let mut found = false;
            let mut cap = Capture { found: &mut found, this, table: &table };
            let cb: unsafe extern "C-unwind" fn(*mut u8, i64) -> bool = match cmp {
                ECT_ALL => gwc_all_fun,
                ECT_NONE => gwc_none_fun,
                _ => gwc_any_fun,
            };
            link_map_map_links_row(lm(this), 0, start, LinkFn { obj: (&raw mut cap).cast(), cb });
            let hit = if cmp == ECT_NONE { !found } else { found };
            if hit {
                return start;
            }
            start += 1;
        }
        usize::MAX
    }
}

/// `util::serializer::print_value(Geospatial)` (by value, inlined): a copy
/// streamed through a `std::stringstream`.
///
/// # Safety
///
/// `ret` is writable string storage and `geo` a constructed `Geospatial`.
unsafe fn print_value_geospatial_copy(ret: *mut u8, geo: *const u8) {
    // SAFETY: the copy and the stringstream are local and guarded; the string is read out
    // before the buffer is released.
    unsafe {
        let mut copy = [0u64; L::Geospatial_SIZE / 8];
        let cp: *mut u8 = copy.as_mut_ptr().cast();
        super::geo::geospatial_copy(cp, geo);
        let _cg = Guard::new(|| crate::geospatial::geospatial_destroy(cp));
        let mut ss = crate::cxx::CxxObj::<STRINGSTREAM_WORDS>::new();
        stringstream_ctor(ss.ptr());
        ss.constructed(destroy_stringstream);
        geospatial_ostream_insert(OStream::from_raw(ss.ptr().add(L::StdStringstream_ostream)), &*cp.cast());
        stringstream_str(ret, ss.ptr());
        release_stringstream_buf(ss.ptr());
    }
}

/// `describe_expression_type(m_comp_type) + describe_columns(m_link_map, ColKey())
/// + " GEOWITHIN " + print_value(m_bounds)`, right operands first.
///
/// # Safety
///
/// `ret` is writable string storage, `this` a live `GeoWithinCompare` and
/// `state` a live `SerialisationState`.
#[export_name = "_ZNK5realm16GeoWithinCompare11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn gwc_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract; each local string is constructed before its guard
    // and destroyed after the result is built (in C++ temporary order).
    unsafe {
        let mut bounds = StdStringObj::new();
        print_value_geospatial_copy(bounds.ptr(), this.add(GWC_GEO));
        bounds.constructed(std_string_dispose);
        let mut cols = StdStringObj::new();
        describe_columns(cols.ptr(), state, lm(this), NO_COL);
        cols.constructed(std_string_dispose);
        let mut ty = StdStringObj::new();
        describe_expression_type(ty.ptr(), state, rd::<u16>(this, GWC_CMP) as u32);
        ty.constructed(std_string_dispose);
        let mut sum = StdStringObj::new();
        s_plus_rr(sum.ptr(), ty.ptr(), cols.ptr());
        sum.constructed(std_string_dispose);
        crate::query_engine::s_append(sum.ptr(), b" GEOWITHIN ");
        s_plus_rr(ret, sum.ptr(), bounds.ptr());
        sum.destroy();
        ty.destroy();
        cols.destroy();
        bounds.destroy();
        ret
    }
}
