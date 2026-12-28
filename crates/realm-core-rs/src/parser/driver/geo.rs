//! Geospatial: `GeospatialNode` (constructors, `add_point_to_loop`,
//! `add_loop_to_polygon`, `visit`) and `GeoWithinNode::visit`.


use super::cmp::*;
use super::nodes::*;
use super::*;
use crate::parser::qe::misc::cgv_new;
use crate::parser::qe::sub::s_get_type;

const GP_SIZE: usize = L::GeoPoint_SIZE;
const GEO_SIZE: usize = L::Geospatial_SIZE;
const GEO_INDEX: usize = L::Geospatial_m_index;
const GEO_REGION: usize = L::Geospatial_m_region;
const IX_BOX: u32 = 2;
const IX_POLYGON: u32 = 3;
const IX_CIRCLE: u32 = 4;
const T_GEOSPATIAL: i32 = 22;
const _: () = assert!(GN_GEO + GEO_SIZE == 0x60 && GEO_INDEX == 48 && GEO_REGION == 56);

const DRIVER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/parser/driver.cpp\0");

extern "C" {
    #[link_name = "_ZTVN5realm12query_parser14GeospatialNodeE"]
    static VT_GEOSPATIAL_NODE: [*const u8; 0];
    #[link_name = "_ZTVN5realm23ConstantGeospatialValueE"]
    static VT_CONSTANT_GEOSPATIAL_VALUE: [*const u8; 0];
    #[link_name = "_ZTIN5realm23ConstantGeospatialValueE"]
    static TI_CONSTANT_GEOSPATIAL_VALUE: u8;
    #[link_name = "_ZTIN5realm12query_parser9QueryNodeE"]
    static TI_QUERY_NODE: u8;
    #[link_name = "_ZTIN5realm12query_parser13GeoWithinNodeE"]
    static TI_GEO_WITHIN_NODE: u8;
}

use crate::libstdcxx::{LocalVec, StdVec};
use crate::parser::qe::geo::{GeoPoint, Ring, Rings};

/// `GeospatialNode::m_points`
///
/// # Safety
///
/// `this` points to a live `GeospatialNode` whose points nothing else
/// references while the borrow is used.
unsafe fn points<'a>(this: *mut u8) -> &'a mut Rings {
    // SAFETY: the caller's contract; the vector is at `GN_POINTS`.
    unsafe { &mut *this.add(GN_POINTS).cast::<Rings>() }
}

/// A `GeoPoint&` argument.
///
/// # Safety
///
/// `p` points to a `GeoPoint`.
unsafe fn point(p: *const u8) -> GeoPoint {
    // SAFETY: the caller's contract; a `GeoPoint` is three doubles.
    unsafe { p.cast::<GeoPoint>().read_unaligned() }
}

/// # Safety
///
/// `this` is storage for a `GeospatialNode`.
unsafe fn node_init(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, (&raw const VT_GEOSPATIAL_NODE).cast::<u8>().add(16));
        this.add(GN_POINTS).cast::<Rings>().write(StdVec::EMPTY);
    }
}
/// # Safety
///
/// `geo` points to storage for a `Geospatial` whose alternative is built.
unsafe fn geo_set_index(geo: *mut u8, ix: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u32>(geo, GEO_INDEX, ix);
        wr::<*mut u8>(geo, GEO_REGION, core::ptr::null_mut());
    }
}

/// `GeospatialNode(Box, GeoPoint& p1, GeoPoint& p2)`: `Geospatial{GeoBox{p1, p2}}`.
///
/// # Safety
///
/// `this` is storage for a `GeospatialNode`; `p1` and `p2` point to `GeoPoint`s.
#[export_name = "_ZN5realm12query_parser14GeospatialNodeC1ENS1_3BoxERNS_8GeoPointES4_"]
pub unsafe extern "C-unwind" fn geospatial_node_c1_box(this: *mut u8, p1: *const u8, p2: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        node_init(this);
        let geo = this.add(GN_GEO);
        core::ptr::copy_nonoverlapping(p1, geo, GP_SIZE);
        core::ptr::copy_nonoverlapping(p2, geo.add(GP_SIZE), GP_SIZE);
        geo_set_index(geo, IX_BOX);
    }
}
/// # Safety
///
/// As for [`geospatial_node_c1_box`].
#[export_name = "_ZN5realm12query_parser14GeospatialNodeC2ENS1_3BoxERNS_8GeoPointES4_"]
pub unsafe extern "C-unwind" fn geospatial_node_c2_box(this: *mut u8, p1: *const u8, p2: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        geospatial_node_c1_box(this, p1, p2)
    }
}

/// `GeospatialNode(Circle, GeoPoint& p, double radius)`: `Geospatial{GeoCircle{radius, p}}`.
///
/// # Safety
///
/// `this` is storage for a `GeospatialNode`; `p` points to a `GeoPoint`.
#[export_name = "_ZN5realm12query_parser14GeospatialNodeC1ENS1_6CircleERNS_8GeoPointEd"]
pub unsafe extern "C-unwind" fn geospatial_node_c1_circle(this: *mut u8, p: *const u8, radius: f64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        node_init(this);
        let geo = this.add(GN_GEO);
        wr::<f64>(geo, L::GeoCircle_radius_radians, radius);
        core::ptr::copy_nonoverlapping(p, geo.add(L::GeoCircle_center), GP_SIZE);
        geo_set_index(geo, IX_CIRCLE);
    }
}
/// # Safety
///
/// As for [`geospatial_node_c1_circle`].
#[export_name = "_ZN5realm12query_parser14GeospatialNodeC2ENS1_6CircleERNS_8GeoPointEd"]
pub unsafe extern "C-unwind" fn geospatial_node_c2_circle(this: *mut u8, p: *const u8, radius: f64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        geospatial_node_c1_circle(this, p, radius)
    }
}

/// `std::vector<GeoPoint>(const std::vector<GeoPoint>&)`: exact size.
fn ring_copy(src: &Ring) -> Ring {
    let mut copy = LocalVec::new();
    copy.reserve(src.len()); // Throws
    for p in src.as_slice() {
        copy.push(*p);
    }
    copy.into_inner()
}

/// `m_points({{p}})` with a default (monostate) `m_geo`: the inner
/// `vector<GeoPoint>{p}` is a temporary, copied into the outer vector's
/// storage (allocated first) and destroyed afterwards.
///
/// # Safety
///
/// `this` is storage for a `GeospatialNode`; `p` points to a `GeoPoint`.
unsafe fn node_init_points(this: *mut u8, p: *const u8) {
    // SAFETY: the caller's contract; the node's points are written once every buffer is built.
    unsafe {
        node_init(this);
        let geo = this.add(GN_GEO);
        core::ptr::write_bytes(geo, 0, GEO_SIZE);
        geo_set_index(geo, 0);
        let mut tmp = LocalVec::new();
        tmp.reserve(1); // Throws
        tmp.push(point(p));
        let mut outer = LocalVec::new();
        outer.reserve(1); // Throws
        outer.push(ring_copy(&tmp.0)); // Throws
        *points(this) = outer.into_inner();
        drop(tmp);
    }
}
/// # Safety
///
/// `this` is storage for a `GeospatialNode`; `p` points to a `GeoPoint`.
#[export_name = "_ZN5realm12query_parser14GeospatialNodeC1ENS1_7PolygonERNS_8GeoPointE"]
pub unsafe extern "C-unwind" fn geospatial_node_c1_polygon(this: *mut u8, p: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        node_init_points(this, p)
    }
}
/// # Safety
///
/// `this` is storage for a `GeospatialNode`; `p` points to a `GeoPoint`.
#[export_name = "_ZN5realm12query_parser14GeospatialNodeC2ENS1_7PolygonERNS_8GeoPointE"]
pub unsafe extern "C-unwind" fn geospatial_node_c2_polygon(this: *mut u8, p: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        node_init_points(this, p)
    }
}
/// # Safety
///
/// `this` is storage for a `GeospatialNode`; `p` points to a `GeoPoint`.
#[export_name = "_ZN5realm12query_parser14GeospatialNodeC1ENS1_4LoopERNS_8GeoPointE"]
pub unsafe extern "C-unwind" fn geospatial_node_c1_loop(this: *mut u8, p: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        node_init_points(this, p)
    }
}
/// # Safety
///
/// `this` is storage for a `GeospatialNode`; `p` points to a `GeoPoint`.
#[export_name = "_ZN5realm12query_parser14GeospatialNodeC2ENS1_4LoopERNS_8GeoPointE"]
pub unsafe extern "C-unwind" fn geospatial_node_c2_loop(this: *mut u8, p: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        node_init_points(this, p)
    }
}

/// `void GeospatialNode::add_point_to_loop(GeoPoint& p)`: `m_points.back().push_back(p)`
///
/// # Safety
///
/// `this` points to a live loop `GeospatialNode` and `p` to a `GeoPoint`.
#[export_name = "_ZN5realm12query_parser14GeospatialNode17add_point_to_loopERNS_8GeoPointE"]
pub unsafe extern "C-unwind" fn geospatial_node_add_point_to_loop(this: *mut u8, p: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = point(p);
        points(this).as_mut_slice().last_mut().expect("a loop node has a loop").push(p); // Throws
    }
}

/// `void GeospatialNode::add_loop_to_polygon(GeospatialNode* node)`:
/// `m_points.push_back(node->m_points.back())`
///
/// # Safety
///
/// `this` and `node` point to two distinct live `GeospatialNode`s, `node` a
/// loop node.
#[export_name = "_ZN5realm12query_parser14GeospatialNode19add_loop_to_polygonEPS1_"]
pub unsafe extern "C-unwind" fn geospatial_node_add_loop_to_polygon(this: *mut u8, node: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let src = points(node).as_slice().last().expect("a loop node has a loop");
        points(this).emplace_back(|| ring_copy(src)); // Throws
    }
}

/// A local `Geospatial`, destroyed on scope exit once filled.
#[repr(C, align(8))]
struct GeoBuf([u8; GEO_SIZE], bool);
impl GeoBuf {
    fn new() -> Self {
        GeoBuf([0; GEO_SIZE], false)
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
    /// `Geospatial()`
    ///
    /// # Safety
    ///
    /// The buffer holds no live `Geospatial`.
    unsafe fn set_default(&mut self) {
        // SAFETY: the method's contract (see `# Safety`).
        unsafe {
            geo_set_index(self.p(), 0);
            self.1 = true;
        }
    }
    /// `Geospatial(const Geospatial&)`
    ///
    /// # Safety
    ///
    /// The buffer holds no live `Geospatial`; `other` points to a live one.
    unsafe fn set_copy(&mut self, other: *const u8) {
        // SAFETY: the method's contract (see `# Safety`).
        unsafe {
            crate::parser::qe::geo::geospatial_copy(self.p(), other);
            self.1 = true;
        }
    }
    /// `Geospatial(GeoPolygon{points})`
    ///
    /// # Safety
    ///
    /// The buffer holds no live `Geospatial`; `points` points to a live
    /// `std::vector<std::vector<GeoPoint>>`.
    unsafe fn set_polygon(&mut self, points: *const u8) {
        // SAFETY: the method's contract (see `# Safety`).
        unsafe {
            crate::parser::qe::geo::poly_vec_copy_c1(self.p(), points);
            geo_set_index(self.p(), IX_POLYGON);
            self.1 = true;
        }
    }
    /// `~Geospatial()` once filled.
    fn destroy(&mut self) {
        if core::mem::replace(&mut self.1, false) {
            // SAFETY: the flag is set only while the buffer holds a live value.
            unsafe { crate::geospatial::geospatial_destroy(self.p()) };
        }
    }
}
impl Drop for GeoBuf {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// `std::unique_ptr<Subexpr> GeospatialNode::visit(ParserDriver*, DataType)`
///
/// # Safety
///
/// `ret` is writable and `this` points to a live `GeospatialNode`.
#[export_name = "_ZN5realm12query_parser14GeospatialNode5visitEPNS0_12ParserDriverENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn geospatial_node_visit(ret: *mut *mut u8, this: *mut u8, _drv: *mut u8, _t: i32) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let vp = (&raw const VT_CONSTANT_GEOSPATIAL_VALUE).cast::<u8>().add(16);
        let geo = this.add(GN_GEO);
        if crate::geospatial::geospatial_get_type(&*geo.cast()) != 0 {
            *ret = cgv_new(geo, vp);
        } else {
            let mut tmp = GeoBuf::new();
            tmp.set_polygon(this.add(GN_POINTS));
            *ret = cgv_new(tmp.p(), vp);
        }
        ret
    }
}

/// `link_column->geo_within(geo)`: the argument is a copy the call may move from.
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `link_column` points to a live
/// `Columns<Link>` and `geo` to a live `Geospatial`.
unsafe fn geo_within(ret: *mut u8, link_column: *const u8, geo: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut arg = GeoBuf::new();
        arg.set_copy(geo);
        crate::parser::qe::geo_cmp::columns_link_geo_within(ret, link_column, arg.p());
        arg.destroy();
        ret
    }
}

/// `Query GeoWithinNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `this` points to a live
/// `GeoWithinNode` and `drv` to a live `ParserDriver` with its base table set.
#[export_name = "_ZN5realm12query_parser13GeoWithinNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn geo_within_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract; the casts follow the node types the parser builds.
    unsafe {
        let prop: *mut u8 = rd(this, GW_PROP);
        let mut left = UPtr::null();
        vf::<unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8, *mut u8, i32) -> *mut *mut u8>(prop, VS_EXPR_VISIT)(
            left.slot(),
            prop,
            drv,
            T_INT,
        );
        let left_type = s_get_type(left.0);
        if left_type != T_LINK {
            throw_fmt(
                QErr::Query,
                c"The left hand side of 'geoWithin' must be a link to geoJSON formatted data. But the provided type is '%1'",
                || [p_cstr(type_name(left_type))],
            );
        }
        let link_column = dyn_cast(left.0, &raw const TI_SUBEXPR, &raw const TI_COLUMNS_LINK);

        let geo_node: *mut u8 = rd(this, GW_GEO);
        if !geo_node.is_null() {
            let mut right = UPtr::null();
            vf::<unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8, *mut u8, i32) -> *mut *mut u8>(geo_node, VS_EXPR_VISIT)(
                right.slot(),
                geo_node,
                drv,
                T_INT,
            );
            let geo_value = dyn_cast(right.0, &raw const TI_SUBEXPR, &raw const TI_CONSTANT_GEOSPATIAL_VALUE);
            // geo_value->get_mixed().get<Geospatial>(): the Mixed holds a pointer.
            let m: *const u8 = rd(crate::query_expression::vb_at(geo_value.add(8), 0), 8);
            geo_within(ret, link_column, m);
            return ret;
        }

        let argument = this.add(GW_ARG);
        let ab = s_bytes(argument);
        if ab.len() <= 1 {
            assert3(878, c"Assertion failed: argument.size() > 1", ab.len() as u64, 1, false);
        }
        if ab[0] != b'$' {
            assert3(879, c"Assertion failed: argument[0] == '$'", ab[0] as u64, b'$' as u64, true);
        }
        let arg_no = {
            let mut s = LocalString::new();
            std_string_from_bytes(s.ptr(), &ab[1..]);
            let _g = StringGuard(s.ptr());
            strtol(s_ptr(s.ptr()), core::ptr::null_mut(), 10) as usize
        };
        let args = drv_args(drv);
        let right_type = if a_is_null(args, arg_no) { -1 } else { a_type(args, arg_no) };

        let mut geo_from_argument = GeoBuf::new();
        if right_type == T_GEOSPATIAL {
            a_geospatial(geo_from_argument.p(), args, arg_no);
            geo_from_argument.1 = true;
        } else if right_type == T_STRING {
            geo_from_argument.set_default();
            geo_from_string_argument(&mut geo_from_argument, args, arg_no);
        } else {
            throw_fmt(
                QErr::Query,
                c"The right hand side of 'geoWithin' must be a geospatial constant value. But the provided type is '%1'",
                || [p_cstr(type_name(right_type))],
            );
        }

        let gp = geo_from_argument.p();
        if crate::geospatial::geospatial_get_type(&*gp.cast()) == 0 {
            throw_fmt(
                QErr::Query,
                c"The right hand side of 'geoWithin' must be a valid Geospatial value, got '%1'",
                || [crate::db::p_callback(gp, printable_geospatial)],
            );
        }
        let mut status: *mut u8 = core::ptr::null_mut();
        crate::geospatial::geospatial_is_valid((&raw mut status).cast(), &*gp.cast());
        struct St(*mut u8);
        impl Drop for St {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: a non-null pointer is the error info `is_valid` returned, owned here.
                    unsafe { crate::status::error_info_unbind_ptr(self.0.cast()) }
                }
            }
        }
        let st = St(status);
        if !st.0.is_null() {
            let reason = st.0.add(L::StatusErrorInfo_m_reason);
            throw_fmt(QErr::Query, c"The Geospatial query argument region is invalid: '%1'", || [p_str(reason)]);
        }
        drop(st);
        geo_within(ret, link_column, gp);
        ret
    }
}

/// # Safety
///
/// `os` points to a live `std::ostream` and `p` to a live `Geospatial`.
unsafe extern "C-unwind" fn printable_geospatial(os: *mut u8, p: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        crate::parser::qe::geo_cmp::printable_geospatial_fun(os, p)
    }
}

/// `REALM_ASSERT_3(left, cmp, right)` failure (`util::terminate` with both values).
#[cold]
fn assert3(line: i64, msg: &core::ffi::CStr, l: u64, r: u64, chars: bool) -> ! {
    // Printable(size_t) is Uint; Printable(char) is a one-char string.
    let lc = [l as u8];
    let rc = [r as u8];
    let p = if chars {
        [p_sv(&lc), p_sv(&rc)]
    } else {
        [p_u(l), p_u(r)]
    };
    let mut list: [usize; 2] = [p.as_ptr() as usize, 2];
    // SAFETY: the message and file are C strings, and `list` is the
    // `{data, size}` of the two printables, which outlive the call.
    unsafe { super::cols::util_terminate(msg.as_ptr().cast(), DRIVER_CPP.as_ptr(), line, &mut list) }
}

/// The `type_String` branch: parse `"simulated GEOWITHIN " + str` with a
/// default `ParserDriver` and take its geospatial node.
///
/// # Safety
///
/// `args` points to a live `Arguments` whose argument `arg_no` is a string.
unsafe fn geo_from_string_argument(geo_from_argument: &mut GeoBuf, args: *mut u8, arg_no: usize) {
    // SAFETY: the caller's contract; the sub-driver is destroyed by its guard on every path.
    unsafe {
        let sd = a_string(args, arg_no);
        let mut str_val = LocalString::new();
        let bytes = if sd.data.is_null() { &[][..] } else { core::slice::from_raw_parts(sd.data, sd.size) };
        std_string_from_bytes(str_val.ptr(), bytes);
        let _sg = StringGuard(str_val.ptr());
        const PREFIX: &[u8] = b"simulated GEOWITHIN ";
        let mut simulated_prefix = LocalString::new();
        std_string_from_bytes(simulated_prefix.ptr(), PREFIX);
        let _pg = StringGuard(simulated_prefix.ptr());
        {
            // str_val = simulated_prefix + str_val
            let mut t = LocalString::new();
            std_string_from_bytes(t.ptr(), PREFIX);
            let tg = StringGuard(t.ptr());
            s_append(t.ptr(), s_bytes(str_val.ptr()));
            crate::serializer::s_move_assign(str_val.ptr(), t.ptr());
            drop(tg);
        }

        #[repr(C, align(8))]
        struct Drv([u8; D_SIZE]);
        let mut sub = Drv([0; D_SIZE]);
        let sub_driver = sub.0.as_mut_ptr();
        parser_driver_c1(
            sub_driver,
            core::ptr::null_mut(),
            0,
            default_args(),
            default_mapping(),
        );
        struct DG(*mut u8);
        impl Drop for DG {
            fn drop(&mut self) {
                // SAFETY: the guard is made once the sub-driver is constructed.
                unsafe { parser_driver_d1(self.0) }
            }
        }
        let _dg = DG(sub_driver);
        let sp = str_val.ptr();
        crate::object_store::shared_realm::catch_std_exception(
            || {
                parser_driver_parse(sub_driver, sp);
            },
            |ex| {
                let what = vf::<unsafe extern "C-unwind" fn(*const u8) -> *const u8>(ex, 0x10)(ex);
                let mut doctored_err = LocalString::new();
                std_string_from_bytes(doctored_err.ptr(), core::ffi::CStr::from_ptr(what.cast()).to_bytes());
                let _dg = StringGuard(doctored_err.ptr());
                let d = s_bytes(doctored_err.ptr());
                if let Some(loc) = d.windows(PREFIX.len()).position(|w| w == PREFIX) {
                    // doctored_err.erase(prefix_location, simulated_prefix.size())
                    let n = d.len();
                    let p = s_ptr(doctored_err.ptr());
                    core::ptr::copy(p.add(loc + PREFIX.len()), p.add(loc), n - loc - PREFIX.len());
                    crate::serializer::s_set_len(doctored_err.ptr(), n - PREFIX.len());
                }
                let dp = doctored_err.ptr();
                throw_fmt(
                    QErr::Query,
                    c"Invalid syntax in serialized geospatial object at argument %1: '%2'",
                    || [p_u(arg_no as u64), p_str(dp)],
                );
            },
        );
        let result: *mut u8 = rd(sub_driver, D_RESULT);
        let node = dyn_cast(result, &raw const TI_QUERY_NODE, &raw const TI_GEO_WITHIN_NODE);
        if node.is_null() {
            let mut empty = [0usize; 2];
            super::cols::util_terminate(c"Assertion failed: node".as_ptr().cast(), DRIVER_CPP.as_ptr(), 910, &mut empty);
        }
        let geo: *mut u8 = rd(node, GW_GEO);
        if !geo.is_null() {
            let g = geo.add(GN_GEO);
            // geo_from_argument (still the default) = ...
            geo_from_argument.destroy();
            if crate::geospatial::geospatial_get_type(&*g.cast()) != 0 {
                geo_from_argument.set_copy(g);
            } else {
                geo_from_argument.set_polygon(geo.add(GN_POINTS));
            }
        }
    }
}
