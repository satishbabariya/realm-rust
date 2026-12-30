//! `DescriptorOrderingNode::visit`: SORT / DISTINCT / LIMIT clauses.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use super::cols::{link_chain_add, sd_of, table_get_column_key};
use super::nodes::*;
use super::*;
use crate::libstdcxx::BitVec;
use crate::sort_descriptor::{ColumnKey, ColumnPath, Descriptor, DescriptorOrdering};

const PE_SIZE: usize = L::PathElement_SIZE;
const PE_TYPE: usize = L::PathElement_m_type;
const DN_SORT_DISTINCT: i32 = 1;
const DN_LIMIT_TYPE: i32 = 2;
const ATTR_DICTIONARY: i64 = 1 << 28;

const PATH_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/path.hpp\0");

/// `~LinkChain()`: only its column vector owns anything.
struct LinkChainGuard([u64; 8]);
impl LinkChainGuard {
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LinkChainGuard {
    fn drop(&mut self) {
        // SAFETY: the buffer holds a link chain, which nothing else destroys.
        unsafe { eck_vec_destroy(self.p().add(super::cols::LCH_COLS)) }
    }
}

/// `std::unique_ptr<DescriptorOrdering> DescriptorOrderingNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned pointer, `this` points to a live
/// `DescriptorOrderingNode` and `drv` to a live `ParserDriver` with its base
/// table set.
pub unsafe extern "C-unwind" fn descriptor_ordering_node_visit(ret: *mut *mut u8, this: *mut u8, drv: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract. Each `Local` is armed only once its object is
    // constructed in it (a zeroed vector or link chain counts as constructed).
    unsafe {
        let target = base_table(drv);
        let mut ordering: Option<DescriptorOrdering> = None;
        let orderings = &*(this.add(DO_ORDERINGS) as *const CxxVec<8>);
        for i in 0..orderings.len() {
            let cur: *mut u8 = rd(orderings.begin, i * 8);
            let ordering = ordering.get_or_insert_with(DescriptorOrdering::new);
            let ty: i32 = rd(cur, DN_TYPE);
            if ty == DN_LIMIT_TYPE {
                ordering.append_limit(rd(cur, DN_LIMIT));
                continue;
            }
            let is_distinct = ty == DN_SORT_DISTINCT;
            let mut property_columns: Vec<ColumnPath> = Vec::new();
            let paths = &*(cur.add(DN_COLUMNS) as *const CxxVec<24>);
            for pi in 0..paths.len() {
                let path = &*(paths.begin.add(pi * 24) as *const CxxVec<PE_SIZE>);
                let mut columns: ColumnPath = Vec::new();
                // A zeroed link chain counts as constructed.
                let mut link_chain = LinkChainGuard([0; 8]);
                let lc = link_chain.p();
                wr(lc, super::cols::LCH_CURRENT, target);
                wr(lc, super::cols::LCH_BASE, target);
                let mut col_key: i64 = L::ColKey_null_value;
                let n = path.len();
                for ndx_in_path in 0..n {
                    let pe = path.begin.add(ndx_in_path * PE_SIZE);
                    if rd::<i32>(pe, PE_TYPE) != L::PathElement_Type_key {
                        let mut empty = [0usize; 2];
                        super::cols::util_terminate(c"Assertion failed: is_key()".as_ptr().cast(), PATH_HPP.as_ptr(), 143, &mut empty);
                    }
                    let mut prop_name = LocalString::new();
                    super::cols::parser_driver_translate(prop_name.ptr(), drv, lc, pe);
                    let _pg = StringGuard(prop_name.ptr());
                    // If last column was a dictionary, We will treat the next entry as a key to
                    // the dictionary
                    if col_key != L::ColKey_null_value && col_key & ATTR_DICTIONARY != 0 {
                        let back = columns.last_mut().expect("a dictionary column before its key");
                        back.key = Some(s_bytes(prop_name.ptr()).into());
                    } else {
                        let cur_t: TableRef = rd(lc, super::cols::LCH_CURRENT);
                        col_key = table_get_column_key(crate::query_expression::const_table_ref_arrow((&raw const cur_t).cast()), sd_of(prop_name.ptr()));
                        if col_key == L::ColKey_null_value {
                            let pp = prop_name.ptr();
                            throw_fmt(
                                QErr::Query,
                                c"No property '%1' found on object type '%2' specified in '%3' clause",
                                || {
                                    let cn = crate::table::objects::get_class_name(Table::from_ptr(crate::query_expression::const_table_ref_arrow((&raw const cur_t).cast())));
                                    [
                                        p_str(pp),
                                        p_sv(if cn.data.is_null() { &[][..] } else { core::slice::from_raw_parts(cn.data, cn.size) }),
                                        p_sv(if is_distinct { b"distinct" } else { b"sort" }),
                                    ]
                                },
                            );
                        }
                        columns.push(ColumnKey::new(col_key));
                        if ndx_in_path < n - 1 {
                            link_chain_add(&mut *lc.cast(), col_key);
                        }
                    }
                }
                property_columns.push(columns);
            }

            if is_distinct {
                ordering.append_distinct(property_columns);
            } else {
                let ascending = (*cur.add(DN_ASC).cast::<BitVec>()).to_vec();
                ordering.prepend_sort(Descriptor::sort(property_columns, ascending));
            }
        }
        *ret = ordering.map_or(core::ptr::null_mut(), DescriptorOrdering::into_shared);
        ret
    }
}
