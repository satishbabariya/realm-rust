//! `DescriptorOrderingNode::visit`: SORT / DISTINCT / LIMIT clauses.

use super::cols::{link_chain_add, sd_of, table_get_column_key};
use super::nodes::*;
use super::*;
use crate::parser::query_bison::PeTemp;
use crate::sort_descriptor::{bv_copy, vveck_copy, vveck_destroy, vveck_push_back_copy, veck_destroy, veck_emplace_back};

const ECK_SIZE: usize = L::ExtendedColumnKey_SIZE;
const ECK_INDEX: usize = L::ExtendedColumnKey_m_index;
const PE_SIZE: usize = L::PathElement_SIZE;
const PE_TYPE: usize = L::PathElement_m_type;
const DN_SORT_DISTINCT: i32 = 1;
const DN_LIMIT_TYPE: i32 = 2;
const ATTR_DICTIONARY: i64 = 1 << 28;

const PATH_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/path.hpp\0");

extern "C" {
    #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
    static VT_DESCRIPTOR_ORDERING: [*const u8; 0];
    #[link_name = "_ZTVN5realm18DistinctDescriptorE"]
    static VT_DISTINCT_DESCRIPTOR: [*const u8; 0];
    #[link_name = "_ZTVN5realm15LimitDescriptorE"]
    static VT_LIMIT_DESCRIPTOR: [*const u8; 0];
}
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm18DescriptorOrdering11append_sortENS_14SortDescriptorENS1_9MergeModeE"]
    fn ordering_append_sort(o: *mut u8, sort: *mut u8, mode: i32);
    #[link_name = "_ZN5realm18DescriptorOrdering15append_distinctENS_18DistinctDescriptorE"]
    fn ordering_append_distinct(o: *mut u8, d: *mut u8);
    #[link_name = "_ZN5realm18DescriptorOrdering12append_limitENS_15LimitDescriptorE"]
    fn ordering_append_limit(o: *mut u8, d: *mut u8);
    #[link_name = "_ZN5realm14SortDescriptorC1ESt6vectorIS1_INS_17ExtendedColumnKeyESaIS2_EESaIS4_EES1_IbSaIbEE"]
    fn sort_descriptor_ctor(this: *mut u8, cols: *mut u8, asc: *mut u8);
    #[link_name = "_ZN5realm17ColumnsDescriptorC2ESt6vectorIS1_INS_17ExtendedColumnKeyESaIS2_EESaIS4_EE"]
    fn columns_descriptor_ctor(this: *mut u8, cols: *mut u8);
    #[link_name = "_ZN5realm14SortDescriptorD1Ev"]
    fn sort_descriptor_d1(p: *mut u8);
    #[link_name = "_ZN5realm18DistinctDescriptorD1Ev"]
    fn distinct_descriptor_d1(p: *mut u8);
    #[link_name = "_ZN5realm15LimitDescriptorD1Ev"]
    fn limit_descriptor_d1(p: *mut u8);
    #[link_name = "_ZNSt13_Bvector_baseISaIbEE13_M_deallocateEv"]
    fn bv_deallocate(bv: *mut u8);
}

/// A local object destroyed on scope exit by `d` (once armed).
struct Local<const W: usize>([u64; W], unsafe extern "C-unwind" fn(*mut u8), bool);
impl<const W: usize> Local<W> {
    fn new(d: unsafe extern "C-unwind" fn(*mut u8)) -> Self {
        Local([0; W], d, false)
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn arm(&mut self) {
        self.2 = true;
    }
}
impl<const W: usize> Drop for Local<W> {
    fn drop(&mut self) {
        if self.2 {
            unsafe { (self.1)(self.0.as_mut_ptr().cast()) }
        }
    }
}
unsafe extern "C-unwind" fn vveck_d(v: *mut u8) {
    vveck_destroy(v)
}
unsafe extern "C-unwind" fn veck_d(v: *mut u8) {
    veck_destroy(v)
}
unsafe extern "C-unwind" fn bv_d(v: *mut u8) {
    bv_deallocate(v)
}
unsafe extern "C-unwind" fn lc_d(lc: *mut u8) {
    eck_vec_destroy(lc.add(super::cols::LCH_COLS))
}

/// `std::unique_ptr<DescriptorOrdering> DescriptorOrderingNode::visit(ParserDriver* drv)`
#[export_name = "_ZN5realm12query_parser22DescriptorOrderingNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn descriptor_ordering_node_visit(ret: *mut *mut u8, this: *mut u8, drv: *mut u8) -> *mut *mut u8 {
    let target = base_table(drv);
    let mut ordering = UPtr(core::ptr::null_mut());
    let orderings = &*(this.add(DO_ORDERINGS) as *const CxxVec<8>);
    for i in 0..orderings.len() {
        let cur: *mut u8 = rd(orderings.begin, i * 8);
        if ordering.0.is_null() {
            let g = crate::query_expression::NewGuard::new(L::DescriptorOrdering_SIZE);
            wr(g.p, 0, (&raw const VT_DESCRIPTOR_ORDERING).cast::<u8>().add(16));
            core::ptr::write_bytes(g.p.add(8), 0, L::DescriptorOrdering_SIZE - 8);
            ordering.0 = g.release();
        }
        let ty: i32 = rd(cur, DN_TYPE);
        if ty == DN_LIMIT_TYPE {
            let mut lim = Local::<{ L::LimitDescriptor_SIZE / 8 }>::new(limit_descriptor_d1);
            wr(lim.p(), 0, (&raw const VT_LIMIT_DESCRIPTOR).cast::<u8>().add(16));
            wr::<usize>(lim.p(), L::LimitDescriptor_m_limit, rd(cur, DN_LIMIT));
            lim.arm();
            ordering_append_limit(ordering.0, lim.p());
            continue;
        }
        let is_distinct = ty == DN_SORT_DISTINCT;
        let mut property_columns = Local::<3>::new(vveck_d);
        property_columns.arm();
        let paths = &*(cur.add(DN_COLUMNS) as *const CxxVec<24>);
        for pi in 0..paths.len() {
            let path = &*(paths.begin.add(pi * 24) as *const CxxVec<PE_SIZE>);
            let mut columns = Local::<3>::new(veck_d);
            columns.arm();
            let mut link_chain = Local::<8>::new(lc_d);
            let lc = link_chain.p();
            wr(lc, super::cols::LCH_CURRENT, target);
            wr(lc, super::cols::LCH_BASE, target);
            link_chain.arm();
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
                    let cols = &*(columns.p() as *const CxxVec<ECK_SIZE>);
                    let back = cols.end.sub(ECK_SIZE);
                    let mut index = PeTemp::uninit();
                    index.set_string(s_bytes(prop_name.ptr()));
                    super::paths::pe_assign(back.add(ECK_INDEX), index.p());
                    index.destroy();
                } else {
                    let cur_t: TableRef = rd(lc, super::cols::LCH_CURRENT);
                    col_key = table_get_column_key(crate::query_expression::const_table_ref_arrow(&cur_t), sd_of(prop_name.ptr()));
                    if col_key == L::ColKey_null_value {
                        let pp = prop_name.ptr();
                        throw_fmt(
                            QErr::Query,
                            c"No property '%1' found on object type '%2' specified in '%3' clause",
                            || {
                                let cn = crate::table::objects::get_class_name(crate::query_expression::const_table_ref_arrow(&cur_t));
                                [
                                    p_str(pp),
                                    p_sv(if cn.data.is_null() { &[][..] } else { core::slice::from_raw_parts(cn.data, cn.size) }),
                                    p_sv(if is_distinct { b"distinct" } else { b"sort" }),
                                ]
                            },
                        );
                    }
                    veck_emplace_back(columns.p(), col_key, None);
                    if ndx_in_path < n - 1 {
                        link_chain_add(lc, col_key);
                    }
                }
            }
            vveck_push_back_copy(property_columns.p(), columns.p());
        }

        if is_distinct {
            // DistinctDescriptor(property_columns): the by-value parameter is a
            // copy, moved on into ColumnsDescriptor's own parameter.
            let mut p1 = Local::<3>::new(vveck_d);
            vveck_copy(p1.p(), property_columns.p());
            p1.arm();
            let mut p2 = Local::<3>::new(vveck_d);
            core::ptr::copy_nonoverlapping(p1.p(), p2.p(), 24);
            core::ptr::write_bytes(p1.p(), 0, 24);
            p2.arm();
            let mut dd = Local::<{ L::DistinctDescriptor_SIZE / 8 }>::new(distinct_descriptor_d1);
            columns_descriptor_ctor(dd.p(), p2.p());
            wr(dd.p(), 0, (&raw const VT_DISTINCT_DESCRIPTOR).cast::<u8>().add(16));
            dd.arm();
            drop(p2);
            ordering_append_distinct(ordering.0, dd.p());
        } else {
            // SortDescriptor(property_columns, cur_ordering->ascending): the
            // arguments are built right to left.
            let mut asc = Local::<5>::new(bv_d);
            bv_copy(asc.p(), cur.add(DN_ASC));
            asc.arm();
            let mut p1 = Local::<3>::new(vveck_d);
            vveck_copy(p1.p(), property_columns.p());
            p1.arm();
            let mut sd = Local::<{ L::SortDescriptor_SIZE / 8 }>::new(sort_descriptor_d1);
            sort_descriptor_ctor(sd.p(), p1.p(), asc.p());
            sd.arm();
            ordering_append_sort(ordering.0, sd.p(), L::SortDescriptor_MergeMode_prepend);
        }
    }
    *ret = ordering.take();
    ret
}
