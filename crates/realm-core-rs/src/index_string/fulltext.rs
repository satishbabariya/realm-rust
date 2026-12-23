//! The entry points that pick a path by index kind (plain, list of strings,
//! full text): `insert`, `set`, `erase`, `erase_list`, the bulk inserts, and
//! the full-text search.

use super::column::{get_all_keys, get_list, LocalLst};
use super::find::{index_string_find_all_prefix, int_set, si_find_all_no_copy};
use super::modify::{erase_string, insert_with_offset};
use super::vec::{CVec, LocalVec};
use super::*;
use crate::tokenizer::string_set;

const SET_SIZE: usize = L::RbTree_SIZE;

extern "C-unwind" {
    #[link_name = "_ZN5realm9Tokenizer12get_instanceEv"]
    fn tokenizer_get_instance(out: *mut *mut u8) -> *mut *mut u8;
    #[link_name = "_ZN5realm9Tokenizer14get_all_tokensB5cxx11Ev"]
    fn tokenizer_get_all_tokens(out: *mut u8, this: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm9Tokenizer17get_search_tokensB5cxx11Ev"]
    fn tokenizer_get_search_tokens(out: *mut u8, this: *mut u8) -> *mut u8;
    #[link_name = "_ZNK5realm3LstINS_10StringDataEE4sizeEv"]
    fn lst_string_size(this: *const u8) -> usize;
    #[link_name = "_ZNK5realm3LstINS_10StringDataEE3getEm"]
    fn lst_string_get(this: *const u8, ndx: usize) -> StringData;
    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_base_init_from_ref(tree: *mut u8, r: usize);
    fn realm_rs_bpt_string_c1(this: *mut u8, alloc: *const u8);
    fn realm_rs_bpt_string_d1(this: *mut u8);
}

/// `Tokenizer::reset` (vtable slot 2).
const TOKENIZER_RESET: usize = 0x10;

/// `std::unique_ptr<Tokenizer>` from `Tokenizer::get_instance()`; deleted
/// (virtual D0) when dropped.
struct TokenizerPtr(*mut u8);
impl TokenizerPtr {
    unsafe fn get() -> Self {
        let mut p: *mut u8 = null_mut();
        tokenizer_get_instance(&mut p);
        TokenizerPtr(p)
    }
    /// `reset(std::string_view(s))`
    unsafe fn reset(&self, s: StringData) {
        let f: unsafe extern "C-unwind" fn(*mut u8, usize, *const u8) -> *mut u8 = core::mem::transmute(vfn(self.0, TOKENIZER_RESET));
        f(self.0, s.size, s.data);
    }
}
impl Drop for TokenizerPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { delete_virtual(self.0) }
        }
    }
}

/// A `std::set<std::string>` local. Built in place, never moved once live.
/// `live` is set once the constructing call has returned: a callee that
/// unwinds has already destroyed what it built.
struct StrSet {
    buf: [u64; SET_SIZE / 8],
    live: bool,
}
impl StrSet {
    fn uninit() -> Self {
        StrSet { buf: [0; SET_SIZE / 8], live: false }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    /// `= tokenizer.get_all_tokens()`
    unsafe fn fill(&mut self, t: &TokenizerPtr) {
        tokenizer_get_all_tokens(self.ptr(), t.0);
        self.live = true;
    }
    /// `std::set<std::string>()`
    unsafe fn empty(&mut self) {
        string_set::init(self.ptr());
        self.live = true;
    }
}
impl Drop for StrSet {
    fn drop(&mut self) {
        if self.live {
            unsafe { string_set::destroy(self.buf.as_mut_ptr().cast()) }
        }
    }
}

#[inline]
fn sd_of(bytes: &[u8]) -> StringData {
    StringData { data: bytes.as_ptr(), size: bytes.len() }
}

/// `Mixed m(word); insert_with_offset(key, m.get_index_data(buffer), m, 0)`
unsafe fn insert_word(this: *mut StringIndex, key: i64, word: &[u8], buffer: &mut [u8; 16]) {
    let m = mixed_from_sd(sd_of(word));
    let d = index_data(&m, buffer);
    insert_with_offset(this, key, d, &m, 0);
}

// ---------------------------------------------------------------------------
// insert / set / erase
// ---------------------------------------------------------------------------

/// `void StringIndex::insert(ObjKey, const Mixed&)`
#[export_name = "_ZN5realm11StringIndex6insertENS_6ObjKeyERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn insert(this: *mut StringIndex, key: i64, value: *const Mixed) {
    let mut buffer = [0u8; 16];
    let value = &*value;

    if (*this).col.tokenize {
        if mixed_is_string(value) {
            let mut words = StrSet::uninit();
            {
                let t = TokenizerPtr::get();
                t.reset(mixed_get_string(value));
                words.fill(&t);
            }
            let w = words.ptr();
            let mut n = string_set::begin(w);
            while n != string_set::end(w) {
                insert_word(this, key, string_set::value(n), &mut buffer); // Throws
                n = string_set::next(n);
            }
        }
    } else {
        let d = index_data(value, &mut buffer);
        insert_with_offset(this, key, d, value, 0); // Throws
    }
}

/// `void StringIndex::set(ObjKey, const Mixed& new_value)`
#[export_name = "_ZN5realm11StringIndex3setENS_6ObjKeyERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn set(this: *mut StringIndex, key: i64, new_value: *const Mixed) {
    let mut buffer = [0u8; 16];
    let new_value = &*new_value;
    let old_value = get_value_of(this, key);

    if (*this).col.tokenize {
        let tokenizer = TokenizerPtr::get();
        let old_string = index_data(&old_value, &mut buffer);
        let mut old_words = StrSet::uninit();
        // `old_words = tokenizer->get_all_tokens()` move-assigns into the
        // empty set: no allocation of its own, so the result is built in place.
        if old_string.size > 0 {
            tokenizer.reset(old_string);
            old_words.fill(&tokenizer);
        } else {
            old_words.empty();
        }
        let mut new_words = StrSet::uninit();
        if mixed_is_string(new_value) {
            tokenizer.reset(mixed_get_string(new_value));
            new_words.fill(&tokenizer);
        } else {
            new_words.empty();
        }

        let (o, n) = (old_words.ptr(), new_words.ptr());
        let mut w1 = string_set::begin(o);
        let mut w2 = string_set::begin(n);

        // Do a diff, deleting words no longer present and
        // inserting new words
        while w1 != string_set::end(o) && w2 != string_set::end(n) {
            let (a, b) = (string_set::value(w1), string_set::value(w2));
            if a < b {
                erase_string(this, key, sd_of(a));
                w1 = string_set::next(w1);
            } else if b < a {
                insert_word(this, key, b, &mut buffer);
                w2 = string_set::next(w2);
            } else {
                w1 = string_set::next(w1);
                w2 = string_set::next(w2);
            }
        }
        while w1 != string_set::end(o) {
            erase_string(this, key, sd_of(string_set::value(w1)));
            w1 = string_set::next(w1);
        }
        while w2 != string_set::end(n) {
            insert_word(this, key, string_set::value(w2), &mut buffer);
            w2 = string_set::next(w2);
        }
        // new_words, old_words, then the tokenizer.
        drop(new_words);
        drop(old_words);
        drop(tokenizer);
    } else if !mixed_eq(new_value, &old_value) {
        // We must erase this row first because erase uses find_first which
        // might find the duplicate if we insert before erasing.
        erase(this, key); // Throws

        let d = index_data(new_value, &mut buffer);
        insert_with_offset(this, key, d, new_value, 0); // Throws
    }
}

/// `void StringIndex::erase(ObjKey)`
#[export_name = "_ZN5realm11StringIndex5eraseENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn erase(this: *mut StringIndex, key: i64) {
    let mut buffer = [0u8; 16];
    if (*this).col.full_word {
        if (*this).col.tokenize {
            // This is a full text index
            let v = get_value_of(this, key);
            let d = index_data(&v, &mut buffer);
            let mut words = StrSet::uninit();
            {
                let t = TokenizerPtr::get();
                t.reset(d);
                words.fill(&t);
            }
            let w = words.ptr();
            let mut n = string_set::begin(w);
            while n != string_set::end(w) {
                erase_string(this, key, sd_of(string_set::value(n)));
                n = string_set::next(n);
            }
        } else {
            // This is a list (of strings)
            let mut list = LocalLst::new();
            get_list(list.ptr(), &(*this).col, key);
            list.constructed();
            erase_list(this, key, list.ptr());
        }
    } else {
        let v = get_value_of(this, key);
        let d = index_data(&v, &mut buffer);
        erase_string(this, key, d);
    }
}

/// `void StringIndex::erase_list(ObjKey, const Lst<String>&)`
#[export_name = "_ZN5realm11StringIndex10erase_listENS_6ObjKeyERKNS_3LstINS_10StringDataEEE"]
pub unsafe extern "C-unwind" fn erase_list(this: *mut StringIndex, key: i64, list: *const u8) {
    let mut strings = LocalVec(CVec::<StringData>::new());
    strings.0.reserve(lst_string_size(list));
    let mut i = 0;
    while i < lst_string_size(list) {
        strings.0.push(lst_string_get(list, i));
        i += 1;
    }

    // std::sort then std::unique: equal elements have equal bytes, and only
    // the bytes reach erase_string, so neither stability nor which duplicate
    // survives is observable.
    let s = strings.0.as_mut_slice();
    s.sort_unstable_by(|a, b| {
        if sd_lt(*a, *b) {
            core::cmp::Ordering::Less
        } else if sd_lt(*b, *a) {
            core::cmp::Ordering::Greater
        } else {
            core::cmp::Ordering::Equal
        }
    });
    let mut last = 0usize;
    for j in 0..s.len() {
        if j == 0 || !sd_eq(s[last - 1], s[j]) {
            s[last] = s[j];
            last += 1;
        }
    }
    for it in 0..last {
        erase_string(this, key, s[it]);
    }
}

// ---------------------------------------------------------------------------
// Bulk inserts
// ---------------------------------------------------------------------------

/// `ArrayPayload::get_any(ndx)` (vtable slot 4).
const PAYLOAD_GET_ANY: usize = 0x20;

/// `void StringIndex::insert_bulk(const ArrayUnsigned* keys, uint64_t
/// key_offset, size_t num_values, ArrayPayload& values)`
#[export_name = "_ZN5realm11StringIndex11insert_bulkEPKNS_13ArrayUnsignedEmmRNS_12ArrayPayloadE"]
pub unsafe extern "C-unwind" fn insert_bulk(this: *mut StringIndex, keys: *const u8, key_offset: u64, num_values: usize, values: *const u8) {
    let get_any: unsafe extern "C-unwind" fn(*mut Mixed, *const u8, usize) -> *mut Mixed = core::mem::transmute(vfn(values, PAYLOAD_GET_ANY));
    for i in 0..num_values {
        let key = if !keys.is_null() {
            crate::array_unsigned::get(keys as *mut u8, i).wrapping_add(key_offset) as i64
        } else {
            (i as u64).wrapping_add(key_offset) as i64
        };
        let mut v = mixed_null();
        get_any(&mut v, values, i);
        insert(this, key, &v);
    }
}

/// A `BPlusTree<String>` local, built in place.
struct StrTree {
    buf: [u64; L::BPlusTreeString_SIZE / 8],
}
impl Drop for StrTree {
    fn drop(&mut self) {
        unsafe { realm_rs_bpt_string_d1(self.buf.as_mut_ptr().cast()) }
    }
}

#[repr(C)]
struct BulkListCap {
    this: *mut StringIndex,
    key: i64,
}

/// The `for_all` traverse lambda of `insert_bulk_list`: `insert(key, str)`
/// for every string of the leaf.
unsafe extern "C-unwind" fn bulk_list_cb(obj: *mut u8, node: *mut u8, _offset: usize) -> u32 {
    let cap = &*(obj as *const BulkListCap);
    let leaf = node.add(L::BPlusTreeString_LeafNode_ARRAY_BASE);
    let sz = crate::array_string::size(leaf);
    for i in 0..sz {
        let s = crate::array_string::get(leaf, i);
        let m = mixed_from_sd(StringData { data: s.data, size: s.size });
        insert(cap.this, cap.key, &m);
    }
    0 // IteratorControl::AdvanceToNext
}

/// `void StringIndex::insert_bulk_list(const ArrayUnsigned* keys, uint64_t
/// key_offset, size_t num_values, ArrayInteger& ref_array)`
#[export_name = "_ZN5realm11StringIndex16insert_bulk_listEPKNS_13ArrayUnsignedEmmRNS_12ArrayIntegerE"]
pub unsafe extern "C-unwind" fn insert_bulk_list(this: *mut StringIndex, keys: *const u8, key_offset: u64, num_values: usize, ref_array: *mut u8) {
    let ra = ArrayPtr(ref_array);
    for i in 0..num_values {
        let key = if !keys.is_null() {
            crate::array_unsigned::get(keys as *mut u8, i).wrapping_add(key_offset) as i64
        } else {
            (i as u64).wrapping_add(key_offset) as i64
        };
        let r = ra.get(i) as usize;
        if r != 0 {
            let mut values = StrTree { buf: [0; L::BPlusTreeString_SIZE / 8] };
            let t: *mut u8 = values.buf.as_mut_ptr().cast();
            realm_rs_bpt_string_c1(t, alloc_of(ra));
            bptree_base_init_from_ref(t, r);
            let mut cap = BulkListCap { this, key };
            let root = *fld::<*mut u8>(t, L::BPlusTreeBase_m_root);
            let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> u32) -> bool =
                core::mem::transmute(vfn(root, L::BPlusTreeNode_bptree_traverse_VSLOT));
            f(root, (&mut cap as *mut BulkListCap).cast(), bulk_list_cb);
        }
    }
}

// ---------------------------------------------------------------------------
// Full-text search
// ---------------------------------------------------------------------------

/// `std::pair<std::set<std::string>, std::set<std::string>>` from
/// `get_search_tokens()`; the members are destroyed second first.
struct SearchTokens {
    buf: [u64; 2 * SET_SIZE / 8],
    live: bool,
}
impl SearchTokens {
    fn includes(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    fn excludes(&mut self) -> *mut u8 {
        unsafe { self.includes().add(SET_SIZE) }
    }
}
impl Drop for SearchTokens {
    fn drop(&mut self) {
        if !self.live {
            return;
        }
        unsafe {
            string_set::destroy(self.excludes());
            string_set::destroy(self.includes());
        }
    }
}

/// `std::lower_bound(result.begin(), result.end(), key)`
unsafe fn vec_lower_bound(v: &CVec<i64>, key: i64) -> usize {
    let mut first = 0usize;
    let mut len = v.len();
    while len > 0 {
        let half = len >> 1;
        let mid = first + half;
        if v.at(mid) < key {
            first = mid + 1;
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    first
}

/// The merge loop of `intersect(result, keys)` over a non-empty `result`:
/// keep only the keys also produced by `next` (ascending).
unsafe fn intersect_merge(result: &mut CVec<i64>, mut m: impl FnMut() -> Option<i64>) {
    let mut it = 0usize;
    let mut keep = 0usize;
    let mut cur = m();

    // only keep intersection
    while it != result.len() {
        let Some(int_val) = cur else { break };
        let v = result.at(it);
        if v < int_val {
            it += 1; // don't keep if match is not in new set
        } else if v > int_val {
            cur = m(); // ignore new matches
        } else {
            // Found both places - make sure it is kept
            if keep < it {
                *result.as_mut_slice().get_unchecked_mut(keep) = v;
            }
            keep += 1;
            it += 1;
            cur = m();
        }
    }
    if keep != result.len() {
        result.truncate(keep);
    }
}

/// `intersect(result, std::set<int64_t>& keys)`
unsafe fn intersect_set(result: &mut CVec<i64>, keys: *mut u8) {
    if result.is_empty() {
        result.reserve(int_set::len(keys));
        int_set::for_each(keys, |k| result.push(k));
    } else {
        // Walk the set lazily, the way the iterator does.
        let mut node = int_set::begin(keys);
        let end = int_set::end(keys);
        intersect_merge(result, || {
            if node == end {
                None
            } else {
                let v = int_set::value(node);
                node = int_set::next(node);
                Some(v)
            }
        });
    }
}

/// `intersect(result, FindResWrapper{res, indexes})`: `size()` is the found
/// range, but the iteration covers the whole `indexes` column, as in the C++.
unsafe fn intersect_column(result: &mut CVec<i64>, res: &InternalFindResult, indexes: &BTree) {
    let n = indexes.size();
    if result.is_empty() {
        result.reserve(res.end_ndx.wrapping_sub(res.start_ndx));
        for i in 0..n {
            result.push(col_at(indexes, i));
        }
    } else {
        let mut i = 0usize;
        intersect_merge(result, || {
            if i == n {
                None
            } else {
                let v = col_at(indexes, i);
                i += 1;
                Some(v)
            }
        });
    }
}

#[cold]
unsafe fn throw_missing_search_token() -> ! {
    use crate::exceptions::InvalidArgument as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = crate::cxx::PendingException::new(L::Exception_SIZE);
    let m = b"Missing search token";
    crate::exceptions::invalid_argument_msg_c1(pe.ptr(), m.len(), m.as_ptr());
    pe.throw(T::TI.as_ptr().cast(), d1)
}

#[cold]
unsafe fn throw_exclude_by_prefix() -> ! {
    use crate::exceptions::IllegalOperation as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = crate::cxx::PendingException::new(L::Exception_SIZE);
    let m = b"Exclude by prefix is not implemented";
    crate::exceptions::logic_error_c1(pe.ptr(), crate::error_codes::code::IllegalOperation, m.len(), m.as_ptr());
    *(pe.ptr() as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(T::TI.as_ptr().cast(), d1)
}

/// `find_all_no_copy(StringData{token}, res)`
unsafe fn find_token(this: *const StringIndex, token: &[u8], res: &mut InternalFindResult) -> i64 {
    let m = mixed_from_sd(sd_of(token));
    si_find_all_no_copy(this, m, res) as i64
}

/// `void StringIndex::find_all_fulltext(std::vector<ObjKey>&, StringData) const`
#[export_name = "_ZNK5realm11StringIndex17find_all_fulltextERSt6vectorINS_6ObjKeyESaIS2_EENS_10StringDataE"]
pub unsafe extern "C-unwind" fn find_all_fulltext(this: *const StringIndex, result: *mut CVec<i64>, value: StringData) {
    let result = &mut *result;
    let mut res = InternalFindResult { payload: 0, start_ndx: 0, end_ndx: 0 };

    let tokenizer = TokenizerPtr::get();
    tokenizer.reset(value);
    let mut tokens = SearchTokens { buf: [0; 2 * SET_SIZE / 8], live: false };
    tokenizer_get_search_tokens(tokens.includes(), tokenizer.0);
    tokens.live = true;
    let includes = tokens.includes();
    let excludes = tokens.excludes();

    'body: {
        if string_set::is_empty(includes) {
            if string_set::is_empty(excludes) {
                throw_missing_search_token();
            }
            // result = m_target_column.get_all_keys();
            let mut all = CVec::<i64>::new();
            get_all_keys(&mut all, &(*this).col);
            result.move_assign(&mut all);
        } else {
            let mut n = string_set::begin(includes);
            while n != string_set::end(includes) {
                let token = string_set::value(n);
                if token.last() == Some(&b'*') {
                    let mut keys = int_set::LocalSet::uninit();
                    int_set::init(keys.ptr());
                    let data = (*this).arr;
                    index_string_find_all_prefix(data, keys.ptr(), sd_of(&token[..token.len() - 1]), header_from_data(ArrayPtr(data).data()));
                    intersect_set(result, keys.ptr());
                } else {
                    match find_token(this, token, &mut res) {
                        FIND_RES_NOT_FOUND => result.clear(),
                        FIND_RES_COLUMN => {
                            int_col!(indexes, si_alloc(this), res.payload as usize);
                            intersect_column(result, &res, &indexes);
                        }
                        FIND_RES_SINGLE => {
                            // merge in single res
                            if result.is_empty() {
                                result.push(res.payload);
                            } else {
                                let key = res.payload;
                                let pos = vec_lower_bound(result, key);
                                if pos != result.len() && key == result.at(pos) {
                                    result.clear();
                                    result.push(key);
                                } else {
                                    result.clear();
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if result.is_empty() {
                    break 'body;
                }
                n = string_set::next(n);
            }
        }

        let mut n = string_set::begin(excludes);
        while n != string_set::end(excludes) {
            let token = string_set::value(n);
            if token.last() == Some(&b'*') {
                throw_exclude_by_prefix();
            }
            if result.is_empty() {
                break 'body;
            }

            match find_token(this, token, &mut res) {
                FIND_RES_COLUMN => {
                    int_col!(indexes, si_alloc(this), res.payload as usize);

                    let mut it = 0usize;
                    let mut keep = 0usize;
                    let mut m = res.start_ndx;
                    let mut idx_val = indexes.get(m);

                    while it != result.len() {
                        let v = result.at(it);
                        if v < idx_val {
                            // Not found in excludes
                            if keep < it {
                                *result.as_mut_slice().get_unchecked_mut(keep) = v;
                            }
                            keep += 1;
                            it += 1;
                        } else {
                            if v == idx_val {
                                // found in excludes - don't keep
                                it += 1;
                            }
                            m += 1;
                            idx_val = if m < res.end_ndx { indexes.get(m) } else { i64::MAX };
                        }
                    }
                    if keep != result.len() {
                        result.truncate(keep);
                    }
                }
                FIND_RES_SINGLE => {
                    // exclude single res
                    let key = res.payload;
                    let pos = vec_lower_bound(result, key);
                    if pos != result.len() && key == result.at(pos) {
                        result.erase_at(pos);
                    }
                }
                _ => {} // Nothing to exclude
            }
            n = string_set::next(n);
        }
    }
    // The pair of token sets, then the tokenizer.
    drop(tokens);
    drop(tokenizer);
}
