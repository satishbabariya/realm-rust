//! Building `Columns<T>` subexpressions: `LinkChain::column`,
//! `LinkChain::subquery`, `PostOpNode`, `AggrNode::aggregate` and the
//! aggregate nodes.
//!
//! The C++ constructs each `Columns<T>` with its (inline) constructor. The
//! Rust side only has the copy constructors (each class's `clone()`), so a
//! fresh object is made by filling a stack prototype with exactly the state
//! the constructor would produce (the link map built from the base table and
//! the link columns, the column key, the comparison type, and the
//! class-specific members), cloning it, and destroying the prototype. Every
//! copy constructor copies these members and starts the per-cluster leaf
//! state empty, which is also what the constructor leaves.


use super::cmp::*;
use super::nodes::*;
use super::*;
use crate::parser::qe::elem::{EDecimal, EDouble, EFloat, EInt, EMixed, ETimestamp};
use crate::parser::qe::obj_prop::{OP_CMP, OP_COL, OP_LM};
use crate::parser::qe::sca::{sc_lm_off, ScaCol, SC_COL};
use crate::parser::qe::sub::*;
use crate::query_engine::strings::{eck_copy, link_map_default, link_map_destroy, ECK_SIZE, LM_KEYS};
use crate::query_expression::columns::{CC_CLB, CC_CMP, CC_COL, CC_LIST_REFS, CC_LM, CC_NULLABLE};
use crate::query_expression::{link_map_copy_c1, link_map_set_base_table, lm_target_table, NewGuard};
pub(crate) use crate::geospatial::table_get_column_key;
pub(crate) use crate::table::misc::link_chain_add;
pub(crate) use crate::terminate::terminate as util_terminate;

// --- layouts -----------------------------------------------------------------

// LinkChain (0x40)
pub(crate) const LCH_COLS: usize = 0x00;
pub(crate) const LCH_CURRENT: usize = 0x18;
pub(crate) const LCH_BASE: usize = 0x28;
pub(crate) const LCH_CMP: usize = 0x38;

// Columns<Link>
const CL_LM: usize = L::ColumnsLink_m_link_map;
const CL_CMP: usize = L::ColumnsLink_m_comparison_type;
const CL_IS_LIST: usize = L::ColumnsLink_m_is_list;
// Columns<Dictionary>
const CD_KEY_TYPE: usize = L::ColumnsDictionary_m_key_type;
const CD_PATH: usize = L::ColumnsDictionary_m_ctrl + L::QueryCtrlBlock_path;
// LinkCount
const LC_LM: usize = L::LinkCount_m_link_map;
const LC_COL: usize = L::LinkCount_m_column_key;
const LC_SIZE: usize = L::LinkCount_SIZE;
const _: () = assert!(LC_SIZE <= 0x700);
// SizeOperator<T> / TypeOfValueOperator<Mixed>: vptr + unique_ptr<Subexpr>
const UO_EXPR: usize = 8;
const UO_SIZE: usize = 0x10;
// BacklinkCount<Int>
const BLC_LM: usize = 0x10;
// SubQueryCount
const SQC_QUERY: usize = 8;
const SQC_LM: usize = 0x90;
const SQC_INIT: usize = 0x160;
const SQC_SIZE: usize = 0x168;

// ColKey attributes and column types
const ATTR_NULLABLE: i64 = 1 << 26;
const ATTR_LIST: i64 = 1 << 27;
const ATTR_DICTIONARY: i64 = 1 << 28;
const ATTR_SET: i64 = 1 << 29;
const ATTR_COLLECTION: i64 = ATTR_LIST | ATTR_DICTIONARY | ATTR_SET;
pub(crate) const CT_INT: i64 = 0;
pub(crate) const CT_BOOL: i64 = 1;
pub(crate) const CT_STRING: i64 = 2;
pub(crate) const CT_BINARY: i64 = 4;
pub(crate) const CT_MIXED: i64 = 6;
pub(crate) const CT_TIMESTAMP: i64 = 8;
pub(crate) const CT_FLOAT: i64 = 9;
pub(crate) const CT_DOUBLE: i64 = 10;
pub(crate) const CT_DECIMAL: i64 = 11;
pub(crate) const CT_LINK: i64 = 12;
pub(crate) const CT_BACKLINK: i64 = 14;
pub(crate) const CT_OBJECT_ID: i64 = 15;
pub(crate) const CT_UUID: i64 = 17;

#[inline]
pub(crate) fn ck_type(ck: i64) -> i64 {
    crate::query_expression::col_type(ck)
}
#[inline]
pub(crate) fn ck_is_list(ck: i64) -> bool {
    ck & ATTR_LIST != 0
}
#[inline]
pub(crate) fn ck_is_set(ck: i64) -> bool {
    ck & ATTR_SET != 0
}
#[inline]
pub(crate) fn ck_is_dictionary(ck: i64) -> bool {
    ck & ATTR_DICTIONARY != 0
}
#[inline]
pub(crate) fn ck_is_collection(ck: i64) -> bool {
    ck & ATTR_COLLECTION != 0
}

macro_rules! vtables {
    ($($name:ident = $sym:literal;)*) => {
        extern "C" {
            $(
                #[link_name = $sym]
                pub(crate) static $name: [*const u8; 0];
            )*
        }
    };
}
vtables! {
    VT_C_INT = "_ZTVN5realm7ColumnsIlEE";
    VT_C_BOOL = "_ZTVN5realm7ColumnsIbEE";
    VT_C_STRING = "_ZTVN5realm7ColumnsINS_10StringDataEEE";
    VT_C_BINARY = "_ZTVN5realm7ColumnsINS_10BinaryDataEEE";
    VT_C_FLOAT = "_ZTVN5realm7ColumnsIfEE";
    VT_C_DOUBLE = "_ZTVN5realm7ColumnsIdEE";
    VT_C_TIMESTAMP = "_ZTVN5realm7ColumnsINS_9TimestampEEE";
    VT_C_DECIMAL = "_ZTVN5realm7ColumnsINS_10Decimal128EEE";
    VT_C_UUID = "_ZTVN5realm7ColumnsINS_4UUIDEEE";
    VT_C_OBJECT_ID = "_ZTVN5realm7ColumnsINS_8ObjectIdEEE";
    VT_C_MIXED = "_ZTVN5realm7ColumnsINS_5MixedEEE";
    VT_L_INT = "_ZTVN5realm7ColumnsINS_3LstIlEEEE";
    VT_L_BOOL = "_ZTVN5realm7ColumnsINS_3LstIbEEEE";
    VT_L_STRING = "_ZTVN5realm7ColumnsINS_3LstINS_10StringDataEEEEE";
    VT_L_BINARY = "_ZTVN5realm7ColumnsINS_3LstINS_10BinaryDataEEEEE";
    VT_L_FLOAT = "_ZTVN5realm7ColumnsINS_3LstIfEEEE";
    VT_L_DOUBLE = "_ZTVN5realm7ColumnsINS_3LstIdEEEE";
    VT_L_TIMESTAMP = "_ZTVN5realm7ColumnsINS_3LstINS_9TimestampEEEEE";
    VT_L_DECIMAL = "_ZTVN5realm7ColumnsINS_3LstINS_10Decimal128EEEEE";
    VT_L_UUID = "_ZTVN5realm7ColumnsINS_3LstINS_4UUIDEEEEE";
    VT_L_OBJECT_ID = "_ZTVN5realm7ColumnsINS_3LstINS_8ObjectIdEEEEE";
    VT_L_MIXED = "_ZTVN5realm7ColumnsINS_3LstINS_5MixedEEEEE";
    VT_S_INT = "_ZTVN5realm7ColumnsINS_3SetIlEEEE";
    VT_S_BOOL = "_ZTVN5realm7ColumnsINS_3SetIbEEEE";
    VT_S_STRING = "_ZTVN5realm7ColumnsINS_3SetINS_10StringDataEEEEE";
    VT_S_BINARY = "_ZTVN5realm7ColumnsINS_3SetINS_10BinaryDataEEEEE";
    VT_S_FLOAT = "_ZTVN5realm7ColumnsINS_3SetIfEEEE";
    VT_S_DOUBLE = "_ZTVN5realm7ColumnsINS_3SetIdEEEE";
    VT_S_TIMESTAMP = "_ZTVN5realm7ColumnsINS_3SetINS_9TimestampEEEEE";
    VT_S_DECIMAL = "_ZTVN5realm7ColumnsINS_3SetINS_10Decimal128EEEEE";
    VT_S_UUID = "_ZTVN5realm7ColumnsINS_3SetINS_4UUIDEEEEE";
    VT_S_OBJECT_ID = "_ZTVN5realm7ColumnsINS_3SetINS_8ObjectIdEEEEE";
    VT_S_MIXED = "_ZTVN5realm7ColumnsINS_3SetINS_5MixedEEEEE";
    VT_DICTIONARY = "_ZTVN5realm7ColumnsINS_10DictionaryEEE";
    VT_LINK = "_ZTVN5realm7ColumnsINS_4LinkEEE";
    VT_SC_INT = "_ZTVN5realm10SubColumnsIlEE";
    VT_SC_FLOAT = "_ZTVN5realm10SubColumnsIfEE";
    VT_SC_DOUBLE = "_ZTVN5realm10SubColumnsIdEE";
    VT_SC_DECIMAL = "_ZTVN5realm10SubColumnsINS_10Decimal128EEE";
    VT_SC_TIMESTAMP = "_ZTVN5realm10SubColumnsINS_9TimestampEEE";
    VT_SC_MIXED = "_ZTVN5realm10SubColumnsINS_5MixedEEE";
    VT_LINK_COUNT = "_ZTVN5realm9LinkCountE";
    VT_SIZE_INT = "_ZTVN5realm12SizeOperatorIlEE";
    VT_SIZE_STRING = "_ZTVN5realm12SizeOperatorINS_10StringDataEEE";
    VT_SIZE_BINARY = "_ZTVN5realm12SizeOperatorINS_10BinaryDataEEE";
    VT_SIZE_MIXED = "_ZTVN5realm12SizeOperatorINS_5MixedEEE";
    VT_TYPE_OF_MIXED = "_ZTVN5realm19TypeOfValueOperatorINS_5MixedEEE";
    VT_VALUE_TYPE_OF_VALUE = "_ZTVN5realm5ValueINS_11TypeOfValueEEE";
    VT_BACKLINK_COUNT = "_ZTVN5realm13BacklinkCountIlEE";
    VT_SUB_QUERY_COUNT = "_ZTVN5realm13SubQueryCountE";
}

extern "C" {
    #[link_name = "_ZTIN5realm7ColumnsINS_10StringDataEEE"]
    static TI_COLUMNS_STRING: u8;
    #[link_name = "_ZTIN5realm7ColumnsINS_10BinaryDataEEE"]
    static TI_COLUMNS_BINARY: u8;
    #[link_name = "_ZTIN5realm7ColumnsINS_5MixedEEE"]
    pub(crate) static TI_COLUMNS_MIXED: u8;
    #[link_name = "_ZTIN5realm17ColumnsCollectionINS_5MixedEEE"]
    static TI_COLUMNS_COLLECTION_MIXED: u8;
    #[link_name = "_ZTIN5realm13SubColumnBaseE"]
    static TI_SUB_COLUMN_BASE: u8;
}

/// The address point of a vtable symbol (past offset-to-top and RTTI).
#[inline]
pub(crate) fn vt16(vt: *const [*const u8; 0]) -> *const u8 {
    vt.cast::<u8>().wrapping_add(16)
}

/// `REALM_UNREACHABLE()` in driver.cpp at `line`.
pub(crate) fn unreachable(line: i64) -> ! {
    const DRIVER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/parser/driver.cpp\0");
    let mut empty = [0usize; 2];
    // SAFETY: C strings for the message and file, and an empty printable list.
    unsafe { util_terminate(c"Unreachable code".as_ptr().cast(), DRIVER_CPP.as_ptr(), line, &mut empty) }
}

/// `std::string` of a `StringData` table name etc.
///
/// # Safety
///
/// `s` points to a `std::string` that outlives the returned `StringData`.
pub(crate) unsafe fn sd_of(s: *const u8) -> crate::array_string_short::StringData {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = s_bytes(s);
        crate::array_string_short::StringData { data: b.as_ptr(), size: b.len() }
    }
}

// --- fresh construction ------------------------------------------------------

/// Destroys a constructed LinkMap member if a later step throws.
struct LinkMapGuard(*mut u8);
impl Drop for LinkMapGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is made once the link map is constructed.
        unsafe { link_map_destroy(self.0) }
    }
}

/// `LinkMap(table, links)` into `lm` (uninitialized): the keys copied, then
/// `set_base_table(table)`.
///
/// # Safety
///
/// `lm` is uninitialized storage for a `LinkMap`, `table` refers to a live
/// table and `links` points to a live vector of `ExtendedColumnKey`s.
pub(crate) unsafe fn fresh_link_map(lm: *mut u8, table: TableRef, links: *const CxxVec<ECK_SIZE>) {
    // SAFETY: the caller's contract; the link map is destroyed by its guard if a copy throws.
    unsafe {
        link_map_default(lm);
        let g = LinkMapGuard(lm);
        let src = &*links;
        let n = src.len();
        let dst = &mut *(lm.add(LM_KEYS) as *mut CxxVec<ECK_SIZE>);
        if n != 0 {
            let block = crate::cxx::operator_new(n * ECK_SIZE);
            dst.begin = block;
            dst.end = block;
            dst.cap = block.add(n * ECK_SIZE);
            for i in 0..n {
                eck_copy(block.add(i * ECK_SIZE), src.begin.add(i * ECK_SIZE));
                dst.end = block.add((i + 1) * ECK_SIZE);
            }
        }
        link_map_set_base_table(lm, table);
        core::mem::forget(g);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Fam {
    /// `ObjPropertyExpr<T>` based (the scalar `Columns<T>`).
    Prop,
    /// `ColumnsCollection<T>` based (`Columns<Lst<T>>`, `Columns<Set<T>>`).
    Coll,
    Dict,
    Link,
}

/// A 16-aligned stack buffer for a prototype object.
#[repr(C, align(16))]
pub(crate) struct Proto(pub(crate) [u8; 0x700]);

/// The prototype's complete destructor (vtable slot 0) when armed.
struct ProtoGuard(*mut u8, bool);
impl Drop for ProtoGuard {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: an armed guard points to a constructed prototype; slot 0 is its complete destructor.
            unsafe { vf::<unsafe extern "C-unwind" fn(*mut u8)>(self.0, 0)(self.0) }
        }
    }
}

/// Fills the zeroed `p` with what `Columns<T>(col, table, links, cmp)` builds.
///
/// # Safety
///
/// `p` is zeroed storage for the `Columns<T>` whose address point is `vt`,
/// of family `fam`; `table` and `links` as for [`fresh_link_map`].
unsafe fn proto_columns(p: *mut u8, vt: *const u8, fam: Fam, col: i64, table: TableRef, links: *const CxxVec<ECK_SIZE>, cmp: u16) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(p, 0, vt);
        match fam {
            Fam::Prop => {
                fresh_link_map(p.add(OP_LM), table, links);
                wr::<i64>(p, OP_COL, col);
                wr::<u16>(p, OP_CMP, cmp);
            }
            Fam::Coll | Fam::Dict => {
                fresh_link_map(p.add(CC_LM), table, links);
                // A later throw destroys the completed link map, as the C++ ctor does.
                let lmg = LinkMapGuard(p.add(CC_LM));
                wr::<i64>(p, CC_COL, col);
                wr::<u16>(p, CC_CMP, cmp);
                wr::<u8>(p, CC_NULLABLE, (col & ATTR_NULLABLE != 0) as u8);
                if fam == Fam::Dict {
                    let target = lm_target_table(p.add(CC_LM));
                    let kt = crate::query_expression::columns::dictionary_key_type(
                        crate::query_expression::const_table_ref_arrow((&raw const target).cast()),
                        col,
                    );
                    wr::<i32>(p, CD_KEY_TYPE, kt);
                    // m_ctrl.path.push_back(PathElement::AllTag())
                    let mut pe = [0u8; L::PathElement_SIZE];
                    wr::<i32>(pe.as_mut_ptr(), L::PathElement_m_type, PE_ALL);
                    (*(p.add(CD_PATH) as *mut CxxVec<{ L::PathElement_SIZE }>)).push(&pe);
                }
                core::mem::forget(lmg);
            }
            Fam::Link => {
                fresh_link_map(p.add(CL_LM), table, links);
                wr::<u16>(p, CL_CMP, cmp);
                wr::<u8>(p, CL_IS_LIST, ck_is_list(col) as u8);
            }
        }
    }
}
const PE_ALL: i32 = 3;

/// `sizeof(Columns<T>)` for the classes `new_columns` builds (from the
/// oracle's headers).
fn columns_size(vt: *const [*const u8; 0]) -> usize {
    let is = |v: *const [*const u8; 0]| core::ptr::eq(vt, v);
    if is(&raw const VT_C_INT) || is(&raw const VT_C_BOOL) || is(&raw const VT_C_DECIMAL) || is(&raw const VT_C_UUID) || is(&raw const VT_C_OBJECT_ID) {
        368
    } else if is(&raw const VT_C_STRING) {
        760
    } else if is(&raw const VT_C_BINARY) {
        728
    } else if is(&raw const VT_C_FLOAT) || is(&raw const VT_C_DOUBLE) {
        312
    } else if is(&raw const VT_C_TIMESTAMP) {
        608
    } else if is(&raw const VT_C_MIXED) {
        1400
    } else if is(&raw const VT_L_MIXED) {
        712
    } else if is(&raw const VT_DICTIONARY) {
        696
    } else if is(&raw const VT_LINK) {
        224
    } else {
        // Every other Columns<Lst<T>> and Columns<Set<T>>
        616
    }
}

/// `std::make_unique<Columns<T>>(col, table, links, cmp)`: allocated, then
/// constructed in place.
///
/// # Safety
///
/// `vt` is one of the `Columns<T>` vtables `columns_size` knows, of family
/// `fam`; `table` and `links` as for [`fresh_link_map`].
pub(crate) unsafe fn new_columns(vt: *const [*const u8; 0], fam: Fam, col: i64, table: TableRef, links: *const CxxVec<ECK_SIZE>, cmp: u16) -> *mut u8 {
    // SAFETY: the caller's contract; the allocation is guarded until it is built.
    unsafe {
        let size = columns_size(vt);
        let g = NewGuard::new(size);
        // The members proto_columns leaves alone start out zero (empty vectors,
        // disengaged optionals), as in the stack prototypes.
        core::ptr::write_bytes(g.p, 0, size);
        proto_columns(g.p, vt16(vt), fam, col, table, links, cmp);
        // What the prototype got from its copy constructor before: the second
        // vptr, and ColumnsCollection's m_list_refs (Value<int64_t>).
        match fam {
            Fam::Prop => {
                let second = if core::ptr::eq(vt, &raw const VT_C_MIXED) {
                    <EMixed as crate::parser::qe::obj_prop::Col>::SECONDARY_VPTR
                } else {
                    <EInt as crate::parser::qe::obj_prop::Col>::SECONDARY_VPTR
                };
                wr::<*const u8>(g.p, 8, vt16(vt).add(second));
            }
            Fam::Coll | Fam::Dict => {
                wr::<*const u8>(g.p, CC_CLB, crate::parser::qe::coll::vptrs(vt16(vt)).1);
                crate::query_expression::columns::value_int_construct(g.p.add(CC_LIST_REFS));
            }
            Fam::Link => {}
        }
        g.release()
    }
}

/// The vtable and family of `Columns<T>` for a column key (as
/// `LinkChain::column` picks the type).
fn columns_class(ck: i64, ct: i64) -> Option<(*const [*const u8; 0], Fam)> {
    let set = ck_is_set(ck);
    let list = ck_is_list(ck);
    let (s, l, c): (*const [*const u8; 0], *const [*const u8; 0], *const [*const u8; 0]) = match ct {
        CT_INT => (&raw const VT_S_INT, &raw const VT_L_INT, &raw const VT_C_INT),
        CT_BOOL => (&raw const VT_S_BOOL, &raw const VT_L_BOOL, &raw const VT_C_BOOL),
        CT_STRING => (&raw const VT_S_STRING, &raw const VT_L_STRING, &raw const VT_C_STRING),
        CT_BINARY => (&raw const VT_S_BINARY, &raw const VT_L_BINARY, &raw const VT_C_BINARY),
        CT_FLOAT => (&raw const VT_S_FLOAT, &raw const VT_L_FLOAT, &raw const VT_C_FLOAT),
        CT_DOUBLE => (&raw const VT_S_DOUBLE, &raw const VT_L_DOUBLE, &raw const VT_C_DOUBLE),
        CT_TIMESTAMP => (&raw const VT_S_TIMESTAMP, &raw const VT_L_TIMESTAMP, &raw const VT_C_TIMESTAMP),
        CT_DECIMAL => (&raw const VT_S_DECIMAL, &raw const VT_L_DECIMAL, &raw const VT_C_DECIMAL),
        CT_UUID => (&raw const VT_S_UUID, &raw const VT_L_UUID, &raw const VT_C_UUID),
        CT_OBJECT_ID => (&raw const VT_S_OBJECT_ID, &raw const VT_L_OBJECT_ID, &raw const VT_C_OBJECT_ID),
        CT_MIXED => (&raw const VT_S_MIXED, &raw const VT_L_MIXED, &raw const VT_C_MIXED),
        _ => return None,
    };
    Some(if set {
        (s, Fam::Coll)
    } else if list {
        (l, Fam::Coll)
    } else {
        (c, Fam::Prop)
    })
}

// --- LinkChain ---------------------------------------------------------------

/// # Safety
///
/// `lc` points to a live `LinkChain` and `off` is one of its `TableRef` fields.
unsafe fn lc_table(lc: *const u8, off: usize) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(lc, off)
    }
}
fn lc_cols(lc: *const u8) -> *const CxxVec<ECK_SIZE> {
    lc.wrapping_add(LCH_COLS).cast()
}

/// `create_subexpr<T>(col_key)`
///
/// # Safety
///
/// `lc` points to a live `LinkChain`; `vt` and `fam` as for [`new_columns`].
pub(crate) unsafe fn create_subexpr(lc: *const u8, vt: *const [*const u8; 0], fam: Fam, ck: i64) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        new_columns(vt, fam, ck, lc_table(lc, LCH_BASE), lc_cols(lc), rd(lc, LCH_CMP))
    }
}

fn expression_cmp_type_to_str(t: u16) -> &'static [u8] {
    if (t >> 8) & 1 != 0 {
        match t as u8 {
            0 => return b"ANY",
            1 => return b"ALL",
            2 => return b"NONE",
            _ => {}
        }
    }
    b""
}

/// `std::unique_ptr<Subexpr> LinkChain::column(const std::string&, bool has_path)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `LinkChain` and `col` to a live
/// `ExtendedColumnKey`.
#[export_name = "_ZN5realm9LinkChain6columnERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEb"]
pub unsafe extern "C-unwind" fn link_chain_column(ret: *mut *mut u8, this: *mut u8, col: *const u8, has_path: u32) -> *mut *mut u8 {
    // SAFETY: the caller's contract; the casts follow the column type the key names.
    unsafe {
        let has_path = has_path as u8 != 0;
        let cur = lc_table(this, LCH_CURRENT);
        let ck = table_get_column_key(crate::query_expression::const_table_ref_arrow((&raw const cur).cast()), sd_of(col));
        if ck == L::ColKey_null_value {
            *ret = core::ptr::null_mut();
            return ret;
        }
        let ct = ck_type(ck);
        if ck_is_dictionary(ck) {
            *ret = create_subexpr(this, &raw const VT_DICTIONARY, Fam::Dict, ck);
            return ret;
        }
        if ct == CT_LINK {
            link_chain_add(&mut *this.cast(), ck);
            *ret = create_subexpr(this, &raw const VT_LINK, Fam::Link, ck);
            return ret;
        }
        if !ck_is_set(ck) && !ck_is_list(ck) {
            // Having a path implies a collection
            let cmp: u16 = rd(this, LCH_CMP);
            if (cmp >> 8) & 1 != 0 && !has_path {
                let cols = &*lc_cols(this);
                let mut has_list = false;
                for i in 0..cols.len() {
                    let lk: i64 = rd(cols.begin, i * ECK_SIZE);
                    if ck_is_collection(lk) || ck_type(lk) == CT_BACKLINK {
                        has_list = true;
                        break;
                    }
                }
                if !has_list {
                    throw_fmt(QErr::Query, c"The keypath following '%1' must contain a list", || {
                        [p_sv(expression_cmp_type_to_str(cmp))]
                    });
                }
            }
        }
        match columns_class(ck, ct) {
            Some((vt, fam)) => {
                *ret = create_subexpr(this, vt, fam, ck);
                ret
            }
            None => unreachable(2172),
        }
    }
}

/// `std::unique_ptr<Subexpr> LinkChain::subquery(Query subquery)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `LinkChain` and `subquery` to a
/// live `Query`.
#[export_name = "_ZN5realm9LinkChain8subqueryENS_5QueryE"]
pub unsafe extern "C-unwind" fn link_chain_subquery(ret: *mut *mut u8, this: *mut u8, subquery: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // Columns<Link>(col_key, m_base_table, m_link_cols).link_map()
        let mut lmb = Proto([0; 0x700]);
        let lm = lmb.0.as_mut_ptr();
        fresh_link_map(lm, lc_table(this, LCH_BASE), lc_cols(this));
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard is made once the link map is constructed.
                unsafe { link_map_destroy(self.0) }
            }
        }
        let _lg = G(lm);
        let g = NewGuard::new(SQC_SIZE);
        let p = g.p;
        wr(p, 0, vt16(&raw const VT_SUB_QUERY_COUNT));
        crate::query::q::query_copy_c1(p.add(SQC_QUERY), subquery);
        struct Qg(*mut u8);
        impl Drop for Qg {
            fn drop(&mut self) {
                // SAFETY: the guard is made once the query is constructed.
                unsafe { crate::query::q::query_d1(self.0) }
            }
        }
        let qg = Qg(p.add(SQC_QUERY));
        link_map_copy_c1(p.add(SQC_LM), lm);
        core::mem::forget(qg);
        wr::<u8>(p, SQC_INIT, 0);
        *ret = g.release();
        ret
    }
}

/// `link_chain.get_backlink_count<Int>().clone()`: the link columns are
/// moved out of the chain.
///
/// # Safety
///
/// `lc` points to a live `LinkChain`.
pub(crate) unsafe fn backlink_count_clone(lc: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut cols = CxxVec::<ECK_SIZE>::new();
        core::ptr::swap(&mut cols, lc.add(LCH_COLS) as *mut CxxVec<ECK_SIZE>);
        struct Cols(CxxVec<ECK_SIZE>);
        impl Drop for Cols {
            fn drop(&mut self) {
                // SAFETY: the vector owns the copied keys.
                unsafe { super::nodes::eck_vec_destroy((&raw mut self.0).cast()) }
            }
        }
        let cols = Cols(cols);
        let mut b = Proto([0; 0x700]);
        let p = b.0.as_mut_ptr();
        wr(p, 0, vt16(&raw const VT_BACKLINK_COUNT));
        fresh_link_map(p.add(BLC_LM), lc_table(lc, LCH_BASE), &cols.0);
        let _g = ProtoGuard(p, true);
        let r = s_clone(p);
        drop(_g);
        drop(cols);
        r
    }
}

// --- PostOpNode --------------------------------------------------------------

/// `UnaryOp(const UnaryOp&)` into `make_unique`'s storage (vptr +
/// `unique_ptr<Subexpr>`): the storage is allocated first, then the operand
/// at `src` is cloned into it.
///
/// # Safety
///
/// `vt` is the vtable of the unary operator class `src` points to (live).
unsafe fn new_unary_copy(vt: *const [*const u8; 0], src: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(UO_SIZE);
        let e = s_clone(src);
        wr(g.p, 0, vt16(vt));
        wr(g.p, UO_EXPR, e);
        g.release()
    }
}
/// `Op(this->clone()).clone()`: the temporary's operand is cloned again.
///
/// # Safety
///
/// `vt` is a unary operator vtable and `s` points to a live `Subexpr`.
unsafe fn unary_of_clone(vt: *const [*const u8; 0], s: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract; the clone is deleted by its guard if the build throws.
    unsafe {
        let tmp = s_clone(s);
        struct E(*mut u8);
        impl Drop for E {
            fn drop(&mut self) {
                // SAFETY: the guard owns the cloned expression.
                unsafe { s_delete(self.0) }
            }
        }
        let _t = E(tmp);
        new_unary_copy(vt, tmp)
    }
}

/// `Value<TypeOfValue>(tv).clone()`
fn type_of_value_clone(attributes: i64) -> *mut u8 {
    let m = Mixed { m_type: (T_TYPE_OF_VALUE + 1) as u32, _pad: 0, w: [attributes as u64, 0] };
    // SAFETY: `m` is a plain `Mixed`; the new `Value` is retagged as a
    // `Value<TypeOfValue>`, which has the same layout.
    unsafe {
        let p = new_value_mixed(&m);
        wr(p, 0, vt16(&raw const VT_VALUE_TYPE_OF_VALUE));
        p
    }
}

const POST_OP_SIZE: u32 = 0;
const POST_OP_TYPE: u32 = 1;
const TOV_OBJECT_LINK: i64 = 0x0800;

/// `std::unique_ptr<Subexpr> PostOpNode::visit(ParserDriver*, Subexpr* subexpr)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `PostOpNode` and `subexpr` to a
/// live `Subexpr`.
#[export_name = "_ZN5realm12query_parser10PostOpNode5visitEPNS0_12ParserDriverEPNS_7SubexprE"]
pub unsafe extern "C-unwind" fn post_op_node_visit(ret: *mut *mut u8, this: *mut u8, _drv: *mut u8, subexpr: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let sub = &raw const TI_SUBEXPR;
        let op_type: u32 = rd(this, PO_TYPE);
        if op_type == POST_OP_SIZE {
            let s = dyn_cast_hint(subexpr, sub, &raw const TI_COLUMNS_LINK, 0);
            if !s.is_null() {
                // count().clone(): the temporary LinkCount(m_link_map), cloned.
                let mut b = Proto([0; 0x700]);
                let p = b.0.as_mut_ptr();
                let lm = p.add(LC_LM);
                link_map_copy_c1(lm, s.add(CL_LM));
                wr(p, 0, vt16(&raw const VT_LINK_COUNT));
                let _g = ProtoGuard(p, true);
                wr::<i64>(p, LC_COL, L::ColKey_null_value);
                if crate::query_expression::lm_nb_hops(lm) > 1 {
                    // m_column_key = m_link_map.pop_last();
                    let keys = &mut *(lm.add(LM_KEYS) as *mut CxxVec<ECK_SIZE>);
                    let last = keys.end.sub(ECK_SIZE);
                    let col: i64 = rd(last, 0);
                    crate::query_engine::strings::eck_destroy(last);
                    keys.end = last;
                    let tables = &mut *(lm.add(crate::query_engine::strings::LM_TABLES) as *mut CxxVec<16>);
                    tables.end = tables.end.sub(16);
                    wr::<i64>(p, LC_COL, col);
                }
                *ret = s_clone(p);
                return ret;
            }
            let s = dyn_cast_hint(subexpr, sub, &raw const TI_COLUMN_LIST_BASE, -2);
            if !s.is_null() {
                // size().clone(): the temporary SizeOperator<int64_t>, cloned.
                let mut tmp = [0u64; 2];
                vf::<unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8>(s, 0)(tmp.as_mut_ptr().cast(), s);
                struct E(*mut u8);
                impl Drop for E {
                    fn drop(&mut self) {
                        // SAFETY: the guard owns the cloned expression.
                        unsafe { s_delete(self.0) }
                    }
                }
                let _t = E(tmp[1] as *mut u8);
                *ret = new_unary_copy(&raw const VT_SIZE_INT, tmp[1] as *const u8);
                return ret;
            }
            let s = dyn_cast_hint(subexpr, sub, &raw const TI_COLUMNS_STRING, 0);
            if !s.is_null() {
                *ret = unary_of_clone(&raw const VT_SIZE_STRING, s);
                return ret;
            }
            let s = dyn_cast_hint(subexpr, sub, &raw const TI_COLUMNS_BINARY, 0);
            if !s.is_null() {
                *ret = unary_of_clone(&raw const VT_SIZE_BINARY, s);
                return ret;
            }
            let s = dyn_cast_hint(subexpr, sub, &raw const TI_COLUMNS_MIXED, 0);
            if !s.is_null() {
                *ret = unary_of_clone(&raw const VT_SIZE_MIXED, s);
                return ret;
            }
        } else if op_type == POST_OP_TYPE {
            let s = dyn_cast_hint(subexpr, sub, &raw const TI_COLUMNS_MIXED, 0);
            if !s.is_null() {
                *ret = unary_of_clone(&raw const VT_TYPE_OF_MIXED, s);
                return ret;
            }
            let s = dyn_cast_hint(subexpr, sub, &raw const TI_COLUMNS_COLLECTION_MIXED, 0);
            if !s.is_null() {
                *ret = unary_of_clone(&raw const VT_TYPE_OF_MIXED, s);
                return ret;
            }
            let s = obj_prop(subexpr);
            if !s.is_null() {
                let ck = opb_column_key(s);
                let mut tv = 0i64;
                crate::query_value::ctor_col_key_c1((&raw mut tv).cast(), &ck);
                *ret = type_of_value_clone(tv);
                return ret;
            }
            if !dyn_cast_hint(subexpr, sub, &raw const TI_COLUMNS_LINK, 0).is_null() {
                let mut tv = 0i64;
                crate::query_value::ctor_attributes_c1((&raw mut tv).cast(), TOV_OBJECT_LINK);
                *ret = type_of_value_clone(tv);
                return ret;
            }
        }

        if !subexpr.is_null() {
            let name = this.add(PO_NAME);
            let t = s_get_type(subexpr);
            throw_fmt(QErr::Query, c"Operation '%1' is not supported on property of type '%2'", || {
                [p_str(name), p_cstr(type_name(t))]
            });
        }
        unreachable(1128)
    }
}

// --- aggregates --------------------------------------------------------------

fn agg_op_type_to_str(t: u32) -> &'static [u8] {
    match t {
        0 => b".@max",
        1 => b".@min",
        2 => b".@sum",
        3 => b".@avg",
        _ => b"",
    }
}

/// `std::unique_ptr<Subexpr> AggrNode::aggregate(Subexpr* subexpr)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `AggrNode` and `subexpr` to a
/// live `Subexpr`.
#[export_name = "_ZN5realm12query_parser8AggrNode9aggregateEPNS_7SubexprE"]
pub unsafe extern "C-unwind" fn aggr_node_aggregate(ret: *mut *mut u8, this: *mut u8, subexpr: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t: u32 = rd(this, LA_TYPE);
        let mut agg: *mut u8 = core::ptr::null_mut();
        type Agg = unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8) -> *mut *mut u8;
        let list_prop = dyn_cast_hint(subexpr, &raw const TI_SUBEXPR, &raw const TI_COLUMN_LIST_BASE, -2);
        if !list_prop.is_null() {
            // ColumnListBase: size 0, get_element_length 8, max 0x10, min 0x18, sum 0x20, avg 0x28
            if t < 4 {
                vf::<Agg>(list_prop, 0x10 + 8 * t as usize)(&mut agg, list_prop);
            }
        } else {
            let prop = dyn_cast_hint(subexpr, &raw const TI_SUBEXPR, &raw const TI_SUB_COLUMN_BASE, -2);
            if !prop.is_null() && t < 4 {
                // SubColumnBase: max 0, min 8, sum 0x10, avg 0x18
                vf::<Agg>(prop, 8 * t as usize)(&mut agg, prop);
            }
        }
        if agg.is_null() {
            throw_fmt(QErr::Query, c"Cannot use aggregate '%1' for this type of property", || {
                [p_sv(agg_op_type_to_str(t))]
            });
        }
        *ret = agg;
        ret
    }
}

/// `std::unique_ptr<Subexpr> ListAggrNode::visit(ParserDriver*, DataType)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `ListAggrNode` and `drv` to a
/// live `ParserDriver`.
#[export_name = "_ZN5realm12query_parser12ListAggrNode5visitEPNS0_12ParserDriverENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn list_aggr_node_visit(ret: *mut *mut u8, this: *mut u8, drv: *mut u8, _t: i32) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut subexpr = UPtr::null();
        expr_visit(subexpr.slot(), rd(this, LA_PROP), drv, T_INT);
        aggr_node_aggregate(ret, this, subexpr.0);
        ret
    }
}

/// `link_prop->column<T>(col_key).clone()`: `Columns<Link>::column<T>`
/// builds `SubColumns<T>(Columns<T>(col_key, target_table), link_map)`; the
/// temporary column is copied in (`Columns<T>` has no move constructor) and
/// destroyed when `column()` returns, then the result is cloned and assigned
/// to `*slot` (deleting the previous expression, which `lm` belongs to)
/// before the temporary `SubColumns` goes.
///
/// # Safety
///
/// `slot` is writable, `vt_sc` and `vt_c` are the `SubColumns<C>` and
/// `Columns<C>` vtables, and `lm` points to a live `LinkMap`.
unsafe fn sub_columns<C: ScaCol>(slot: *mut *mut u8, vt_sc: *const [*const u8; 0], vt_c: *const [*const u8; 0], col: i64, lm: *const u8) {
    // SAFETY: the caller's contract; the temporary column is destroyed by its guard.
    unsafe {
        use crate::parser::qe::obj_prop as op;
        let empty = CxxVec::<ECK_SIZE>::new();
        // Columns<T>(col_key, target_table)
        let mut tb = Proto([0; 0x700]);
        let tc = tb.0.as_mut_ptr();
        proto_columns(tc, vt16(vt_c), Fam::Prop, col, lm_target_table(lm), &empty, 0);
        wr::<*const u8>(tc, 8, vt16(vt_c).add(<C as op::Col>::SECONDARY_VPTR));
        let tg = ProtoGuard(tc, true);
        // SubColumns<T>(std::move(column), link_map)
        let mut b = Proto([0; 0x700]);
        let p = b.0.as_mut_ptr();
        op::copy_construct::<C>(p.add(SC_COL), tc, vt16(vt_c));
        struct ColG(*mut u8, bool);
        impl Drop for ColG {
            fn drop(&mut self) {
                if self.1 {
                    // SAFETY: an armed guard points to a constructed column; slot 0 is its complete destructor.
                    unsafe { vf::<unsafe extern "C-unwind" fn(*mut u8)>(self.0, 0)(self.0) }
                }
            }
        }
        let mut cg = ColG(p.add(SC_COL), true);
        link_map_copy_c1(p.add(sc_lm_off::<C>()), lm);
        cg.1 = false;
        wr(p, 0, vt16(vt_sc));
        wr(p, 8, vt16(vt_sc).add(crate::parser::qe::sca::SC_SECONDARY));
        let _g = ProtoGuard(p, true);
        drop(tg);
        let r = s_clone(p);
        let old = core::mem::replace(&mut *slot, r);
        s_delete(old);
    }
}

/// `std::unique_ptr<Subexpr> LinkAggrNode::visit(ParserDriver*, DataType)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `LinkAggrNode` and `drv` to a
/// live `ParserDriver` with its base table set.
#[export_name = "_ZN5realm12query_parser12LinkAggrNode5visitEPNS0_12ParserDriverENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn link_aggr_node_visit(ret: *mut *mut u8, this: *mut u8, drv: *mut u8, _t: i32) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let property: *mut u8 = rd(this, LA_PROP);
        let mut subexpr = UPtr::null();
        expr_visit(subexpr.slot(), property, drv, T_INT);
        let link_prop = dyn_cast_hint(subexpr.0, &raw const TI_SUBEXPR, &raw const TI_COLUMNS_LINK, 0);
        if link_prop.is_null() {
            let t: u32 = rd(this, LA_TYPE);
            let ident = property.add(PR_IDENTIFIER);
            throw_fmt(
                QErr::Query,
                c"Operation '%1' cannot apply to property '%2' because it is not a list",
                || [p_sv(agg_op_type_to_str(t)), p_str(ident)],
            );
        }
        let link_chain = property.add(PR_LINK_CHAIN);
        let name = this.add(LA_NAME);
        {
            // prop_name = drv->translate(link_chain, prop_name);
            let mut tr = LocalString::new();
            parser_driver_translate(tr.ptr(), drv, link_chain, name);
            let tg = StringGuard(tr.ptr());
            crate::serializer::s_move_assign(name, tr.ptr());
            drop(tg);
        }
        let cur = lc_table(link_chain, LCH_CURRENT);
        let col_key = table_get_column_key(crate::query_expression::const_table_ref_arrow((&raw const cur).cast()), sd_of(name));
        let lm = link_prop.add(CL_LM);
        match ck_type(col_key) {
            CT_INT => sub_columns::<EInt>(subexpr.slot(), &raw const VT_SC_INT, &raw const VT_C_INT, col_key, lm),
            CT_FLOAT => sub_columns::<EFloat>(subexpr.slot(), &raw const VT_SC_FLOAT, &raw const VT_C_FLOAT, col_key, lm),
            CT_DOUBLE => sub_columns::<EDouble>(subexpr.slot(), &raw const VT_SC_DOUBLE, &raw const VT_C_DOUBLE, col_key, lm),
            CT_DECIMAL => sub_columns::<EDecimal>(subexpr.slot(), &raw const VT_SC_DECIMAL, &raw const VT_C_DECIMAL, col_key, lm),
            CT_TIMESTAMP => sub_columns::<ETimestamp>(subexpr.slot(), &raw const VT_SC_TIMESTAMP, &raw const VT_C_TIMESTAMP, col_key, lm),
            CT_MIXED => sub_columns::<EMixed>(subexpr.slot(), &raw const VT_SC_MIXED, &raw const VT_C_MIXED, col_key, lm),
            t => throw_fmt(QErr::Query, c"collection aggregate not supported for type '%1'", || {
                [p_cstr(type_name(t as i32))]
            }),
        }
        aggr_node_aggregate(ret, this, subexpr.0);
        ret
    }
}

/// `std::string ParserDriver::translate(const LinkChain&, const std::string& identifier)`
///
/// # Safety
///
/// `ret` is writable for a `std::string`, `this` points to a live
/// `ParserDriver`, `link_chain` to a live `LinkChain` and `identifier` to a
/// live `std::string`.
#[export_name = "_ZN5realm12query_parser12ParserDriver9translateERKNS_9LinkChainERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn parser_driver_translate(ret: *mut u8, this: *mut u8, link_chain: *const u8, identifier: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = s_bytes(identifier);
        crate::parser::keypath_mapping::kpm_translate_link_chain(ret, this.add(D_MAPPING), link_chain, b.len(), b.as_ptr());
        ret
    }
}
