//! Value comparison between objects: `compare_values`,
//! `compare_list_in_mixed`, `compare_dict_in_mixed`, `operator==`.

#![allow(unsafe_op_in_unsafe_fn)]
#![allow(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::collections::{
    as_dictionary, vfn, Guard, VS_GET_ANY, VS_GET_DICTIONARY,
    VS_GET_LIST, VS_SIZE,
};
use super::*;
use crate::db::SharedPtr;
use crate::dictionary::json::DummyParent;
use crate::dictionary::Dictionary;
use super::path::path_element_from_string;
use crate::lst::mixed::LstMixed;
use crate::collection_parent::elem::MixE;
use crate::collection_parent::set_t::Set;
use crate::table_ref::const_table_ref_arrow as const_tref_arrow;
use crate::parser::qe::exports::x1401 as allocator_get_instance_version;

const PE_WORDS: usize = L::PathElement_SIZE / 8;

#[inline]
unsafe fn mcmp(a: &Mixed, b: &Mixed) -> bool {
    crate::mixed::compare(a, b) == 0
}

/// `bool Obj::compare_values(Mixed, Mixed, ColKey, Obj other, StringData col_name) const`
#[export_name = "_ZNK5realm3Obj14compare_valuesENS_5MixedES1_NS_6ColKeyES0_NS_10StringDataE"]
pub unsafe extern "C-unwind" fn compare_values(this: *const Obj, val1: Mixed, val2: Mixed, ck: i64, other: Obj, col_name: StringData) -> bool {
    if val1.m_type == MT_NULL {
        return val2.m_type == MT_NULL;
    }
    if val1.m_type != val2.m_type {
        return false;
    }
    if m_is(&val1, MT_LINK) || m_is(&val1, MT_TYPEDLINK) {
        let o1 = (*this).linked_by(ck, &val1);
        let oc = get_column_key(&other, col_name);
        let o2 = other.linked_by(oc, &val2);
        if table_is_embedded(tref_arrow((&raw const o1.table).cast())) {
            return obj_eq(&o1, &o2);
        }
        let mut p1 = mixed_null();
        get_primary_key(&mut p1, &o1);
        let mut p2 = mixed_null();
        get_primary_key(&mut p2, &o2);
        return mcmp(&p1, &p2);
    }
    if m_is(&val1, MT_LIST) {
        return LstMixed::with_owner(&*this, ck, |l1| {
            let oc = get_column_key(&other, col_name);
            LstMixed::with_owner(&other, oc, |l2| {
                compare_list_in_mixed(this, l1.as_ptr(), l2.as_ptr(), ck, other.clone(), col_name)
            })
        });
    }
    if m_is(&val1, MT_SET) {
        return Set::<MixE>::with_owner(&*this, ck, |s1| {
            let oc = get_column_key(&other, col_name);
            Set::<MixE>::with_owner(&other, oc, |s2| s1.set.collection.is_same_as(&s2.set.collection))
        });
    }
    if m_is(&val1, MT_DICTIONARY) {
        return Dictionary::with_owner(&*this, ck, |d1| {
            let oc = get_column_key(&other, col_name);
            Dictionary::with_owner(&other, oc, |d2| {
                compare_dict_in_mixed(this, d1.as_ptr(), d2.as_ptr(), ck, other.clone(), col_name)
            })
        });
    }
    mcmp(&val1, &val2)
}

/// `coll.get_list(elem)` / `coll.get_dictionary(elem)` through the vtable.
unsafe fn get_nested(coll: *mut u8, slot: usize, elem: *const u8) -> SharedPtr {
    let mut sp = SharedPtr::null();
    let f: unsafe extern "C-unwind" fn(*mut [*mut u8; 2], *const u8, *const u8) = core::mem::transmute(vfn(coll, slot));
    f(&mut sp.0, coll, elem);
    sp
}

/// The nested-collection step shared by the two `compare_*_in_mixed`:
/// `elem` builds the `PathElement` temporary (after the `DummyParent` and
/// the local collection), then the recursive comparison.
unsafe fn compare_nested(
    this: *const Obj,
    val1: *mut u8,
    list: bool,
    m2_ref: usize,
    elem: impl FnOnce(*mut u8),
    elem_is_key: bool,
    ck: i64,
    other: Obj,
    col_name: StringData,
) -> bool {
    let parent = DummyParent::new(other.table_ref(), m2_ref);
    let with_element = |slot: usize, compare: &dyn Fn(*mut u8) -> bool| {
        let mut pe = [0u64; PE_WORDS];
        let pp: *mut u8 = pe.as_mut_ptr().cast();
        elem(pp);
        let _pg = Guard(Some(|| {
            if elem_is_key {
                crate::unicode::std_string_dispose(pp)
            }
        }));
        let nested = get_nested(val1, slot, pp);
        compare(nested.get())
    };
    if list {
        LstMixed::with_parent(parent.as_parent(), 0, |val2| {
            with_element(VS_GET_LIST, &|val1| compare_list_in_mixed(this, val1, val2.as_ptr(), ck, other.clone(), col_name))
        })
    } else {
        Dictionary::with_parent(parent.as_parent(), 0, |val2| {
            with_element(VS_GET_DICTIONARY, &|val1| compare_dict_in_mixed(this, val1, val2.as_ptr(), ck, other.clone(), col_name))
        })
    }
}

unsafe fn coll_size(c: *mut u8) -> usize {
    let f: unsafe extern "C-unwind" fn(*const u8) -> usize = core::mem::transmute(vfn(c, VS_SIZE));
    f(c)
}
unsafe fn coll_get_any(c: *mut u8, i: usize) -> Mixed {
    let mut m = mixed_null();
    let f: unsafe extern "C-unwind" fn(*mut Mixed, *const u8, usize) -> *mut Mixed = core::mem::transmute(vfn(c, VS_GET_ANY));
    f(&mut m, c, i);
    m
}

/// `bool Obj::compare_list_in_mixed(Lst<Mixed>&, Lst<Mixed>&, ColKey, Obj, StringData) const`
#[export_name = "_ZNK5realm3Obj21compare_list_in_mixedERNS_3LstINS_5MixedEEES4_NS_6ColKeyES0_NS_10StringDataE"]
pub unsafe extern "C-unwind" fn compare_list_in_mixed(this: *const Obj, val1: *mut u8, val2: *mut u8, ck: i64, other: Obj, col_name: StringData) -> bool {
    if coll_size(val1) != coll_size(val2) {
        return false;
    }
    let mut i = 0;
    while i < coll_size(val1) {
        let m1 = coll_get_any(val1, i);
        let m2 = coll_get_any(val2, i);
        let ndx = i;
        if m_is(&m1, MT_LIST) && m_is(&m2, MT_LIST) {
            let set = |p: *mut u8| {
                *fld::<u64>(p, 0) = ndx as u64;
                *fld::<i32>(p, L::PathElement_m_type) = 2;
            };
            return compare_nested(this, val1, true, m2.w[0] as usize, set, false, ck, other, col_name);
        } else if m_is(&m1, MT_DICTIONARY) && m_is(&m2, MT_DICTIONARY) {
            let set = |p: *mut u8| {
                *fld::<u64>(p, 0) = ndx as u64;
                *fld::<i32>(p, L::PathElement_m_type) = 2;
            };
            return compare_nested(this, val1, false, m2.w[0] as usize, set, false, ck, other, col_name);
        } else if !compare_values(this, m1, m2, ck, other.clone(), col_name) {
            return false;
        }
        i += 1;
    }
    true
}

/// `bool Obj::compare_dict_in_mixed(Dictionary&, Dictionary&, ColKey, Obj, StringData) const`
#[export_name = "_ZNK5realm3Obj21compare_dict_in_mixedERNS_10DictionaryES2_NS_6ColKeyES0_NS_10StringDataE"]
pub unsafe extern "C-unwind" fn compare_dict_in_mixed(this: *const Obj, val1: *mut u8, val2: *mut u8, ck: i64, other: Obj, col_name: StringData) -> bool {
    let (dict1, dict2) = (Dictionary::from_ptr(val1), Dictionary::from_ptr(val2));
    if dict1.len() != dict2.len() {
        return false;
    }
    let mut i = 0;
    while i < dict1.len() {
        let (k1, m1) = dict1.get_pair(i);
        let (k2, m2) = dict2.get_pair(i);
        if !mcmp(&k1, &k2) {
            return false;
        }
        let key = StringData { data: k1.w[0] as *const u8, size: k1.w[1] as usize };
        if m_is(&m1, MT_LIST) && m_is(&m2, MT_LIST) {
            let set = |p: *mut u8| path_element_from_string(p, key);
            return compare_nested(this, val1, true, m2.w[0] as usize, set, true, ck, other, col_name);
        } else if m_is(&m1, MT_DICTIONARY) && m_is(&m2, MT_DICTIONARY) {
            let set = |p: *mut u8| path_element_from_string(p, key);
            return compare_nested(this, val1, false, m2.w[0] as usize, set, true, ck, other, col_name);
        } else if !compare_values(this, m1, m2, ck, other.clone(), col_name) {
            return false;
        }
        i += 1;
    }
    true
}

/// `bool Obj::operator==(const Obj& other) const`
#[export_name = "_ZNK5realm3ObjeqERKS0_"]
pub unsafe extern "C-unwind" fn obj_eq(this: *const Obj, other: *const Obj) -> bool {
    // for (auto ck : m_table->get_column_keys())
    let t = tarrow(this);
    let ct = TableRef { table: t, version: allocator_get_instance_version(t) };
    let n = *fld::<usize>(const_tref_arrow((&raw const ct).cast()).add(L::Table_m_spec), L::Spec_m_num_public_columns);
    for pos in 0..n {
        let ck = if pos < *fld::<usize>(const_tref_arrow((&raw const ct).cast()).add(L::Table_m_spec), L::Spec_m_num_public_columns) {
            spec_get_key(crate::spec::spec_of(const_tref_arrow((&raw const ct).cast())), pos)
        } else {
            COL_NULL
        };
        let col_name = table_column_name(tarrow(this), ck);
        let o = &*other;
        if !col_has(ck, ATTR_COLLECTION) {
            // compare(get_any(ck), other.get_any(col_name)): arguments right to left
            let oc = get_column_key(other, col_name);
            let mut v2 = mixed_null();
            get_any(&mut v2, other, oc);
            let mut v1 = mixed_null();
            get_any(&mut v1, this, ck);
            if !compare_values(this, v1, v2, ck, o.clone(), col_name) {
                return false;
            }
            continue;
        }
        let mut coll1 = SharedPtr::null();
        super::collections::get_collection_ptr(&mut coll1.0, this, ck);
        let oc = get_column_key(other, col_name);
        let mut coll2 = SharedPtr::null();
        super::collections::get_collection_ptr(&mut coll2.0, other, oc);
        let c1 = coll1.get();
        let c2 = coll2.get();
        let sz = coll_size(c1);
        if coll_size(c2) != sz {
            return false;
        }
        if col_has(ck, ATTR_LIST) || col_has(ck, ATTR_SET) {
            for i in 0..sz {
                let m2 = coll_get_any(c2, i);
                let m1 = coll_get_any(c1, i);
                if !compare_values(this, m1, m2, ck, o.clone(), col_name) {
                    return false;
                }
            }
        }
        if col_has(ck, ATTR_DICTIONARY) {
            let dict1 = Dictionary::from_ptr(as_dictionary(c1));
            let dict2 = Dictionary::from_ptr(as_dictionary(c2));
            for i in 0..sz {
                let (key, value) = dict1.get_pair(i);
                let Some(val2) = dict2.try_get(&key) else { return false };
                if !compare_values(this, value, val2, ck, o.clone(), col_name) {
                    return false;
                }
            }
        }
    }
    true
}
