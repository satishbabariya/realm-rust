//! `StringNodeBase`'s out-of-line members and the `StringNode<C>` templates
//! query.o instantiates (all but `Equal` / `EqualIns`, which query_engine.o
//! defines).

use crate::table::Table;
use super::cond::*;
use super::node::{clone_with, describe3, describe_col, desc, v_describe_condition, Vt};
use crate::abi::layout as L;
use crate::array_string_short::StringData;
use crate::cxx::operator_delete;
use crate::query_engine::strings::*;
use crate::query_engine::*;
use crate::serializer::{s_bytes, s_init_empty, s_len, s_move_assign, s_ptr};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

extern "C" {
    #[link_name = "_ZTVN5realm14StringNodeBaseE"]
    static STRING_NODE_BASE_VTABLE: [usize; 0];
}
#[inline]
fn base_vt() -> *const u8 {
    (&raw const STRING_NODE_BASE_VTABLE).cast::<u8>().wrapping_add(16)
}

const SB_SIZE: usize = L::StringNodeBase_SIZE;
const SB_VALUE_ENGAGED: usize = SB_VALUE + L::StdString_SIZE;
const SB_LEAF_ENGAGED: usize = SB_LEAF + L::ArrayString_SIZE;
const _: () = assert!(SB_VALUE_ENGAGED == 144 && SB_LEAF_ENGAGED == 0x298);

/// `StringData` from a raw `StringData` in memory.
///
/// # Safety
///
/// `this` points to a live `StringNodeBase`.
#[inline]
unsafe fn string_value(this: *const u8) -> StringData {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(this, SB_STRING_VALUE)
    }
}

// ---------------------------------------------------------------------------
// StringNodeBase
// ---------------------------------------------------------------------------

/// `StringNodeBase(StringData v, ColKey column)`: leaves the base vptr.
///
/// # Safety
///
/// `this` is storage for a `StringNodeBase`. `v` is null with size 0, or a readable byte range.
pub(crate) unsafe fn sb_construct(this: *mut u8, v: StringData, column: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        wr::<u8>(this, SB_VALUE_ENGAGED, 0);
        if !v.data.is_null() {
            // make_optional(std::string(v)): a temporary moved into the optional.
            let g = CtorGuard { this, dtor: parent_destroy };
            let mut tmp = LocalString::new();
            std_string_from_bytes(tmp.ptr(), core::slice::from_raw_parts(v.data, v.size));
            g.disarm();
            crate::serializer::s_move_construct(this.add(SB_VALUE), tmp.ptr());
            std_string_dispose(tmp.ptr());
            wr::<u8>(this, SB_VALUE_ENGAGED, 1);
        }
        wr::<u8>(this, SB_LEAF_ENGAGED, 0);
        wr(this, SB_STRING_VALUE, sd_of_opt_string(this));
        wr::<u8>(this, SB_IS_STRING_ENUM, 0);
        wr::<usize>(this, SB_END_S, 0);
        wr::<usize>(this, SB_LEAF_START, 0);
        wr::<usize>(this, SB_LEAF_END, 0);
        wr(this, 0, base_vt());
        wr::<i64>(this, PN_COL, column);
        wr(this, PN_DT, 10.0f64);
    }
}
/// `StringNodeBase(const StringNodeBase&)`
///
/// # Safety
///
/// `this` is storage for a `StringNodeBase`; `from` points to a live one.
pub(crate) unsafe fn sb_copy_construct(this: *mut u8, from: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_copy_construct(this, from);
        let g = CtorGuard { this, dtor: parent_destroy };
        wr::<u8>(this, SB_VALUE_ENGAGED, 0);
        if rd::<u8>(from, SB_VALUE_ENGAGED) != 0 {
            std_string_from_bytes(this.add(SB_VALUE), s_bytes(from.add(SB_VALUE)));
            wr::<u8>(this, SB_VALUE_ENGAGED, 1);
        }
        g.disarm();
        wr::<u8>(this, SB_LEAF_ENGAGED, 0);
        wr(this, SB_STRING_VALUE, sd_of_opt_string(this));
        wr::<u8>(this, SB_IS_STRING_ENUM, rd::<u8>(from, SB_IS_STRING_ENUM));
        wr::<usize>(this, SB_END_S, 0);
        wr::<usize>(this, SB_LEAF_START, 0);
        wr::<usize>(this, SB_LEAF_END, 0);
        wr(this, 0, base_vt());
    }
}
/// `~StringNodeBase()` minus the vptr store.
///
/// # Safety
///
/// `this` points to a live `StringNodeBase`, not used again.
pub(crate) unsafe fn sb_members_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_reset(this);
        if rd::<u8>(this, SB_VALUE_ENGAGED) != 0 {
            wr::<u8>(this, SB_VALUE_ENGAGED, 0);
            std_string_dispose(this.add(SB_VALUE));
        }
        parent_destroy(this);
    }
}
/// # Safety
///
/// `this` points to a live `StringNodeBase`.
pub(crate) unsafe fn sb_init(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_init(this, will_query_ranges);
        wr::<usize>(this, PN_PROBES, 0);
        wr::<usize>(this, PN_MATCHES, 0);
        wr::<usize>(this, SB_END_S, 0);
        wr::<usize>(this, SB_LEAF_START, 0);
        wr::<usize>(this, SB_LEAF_END, 0);
    }
}
/// `clear_leaf_state()` through the vtable.
///
/// # Safety
///
/// `this` points to a live `StringNodeBase`.
unsafe fn v_clear_leaf_state(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(this, L::StringNodeBase_clear_leaf_state_VSLOT));
        f(this)
    }
}

/// # Safety
///
/// `this` is storage for a `StringNodeBase`. `v` is null with size 0, or a readable byte range.
#[export_name = "_ZN5realm14StringNodeBaseC2ENS_10StringDataENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn string_node_base_c2(this: *mut u8, v: StringData, column: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sb_construct(this, v, column)
    }
}
/// # Safety
///
/// `this` is storage for a `StringNodeBase`; `from` points to a live one.
#[export_name = "_ZN5realm14StringNodeBaseC2ERKS0_"]
pub unsafe extern "C-unwind" fn string_node_base_copy_c2(this: *mut u8, from: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sb_copy_construct(this, from)
    }
}
/// # Safety
///
/// `this` points to a live `StringNodeBase`, not used again.
#[export_name = "_ZN5realm14StringNodeBaseD2Ev"]
pub unsafe extern "C-unwind" fn string_node_base_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, base_vt());
        sb_members_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `StringNodeBase` with a cluster set.
#[export_name = "_ZN5realm14StringNodeBase15cluster_changedEv"]
pub unsafe extern "C-unwind" fn string_node_base_cluster_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        string_base_cluster_changed(this)
    }
}
/// # Safety
///
/// `this` points to a live `StringNodeBase`.
#[export_name = "_ZN5realm14StringNodeBase16clear_leaf_stateEv"]
pub unsafe extern "C-unwind" fn string_node_base_clear_leaf_state(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_reset(this)
    }
}
/// # Safety
///
/// `this` points to a live `StringNodeBase`.
#[export_name = "_ZN5realm14StringNodeBase4initEb"]
pub unsafe extern "C-unwind" fn string_node_base_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        sb_init(this, will_query_ranges)
    }
}
/// # Safety
///
/// `this` points to a live `StringNodeBase` with a table set.
#[export_name = "_ZN5realm14StringNodeBase13table_changedEv"]
pub unsafe extern "C-unwind" fn string_node_base_table_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr::<u8>(this, SB_IS_STRING_ENUM, table_is_enumerated(Table::from_ptr(table_ptr(this)), cond_col(this)) as u8);
    }
}
/// `col + " " + describe_condition() + " " + print_value(m_string_value)`
///
/// # Safety
///
/// `ret` is storage for a `std::string`. `this` points to a live `StringNodeBase`; `state` to a live `util::serializer::SerialisationState`.
#[export_name = "_ZNK5realm14StringNodeBase8describeB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn string_node_base_describe(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        describe3(
            ret,
            |v| {
                let s = string_value(this);
                crate::serializer::print_value_string(v, s.data, s.size);
            },
            |c| v_describe_condition(c, this),
            |k| describe_col(k, this, state),
        )
    }
}

// ---------------------------------------------------------------------------
// StringNode<C> (generic): m_ucase, m_lcase
// ---------------------------------------------------------------------------

const SN_UCASE: usize = L::StrNodeBegins_m_ucase;
const SN_LCASE: usize = L::StrNodeBegins_m_lcase;
pub(crate) const SN_SIZE: usize = L::StrNodeBegins_SIZE;
const _: () = assert!(SN_UCASE == SB_SIZE && SN_LCASE == SB_SIZE + 32);

/// The condition's flavour: `Greater`..`LessEqual` compare case-sensitively
/// with the two-argument form and never case-map the needle.
pub(crate) trait StrCond: Cond {
    const CASE_SENSITIVE: bool = false;
}
macro_rules! str_cond {
    ($($c:ty),*; $($s:ty),*) => {
        $(impl StrCond for $c {})*
        $(impl StrCond for $s { const CASE_SENSITIVE: bool = true; })*
    };
}
str_cond!(NotEqual, NotEqualIns, BeginsWith, BeginsWithIns, EndsWith, EndsWithIns, Like, LikeIns, Contains, ContainsIns;
          Greater, GreaterEqual, Less, LessEqual);

/// `case_map(v, upper)` into the `std::optional<std::string>` at `out`.
///
/// # Safety
///
/// `out` is storage for a `std::optional<std::string>`. `v` is null with size 0, or a readable byte range.
unsafe fn case_map_opt(out: *mut u8, v: StringData, upper: bool) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::unicode::case_map(out, sdv(v), upper as i32);
        *out.add(L::OptionalStdString_engaged) != 0
    }
}
/// `util::format("Malformed UTF-8: %1", v)`
///
/// # Safety
///
/// `ret` is storage for a `std::string`. `v` is null with size 0, or a readable byte range.
unsafe fn malformed_utf8_message(ret: *mut u8, v: StringData) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        util_format_string_data(ret, c"Malformed UTF-8: %1".as_ptr().cast(), &v);
    }
}

/// `std::string util::format<StringData&>(const char*, StringData&)`
///
/// # Safety
///
/// `ret` is storage for a `std::string`; `fmt` is a NUL-terminated format; `v`'s bytes are readable.
#[export_name = "_ZN5realm4util6formatIJRNS_10StringDataEEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPKcDpOT_"]
pub unsafe extern "C-unwind" fn util_format_string_data(ret: *mut u8, fmt: *const u8, v: &StringData) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut printable = [0u64; L::Printable_SIZE / 8];
        crate::to_string::printable_ctor_c1(printable.as_mut_ptr().cast(), v.data, v.size);
        crate::to_string::format(ret, fmt, printable.as_ptr().cast(), 1)
    }
}

/// `std::optional<std::string>` locals (destroyed in reverse order).
struct OptStr([u64; 5]);
impl OptStr {
    fn new() -> Self {
        OptStr([0; 5])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for OptStr {
    fn drop(&mut self) {
        // SAFETY: the local is a valid optional from `new` or `case_map_opt`.
        unsafe {
            let p = self.ptr();
            if *p.add(L::OptionalStdString_engaged) != 0 {
                std_string_dispose(p);
            }
        }
    }
}
const _: () = assert!(L::OptionalStdString_SIZE == 40);

/// `auto upper = case_map(v, true); auto lower = case_map(v, false);` then
/// `m_ucase = std::move(*upper); m_lcase = std::move(*lower);`, or `fail`
/// (which throws) while both optionals are alive.
///
/// # Safety
///
/// `this` points to a live node with `std::string` members at `ucase` and `lcase`. `v` is null with size 0, or a readable byte range.
pub(crate) unsafe fn take_case_maps(this: *mut u8, v: StringData, ucase: usize, lcase: usize, fail: unsafe fn(StringData) -> !) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut upper = OptStr::new();
        let ok_u = case_map_opt(upper.ptr(), v, true);
        let mut lower = OptStr::new();
        let ok_l = case_map_opt(lower.ptr(), v, false);
        if !ok_u || !ok_l {
            fail(v);
        }
        s_move_assign(this.add(ucase), upper.ptr());
        s_move_assign(this.add(lcase), lower.ptr());
    }
}
/// # Safety
///
/// `v` is null with size 0, or a readable byte range.
unsafe fn throw_invalid_argument_utf8(v: StringData) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::tokenizer::throw_invalid_argument_built(|m| malformed_utf8_message(m, v))
    }
}

/// # Safety
///
/// `this` points to a live `StringNode` of this instantiation, not used again.
unsafe fn sn_destroy<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        std_string_dispose(this.add(SN_LCASE));
        std_string_dispose(this.add(SN_UCASE));
        sb_members_destroy(this);
    }
}
/// # Safety
///
/// `this` points to a live `StringNode` of this instantiation, not used again.
pub(crate) unsafe fn sn_d1<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sn_destroy::<V>(this)
    }
}
/// # Safety
///
/// `this` points to a live, `operator new`-allocated `StringNode` of this instantiation, not used again.
pub(crate) unsafe fn sn_d0<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sn_destroy::<V>(this);
        operator_delete(this, SN_SIZE);
    }
}
/// `StringNode<C>(StringData v, ColKey column)`
///
/// # Safety
///
/// `this` is storage for a `StringNode` of this instantiation. `v` is null with size 0, or a readable byte range.
pub(crate) unsafe fn sn_construct<C: StrCond, V: Vt>(this: *mut u8, v: StringData, column: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sb_construct(this, v, column);
        wr(this, 0, V::vt());
        s_init_empty(this.add(SN_UCASE));
        s_init_empty(this.add(SN_LCASE));
        if C::CASE_SENSITIVE {
            return;
        }
        let g = CtorGuard { this, dtor: |p| sn_destroy::<V>(p) };
        take_case_maps(this, v, SN_UCASE, SN_LCASE, throw_invalid_argument_utf8);
        g.disarm();
    }
}
/// # Safety
///
/// `this` points to a live `StringNode`.
pub(crate) unsafe fn sn_init(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sb_init(this, will_query_ranges);
        v_clear_leaf_state(this);
    }
}
/// # Safety
///
/// `this` points to a live `StringNode` of this condition with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn sn_find_first_local<C: StrCond>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let leaf = this.add(SB_LEAF);
        let sv = string_value(this);
        for s in start..end {
            let t = crate::array_string::get(leaf, s);
            let hit = if C::CASE_SENSITIVE {
                C::t(&t, &sv, false, false)
            } else {
                C::str4(sv, s_ptr(this.add(SN_UCASE)), s_ptr(this.add(SN_LCASE)), t)
            };
            if hit {
                return s;
            }
        }
        NPOS
    }
}
/// # Safety
///
/// `ret` is storage for a `std::string`.
pub(crate) unsafe fn sn_describe_condition<C: Cond>(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        desc::<C>(ret)
    }
}
/// `StringNode(const StringNode&)`: base, then the two strings.
///
/// # Safety
///
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `StringNode` of this instantiation.
pub(crate) unsafe fn sn_clone<V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, SN_SIZE, |p| {
            sb_copy_construct(p, this);
            let g = CtorGuard { this: p, dtor: |p| sb_members_destroy(p) };
            std_string_from_bytes(p.add(SN_UCASE), s_bytes(this.add(SN_UCASE)));
            let g2 = StringGuard(p.add(SN_UCASE));
            std_string_from_bytes(p.add(SN_LCASE), s_bytes(this.add(SN_LCASE)));
            core::mem::forget(g2);
            g.disarm();
            wr(p, 0, V::vt());
        })
    }
}

// ---------------------------------------------------------------------------
// StringNode<Contains>: Boyer-Moore jump table
// ---------------------------------------------------------------------------

const SC_CHARMAP: usize = L::StrNodeContains_m_charmap;
pub(crate) const SC_SIZE: usize = L::StrNodeContains_SIZE;
const _: () = assert!(SC_CHARMAP == SB_SIZE && SC_SIZE == SB_SIZE + 256);

/// # Safety
///
/// `this` points to a live `StringNode<Contains>`, its charmap not otherwise borrowed for `'a`.
#[inline]
unsafe fn charmap<'a>(this: *mut u8) -> &'a mut [u8; 256] {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        &mut *this.add(SC_CHARMAP).cast::<[u8; 256]>()
    }
}
/// `uint8_t jump = last_char_pos - i < 255 ? last_char_pos - i : 255`
#[inline]
fn jump(last_char_pos: usize, i: usize) -> u8 {
    if last_char_pos - i < 255 {
        (last_char_pos - i) as u8
    } else {
        255
    }
}
/// # Safety
///
/// `this` points to a live `StringNode<Contains>`, not used again.
unsafe fn sc_destroy<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        sb_members_destroy(this);
    }
}
/// # Safety
///
/// `this` points to a live `StringNode<Contains>`, not used again.
pub(crate) unsafe fn sc_d1<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sc_destroy::<V>(this)
    }
}
/// # Safety
///
/// `this` points to a live, `operator new`-allocated `StringNode<Contains>`, not used again.
pub(crate) unsafe fn sc_d0<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sc_destroy::<V>(this);
        operator_delete(this, SC_SIZE);
    }
}
/// # Safety
///
/// `this` is storage for a `StringNode<Contains>`. `v` is null with size 0, or a readable byte range.
pub(crate) unsafe fn sc_construct<V: Vt>(this: *mut u8, v: StringData, column: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sb_construct(this, v, column);
        wr(this, 0, V::vt());
        *charmap(this) = [0; 256];
        if v.size == 0 {
            return;
        }
        let last_char_pos = v.size - 1;
        let cm = charmap(this);
        for i in 0..last_char_pos {
            cm[*v.data.add(i) as usize] = jump(last_char_pos, i);
        }
        wr(this, PN_DT, 50.0f64);
    }
}
/// # Safety
///
/// `this` points to a live `StringNode<Contains>` with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn sc_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let leaf = this.add(SB_LEAF);
        let sv = string_value(this);
        for s in start..end {
            let t = crate::array_string::get(leaf, s);
            // Contains()(m_string_value, m_charmap, t) == t.contains(m_string_value, m_charmap)
            if contains_charmap(t, sv, charmap(this)) {
                return s;
            }
        }
        NPOS
    }
}
/// # Safety
///
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `StringNode<Contains>`.
pub(crate) unsafe fn sc_clone<V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, SC_SIZE, |p| {
            sb_copy_construct(p, this);
            *charmap(p) = *charmap(this.cast_mut());
            wr(p, 0, V::vt());
        })
    }
}

// ---------------------------------------------------------------------------
// StringNode<ContainsIns>: jump table over both case maps
// ---------------------------------------------------------------------------

const SI_CHARMAP: usize = L::StrNodeContainsIns_m_charmap;
const SI_UCASE: usize = L::StrNodeContainsIns_m_ucase;
const SI_LCASE: usize = L::StrNodeContainsIns_m_lcase;
pub(crate) const SI_SIZE: usize = L::StrNodeContainsIns_SIZE;
const _: () = assert!(SI_CHARMAP == SB_SIZE && SI_UCASE == SB_SIZE + 256 && SI_LCASE == SI_UCASE + 32);

/// # Safety
///
/// `this` points to a live `StringNode<ContainsIns>`, not used again.
unsafe fn si_destroy<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        std_string_dispose(this.add(SI_LCASE));
        std_string_dispose(this.add(SI_UCASE));
        sb_members_destroy(this);
    }
}
/// # Safety
///
/// `this` points to a live `StringNode<ContainsIns>`, not used again.
pub(crate) unsafe fn si_d1<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        si_destroy::<V>(this)
    }
}
/// # Safety
///
/// `this` points to a live, `operator new`-allocated `StringNode<ContainsIns>`, not used again.
pub(crate) unsafe fn si_d0<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        si_destroy::<V>(this);
        operator_delete(this, SI_SIZE);
    }
}
/// # Safety
///
/// `v` is null with size 0, or a readable byte range.
unsafe fn throw_invalid_query_utf8(v: StringData) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::query_engine::mixed::throw_malformed_utf8(v)
    }
}
/// # Safety
///
/// `this` is storage for a `StringNode<ContainsIns>`. `v` is null with size 0, or a readable byte range.
pub(crate) unsafe fn si_construct<V: Vt>(this: *mut u8, v: StringData, column: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sb_construct(this, v, column);
        wr(this, 0, V::vt());
        *charmap(this) = [0; 256];
        s_init_empty(this.add(SI_UCASE));
        s_init_empty(this.add(SI_LCASE));
        let g = CtorGuard { this, dtor: |p| si_destroy::<V>(p) };
        take_case_maps(this, v, SI_UCASE, SI_LCASE, throw_invalid_query_utf8);
        g.disarm();
        if v.size == 0 {
            return;
        }
        let last_char_pos = s_len(this.add(SI_UCASE)).wrapping_sub(1);
        let up = s_ptr(this.add(SI_UCASE));
        let lo = s_ptr(this.add(SI_LCASE));
        for i in 0..last_char_pos {
            let j = jump(last_char_pos, i);
            let cm = charmap(this);
            cm[*up.add(i) as usize] = j;
            cm[*lo.add(i) as usize] = j;
        }
        wr(this, PN_DT, 75.0f64);
    }
}
/// # Safety
///
/// `this` points to a live `StringNode<ContainsIns>` with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn si_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let leaf = this.add(SB_LEAF);
        let sv = string_value(this);
        let value_engaged = rd::<u8>(this, SB_VALUE_ENGAGED) != 0;
        for s in start..end {
            let t = crate::array_string::get(leaf, s);
            if !value_engaged {
                return s;
            }
            let up = s_ptr(this.add(SI_UCASE));
            let lo = s_ptr(this.add(SI_LCASE));
            if ContainsIns::charmap(sv, up, lo, charmap(this), t) {
                return s;
            }
        }
        NPOS
    }
}
/// # Safety
///
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `StringNode<ContainsIns>`.
pub(crate) unsafe fn si_clone<V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, SI_SIZE, |p| {
            sb_copy_construct(p, this);
            *charmap(p) = *charmap(this.cast_mut());
            let g = CtorGuard { this: p, dtor: |p| sb_members_destroy(p) };
            std_string_from_bytes(p.add(SI_UCASE), s_bytes(this.add(SI_UCASE)));
            let g2 = StringGuard(p.add(SI_UCASE));
            std_string_from_bytes(p.add(SI_LCASE), s_bytes(this.add(SI_LCASE)));
            core::mem::forget(g2);
            g.disarm();
            wr(p, 0, V::vt());
        })
    }
}

/// `StringNode<NotEqual>`'s vtable.
pub(crate) struct VtStrNotEqual;
impl Vt for VtStrNotEqual {
    fn vt() -> *const u8 {
        extern "C" {
            #[link_name = "_ZTVN5realm10StringNodeINS_8NotEqualEEE"]
            static V: [usize; 0];
        }
        (&raw const V).cast::<u8>().wrapping_add(16)
    }
}
/// # Safety
///
/// `this` is storage for a `StringNode<NotEqual>`. `v` is null with size 0, or a readable byte range.
#[export_name = "_ZN5realm10StringNodeINS_8NotEqualEEC1ENS_10StringDataENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn string_node_not_equal_c1(this: *mut u8, v: StringData, column: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sn_construct::<NotEqual, VtStrNotEqual>(this, v, column)
    }
}
