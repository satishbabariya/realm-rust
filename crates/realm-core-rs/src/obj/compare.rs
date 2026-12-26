//! Value comparison between objects: `compare_values`,
//! `compare_list_in_mixed`, `compare_dict_in_mixed`, `operator==`.

use super::collections::{
    as_dictionary, dummy_parent_c1, vfn, DictionaryBuf, Guard, LstMixedBuf, SetBuf, VS_GET_ANY, VS_GET_DICTIONARY,
    VS_GET_LIST, VS_SIZE,
};
use super::*;
use crate::db::SharedPtr;
use crate::dictionary::nested::{ctor_parent, lst_ctor_parent, path_element_from_string};
use crate::link_translator as lt;
use crate::table_ref::const_table_ref_arrow as const_tref_arrow;

const SET_OBJ: usize = 0x38;
const SET_COL: usize = 0x90;
const PE_WORDS: usize = L::PathElement_SIZE / 8;
const DP_WORDS: usize = L::DummyParent_SIZE / 8;

// ABI-identical redeclarations of symbols other modules declare with other
// pointee types.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm18CollectionBaseImplINS_7SetBaseEE9set_ownerERKNS_3ObjENS_6ColKeyE"]
    fn cbi_set_set_owner(this: *mut u8, obj: *const Obj, col: i64);
    #[link_name = "_ZN5realm9Allocator20get_instance_versionEv"]
    fn allocator_get_instance_version(alloc: *const u8) -> u64;
}

#[inline]
unsafe fn mcmp(a: &Mixed, b: &Mixed) -> bool {
    crate::mixed::compare(a, b) == 0
}

/// `Set<Mixed> s(obj, col)` into `s` (armed).
unsafe fn set_mixed_at(s: &mut SetBuf, obj: *const Obj, col: i64) {
    super::collections::set_mixed_c1(s.ptr(), col, 1);
    s.armed = true;
    cbi_set_set_owner(s.ptr(), obj, col);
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
        let o1 = linked_object(this, ck, &val1);
        let oc = get_column_key(&other, col_name);
        let o2 = linked_object(&other, oc, &val2);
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
        let mut l1 = LstMixedBuf::new();
        super::collections::lst_mixed_c1(l1.ptr(), this, ck);
        l1.armed = true;
        let oc = get_column_key(&other, col_name);
        let mut l2 = LstMixedBuf::new();
        super::collections::lst_mixed_c1(l2.ptr(), &other, oc);
        l2.armed = true;
        return compare_list_in_mixed(this, l1.ptr(), l2.ptr(), ck, other, col_name);
    }
    if m_is(&val1, MT_SET) {
        let mut s1 = SetBuf::new(&raw const lt::SET_MIXED_VTABLE);
        set_mixed_at(&mut s1, this, ck);
        let oc = get_column_key(&other, col_name);
        let mut s2 = SetBuf::new(&raw const lt::SET_MIXED_VTABLE);
        set_mixed_at(&mut s2, &other, oc);
        // CollectionBase::operator==: table, owner key, column
        let (a, b) = (s1.ptr(), s2.ptr());
        return *fld::<*const u8>(a, SET_OBJ) == *fld::<*const u8>(b, SET_OBJ)
            && *fld::<u64>(a, SET_OBJ + 8) == *fld::<u64>(b, SET_OBJ + 8)
            && *fld::<i64>(a, SET_OBJ + 16) == *fld::<i64>(b, SET_OBJ + 16)
            && *fld::<i64>(a, SET_COL) == *fld::<i64>(b, SET_COL);
    }
    if m_is(&val1, MT_DICTIONARY) {
        let mut d1 = DictionaryBuf::new();
        super::collections::dictionary_c1(d1.ptr(), this, ck);
        d1.armed = true;
        let oc = get_column_key(&other, col_name);
        let mut d2 = DictionaryBuf::new();
        super::collections::dictionary_c1(d2.ptr(), &other, oc);
        d2.armed = true;
        return compare_dict_in_mixed(this, d1.ptr(), d2.ptr(), ck, other, col_name);
    }
    mcmp(&val1, &val2)
}

/// A `DummyParent(other.get_table(), ref)` on the stack.
struct Dummy([u64; DP_WORDS], bool);
impl Dummy {
    unsafe fn new(t: TableRef, r: usize) -> Self {
        let mut d = Dummy([0; DP_WORDS], false);
        dummy_parent_c1(d.0.as_mut_ptr().cast(), t.table, t.version, r);
        d.1 = true;
        d
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for Dummy {
    fn drop(&mut self) {
        if self.1 {
            unsafe { lt::collection_parent_d2(self.ptr()) }
        }
    }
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
    let mut parent = Dummy::new(other.table, m2_ref);
    if list {
        let mut l = LstMixedBuf::new();
        lst_ctor_parent(l.ptr(), parent.ptr(), 0);
        l.armed = true;
        let mut pe = [0u64; PE_WORDS];
        let pp: *mut u8 = pe.as_mut_ptr().cast();
        elem(pp);
        let _pg = Guard(Some(|| {
            if elem_is_key {
                crate::unicode::std_string_dispose(pp)
            }
        }));
        let sp = get_nested(val1, VS_GET_LIST, pp);
        let r = compare_list_in_mixed(this, sp.get(), l.ptr(), ck, other, col_name);
        drop(sp);
        r
    } else {
        let mut d = DictionaryBuf::new();
        ctor_parent(d.ptr(), parent.ptr(), 0);
        d.armed = true;
        let mut pe = [0u64; PE_WORDS];
        let pp: *mut u8 = pe.as_mut_ptr().cast();
        elem(pp);
        let _pg = Guard(Some(|| {
            if elem_is_key {
                crate::unicode::std_string_dispose(pp)
            }
        }));
        let sp = get_nested(val1, VS_GET_DICTIONARY, pp);
        let r = compare_dict_in_mixed(this, sp.get(), d.ptr(), ck, other, col_name);
        drop(sp);
        r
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
        } else if !compare_values(this, m1, m2, ck, other, col_name) {
            return false;
        }
        i += 1;
    }
    true
}

/// `bool Obj::compare_dict_in_mixed(Dictionary&, Dictionary&, ColKey, Obj, StringData) const`
#[export_name = "_ZNK5realm3Obj21compare_dict_in_mixedERNS_10DictionaryES2_NS_6ColKeyES0_NS_10StringDataE"]
pub unsafe extern "C-unwind" fn compare_dict_in_mixed(this: *const Obj, val1: *mut u8, val2: *mut u8, ck: i64, other: Obj, col_name: StringData) -> bool {
    if crate::dictionary::size(val1) != crate::dictionary::size(val2) {
        return false;
    }
    let mut i = 0;
    while i < crate::dictionary::size(val1) {
        let mut p1 = [mixed_null(); 2];
        crate::dictionary::get_pair(&mut p1, val1, i);
        let mut p2 = [mixed_null(); 2];
        crate::dictionary::get_pair(&mut p2, val2, i);
        let [k1, m1] = p1;
        let [k2, m2] = p2;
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
        } else if !compare_values(this, m1, m2, ck, other, col_name) {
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
            spec_get_key(table_spec(const_tref_arrow((&raw const ct).cast())), pos)
        } else {
            COL_NULL
        };
        let col_name = table_column_name(tarrow(this), ck);
        let o = *other;
        if !col_has(ck, ATTR_COLLECTION) {
            // compare(get_any(ck), other.get_any(col_name)): arguments right to left
            let oc = get_column_key(other, col_name);
            let mut v2 = mixed_null();
            get_any(&mut v2, other, oc);
            let mut v1 = mixed_null();
            get_any(&mut v1, this, ck);
            if !compare_values(this, v1, v2, ck, o, col_name) {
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
                if !compare_values(this, m1, m2, ck, o, col_name) {
                    return false;
                }
            }
        }
        if col_has(ck, ATTR_DICTIONARY) {
            let dict1 = as_dictionary(c1);
            let dict2 = as_dictionary(c2);
            for i in 0..sz {
                let mut kv = [mixed_null(); 2];
                crate::dictionary::get_pair(&mut kv, dict1, i);
                let [key, value] = kv;
                // try_get writes only `engaged = false` on a miss: start from
                // zeroed storage so the disengaged value is fully initialized.
                let mut val2 = core::mem::MaybeUninit::<crate::dictionary::OptMixed>::zeroed();
                crate::dictionary::try_get(val2.as_mut_ptr(), dict2, key);
                let val2 = val2.assume_init();
                if !val2.engaged() {
                    return false;
                }
                if !compare_values(this, value, val2.value(), ck, o, col_name) {
                    return false;
                }
            }
        }
    }
    true
}
