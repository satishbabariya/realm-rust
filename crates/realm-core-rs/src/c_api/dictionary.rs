//! `object-store/c_api/dictionary.cpp`: the `realm_dictionary_*` entry points.
//!
//! A `realm_dictionary` is laid out like a `realm_list` (`WrapC`, then the
//! 0x50-byte `object_store::Dictionary`), so the wrapper constructors and
//! the `realm_object` builder are shared with `list.rs`. What differs:
//!
//! * Keys are `realm_value_t`s that must be strings; a nested collection is
//!   addressed by a key `PathElement`, which owns a `std::string`. Its heap
//!   buffer (keys over 15 bytes) is allocated after the wrapper and freed
//!   before the wrapper is freed if the accessor throws, as in the oracle.
//! * `realm_dictionary_get_keys` returns a `realm_results` (`WrapC`, then
//!   the 0x2d0-byte `Results`), copy-constructed from the named `keys`.
//!
//! The wrapper vtables and the `thread_safe_reference` typeinfo are weak
//! references, as in `list.rs`: the other c_api objects that build these
//! wrappers (`object.cpp`, `query.cpp`) still define them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::conversion::{check_value_assignable, from_capi, to_capi, RealmValue, RLM_TYPE_STRING};
use super::list::{
    build_object, coll, construct_wrapper, new_object, CollectionWrapper, NewGuard, StackColl,
    COLLECTION_TYPE_DICTIONARY, COLLECTION_TYPE_LIST, REALM_SP, VT_ADDRESS_POINT, WRAPC_COOKIE,
};
use super::set::{catch_resolve_errors, throw_tsr_mismatch, Ptr};
use super::wrap_err;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::collection_parent::M;
use crate::dictionary::OptMixed;
use crate::obj::Obj;
use crate::object_store::collection::{
    collection_c1_move, collection_get_dictionary, collection_get_list, collection_insert_collection,
    collection_is_valid, collection_size, collection_verify_attached,
};
use crate::object_store::dictionary::{
    dictionary_contains, dictionary_find_any, dictionary_freeze, dictionary_get_keys, dictionary_get_object,
    dictionary_get_pair, dictionary_insert_any, dictionary_insert_embedded, dictionary_remove_all,
    dictionary_try_erase, dictionary_try_get_any, StringMixed,
};
use crate::object_store::results::{results_copy_c1, results_d1, results_move_c1, results_size};
use crate::tokenizer::throw_invalid_argument;
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::mem::{offset_of, size_of, MaybeUninit};

/// `sizeof(Results)`.
const RESULTS_SIZE: usize = 0x2d0;
/// `realm_dictionary::thread_safe_reference`: `realm_thread_safe_reference`
/// (vptr, cookie), then its `ThreadSafeReference` base.
const TSR_BASE: usize = 0x10;
/// `get_property`'s `REALM_TERMINATE` line in `dictionary.cpp`.
const GET_PROPERTY_LINE: i64 = 21;
const DICTIONARY_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/dictionary.cpp\0");
const STRING_KEYS_ONLY: &[u8] = b"Only string keys are supported in dictionaries";

/// `realm_results`: `WrapC`, then the `Results` (which has no vptr).
#[repr(C)]
struct ResultsWrapper {
    vptr: *const u8,
    cookie: u64,
    results: [usize; RESULTS_SIZE / 8],
}
const _: () = assert!(size_of::<ResultsWrapper>() == 0x2e0);
const _: () = assert!(offset_of!(ResultsWrapper, results) == 0x10);

core::arch::global_asm!(
    r#"
    .weak _ZTV10realm_list
    .weak _ZTV16realm_dictionary
    .weak _ZTV13realm_results
    .weak _ZTI27realm_thread_safe_reference
    .weak _ZTIN16realm_dictionary21thread_safe_referenceE
    .section .data.rel.ro.realm_rs_capi_dict_refs,"aw"
    .p2align 3
    .globl realm_rs_capi_dict_refs
    .hidden realm_rs_capi_dict_refs
realm_rs_capi_dict_refs:
    .quad _ZTV10realm_list
    .quad _ZTV16realm_dictionary
    .quad _ZTV13realm_results
    .quad _ZTI27realm_thread_safe_reference
    .quad _ZTIN16realm_dictionary21thread_safe_referenceE
    .text
"#,
    options(att_syntax)
);

/// The data words above, by name.
#[repr(C)]
struct Refs {
    vt_realm_list: *const u8,
    vt_realm_dictionary: *const u8,
    vt_realm_results: *const u8,
    ti_tsr: *const u8,
    ti_dict_tsr: *const u8,
}

extern "C-unwind" {
    static realm_rs_capi_dict_refs: Refs;

    #[link_name = "_ZN5realm19ThreadSafeReference7resolveINS_12object_store10DictionaryEEET_RKSt10shared_ptrINS_5RealmEE"]
    fn tsr_resolve_dictionary(ret: *mut u8, this: *mut u8, realm: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(what: *const u8) -> !;
}

extern "C" {
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}

fn refs() -> &'static Refs {
    // SAFETY: the data words are written once by the linker and never
    // mutated; reading them is a plain load.
    unsafe { &realm_rs_capi_dict_refs }
}

fn to_mixed(m: M) -> Mixed {
    Mixed { m_type: m.m_type, _pad: m._pad, w: m.w }
}

fn to_m(m: Mixed) -> M {
    M { m_type: m.m_type, _pad: m._pad, w: m.w }
}

/// `StringData k{key.string.data, key.string.size}`, whatever the type.
fn key_string(key: &RealmValue) -> StringData {
    // SAFETY: a `realm_value_t` from C is plain bytes; its first two words
    // are the string member of the union (read even when another member is
    // active, as the oracle does).
    let w = unsafe { key.u.assume_init() };
    StringData { data: w[0] as *const u8, size: w[1] as usize }
}

/// `if (key.type != RLM_TYPE_STRING) throw InvalidArgument{...}`, then the key.
fn string_key(key: &RealmValue) -> StringData {
    if key.ty != RLM_TYPE_STRING {
        // SAFETY: throws a C++ exception; the caller is inside `wrap_err`
        // and holds nothing that needs cleaning up yet.
        unsafe { throw_invalid_argument(STRING_KEYS_ONLY) };
    }
    key_string(key)
}

/// A `PathElement(StringData)` temporary: a key holding a `std::string`. A
/// short string points into the element itself, so it is built in place
/// and never moved afterwards; dropping it disposes the string.
#[repr(C)]
struct KeyElement {
    words: [u64; L::PathElement_SIZE / 8],
}
impl KeyElement {
    /// An element that owns nothing yet (an index type, so dropping it does
    /// not dispose a string).
    fn empty() -> Self {
        let mut e = KeyElement { words: [0; L::PathElement_SIZE / 8] };
        e.set_type(L::PathElement_Type_index);
        e
    }
    fn set_type(&mut self, t: i32) {
        let p = self.words.as_mut_ptr().cast::<u8>().wrapping_add(L::PathElement_m_type);
        // SAFETY: `m_type` lies inside `words` and is 4-byte aligned.
        unsafe { p.cast::<i32>().write(t) };
    }
    /// Build the key string from `k`, as `std::string(k.data(), k.size())`.
    ///
    /// # Safety
    /// `self` holds no string yet and stays where it is until dropped; `k`
    /// is null with size 0, or `k.size` readable bytes.
    unsafe fn init(&mut self, k: StringData) {
        if k.data.is_null() && k.size != 0 {
            // SAFETY: throws std::logic_error; `self` owns nothing yet.
            unsafe { throw_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast()) };
        }
        let bytes: &[u8] = if k.size == 0 {
            &[]
        } else {
            // SAFETY: `k` points at `k.size` readable bytes.
            unsafe { core::slice::from_raw_parts(k.data, k.size) }
        };
        let s = self.words.as_mut_ptr().cast::<u8>().wrapping_add(L::PathElement_string_val);
        // SAFETY: `s` is the 32-byte string slot, unconstructed.
        unsafe { std_string_from_bytes(s, bytes) };
        self.set_type(L::PathElement_Type_key);
    }
    fn as_ptr(&self) -> *const u8 {
        self.words.as_ptr().cast()
    }
}
impl Drop for KeyElement {
    fn drop(&mut self) {
        let p = self.words.as_mut_ptr().cast::<u8>();
        // SAFETY: `m_type` lies inside `words` and is 4-byte aligned.
        let ty = unsafe { p.wrapping_add(L::PathElement_m_type).cast::<i32>().read() };
        if ty == L::PathElement_Type_key {
            // SAFETY: a key element holds a string built by `init`.
            unsafe { std_string_dispose(p.wrapping_add(L::PathElement_string_val)) };
        }
    }
}

/// A stack `Results`, destroyed with the scope once constructed.
#[repr(C, align(8))]
struct StackResults {
    buf: [u8; RESULTS_SIZE],
    live: bool,
}
impl StackResults {
    fn new() -> Self {
        StackResults { buf: [0; RESULTS_SIZE], live: false }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr()
    }
}
impl Drop for StackResults {
    fn drop(&mut self) {
        if self.live {
            self.live = false;
            // SAFETY: `live` says a Results was constructed in `buf`.
            unsafe { results_d1(self.buf.as_mut_ptr()) }
        }
    }
}

/// `new realm_list_t{dict->get_list(k)}` (or the dictionary counterpart):
/// the wrapper first, then the key element, then the accessor straight into
/// the by-value argument. The argument is destroyed before the element.
///
/// # Safety
/// `dict` is a `realm_dictionary`; `k` is a readable string.
unsafe fn new_nested(dict: *const u8, k: StringData, nested_dict: bool) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<CollectionWrapper>());
    let mut path = KeyElement::empty();
    // SAFETY: `path` is fresh and stays in place; `k` is readable.
    unsafe { path.init(k) };
    let mut arg = StackColl::new(nested_dict);
    if nested_dict {
        // SAFETY: `dict` is a realm_dictionary; `arg` receives the value.
        unsafe { collection_get_dictionary(arg.ptr(), coll(dict), path.as_ptr()) };
    } else {
        // SAFETY: as above.
        unsafe { collection_get_list(arg.ptr(), coll(dict), path.as_ptr()) };
    }
    arg.live = true;
    let p = g.release();
    let r = refs();
    let vt = if nested_dict { r.vt_realm_dictionary } else { r.vt_realm_list };
    // SAFETY: `p` is unconstructed and `arg` live.
    unsafe { construct_wrapper(p, &mut arg, vt) };
    p
}

/// `new realm_dictionary_t{std::move(d)}` for a named `d`: the wrapper is
/// allocated, the by-value argument move-constructed from `d`, the base
/// from the argument, which is then destroyed.
///
/// # Safety
/// `d` holds a live `Dictionary`.
unsafe fn new_dictionary_wrapper(d: &mut StackColl) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<CollectionWrapper>());
    let mut arg = StackColl::new(true);
    // The inline Dictionary move: the Collection move, plus a vptr that the
    // wrapper's own vptr store replaces.
    // SAFETY: `d` is live, `arg` is unconstructed.
    unsafe { collection_c1_move(arg.ptr(), d.ptr()) };
    arg.live = true;
    let p = g.release();
    // SAFETY: `p` is unconstructed and `arg` live.
    unsafe { construct_wrapper(p, &mut arg, refs().vt_realm_dictionary) };
    p
}

/// `bool realm_dictionary_size(const realm_dictionary_t*, size_t* out_size)`
///
/// # Safety
/// `dict` is a `realm_dictionary`; `out_size` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_size(dict: *const u8, out_size: *mut usize) -> bool {
    wrap_err(|| {
        // SAFETY: `dict` is a realm_dictionary.
        let size = unsafe { collection_size(coll(dict)) };
        if !out_size.is_null() {
            // SAFETY: non-null out-parameters are writable.
            unsafe { *out_size = size };
        }
        true
    })
}

/// `bool realm_dictionary_get_property(const realm_dictionary_t*, realm_property_info_t*)`:
/// `REALM_TERMINATE("Not implemented yet.")`.
///
/// # Safety
/// Always terminates.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_get_property(_dict: *const u8, _out: *mut u8) -> bool {
    let mut none = [0usize; 2];
    // SAFETY: both strings are NUL-terminated and the list of printables
    // is empty.
    unsafe {
        terminate(c"Not implemented yet.".as_ptr().cast(), DICTIONARY_CPP.as_ptr(), GET_PROPERTY_LINE, &mut none)
    }
}

/// `bool realm_dictionary_find(const realm_dictionary_t*, realm_value_t key, realm_value_t* out_value, bool* out_found)`:
/// a non-string key is simply not found (checked before anything can throw).
///
/// # Safety
/// `dict` is a `realm_dictionary`; the out-parameters are null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_find(
    dict: *const u8,
    key: RealmValue,
    out_value: *mut RealmValue,
    out_found: *mut bool,
) -> bool {
    if key.ty != RLM_TYPE_STRING {
        if !out_found.is_null() {
            // SAFETY: non-null out-parameters are writable.
            unsafe { *out_found = false };
        }
        return true;
    }
    wrap_err(|| {
        // SAFETY: `dict` is a realm_dictionary.
        unsafe { collection_verify_attached(coll(dict)) };
        let mut val = MaybeUninit::<OptMixed>::uninit();
        // SAFETY: `dict` is a realm_dictionary; `val` is the sret slot.
        let val = unsafe {
            dictionary_try_get_any(val.as_mut_ptr(), coll(dict), key_string(&key));
            val.assume_init()
        };
        let found = val.engaged();
        if found && !out_value.is_null() {
            // SAFETY: the value came from the dictionary; the out-parameter
            // is writable.
            unsafe { *out_value = to_capi(&to_m(val.value())) };
        }
        if !out_found.is_null() {
            // SAFETY: non-null out-parameters are writable.
            unsafe { *out_found = found };
        }
        true
    })
}

/// `bool realm_dictionary_get(const realm_dictionary_t*, size_t index, realm_value_t* out_key, realm_value_t* out_value)`
///
/// # Safety
/// `dict` is a `realm_dictionary`; the out-parameters are null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_get(
    dict: *const u8,
    index: usize,
    out_key: *mut RealmValue,
    out_value: *mut RealmValue,
) -> bool {
    wrap_err(|| {
        let mut pair = MaybeUninit::<StringMixed>::uninit();
        // SAFETY: `dict` is a realm_dictionary; `pair` is the sret slot.
        let pair = unsafe {
            collection_verify_attached(coll(dict));
            dictionary_get_pair(pair.as_mut_ptr(), coll(dict), index);
            pair.assume_init()
        };
        if !out_key.is_null() {
            let key = RealmValue {
                u: MaybeUninit::new([pair.key.data as u64, pair.key.size as u64]),
                ty: RLM_TYPE_STRING,
                _pad: MaybeUninit::uninit(),
            };
            // SAFETY: non-null out-parameters are writable.
            unsafe { *out_key = key };
        }
        if !out_value.is_null() {
            // SAFETY: the value came from the dictionary; the out-parameter
            // is writable.
            unsafe { *out_value = to_capi(&to_m(pair.value)) };
        }
        true
    })
}

/// `bool realm_dictionary_insert(realm_dictionary_t*, realm_value_t key, realm_value_t value, size_t* out_index, bool* out_inserted)`
///
/// # Safety
/// `dict` is a `realm_dictionary`; the out-parameters are null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_insert(
    dict: *mut u8,
    key: RealmValue,
    value: RealmValue,
    out_index: *mut usize,
    out_inserted: *mut bool,
) -> bool {
    wrap_err(|| {
        let k = string_key(&key);
        // SAFETY: `value` is a by-value realm_value_t.
        let val = unsafe { from_capi(value) };
        // SAFETY: `dict` is a realm_dictionary.
        let r = unsafe {
            check_value_assignable(coll(dict), &val);
            dictionary_insert_any(coll(dict), k, to_mixed(val))
        };
        if !out_index.is_null() {
            // SAFETY: non-null out-parameters are writable.
            unsafe { *out_index = r.index };
        }
        if !out_inserted.is_null() {
            // The pair's bool is the low byte of its second word.
            // SAFETY: as above.
            unsafe { *out_inserted = r.inserted as u8 != 0 };
        }
        true
    })
}

/// `realm_object_t* realm_dictionary_insert_embedded(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// `dict` is a `realm_dictionary`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_insert_embedded(dict: *mut u8, key: RealmValue) -> *mut u8 {
    wrap_err(|| {
        let k = string_key(&key);
        let make = |o: *mut Obj| {
            // SAFETY: `dict` is a realm_dictionary; `o` is the sret slot for
            // the returned Obj.
            unsafe { dictionary_insert_embedded(o.cast(), coll(dict), k) };
        };
        // SAFETY: `dict` is a realm_dictionary and `make` fills the Obj.
        Ptr(unsafe { new_object(dict, make) })
    })
    .0
}

/// `dict->insert_collection(k, ty)`, then the nested accessor; the first key
/// element is gone before the wrapper is allocated.
///
/// # Safety
/// `dict` is a `realm_dictionary`.
unsafe fn insert_then_get(dict: *mut u8, key: &RealmValue, nested_dict: bool) -> *mut u8 {
    wrap_err(|| {
        let k = string_key(key);
        let ty = if nested_dict { COLLECTION_TYPE_DICTIONARY } else { COLLECTION_TYPE_LIST };
        {
            let mut path = KeyElement::empty();
            // SAFETY: `path` is fresh and stays in place; `k` is readable.
            unsafe { path.init(k) };
            // SAFETY: `dict` is a realm_dictionary, `path` a live element.
            unsafe { collection_insert_collection(coll(dict), path.as_ptr(), ty) };
        }
        // SAFETY: `dict` is a realm_dictionary.
        Ptr(unsafe { new_nested(dict, k, nested_dict) })
    })
    .0
}

/// `realm_list_t* realm_dictionary_insert_list(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// `dict` is a `realm_dictionary`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_insert_list(dict: *mut u8, key: RealmValue) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { insert_then_get(dict, &key, false) }
}

/// `realm_dictionary_t* realm_dictionary_insert_dictionary(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// `dict` is a `realm_dictionary`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_insert_dictionary(dict: *mut u8, key: RealmValue) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { insert_then_get(dict, &key, true) }
}

/// `realm_list_t* realm_dictionary_get_list(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// `dict` is a `realm_dictionary`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_get_list(dict: *mut u8, key: RealmValue) -> *mut u8 {
    wrap_err(|| {
        let k = string_key(&key);
        // SAFETY: `dict` is a realm_dictionary.
        Ptr(unsafe { new_nested(dict, k, false) })
    })
    .0
}

/// `realm_dictionary_t* realm_dictionary_get_dictionary(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// `dict` is a `realm_dictionary`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_get_dictionary(dict: *mut u8, key: RealmValue) -> *mut u8 {
    wrap_err(|| {
        let k = string_key(&key);
        // SAFETY: `dict` is a realm_dictionary.
        Ptr(unsafe { new_nested(dict, k, true) })
    })
    .0
}

/// `realm_object_t* realm_dictionary_get_linked_object(realm_dictionary_t*, realm_value_t key)`:
/// the object is fetched first and the wrapper allocated only when it holds
/// a table (`Obj::operator bool`).
///
/// # Safety
/// `dict` is a `realm_dictionary`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_get_linked_object(dict: *mut u8, key: RealmValue) -> *mut u8 {
    wrap_err(|| {
        let k = string_key(&key);
        let mut o = MaybeUninit::<Obj>::uninit();
        // SAFETY: `dict` is a realm_dictionary; `o` is the sret slot.
        let o = unsafe {
            dictionary_get_object(o.as_mut_ptr().cast(), coll(dict), k);
            o.assume_init()
        };
        if o.table.ptr.is_null() {
            return Ptr(core::ptr::null_mut());
        }
        let g = NewGuard::alloc(size_of::<super::list::ObjectWrapper>());
        // SAFETY: `dict` is a realm_dictionary and `o` a constructed Obj.
        Ptr(unsafe { build_object(g, dict, &o) })
    })
    .0
}

/// `bool realm_dictionary_erase(realm_dictionary_t*, realm_value_t key, bool* out_erased)`:
/// a non-string key erases nothing.
///
/// # Safety
/// `dict` is a `realm_dictionary`; `out_erased` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_erase(dict: *mut u8, key: RealmValue, out_erased: *mut bool) -> bool {
    wrap_err(|| {
        let erased = if key.ty == RLM_TYPE_STRING {
            // SAFETY: `dict` is a realm_dictionary.
            unsafe { dictionary_try_erase(coll(dict), key_string(&key)) }
        } else {
            false
        };
        if !out_erased.is_null() {
            // SAFETY: non-null out-parameters are writable.
            unsafe { *out_erased = erased };
        }
        true
    })
}

/// `bool realm_dictionary_get_keys(realm_dictionary_t*, size_t* out_size, realm_results_t** out_keys)`:
/// both out-parameters are written unchecked. The size is stored before the
/// wrapper is allocated, the handle before its by-value argument and `keys`
/// are destroyed.
///
/// # Safety
/// `dict` is a `realm_dictionary`; `out_size` and `out_keys` are writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_get_keys(
    dict: *mut u8,
    out_size: *mut usize,
    out_keys: *mut *mut u8,
) -> bool {
    wrap_err(|| {
        let mut keys = StackResults::new();
        // SAFETY: `dict` is a realm_dictionary; `keys` is unconstructed.
        unsafe { dictionary_get_keys(keys.ptr(), coll(dict)) };
        keys.live = true;
        // SAFETY: `keys` is live; `out_size` is writable.
        unsafe { *out_size = results_size(keys.ptr()) };
        let g = NewGuard::alloc(size_of::<ResultsWrapper>());
        let mut arg = StackResults::new();
        // SAFETY: `keys` is live, `arg` unconstructed.
        unsafe { results_copy_c1(arg.ptr(), keys.ptr()) };
        arg.live = true;
        let p = g.release();
        let w = p.cast::<ResultsWrapper>();
        // SAFETY: `p` is an unconstructed 0x2e0-byte block and `arg` live;
        // the vtable address is only stored; `out_keys` is writable.
        unsafe {
            (&raw mut (*w).cookie).write(WRAPC_COOKIE);
            results_move_c1(p.wrapping_add(offset_of!(ResultsWrapper, results)), arg.ptr());
            (&raw mut (*w).vptr).write(refs().vt_realm_results.wrapping_add(VT_ADDRESS_POINT));
            *out_keys = p;
        }
        true
    })
}

/// `bool realm_dictionary_contains_key(const realm_dictionary_t*, realm_value_t key, bool* found)`:
/// the key's string member is used whatever its type.
///
/// # Safety
/// `dict` is a `realm_dictionary`; `found` is writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_contains_key(dict: *const u8, key: RealmValue, found: *mut bool) -> bool {
    wrap_err(|| {
        // SAFETY: `dict` is a realm_dictionary; `found` is writable.
        unsafe { *found = dictionary_contains(coll(dict), key_string(&key)) };
        true
    })
}

/// `bool realm_dictionary_contains_value(const realm_dictionary_t*, realm_value_t value, size_t* index)`
///
/// # Safety
/// `dict` is a `realm_dictionary`; `index` is writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_contains_value(
    dict: *const u8,
    value: RealmValue,
    index: *mut usize,
) -> bool {
    wrap_err(|| {
        // SAFETY: `value` is a by-value realm_value_t.
        let val = unsafe { from_capi(value) };
        // SAFETY: `dict` is a realm_dictionary; `index` is writable.
        unsafe { *index = dictionary_find_any(coll(dict), to_mixed(val)) };
        true
    })
}

/// `bool realm_dictionary_clear(realm_dictionary_t*)`: `Dictionary::remove_all()`.
///
/// # Safety
/// `dict` is a `realm_dictionary`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_clear(dict: *mut u8) -> bool {
    wrap_err(|| {
        // SAFETY: `dict` is a realm_dictionary.
        unsafe { dictionary_remove_all(coll(dict)) };
        true
    })
}

/// `realm_dictionary_t* realm_dictionary_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`
///
/// # Safety
/// `realm` is a `realm_t`; `tsr` is null or a `realm_thread_safe_reference`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_from_thread_safe_reference(realm: *const u8, tsr: *mut u8) -> *mut u8 {
    wrap_err(|| {
        let r = refs();
        // dynamic_cast<realm_dictionary::thread_safe_reference*>(tsr); without
        // the class's typeinfo in the link no such object can exist.
        let dtsr = if tsr.is_null() || r.ti_dict_tsr.is_null() {
            core::ptr::null_mut()
        } else {
            // SAFETY: `tsr` is a polymorphic realm_thread_safe_reference.
            unsafe { __dynamic_cast(tsr, r.ti_tsr, r.ti_dict_tsr, 0) }
        };
        if dtsr.is_null() {
            // SAFETY: throws a LogicError; nothing is held yet.
            unsafe { throw_tsr_mismatch() };
        }
        let mut d = StackColl::new(true);
        // SAFETY: `dtsr` is a realm_dictionary::thread_safe_reference,
        // `realm` a realm_t, `d` unconstructed.
        unsafe { tsr_resolve_dictionary(d.ptr(), dtsr.wrapping_add(TSR_BASE), realm.wrapping_add(REALM_SP)) };
        d.live = true;
        // SAFETY: `d` is live.
        Ptr(unsafe { new_dictionary_wrapper(&mut d) })
    })
    .0
}

/// `bool realm_dictionary_resolve_in(const realm_dictionary_t*, const realm_t*, realm_dictionary_t** resolved)`:
/// `NoSuchTable` and `KeyNotFound` resolve to null.
///
/// # Safety
/// `from_dict` is a `realm_dictionary`, `target_realm` a `realm_t`,
/// `resolved` writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_resolve_in(
    from_dict: *const u8,
    target_realm: *const u8,
    resolved: *mut *mut u8,
) -> bool {
    wrap_err(|| {
        let caught = catch_resolve_errors(|| {
            let mut frozen = StackColl::new(true);
            let realm = target_realm.wrapping_add(REALM_SP) as *const [usize; 2];
            // SAFETY: `from_dict` is a realm_dictionary, `realm` the target's
            // shared_ptr<Realm>, `frozen` unconstructed.
            unsafe { dictionary_freeze(frozen.ptr(), coll(from_dict), realm) };
            frozen.live = true;
            // SAFETY: `frozen` is live.
            let out = if unsafe { collection_is_valid(frozen.ptr()) } {
                // SAFETY: `frozen` is live.
                unsafe { new_dictionary_wrapper(&mut frozen) }
            } else {
                core::ptr::null_mut()
            };
            // SAFETY: `resolved` is writable.
            unsafe { *resolved = out };
        });
        if caught {
            // SAFETY: `resolved` is writable.
            unsafe { *resolved = core::ptr::null_mut() };
        }
        true
    })
}

/// `bool realm_dictionary_is_valid(const realm_dictionary_t*)`
///
/// # Safety
/// `dict` is null or a `realm_dictionary`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_dictionary_is_valid(dict: *const u8) -> bool {
    if dict.is_null() {
        return false;
    }
    // SAFETY: `dict` is a realm_dictionary.
    unsafe { collection_is_valid(coll(dict)) }
}
