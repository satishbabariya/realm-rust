//! Key paths: `PathNode`, `ParserDriver::column` / `backlink`,
//! `PropertyNode` and `SubqueryNode`.


use crate::table::Table;
use super::cmp::*;
use super::cols::*;
use super::nodes::*;
use super::*;
use crate::array_string_short::StringData;
use crate::parser::query_bison::{path_add_element, path_push, pe_copy, pe_destroy, pe_move, PeTemp};
use crate::parser::qe::sub::*;
use crate::query_engine::strings::{eck_destroy, ECK_INDEX, ECK_SIZE};
use crate::query_expression::NewGuard;
use crate::query_engine::std_string_from_bytes;
use crate::serializer::{s_assign, s_len};
use crate::collection_parent::ostream_path_element;
use crate::table::columns::get_opposite_column as table_get_opposite_column;
use crate::table::columns::get_opposite_table as table_get_opposite_table;

const PE_SIZE: usize = L::PathElement_SIZE;
const PE_TYPE: usize = L::PathElement_m_type;
const PE_KEY: i32 = L::PathElement_Type_key;
const PE_INDEX: i32 = L::PathElement_Type_index;
const PE_ALL: i32 = L::PathElement_Type_all;

extern "C" {
    #[link_name = "_ZTIN5realm7ColumnsINS_10DictionaryEEE"]
    static TI_COLUMNS_DICTIONARY: u8;
    #[link_name = "_ZTIN5realm7ColumnsINS_3LstINS_5MixedEEEEE"]
    static TI_COLUMNS_LST_MIXED: u8;
    #[link_name = "_ZTVN5realm20ColumnDictionaryKeysE"]
    static VT_COLUMN_DICTIONARY_KEYS: [*const u8; 0];
}
/// # Safety
///
/// `pe` points to a live `PathElement`.
#[inline]
unsafe fn pe_type(pe: *const u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(pe, PE_TYPE)
    }
}
/// # Safety
///
/// `pe` points to a live `PathElement`.
#[inline]
unsafe fn pe_is_key(pe: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        pe_type(pe) == PE_KEY
    }
}
/// # Safety
///
/// `t` refers to a table that is still alive (its accessor may be stale:
/// the arrow throws then).
#[inline]
unsafe fn arrow(t: &TableRef) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        crate::query_expression::const_table_ref_arrow(core::ptr::from_ref(t).cast()).cast_mut()
    }
}
/// # Safety
///
/// As for [`arrow`].
unsafe fn class_name(t: &TableRef) -> StringData {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        crate::table::objects::get_class_name(Table::from_ptr(arrow(t)))
    }
}
/// `Printable(StringData)`.
///
/// # Safety
///
/// `s` is null or refers to `size` bytes that are live until the
/// `Printable` is used.
unsafe fn p_sd(s: StringData) -> Printable {
    if s.data.is_null() {
        p_sv(b"")
    } else {
        // SAFETY: the caller's contract.
        p_sv(unsafe { core::slice::from_raw_parts(s.data, s.size) })
    }
}
fn sd(b: &[u8]) -> StringData {
    StringData { data: b.as_ptr(), size: b.len() }
}

/// # Safety
///
/// `os` points to a live `std::ostream` and `obj` to a live `PathElement`.
unsafe extern "C-unwind" fn printable_path_element_fun(os: *mut u8, obj: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ostream_path_element(os, obj);
    }
}
/// `Printable(const PathElement&)`: a stream callback.
///
/// # Safety
///
/// `pe` points to a `PathElement` that is live until the `Printable` is used.
unsafe fn p_path_element(pe: *const u8) -> Printable {
    // SAFETY: writes the three words of a callback `Printable`, the layout `L` records.
    unsafe {
        let mut p = [0u64; 3];
        let pp = p.as_mut_ptr().cast::<u8>();
        wr::<i32>(pp, L::Printable_m_type, L::Printable_Type_Callback);
        wr::<*const u8>(pp, L::Printable_m_callback_data, pe);
        wr::<*const u8>(pp, L::Printable_m_callback_fn, printable_path_element_fun as *const u8);
        core::mem::transmute::<[u64; 3], Printable>(p)
    }
}

/// `PathElement::operator=(const PathElement&)` onto an existing element.
///
/// # Safety
///
/// `dst` and `src` point to live `PathElement`s.
pub(crate) unsafe fn pe_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let st = pe_type(src);
        if pe_is_key(dst) {
            if st == PE_KEY {
                s_assign(dst, s_bytes(src));
                return;
            }
            pe_destroy(dst);
        } else if st == PE_KEY {
            pe_copy(dst, src);
            return;
        }
        wr::<i64>(dst, 0, rd(src, 0));
        wr::<i32>(dst, PE_TYPE, st);
    }
}

/// A local `std::vector<PathElement>`.
struct PathVec(CxxVec<PE_SIZE>);
impl Drop for PathVec {
    fn drop(&mut self) {
        // SAFETY: the vector holds live `PathElement`s it owns.
        unsafe { crate::parser::query_bison::path_dispose((&raw mut self.0).cast()) }
    }
}

// --- LinkChain helpers ---------------------------------------------------------

/// # Safety
///
/// `lc` points to a live `LinkChain`; the returned borrow is the only
/// reference to its columns while it lives.
unsafe fn lc_cols<'a>(lc: *mut u8) -> &'a mut CxxVec<ECK_SIZE> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        &mut *(lc.add(LCH_COLS) as *mut CxxVec<ECK_SIZE>)
    }
}
/// # Safety
///
/// `lc` points to a live `LinkChain`.
unsafe fn lc_current(lc: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(lc, LCH_CURRENT)
    }
}

/// `LinkChain(table, type)` into raw storage.
///
/// # Safety
///
/// `lc` points to 0x40 writable bytes that hold no live `LinkChain`.
unsafe fn lc_init(lc: *mut u8, t: TableRef, cmp: u16) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(lc, 0, 0x40);
        wr(lc, LCH_CURRENT, t);
        wr(lc, LCH_BASE, t);
        wr::<u16>(lc, LCH_CMP, cmp);
    }
}
/// # Safety
///
/// `lc` points to a live `LinkChain`, not used again.
unsafe fn lc_destroy(lc: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        eck_vec_destroy(lc.add(LCH_COLS));
    }
}
/// A `LinkChain` local (or return slot) destroyed on drop unless released.
struct LcGuard(*mut u8, bool);
impl Drop for LcGuard {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: an armed guard points to a constructed `LinkChain`.
            unsafe { lc_destroy(self.0) }
        }
    }
}
#[repr(C, align(8))]
struct LcBuf([u8; 0x40]);

/// `LinkChain::operator=(LinkChain&&)`
///
/// # Safety
///
/// `dst` and `src` point to two distinct live `LinkChain`s.
unsafe fn lc_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller's contract; the old columns are destroyed after the swap, as the C++ move does.
    unsafe {
        let old = core::mem::replace(lc_cols(dst), core::mem::replace(lc_cols(src), CxxVec::new()));
        let mut old = old;
        eck_vec_destroy((&raw mut old).cast());
        core::ptr::copy_nonoverlapping(src.add(LCH_CURRENT), dst.add(LCH_CURRENT), 0x40 - LCH_CURRENT);
    }
}

/// `bool LinkChain::link(std::string col_name)`: the argument is a copy,
/// destroyed (by the caller) after the call.
///
/// # Safety
///
/// `lc` points to a live `LinkChain` whose current table is live.
unsafe fn lc_link_name(lc: *mut u8, name: &[u8]) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut copy = LocalString::new();
        std_string_from_bytes(copy.ptr(), name);
        let _g = StringGuard(copy.ptr());
        let cur = lc_current(lc);
        let ck = table_get_column_key(arrow(&cur), sd(s_bytes(copy.ptr())));
        if ck != L::ColKey_null_value {
            return link_chain_add(&mut *lc.cast(), ck);
        }
        false
    }
}

/// `bool LinkChain::index(PathElement index)`
///
/// # Safety
///
/// `lc` points to a live `LinkChain` and `index` to a live `PathElement`.
unsafe fn lc_index(lc: *mut u8, index: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cols = lc_cols(lc);
        if cols.len() != 0 {
            let back = cols.end.sub(ECK_SIZE);
            if pe_type(back.add(ECK_INDEX)) == PE_ALL {
                let t = pe_type(index);
                if t == PE_ALL {
                    return true;
                }
                let last_col: i64 = rd(back, 0);
                if t == PE_INDEX && ck_is_list(last_col) {
                    pe_assign(back.add(ECK_INDEX), index);
                    return true;
                }
                if t == PE_KEY && ck_is_dictionary(last_col) {
                    pe_assign(back.add(ECK_INDEX), index);
                    return true;
                }
            }
        }
        false
    }
}

/// `void LinkChain::pop_back()`
///
/// # Safety
///
/// `lc` points to a live `LinkChain` with at least one column.
unsafe fn lc_pop_back(lc: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cols = lc_cols(lc);
        let last = cols.end.sub(ECK_SIZE);
        eck_destroy(last);
        cols.end = last;
        let mut t: TableRef = rd(lc, LCH_BASE);
        wr(lc, LCH_CURRENT, t);
        let n = cols.len();
        for i in 0..n {
            let col: i64 = rd(cols.begin, i * ECK_SIZE);
            t = table_get_opposite_table(Table::from_ptr(arrow(&t)), col);
            wr(lc, LCH_CURRENT, t);
        }
    }
}

/// `TableRef Group::get_table(StringData)` (inline).
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn group_get_table_by_name(g: *mut u8, name: &[u8]) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if !rd::<bool>(g, L::Group_m_attached) {
            crate::serializer::throw_stale_accessor();
        }
        let t = crate::group::do_get_table_by_name(g, name.as_ptr(), name.len());
        TableRef { table: t, version: if t.is_null() { 0 } else { crate::table::allocator_get_instance_version(t) } }
    }
}

// --- PathNode ------------------------------------------------------------------

/// `void PathNode::resolve_arg(ParserDriver* drv)`
///
/// # Safety
///
/// `this` points to a live `PathNode` and `drv` to a live `ParserDriver`.
#[export_name = "_ZN5realm12query_parser8PathNode11resolve_argEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn path_node_resolve_arg(this: *mut u8, drv: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let arg = this.add(PN_ARG);
        if s_len(arg) == 0 {
            return;
        }
        let elems = &*(this.add(PN_ELEMS) as *const CxxVec<PE_SIZE>);
        if elems.len() != 0 {
            throw_lit(QErr::Query, b"Key path argument cannot be mixed with other elements");
        }
        let mut arg_str = LocalString::new();
        get_arg_for_key_path(arg_str.ptr(), drv, arg);
        let _g = StringGuard(arg_str.ptr());
        let mut path = s_ptr(arg_str.ptr()) as *const u8;
        loop {
            // find_chr(path, '.'): the dot or the terminating NUL
            let mut p = path;
            while *p != 0 && *p != b'.' {
                p = p.add(1);
            }
            let elem = core::slice::from_raw_parts(path, p as usize - path as usize);
            let mut pe = PeTemp::uninit();
            pe.set_string(elem);
            path_add_element(this, pe.p());
            pe.destroy();
            path = p;
            let c = *path;
            path = path.add(1);
            if c != b'.' {
                break;
            }
        }
    }
}

/// `LinkChain PathNode::visit(ParserDriver*, util::Optional<ExpressionComparisonType>)`
///
/// # Safety
///
/// `ret` is 0x40 writable bytes for the returned `LinkChain`, `this` points
/// to a live `PathNode` and `drv` to a live `ParserDriver` with its base table set.
#[export_name = "_ZN5realm12query_parser8PathNode5visitEPNS0_12ParserDriverESt8optionalINS_24ExpressionComparisonTypeEE"]
pub unsafe extern "C-unwind" fn path_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8, comp_type: u16) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lc_init(ret, base_table(drv), comp_type);
        let mut g = LcGuard(ret, true);
        let elems = &*(this.add(PN_ELEMS) as *const CxxVec<PE_SIZE>);
        let mut cur = elems.begin;
        wr(this, PN_CUR, cur);
        while cur != elems.end {
            let mut next = false;
            if pe_is_key(cur) {
                let mut pe = LocalString::new();
                parser_driver_translate(pe.ptr(), drv, ret, cur);
                let _pg = StringGuard(pe.ptr());
                let b = s_bytes(pe.ptr());
                if b.starts_with(b"@links.") {
                    let pair = &b[7..];
                    let (table_name, column_name) = match pair.iter().position(|&c| c == b'.') {
                        Some(d) => (&pair[..d], &pair[d + 1..]),
                        None => (pair, pair),
                    };
                    parser_driver_backlink(drv, ret, table_name.len(), table_name.as_ptr(), column_name.len(), column_name.as_ptr());
                    next = true;
                } else if b == b"@values" {
                    let cols = lc_cols(ret);
                    let ck: i64 = rd(cols.end.sub(ECK_SIZE), 0);
                    if !ck_is_dictionary(ck) {
                        throw_lit(QErr::Query, b"@values only allowed on dictionaries");
                    }
                    next = true;
                } else if b.is_empty() {
                    // this element has been removed, this happens in subqueries
                    next = true;
                } else if lc_link_name(ret, b) {
                    // Check if it is a link
                    next = true;
                } else {
                    // The next identifier being a property on the linked to object takes precedence
                    let t = lc_current(ret);
                    if table_get_column_key(arrow(&t), sd(b)) != L::ColKey_null_value {
                        break;
                    }
                }
            }
            if !next && !lc_index(ret, cur) {
                break;
            }
            cur = cur.add(PE_SIZE);
            wr(this, PN_CUR, cur);
        }
        g.1 = false;
        ret
    }
}

// --- ParserDriver::column / backlink -------------------------------------------

/// `SubexprPtr ParserDriver::column(LinkChain& link_chain, PathNode* path)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `ParserDriver`, `lc` to a live
/// `LinkChain` and `path` to a live `Path`.
#[export_name = "_ZN5realm12query_parser12ParserDriver6columnERNS_9LinkChainEPNS0_8PathNodeE"]
pub unsafe extern "C-unwind" fn parser_driver_column(ret: *mut *mut u8, this: *mut u8, lc: *mut u8, path: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let at_end = |p: *mut u8| -> bool { rd::<*mut u8>(p, PN_CUR) == rd::<*mut u8>(p, PN_ELEMS + 8) };
        if at_end(path) {
            // This is a link property. We can optimize by using Columns<Link>.
            // However Columns<Link> does not handle @keys and indexes
            let cols = lc_cols(lc);
            let back = cols.end.sub(ECK_SIZE);
            if pe_type(back.add(ECK_INDEX)) == PE_ALL {
                *ret = super::cols::create_subexpr(lc, &raw const VT_LINK, Fam::Link, rd(back, 0));
                return ret;
            }
            lc_pop_back(lc);
            let cur: *mut u8 = rd(path, PN_CUR);
            wr(path, PN_CUR, cur.sub(2 * PE_SIZE));
        }
        // next_identifier()
        let cur: *mut u8 = rd(path, PN_CUR);
        wr(path, PN_CUR, cur.add(PE_SIZE));
        let mut identifier = LocalString::new();
        let ib = s_bytes(cur);
        crate::parser::keypath_mapping::kpm_translate_link_chain(identifier.ptr(), this.add(D_MAPPING), lc, ib.len(), ib.as_ptr());
        let _ig = StringGuard(identifier.ptr());
        let mut col = core::ptr::null_mut();
        link_chain_column(&mut col, lc, identifier.ptr(), !at_end(path) as u32);
        if !col.is_null() {
            *ret = col;
            return ret;
        }
        let cur_t = lc_current(lc);
        let ip = identifier.ptr();
        throw_fmt(QErr::Query, c"'%1' has no property '%2'", || [p_sd(class_name(&cur_t)), p_str(ip)]);
    }
}

/// `void ParserDriver::backlink(LinkChain&, std::string_view raw_table_name, std::string_view raw_column_name)`
///
/// # Safety
///
/// `this` points to a live `ParserDriver` and `lc` to a live `LinkChain`;
/// the two names point to `t_len` and `c_len` readable bytes.
#[export_name = "_ZN5realm12query_parser12ParserDriver8backlinkERNS_9LinkChainESt17basic_string_viewIcSt11char_traitsIcEES7_"]
pub unsafe extern "C-unwind" fn parser_driver_backlink(
    this: *mut u8,
    lc: *mut u8,
    t_len: usize,
    t_ptr: *const u8,
    c_len: usize,
    c_ptr: *const u8,
) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mapping = this.add(D_MAPPING);
        let mut table_name = LocalString::new();
        crate::parser::keypath_mapping::kpm_translate_table_name(table_name.ptr(), mapping, t_len, t_ptr);
        let _tg = StringGuard(table_name.ptr());
        let bt = base_table(this);
        let grp = crate::table::columns::get_parent_group(Table::from_ptr(arrow(&bt)));
        let origin_table = group_get_table_by_name(grp, s_bytes(table_name.ptr()));
        let mut column_name = LocalString::new();
        std_string_from_bytes(column_name.ptr(), core::slice::from_raw_parts(c_ptr, c_len));
        let _cg = StringGuard(column_name.ptr());
        let mut origin_column = L::ColKey_null_value;
        if crate::table_ref::const_table_ref_bool((&raw const origin_table).cast()) {
            let mut t = LocalString::new();
            let cb = s_bytes(column_name.ptr());
            crate::parser::keypath_mapping::kpm_translate(
                t.ptr(),
                mapping,
                origin_table.table,
                origin_table.version,
                cb.len(),
                cb.as_ptr(),
            );
            let tg = StringGuard(t.ptr());
            crate::serializer::s_move_assign(column_name.ptr(), t.ptr());
            drop(tg);
            origin_column = table_get_column_key(arrow(&origin_table), sd_of(column_name.ptr()));
        }
        if origin_column == L::ColKey_null_value {
            // Group::table_name_to_class_name(table_name)
            let tn = s_bytes(table_name.ptr());
            let origin_table_name = if tn.starts_with(b"class_") { &tn[6..] } else { tn };
            let cur = lc_current(lc);
            let current_table_name = class_name(&cur);
            let cn = column_name.ptr();
            throw_fmt(QErr::Query, c"No property '%1' found in type '%2' which links to type '%3'", || {
                [p_str(cn), p_sv(origin_table_name), p_sd(current_table_name)]
            });
        }
        // link_chain.backlink(*origin_table, origin_column)
        let backlink_col_key = table_get_opposite_column(Table::from_ptr(crate::table_ref::table_ref_deref((&raw const origin_table).cast())), origin_column);
        link_chain_add(&mut *lc.cast(), backlink_col_key);
    }
}

// --- PropertyNode ----------------------------------------------------------------

/// `bool is_length_suffix(const std::string& s)`
fn is_length_suffix(s: &[u8]) -> bool {
    s.len() == 6 && s.eq_ignore_ascii_case(b"length")
}

/// `std::unique_ptr<Subexpr> PropertyNode::visit(ParserDriver* drv, DataType)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `PropertyNode` and `drv` to a
/// live `ParserDriver` with its base table set.
#[export_name = "_ZN5realm12query_parser12PropertyNode5visitEPNS0_12ParserDriverENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn property_node_visit(ret: *mut *mut u8, this: *mut u8, drv: *mut u8, _t: i32) -> *mut *mut u8 {
    // SAFETY: the caller's contract; the casts follow the node and expression types the parser builds.
    unsafe {
        let path: *mut u8 = rd(this, PR_PATH);
        let comp_type: u16 = rd(this, PR_COMP);
        let identifier = this.add(PR_IDENTIFIER);
        let at_end = |p: *mut u8| -> bool { rd::<*mut u8>(p, PN_CUR) == rd::<*mut u8>(p, PN_ELEMS + 8) };
        path_node_resolve_arg(path, drv);
        {
            let elems = &mut *(path.add(PN_ELEMS) as *mut CxxVec<PE_SIZE>);
            let back = elems.end.sub(PE_SIZE);
            if pe_is_key(back) && s_bytes(back) == b"@links" {
                s_assign(identifier, b"@links");
                // This is a backlink aggregate query
                pe_destroy(back);
                elems.end = back;
                let mut lcb = LcBuf([0; 0x40]);
                let lc = lcb.0.as_mut_ptr();
                path_node_visit(lc, path, drv, comp_type);
                let _lg = LcGuard(lc, true);
                *ret = backlink_count_clone(lc);
                return ret;
            }
        }
        {
            let mut lcb = LcBuf([0; 0x40]);
            let lc = lcb.0.as_mut_ptr();
            path_node_visit(lc, path, drv, comp_type);
            let _lg = LcGuard(lc, true);
            lc_move_assign(this.add(PR_LINK_CHAIN), lc);
        }
        if !at_end(path) {
            let cur: *mut u8 = rd(path, PN_CUR);
            if !pe_is_key(cur) {
                throw_fmt(QErr::Query, c"[%1] not expected", || [p_path_element(cur)]);
            }
            s_assign(identifier, s_bytes(cur));
        }
        let mut subexpr = UPtr::null();
        parser_driver_column(subexpr.slot(), drv, this.add(PR_LINK_CHAIN), path);

        let mut indexes = PathVec(CxxVec::new());
        while !at_end(path) {
            let cur: *mut u8 = rd(path, PN_CUR);
            wr(path, PN_CUR, cur.add(PE_SIZE));
            path_push((&raw mut indexes.0).cast(), |e| pe_move(e, cur));
        }

        if indexes.0.len() != 0 {
            let mut ok = false;
            let first = indexes.0.begin;
            let n = indexes.0.len();
            if n > 1 && s_get_type(subexpr.0) != T_MIXED {
                throw_lit(QErr::Query, b"Only Property of type 'any' can have nested collections");
            }
            let sub = &raw const TI_SUBEXPR;
            let mixed = dyn_cast_hint(subexpr.0, sub, &raw const super::cols::TI_COLUMNS_MIXED, 0);
            if !mixed.is_null() {
                ok = true;
                // Columns<Mixed>::path(indexes)
                for i in 0..n {
                    let elem = first.add(i * PE_SIZE);
                    if pe_type(elem) == PE_ALL {
                        wr::<u8>(mixed, crate::parser::qe::obj_prop::CM_UNARY_KEYS, 0);
                    }
                    path_push(mixed.add(crate::parser::qe::obj_prop::CM_PATH), |e| pe_copy(e, elem));
                }
            } else {
                let dict = dyn_cast_hint(subexpr.0, sub, &raw const TI_COLUMNS_DICTIONARY, 0);
                if !dict.is_null() {
                    if pe_is_key(first) {
                        ok = true;
                        let mut trailing = LocalString::new();
                        std_string_from_bytes(trailing.ptr(), s_bytes(first));
                        let _tg = StringGuard(trailing.ptr());
                        let tb = s_bytes(trailing.ptr());
                        if tb == b"@values" {
                        } else if tb == b"@keys" {
                            let keys = new_column_dictionary_keys(dict);
                            let old = core::mem::replace(&mut subexpr.0, keys);
                            s_delete(old);
                        } else {
                            crate::query_expression::dictionary::columns_dictionary_init_path(dict, first, first.add(n * PE_SIZE));
                        }
                    } else if pe_type(first) == PE_ALL {
                        ok = true;
                        crate::query_expression::dictionary::columns_dictionary_init_path(dict, first, first.add(n * PE_SIZE));
                    }
                } else {
                    let coll = dyn_cast_hint(subexpr.0, sub, &raw const TI_COLUMNS_LST_MIXED, 0);
                    if !coll.is_null() {
                        // Columns<Lst<Mixed>>::indexes(indexes)
                        if crate::query_expression::columns::columns_collection_index(coll, first) {
                            for i in 0..n {
                                let elem = first.add(i * PE_SIZE);
                                path_push(coll.add(crate::parser::qe::coll::LM_PATH), |e| pe_copy(e, elem));
                            }
                            ok = true;
                        }
                    } else {
                        let coll = dyn_cast_hint(subexpr.0, sub, &raw const TI_COLUMN_LIST_BASE, -2);
                        if !coll.is_null() && n == 1 {
                            ok = vf::<unsafe extern "C-unwind" fn(*mut u8, *const u8) -> bool>(coll, 0x30)(coll, first);
                        }
                    }
                }
            }

            if !ok {
                let link_chain = this.add(PR_LINK_CHAIN);
                if pe_is_key(first) {
                    let mut trailing = LocalString::new();
                    std_string_from_bytes(trailing.ptr(), s_bytes(first));
                    let _tg = StringGuard(trailing.ptr());
                    let post_op: *mut u8 = rd(this, PR_POST_OP);
                    if post_op.is_null() && is_length_suffix(s_bytes(trailing.ptr())) {
                        // If 'length' is the operator, the last id in the path must be the name
                        // of a list property
                        let elems = &mut *(path.add(PN_ELEMS) as *mut CxxVec<PE_SIZE>);
                        let back = elems.end.sub(PE_SIZE);
                        pe_destroy(back);
                        elems.end = back;
                        let prop = elems.end.sub(PE_SIZE);
                        let mut sub2 = UPtr::null();
                        {
                            let mut lcb = LcBuf([0; 0x40]);
                            let lc = lcb.0.as_mut_ptr();
                            path_node_visit(lc, path, drv, comp_type);
                            let _lg = LcGuard(lc, true);
                            link_chain_column(sub2.slot(), lc, prop, 0);
                        }
                        let list = dyn_cast_hint(sub2.0, sub, &raw const TI_COLUMN_LIST_BASE, -2);
                        if !list.is_null() {
                            let mut length_expr: *mut u8 = core::ptr::null_mut();
                            vf::<unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8) -> *mut *mut u8>(list, 8)(&mut length_expr, list);
                            if !length_expr.is_null() {
                                *ret = length_expr;
                                return ret;
                            }
                        }
                    }
                    let cur = lc_current(link_chain);
                    let tp = trailing.ptr();
                    throw_fmt(QErr::Query, c"Property '%1.%2' has no property '%3'", || {
                        [p_sd(class_name(&cur)), p_str(identifier), p_str(tp)]
                    });
                } else {
                    let cur = lc_current(link_chain);
                    throw_fmt(QErr::Query, c"Property '%1.%2' does not support index '%3'", || {
                        [p_sd(class_name(&cur)), p_str(identifier), p_path_element(first)]
                    });
                }
            }
        }
        let post_op: *mut u8 = rd(this, PR_POST_OP);
        if !post_op.is_null() {
            super::cols::post_op_node_visit(ret, post_op, drv, subexpr.0);
            drop(indexes);
            return ret;
        }
        drop(indexes);
        *ret = subexpr.take();
        ret
    }
}

/// `std::make_unique<ColumnDictionaryKeys>(dict)`
///
/// # Safety
///
/// `dict` points to a live `Columns<Dictionary>`.
unsafe fn new_column_dictionary_keys(dict: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract; the allocation is guarded until it is filled.
    unsafe {
        use crate::query_expression::columns::{CC_COL, CC_LM};
        let size = L::ColumnDictionaryKeys_SIZE;
        let g = NewGuard::new(size);
        core::ptr::write_bytes(g.p, 0, size);
        wr(g.p, 0, (&raw const VT_COLUMN_DICTIONARY_KEYS).cast::<u8>().add(16));
        let key_type: i32 = rd(dict, L::ColumnsDictionary_m_key_type);
        wr::<i32>(g.p, L::ColumnDictionaryKeys_m_key_type, key_type);
        wr::<i64>(g.p, L::ColumnDictionaryKeys_m_column_key, rd(dict, CC_COL));
        crate::query_expression::link_map_copy_c1(g.p.add(L::ColumnDictionaryKeys_m_link_map), dict.add(CC_LM));
        let ct = s_get_comparison_type(dict);
        wr::<u16>(g.p, L::ColumnDictionaryKeys_m_comparison_type, ct);
        if key_type != T_STRING {
            // REALM_ASSERT(m_key_type == type_String)
            const QE_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/query_expression.hpp\0");
            let mut empty = [0usize; 2];
            util_terminate(c"Assertion failed: m_key_type == type_String".as_ptr().cast(), QE_HPP.as_ptr(), 3460, &mut empty);
        }
        g.release()
    }
}

// --- SubqueryNode ----------------------------------------------------------------

/// `std::unique_ptr<Subexpr> SubqueryNode::visit(ParserDriver* drv, DataType)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `SubqueryNode` and `drv` to a
/// live `ParserDriver` with its base table set.
#[export_name = "_ZN5realm12query_parser12SubqueryNode5visitEPNS0_12ParserDriverENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn subquery_node_visit(ret: *mut *mut u8, this: *mut u8, drv: *mut u8, _t: i32) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let var = this.add(SQ_VAR);
        let vb = s_bytes(var);
        if vb.len() < 2 || vb[0] != b'$' {
            throw_fmt(
                QErr::Syntax,
                c"The subquery variable '%1' is invalid. The variable must start with '$' and cannot be empty; for example '$x'.",
                || [p_str(var)],
            );
        }
        let prop: *mut u8 = rd(this, SQ_PROP);
        let path: *mut u8 = rd(prop, PR_PATH);
        let mut lcb = LcBuf([0; 0x40]);
        let lc = lcb.0.as_mut_ptr();
        path_node_visit(lc, path, drv, rd(prop, PR_COMP));
        let _lg = LcGuard(lc, true);

        let mut identifier = LocalString::new();
        std_string_from_bytes(identifier.ptr(), b"");
        let _ig = StringGuard(identifier.ptr());
        let col_key: i64;
        let cur: *mut u8 = rd(path, PN_CUR);
        let end: *mut u8 = rd(path, PN_ELEMS + 8);
        if cur != end {
            wr(path, PN_CUR, cur.add(PE_SIZE));
            s_assign(identifier.ptr(), s_bytes(cur));
            let t = lc_current(lc);
            col_key = table_get_column_key(arrow(&t), sd_of(identifier.ptr()));
        } else {
            s_assign(identifier.ptr(), s_bytes(end.sub(PE_SIZE)));
            col_key = rd(lc_cols(lc).end.sub(ECK_SIZE), 0);
        }

        let col_type = ck_type(col_key);
        let ip = identifier.ptr();
        if ck_is_list(col_key) && col_type != CT_LINK {
            throw_fmt(QErr::Query, c"A subquery can not operate on a list of primitive values (property '%1')", || {
                [p_str(ip)]
            });
        }
        if !(ck_is_list(col_key) || col_type == CT_BACKLINK) {
            throw_fmt(QErr::Query, c"A subquery must operate on a list property, but '%1' is type '%2'", || {
                [p_str(ip), p_cstr(type_name(col_type as i32))]
            });
        }

        let previous_table: TableRef = rd(drv, D_BASE_TABLE);
        let cur_t = lc_current(lc);
        wr(drv, D_BASE_TABLE, cur_t);
        let did_add = {
            let mut empty = LocalString::new();
            std_string_from_bytes(empty.ptr(), b"");
            let _eg = StringGuard(empty.ptr());
            crate::parser::keypath_mapping::kpm_add_mapping(drv.add(D_MAPPING), cur_t.table, cur_t.version, var, empty.ptr())
        };
        if !did_add {
            throw_fmt(
                QErr::Query,
                c"Unable to create a subquery expression with variable '%1' since an identical variable already exists in this context",
                || [p_str(var)],
            );
        }
        let mut sub = QueryObj::new();
        let sq: *mut u8 = rd(this, SQ_QUERY);
        vf::<unsafe extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8>(sq, VS_QUERY_VISIT)(sub.p(), sq, drv);
        sub.arm();
        let bt: TableRef = rd(drv, D_BASE_TABLE);
        crate::parser::keypath_mapping::kpm_remove_mapping(drv.add(D_MAPPING), bt.table, bt.version, var);
        wr(drv, D_BASE_TABLE, previous_table);

        // return lc.subquery(sub): the Query is passed by value.
        let mut arg = QueryObj::new();
        crate::query::q::query_copy_c1(arg.p(), sub.p());
        arg.arm();
        link_chain_subquery(ret, lc, arg.p());
        arg.destroy();
        sub.destroy();
        ret
    }
}
