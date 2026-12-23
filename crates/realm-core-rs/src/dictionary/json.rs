//! `Dictionary::to_json` and the empty `CollectionBaseImpl<DictionaryBase>::to_json`.
//! Nested collections are printed through a stack `DummyParent` that hands
//! out the nested ref.

use super::nested::{ctor_parent, lst_ctor_parent, lst_mixed_d1, print_mixed_cb, LST_SIZE};
use super::*;
use crate::to_string::{ostream_insert, Ostream};

/// `util::FunctionRef<void(const Mixed&)>` by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FunctionRef {
    pub(crate) obj: *mut u8,
    pub(crate) call: *const u8,
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm5Mixed7to_jsonERSoNS_14JSONOutputModeE"]
    fn mixed_to_json(this: *const Mixed, out: *mut Ostream, mode: i32);
    #[link_name = "_ZNK5realm3LstINS_5MixedEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKS1_EEE"]
    fn lst_mixed_to_json(l: *const u8, out: *mut Ostream, mode: i32, f: FunctionRef);
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_c1(this: *mut u8, t: TableRef, mem: MemRef, key: i64, row_ndx: usize);
}

extern "C" {
    fn realm_rs_dict_vt_dummy_parent() -> *const u8;
}

const DP_SIZE: usize = L::DummyParent_SIZE;
const DP_OBJ: usize = L::DummyParent_m_obj;
const DP_REF: usize = L::DummyParent_m_ref;
const _: () = assert!(DP_SIZE == 104 && DP_OBJ == 32 && DP_REF == 96);

/// `DummyParent parent(table, ref)` in a stack buffer.
pub(crate) struct DummyParent([u64; DP_SIZE / 8]);
impl DummyParent {
    pub(crate) unsafe fn new(t: TableRef, r: usize) -> Self {
        let mut d = DummyParent([0; DP_SIZE / 8]);
        let p = d.ptr();
        wr(p, 0, realm_rs_dict_vt_dummy_parent().add(0x10));
        obj_c1(p.add(DP_OBJ), t, MemRef { addr: core::ptr::null_mut(), r#ref: 0 }, -1, 0);
        wr(p, DP_REF, r);
        d
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for DummyParent {
    fn drop(&mut self) {
        unsafe { collection_parent_d2(self.ptr()) }
    }
}

/// `void CollectionBaseImpl<DictionaryBase>::to_json(...) const` (empty).
#[export_name = "_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
pub extern "C" fn cbi_to_json(_this: *const u8, _out: *mut Ostream, _mode: i32, _f: FunctionRef) {}

/// `void Dictionary::to_json(std::ostream&, JSONOutputMode, util::FunctionRef<void(const Mixed&)>) const`
#[export_name = "_ZNK5realm10Dictionary7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
pub unsafe extern "C-unwind" fn to_json(this: *mut u8, out: *mut Ostream, mode: i32, f: FunctionRef) {
    let put = |s: &[u8]| {
        ostream_insert(out, s.as_ptr(), s.len() as isize);
    };
    if mode == L::JSONOutputMode_xjson_plus {
        put(b"{ \"$dictionary\": ");
    }
    put(b"{");
    let sz = size(this);
    for i in 0..sz {
        if i > 0 {
            put(b",");
        }
        let k = do_get_key(this, i);
        print_mixed_cb(out, (&k as *const Mixed).cast());
        put(b":");
        let val = do_get(this, i);
        if m_is(&val, T_TYPED_LINK) {
            let call: unsafe extern "C-unwind" fn(*mut u8, *const Mixed) = core::mem::transmute(f.call);
            call(f.obj, &val);
        } else if m_is(&val, T_DICTIONARY) {
            let mut parent = DummyParent::new(get_table(this), val.w[0] as usize);
            let mut d = [0u64; SIZE / 8];
            let dp = d.as_mut_ptr().cast::<u8>();
            ctor_parent(dp, parent.ptr(), 0);
            struct D(*mut u8);
            impl Drop for D {
                fn drop(&mut self) {
                    unsafe { d2(self.0) }
                }
            }
            let g = D(dp);
            to_json(dp, out, mode, f);
            drop(g);
            drop(parent);
        } else if m_is(&val, T_LIST) {
            let mut parent = DummyParent::new(get_table(this), val.w[0] as usize);
            let mut l = [0u64; LST_SIZE / 8];
            let lp = l.as_mut_ptr().cast::<u8>();
            lst_ctor_parent(lp, parent.ptr(), 0);
            struct Lg(*mut u8);
            impl Drop for Lg {
                fn drop(&mut self) {
                    unsafe { lst_mixed_d1(self.0) }
                }
            }
            let g = Lg(lp);
            lst_mixed_to_json(lp, out, mode, f);
            drop(g);
            drop(parent);
        } else {
            mixed_to_json(&val, out, mode);
        }
    }
    put(b"}");
    if mode == L::JSONOutputMode_xjson_plus {
        put(b"}");
    }
}
