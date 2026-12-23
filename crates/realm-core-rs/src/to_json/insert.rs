//! `Obj::set_json`, `Dictionary::insert_json<Json>` and
//! `Lst<Mixed>::add_json<Json>`: walk the parsed DOM into a Mixed column.
//!
//! The realm side is all out-of-line calls (`Obj::set<Mixed>`,
//! `set_collection`, `Dictionary::insert`, `insert_collection`,
//! `get_dictionary` / `get_list`, `Lst<Mixed>::insert` / `clear`); what the
//! C++ inlines is mirrored: the `Dictionary(obj, col)` and `Lst<Mixed>(obj,
//! col)` constructors (shared with transaction/replicate.rs), `Lst::size()`,
//! the `PathElement` temporaries (a dictionary key is copied into one) and
//! `j.get<std::string>()`, which is `from_json`'s copy *assignment* into an
//! empty string (so a 16..29-byte value gets a 31-byte buffer).

use super::dom::{destroy, MapIter, J, T_ARRAY, T_BOOLEAN, T_FLOAT, T_INTEGER, T_NULL, T_OBJECT, T_STRING, T_UNSIGNED};
use super::parse::parse;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::serializer::{s_bytes, s_copy_assign};
use crate::transaction::replicate::{
    dictionary_ctor_col, dictionary_finish, lst_mixed_finish, lst_mixed_init, Obj, DICTIONARY_SIZE, LST_MIXED_SIZE,
};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

const COLLECTION_LIST: u32 = 19;
const COLLECTION_DICTIONARY: u32 = 21;

/// `std::pair<Dictionary::Iterator, bool>` (returned through memory).
#[repr(C)]
struct DictInsertResult([u64; L::DictionaryInsertResult_SIZE / 8]);

#[allow(clashing_extern_declarations, improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZN5realm3Obj3setINS_5MixedEEERS0_NS_6ColKeyET_b"]
    fn obj_set_mixed(obj: *mut u8, col: i64, value: Mixed, is_default: bool) -> *mut u8;
    #[link_name = "_ZN5realm3Obj14set_collectionENS_6ColKeyENS_14CollectionTypeE"]
    fn obj_set_collection(obj: *mut u8, col: i64, ty: u32) -> *mut u8;

    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZN5realm10Dictionary6insertENS_5MixedES1_"]
    fn dictionary_insert(this: *mut u8, key: Mixed, value: Mixed) -> DictInsertResult;
    #[link_name = "_ZN5realm10Dictionary17insert_collectionERKNS_11PathElementENS_14CollectionTypeE"]
    fn dictionary_insert_collection(this: *mut u8, path: *const u8, ty: u32);
    #[link_name = "_ZNK5realm10Dictionary8get_listERKNS_11PathElementE"]
    fn dictionary_get_list(ret: *mut [*mut u8; 2], this: *const u8, path: *const u8) -> *mut [*mut u8; 2];
    #[link_name = "_ZNK5realm10Dictionary14get_dictionaryERKNS_11PathElementE"]
    fn dictionary_get_dictionary(ret: *mut [*mut u8; 2], this: *const u8, path: *const u8) -> *mut [*mut u8; 2];

    #[link_name = "_ZN5realm3LstINS_5MixedEED1Ev"]
    fn lst_mixed_d1(this: *mut u8);
    #[link_name = "_ZNK5realm3LstINS_5MixedEE16update_if_neededEv"]
    fn lst_mixed_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZN5realm3LstINS_5MixedEE5clearEv"]
    fn lst_mixed_clear(this: *mut u8);
    #[link_name = "_ZN5realm3LstINS_5MixedEE6insertEmS1_"]
    fn lst_mixed_insert(this: *mut u8, ndx: usize, value: Mixed);
    #[link_name = "_ZN5realm3LstINS_5MixedEE17insert_collectionERKNS_11PathElementENS_14CollectionTypeE"]
    fn lst_mixed_insert_collection(this: *mut u8, path: *const u8, ty: u32);
    #[link_name = "_ZNK5realm3LstINS_5MixedEE8get_listERKNS_11PathElementE"]
    fn lst_mixed_get_list(ret: *mut [*mut u8; 2], this: *const u8, path: *const u8) -> *mut [*mut u8; 2];
    #[link_name = "_ZNK5realm3LstINS_5MixedEE14get_dictionaryERKNS_11PathElementE"]
    fn lst_mixed_get_dictionary(ret: *mut [*mut u8; 2], this: *const u8, path: *const u8) -> *mut [*mut u8; 2];

    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_counted_base_release(ctrl: *mut u8);

    #[link_name = "_ZN5realm15InvalidArgumentC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn invalid_argument_ctor(this: *mut u8, code: i32, len: usize, ptr: *const u8);
}
extern "C" {
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static TYPEINFO_INVALID_ARGUMENT: u8;
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_dtor(this: *mut u8);
}

const TO_JSON_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/to_json.cpp\0");

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

fn mixed(ty: u32, a: u64, b: u64) -> Mixed {
    Mixed { m_type: ty, _pad: 0, w: [a, b] }
}
fn mixed_string(s: &[u8]) -> Mixed {
    mixed(3, s.as_ptr() as u64, s.len() as u64)
}

/// `j.get<std::string>()`: an empty string copy-assigned from the value.
struct StringCopy([u64; 4]);

impl StringCopy {
    /// Built in place; the guard must not move afterwards.
    unsafe fn init(&mut self, j: &J) {
        let p = self.0.as_mut_ptr().cast::<u8>();
        std_string_from_bytes(p, b"");
        s_copy_assign(p, j.str_bytes());
    }
    unsafe fn bytes<'a>(&self) -> &'a [u8] {
        s_bytes(self.0.as_ptr().cast())
    }
}

impl Drop for StringCopy {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.0.as_mut_ptr().cast()) }
    }
}

/// The scalar `Mixed` of a non-container value, with `int64_t` for both
/// integer kinds. `f` gets it while any string copy is alive.
unsafe fn with_scalar(j: &J, f: impl FnOnce(Mixed)) {
    match j.t {
        T_NULL => f(mixed(0, 0, 0)),
        T_STRING => {
            let mut s = StringCopy([0; 4]);
            s.init(j);
            f(mixed_string(s.bytes()));
        }
        T_BOOLEAN => f(mixed(2, (j.v != 0) as u64, 0)),
        T_INTEGER | T_UNSIGNED => f(mixed(1, j.v, 0)),
        T_FLOAT => f(mixed(11, j.v, 0)),
        _ => unreachable!(),
    }
}

/// `REALM_TERMINATE("should never see discarded or binary")`
#[cold]
unsafe fn terminate_discarded(line: i64) -> ! {
    let mut empty = [0usize; 2];
    crate::terminate::terminate(
        b"should never see discarded or binary\0".as_ptr(),
        TO_JSON_CPP.as_ptr(),
        line,
        &mut empty,
    )
}

// ---------------------------------------------------------------------------
// PathElement and shared_ptr temporaries
// ---------------------------------------------------------------------------

/// A `PathElement`: an index, or a key holding a copied `std::string`.
#[repr(C, align(8))]
struct PathElement([u8; L::PathElement_SIZE]);

impl PathElement {
    fn index(ndx: usize) -> PathElement {
        let mut p = PathElement([0; L::PathElement_SIZE]);
        unsafe {
            p.0.as_mut_ptr().add(L::PathElement_int_val).cast::<i64>().write(ndx as i64);
            p.set_type(L::PathElement_Type_index);
        }
        p
    }
    /// `PathElement(const std::string&)`: built in place, must not move.
    unsafe fn init_key(&mut self, k: &[u8]) {
        std_string_from_bytes(self.0.as_mut_ptr().add(L::PathElement_string_val), k);
        self.set_type(L::PathElement_Type_key);
    }
    unsafe fn set_type(&mut self, t: i32) {
        self.0.as_mut_ptr().add(L::PathElement_m_type).cast::<i32>().write(t);
    }
    fn ptr(&self) -> *const u8 {
        self.0.as_ptr()
    }
}

impl Drop for PathElement {
    fn drop(&mut self) {
        unsafe {
            let p = self.0.as_mut_ptr();
            if *p.add(L::PathElement_m_type).cast::<i32>() == L::PathElement_Type_key {
                std_string_dispose(p.add(L::PathElement_string_val));
            }
        }
    }
}

/// A `std::shared_ptr<T>` result: released on drop.
struct SharedPtr([*mut u8; 2]);

impl Drop for SharedPtr {
    fn drop(&mut self) {
        if !self.0[1].is_null() {
            unsafe { sp_counted_base_release(self.0[1]) }
        }
    }
}

// ---------------------------------------------------------------------------
// Dictionary::insert_json / Lst<Mixed>::add_json
// ---------------------------------------------------------------------------

/// `template <class T> void Dictionary::insert_json(const std::string& key,
/// const T& value)`
unsafe fn dictionary_insert_json(dict: *mut u8, key: &[u8], j: &J) {
    match j.t {
        T_OBJECT => {
            {
                let mut pe = PathElement::index(0);
                pe.init_key(key);
                dictionary_insert_collection(dict, pe.ptr(), COLLECTION_DICTIONARY);
            }
            let mut sp = SharedPtr([core::ptr::null_mut(); 2]);
            {
                let mut pe = PathElement::index(0);
                pe.init_key(key);
                dictionary_get_dictionary(&mut sp.0, dict, pe.ptr());
            }
            for (k, v) in MapIter::new(j.map()) {
                dictionary_insert_json(sp.0[0], s_bytes(k), &*v);
            }
        }
        T_ARRAY => {
            {
                let mut pe = PathElement::index(0);
                pe.init_key(key);
                dictionary_insert_collection(dict, pe.ptr(), COLLECTION_LIST);
            }
            let mut sp = SharedPtr([core::ptr::null_mut(); 2]);
            {
                let mut pe = PathElement::index(0);
                pe.init_key(key);
                dictionary_get_list(&mut sp.0, dict, pe.ptr());
            }
            let a = &*j.arr();
            let mut p = a.b;
            while p != a.e {
                lst_add_json(sp.0[0], &*p);
                p = p.add(1);
            }
        }
        T_NULL | T_STRING | T_BOOLEAN | T_INTEGER | T_UNSIGNED | T_FLOAT => with_scalar(j, |m| {
            let _ = dictionary_insert(dict, mixed_string(key), m);
        }),
        _ => terminate_discarded(134),
    }
}

/// `Lst<Mixed>::size()`
unsafe fn lst_size(l: *const u8) -> usize {
    if lst_mixed_update_if_needed(l) != L::UpdateStatus_Detached {
        let tree = *l.add(L::LstMixed_m_tree).cast::<*const u8>();
        *tree.add(L::BPlusTreeBase_m_size).cast::<usize>()
    } else {
        0
    }
}

/// `template <class T> void Lst<Mixed>::add_json(const T& value)`
unsafe fn lst_add_json(list: *mut u8, j: &J) {
    let sz = lst_size(list);
    match j.t {
        T_OBJECT => {
            lst_mixed_insert_collection(list, PathElement::index(sz).ptr(), COLLECTION_DICTIONARY);
            let mut sp = SharedPtr([core::ptr::null_mut(); 2]);
            lst_mixed_get_dictionary(&mut sp.0, list, PathElement::index(sz).ptr());
            for (k, v) in MapIter::new(j.map()) {
                dictionary_insert_json(sp.0[0], s_bytes(k), &*v);
            }
        }
        T_ARRAY => {
            lst_mixed_insert_collection(list, PathElement::index(sz).ptr(), COLLECTION_LIST);
            let mut sp = SharedPtr([core::ptr::null_mut(); 2]);
            lst_mixed_get_list(&mut sp.0, list, PathElement::index(sz).ptr());
            let a = &*j.arr();
            let mut p = a.b;
            while p != a.e {
                lst_add_json(sp.0[0], &*p);
                p = p.add(1);
            }
        }
        T_NULL | T_STRING | T_BOOLEAN | T_INTEGER | T_UNSIGNED | T_FLOAT => {
            with_scalar(j, |m| lst_mixed_insert(list, sz, m))
        }
        _ => terminate_discarded(178),
    }
}

// ---------------------------------------------------------------------------
// Obj::set_json
// ---------------------------------------------------------------------------

/// The parsed document, destroyed (`~basic_json`) when `set_json` returns
/// or unwinds.
struct Doc(J);

impl Drop for Doc {
    fn drop(&mut self) {
        unsafe { destroy(self.0) }
    }
}

/// A C++ collection local, destroyed by its `D1` once constructed.
#[repr(C, align(8))]
struct Local<const N: usize> {
    buf: [u8; N],
    dtor: Option<unsafe extern "C-unwind" fn(*mut u8)>,
}

impl<const N: usize> Local<N> {
    fn new() -> Self {
        Local { buf: [0; N], dtor: None }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr()
    }
}

impl<const N: usize> Drop for Local<N> {
    fn drop(&mut self) {
        if let Some(d) = self.dtor {
            unsafe { d(self.buf.as_mut_ptr()) }
        }
    }
}

#[cold]
unsafe fn throw_illegal_json() -> ! {
    let pe = crate::cxx::PendingException::new(L::InvalidArgument_SIZE);
    let msg = b"Illegal json";
    invalid_argument_ctor(pe.ptr(), L::ErrorCodes_MalformedJson, msg.len(), msg.as_ptr());
    pe.throw(&raw const TYPEINFO_INVALID_ARGUMENT, invalid_argument_dtor)
}

/// `Obj& Obj::set_json(ColKey col_key, StringData json)`
#[export_name = "_ZN5realm3Obj8set_jsonENS_6ColKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn obj_set_json(this: *mut u8, col: i64, json: StringData) -> *mut u8 {
    let input: &[u8] = if json.size == 0 { &[] } else { core::slice::from_raw_parts(json.data, json.size) };
    let mut doc = Doc(J::NULL);
    parse(input, &mut doc.0);
    let j = doc.0;
    let obj = &*this.cast::<Obj>();
    match j.t {
        T_NULL | T_STRING | T_BOOLEAN | T_INTEGER | T_UNSIGNED | T_FLOAT => with_scalar(&j, |m| {
            obj_set_mixed(this, col, m, false);
        }),
        T_OBJECT => {
            obj_set_collection(this, col, COLLECTION_DICTIONARY);
            unsafe extern "C-unwind" fn d1(p: *mut u8) {
                dictionary_d1(p)
            }
            let mut dict = Local::<DICTIONARY_SIZE>::new();
            dictionary_ctor_col(dict.ptr(), col, 1);
            dict.dtor = Some(d1);
            dictionary_finish(dict.ptr(), obj, col);
            for (k, v) in MapIter::new(j.map()) {
                dictionary_insert_json(dict.ptr(), s_bytes(k), &*v);
            }
        }
        T_ARRAY => {
            obj_set_collection(this, col, COLLECTION_LIST);
            unsafe extern "C-unwind" fn d1(p: *mut u8) {
                lst_mixed_d1(p)
            }
            let mut list = Local::<LST_MIXED_SIZE>::new();
            lst_mixed_init(list.ptr(), col);
            list.dtor = Some(d1);
            lst_mixed_finish(list.ptr(), obj, col);
            lst_mixed_clear(list.ptr());
            let a = &*j.arr();
            let mut p = a.b;
            while p != a.e {
                lst_add_json(list.ptr(), &*p);
                p = p.add(1);
            }
        }
        _ => throw_illegal_json(),
    }
    this
}
