//! `realm/parser/keypath_mapping.cpp`: `KeyPathMapping` (property and class
//! name aliases for the query parser) and its `MappingError`.
//!
//! `KeyPathMapping` is two GCC 13 `std::unordered_map`s, laid out back to
//! back:
//!
//! - `m_mapping` (offset 0): `unordered_map<pair<TableKey, string>, string,
//!   TableAndColHash>`. Node 0x58: next 0, `TableKey` 8, key string 0x10,
//!   value string 0x30, cached hash 0x50. `TableAndColHash` is a custom
//!   hasher, so the small-size threshold is 0 (an empty table is never
//!   hashed, any other always is).
//! - `m_table_mappings` (offset 0x38): `unordered_map<string, string>`.
//!   Node 0x50: next 0, key string 8, value string 0x28, cached hash 0x48.
//!   `std::hash<string>` is not a "fast" hash, so up to 20 elements are
//!   looked up by a linear scan. The scan and the bucket lookup find the
//!   same node, and neither allocates, so lookups here always use the
//!   bucket.
//!
//! Both `insert`s build the node before looking the key up (the argument
//! is a braced `value_type` temporary), so a duplicate costs a node and a
//! key copy that are freed again. Every temporary is mirrored from the
//! oracle's disassembly, because their allocations are what the alloc logs
//! compare.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use crate::abi::layout as L;
use crate::cxx::PendingException;
use crate::db::{format_into, p_bytes, Printable};
use crate::object_store::hashtable as ht;
use crate::serializer::s_bytes;
use crate::table_ref::{table_ref_arrow, TableRefRepr};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::marker::PhantomData;
use ht::Kind as _;
use crate::parser::driver::linkage::string_m_assign;
use crate::table::objects::{get_class_name as table_get_class_name, get_name as table_get_name};

const M_MAPPING: usize = 0;
const M_TABLE_MAPPINGS: usize = ht::TABLE_SIZE;

// m_mapping node
const MN_TABLE_KEY: usize = 0x08;
const MN_KEY: usize = 0x10;
const MN_VALUE: usize = 0x30;
// m_table_mappings node
const TN_KEY: usize = 0x08;
const TN_VALUE: usize = 0x28;

/// `std::hash<std::string>`'s seed.
const STRING_HASH_SEED: usize = 0xc70f6907;
/// `max_substitutions_allowed`
const MAX_SUBSTITUTIONS: usize = 50;
/// `sizeof(MappingError)`: vptr + `std::runtime_error`'s COW string.
const MAPPING_ERROR_SIZE: usize = 16;
/// `LinkChain::m_current_table`
const LINK_CHAIN_CURRENT_TABLE: usize = 0x18;
/// `util::Optional<std::string>`: the engaged flag follows the string.
const OPT_ENGAGED: usize = L::StdString_SIZE;
/// `Group::g_class_name_prefix` ("class_") and `max_table_name_length`.
const CLASS_PREFIX: &[u8] = b"class_";
const MAX_TABLE_NAME_LENGTH: usize = 63;

extern "C" {
    #[link_name = "_ZSt11_Hash_bytesPKvmm"]
    fn hash_bytes(p: *const u8, len: usize, seed: usize) -> usize;
    #[link_name = "_ZNSt13runtime_errorD2Ev"]
    fn runtime_error_d2(this: *mut u8);
}
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn runtime_error_c1_string(this: *mut u8, what: *const u8);
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(msg: *const u8) -> !;
}

// MappingError: typeinfo and vtable as the oracle emits them (weak comdat
// data there; only keypath_mapping.cpp defines them).
core::arch::global_asm!(
    r#"
    .section .rodata._ZTSN5realm12query_parser12MappingErrorE,"aG",@progbits,_ZTSN5realm12query_parser12MappingErrorE,comdat
    .weak _ZTSN5realm12query_parser12MappingErrorE
_ZTSN5realm12query_parser12MappingErrorE:
    .asciz "N5realm12query_parser12MappingErrorE"
    .section .data.rel.ro._ZTIN5realm12query_parser12MappingErrorE,"awG",@progbits,_ZTIN5realm12query_parser12MappingErrorE,comdat
    .weak _ZTIN5realm12query_parser12MappingErrorE
    .p2align 3
_ZTIN5realm12query_parser12MappingErrorE:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad _ZTSN5realm12query_parser12MappingErrorE
    .quad _ZTISt13runtime_error
    .section .data.rel.ro._ZTVN5realm12query_parser12MappingErrorE,"awG",@progbits,_ZTVN5realm12query_parser12MappingErrorE,comdat
    .weak _ZTVN5realm12query_parser12MappingErrorE
    .p2align 3
_ZTVN5realm12query_parser12MappingErrorE:
    .quad 0
    .quad _ZTIN5realm12query_parser12MappingErrorE
    .quad _ZN5realm12query_parser12MappingErrorD1Ev
    .quad _ZN5realm12query_parser12MappingErrorD0Ev
    .quad _ZNKSt13runtime_error4whatEv
    .text
"#,
    options(att_syntax)
);

extern "C" {
    #[link_name = "_ZTIN5realm12query_parser12MappingErrorE"]
    static MAPPING_ERROR_TI: u8;
    #[link_name = "_ZTVN5realm12query_parser12MappingErrorE"]
    static MAPPING_ERROR_TV: u8;
}

/// `MappingError::~MappingError()` (base object)
///
/// # Safety
///
/// `this` points to a live `MappingError`, not used again.
#[export_name = "_ZN5realm12query_parser12MappingErrorD2Ev"]
pub unsafe extern "C" fn mapping_error_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *(this as *mut *const u8) = core::ptr::addr_of!(MAPPING_ERROR_TV).add(16);
        runtime_error_d2(this);
    }
}
/// `MappingError::~MappingError()` (complete object)
///
/// # Safety
///
/// As for [`mapping_error_d2`].
#[export_name = "_ZN5realm12query_parser12MappingErrorD1Ev"]
pub unsafe extern "C" fn mapping_error_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        mapping_error_d2(this)
    }
}
/// `MappingError::~MappingError()` (deleting)
///
/// # Safety
///
/// `this` points to a heap `MappingError` from `operator new`, not used again.
#[export_name = "_ZN5realm12query_parser12MappingErrorD0Ev"]
pub unsafe extern "C" fn mapping_error_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        mapping_error_d2(this);
        crate::cxx::operator_delete(this, MAPPING_ERROR_SIZE);
    }
}

/// `throw MappingError(util::format(fmt, values...))`: the exception is
/// allocated first, then `values()` builds the arguments, then the message.
///
/// # Safety
///
/// Every `Printable` that `values` returns refers to data that is live until
/// the message is built.
unsafe fn throw_mapping_error<'a, const N: usize>(
    fmt: &core::ffi::CStr,
    values: impl FnOnce() -> [Printable<'a>; N],
) -> ! {
    // SAFETY: the caller's contract; the message is guarded until the throw.
    unsafe {
        let pe = PendingException::new(MAPPING_ERROR_SIZE);
        let vals = values();
        let mut msg = StrGuard::new();
        format_into(msg.p(), fmt, &vals);
        msg.arm();
        runtime_error_c1_string(pe.ptr(), msg.p());
        *(pe.ptr() as *mut *const u8) = core::ptr::addr_of!(MAPPING_ERROR_TV).add(16);
        msg.destroy();
        pe.throw(core::ptr::addr_of!(MAPPING_ERROR_TI), mapping_error_d1)
    }
}

// --- strings -----------------------------------------------------------------

/// A `std::string` built in place in this buffer (never moved once armed),
/// destroyed when dropped if armed.
pub(super) struct StrGuard {
    buf: [u64; L::StdString_SIZE / 8],
    armed: bool,
}
impl StrGuard {
    pub(super) fn new() -> Self {
        StrGuard { buf: [0; L::StdString_SIZE / 8], armed: false }
    }
    pub(super) fn p(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    pub(super) fn arm(&mut self) {
        self.armed = true;
    }
    /// Destroy now, in place (`drop(x)` would move the string first).
    pub(super) fn destroy(&mut self) {
        if self.armed {
            self.armed = false;
            // SAFETY: armed means the buffer holds a built string.
            unsafe { std_string_dispose(self.p()) }
        }
    }
}
impl Drop for StrGuard {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// Destroys the string at `.0` on unwind unless disarmed (a string built
/// straight into the caller's return slot).
struct RetGuard(*mut u8, bool);
impl Drop for RetGuard {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: an armed guard points to the built return string.
            unsafe { std_string_dispose(self.0) }
        }
    }
}

/// `std::string(const std::string&)`
///
/// # Safety
///
/// `dst` is storage for a `std::string` and `src` points to a live one.
unsafe fn string_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(dst, s_bytes(src))
    }
}

/// `std::string(data, size)` from a `string_view` or `StringData`: a null
/// pointer with a nonzero size throws, as libstdc++ does.
///
/// # Safety
///
/// `dst` is storage for a `std::string`; a non-null `data` points to `size`
/// readable bytes.
pub(super) unsafe fn string_from_raw(dst: *mut u8, data: *const u8, size: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if data.is_null() {
            if size != 0 {
                throw_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast());
            }
            std_string_from_bytes(dst, &[]);
        } else {
            std_string_from_bytes(dst, core::slice::from_raw_parts(data, size));
        }
    }
}

/// `std::string(std::string&&)`: the source is left empty and local.
///
/// # Safety
///
/// `dst` is storage for a `std::string` and `src` points to a live one; the
/// two do not overlap.
pub(super) unsafe fn string_move(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let dst_local = dst.add(L::StdString_local_buf);
        let src_local = src.add(L::StdString_local_buf);
        let p = *(src.add(L::StdString_ptr) as *const *mut u8);
        let len = *(src.add(L::StdString_len) as *const usize);
        if p == src_local {
            core::ptr::copy_nonoverlapping(src_local, dst_local, len + 1);
            *(dst.add(L::StdString_ptr) as *mut *mut u8) = dst_local;
        } else {
            *(dst.add(L::StdString_ptr) as *mut *mut u8) = p;
            *(dst.add(L::StdString_heap_capacity) as *mut usize) = *(src.add(L::StdString_heap_capacity) as *const usize);
        }
        *(dst.add(L::StdString_len) as *mut usize) = len;
        *(src.add(L::StdString_ptr) as *mut *mut u8) = src_local;
        *(src.add(L::StdString_len) as *mut usize) = 0;
        *src_local = 0;
    }
}

/// `dst = std::move(src)` (`basic_string::operator=(basic_string&&)`): a
/// heap source is stolen and `dst`'s former heap buffer goes back to `src`
/// (freed with it); a local source is copied.
///
/// # Safety
///
/// `dst` and `src` point to two distinct live `std::string`s.
unsafe fn string_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let dst_local = dst.add(L::StdString_local_buf);
        let src_local = src.add(L::StdString_local_buf);
        let sp = *(src.add(L::StdString_ptr) as *const *mut u8);
        let slen = *(src.add(L::StdString_len) as *const usize);
        if sp == src_local {
            // _M_assign from a local string: fits in either buffer of dst.
            let dp = *(dst.add(L::StdString_ptr) as *const *mut u8);
            if slen != 0 {
                core::ptr::copy_nonoverlapping(src_local, dp, slen);
            }
            *(dst.add(L::StdString_len) as *mut usize) = slen;
            *dp.add(slen) = 0;
        } else {
            let dp = *(dst.add(L::StdString_ptr) as *const *mut u8);
            let dcap = *(dst.add(L::StdString_heap_capacity) as *const usize);
            *(dst.add(L::StdString_ptr) as *mut *mut u8) = sp;
            *(dst.add(L::StdString_len) as *mut usize) = slen;
            *(dst.add(L::StdString_heap_capacity) as *mut usize) = *(src.add(L::StdString_heap_capacity) as *const usize);
            if dp != dst_local {
                *(src.add(L::StdString_ptr) as *mut *mut u8) = dp;
                *(src.add(L::StdString_heap_capacity) as *mut usize) = dcap;
            } else {
                *(src.add(L::StdString_ptr) as *mut *mut u8) = src_local;
            }
        }
        *(src.add(L::StdString_len) as *mut usize) = 0;
        **(src.add(L::StdString_ptr) as *const *mut u8) = 0;
    }
}

/// `dst = src` (`_M_assign`; a no-op on itself).
///
/// # Safety
///
/// `dst` and `src` point to live `std::string`s.
unsafe fn string_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if dst as *const u8 != src {
            string_m_assign(dst, src);
        }
    }
}

/// # Safety
///
/// `a` and `b` point to live `std::string`s.
#[inline]
unsafe fn str_eq(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        s_bytes(a) == s_bytes(b)
    }
}

/// `std::hash<std::string>`
///
/// # Safety
///
/// `s` points to a live `std::string`.
unsafe fn string_hash(s: *const u8) -> u64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = s_bytes(s);
        hash_bytes(b.as_ptr(), b.len(), STRING_HASH_SEED) as u64
    }
}

/// `Printable(StringData)` (out of line; a null pointer prints `<null>`).
///
/// # Safety
///
/// A non-null `data` points to `size` bytes that are live until the
/// `Printable` is used.
unsafe fn p_sd<'a>(data: *const u8, size: usize) -> Printable<'a> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if data.is_null() {
            p_bytes(b"<null>")
        } else {
            p_bytes(core::slice::from_raw_parts(data, size))
        }
    }
}

/// A `Printable` of a `std::string` (inline: the string's own bytes).
///
/// # Safety
///
/// `s` points to a `std::string` that is live until the `Printable` is used.
unsafe fn p_str<'a>(s: *const u8) -> Printable<'a> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        p_bytes(s_bytes(s))
    }
}

// --- the two hash maps -------------------------------------------------------

struct MappingKind;
impl ht::Kind for MappingKind {
    const NODE_SIZE: usize = 0x58;
    unsafe fn destroy_value(n: *mut u8) {
        // SAFETY: the trait's contract: `n` is a live node, not used again.
        unsafe {
            std_string_dispose(n.add(MN_VALUE));
            std_string_dispose(n.add(MN_KEY));
        }
    }
}
struct TableMapKind;
impl ht::Kind for TableMapKind {
    const NODE_SIZE: usize = 0x50;
    unsafe fn destroy_value(n: *mut u8) {
        // SAFETY: the trait's contract: `n` is a live node, not used again.
        unsafe {
            std_string_dispose(n.add(TN_VALUE));
            std_string_dispose(n.add(TN_KEY));
        }
    }
}

/// `TableAndColHash{}({tk, name})`
///
/// # Safety
///
/// `name` points to a live `std::string`.
unsafe fn mapping_hash(tk: u32, name: *const u8) -> u64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        string_hash(name) ^ tk as u64
    }
}

/// `m_mapping.find({tk, name})`
///
/// # Safety
///
/// `h` points to the live `m_mapping` and `name` to a live `std::string`.
unsafe fn mapping_find(h: *const u8, tk: u32, name: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let code = mapping_hash(tk, name);
        ht::find_by::<MappingKind>(
            h,
            || code,
            |n| ht::hash::<MappingKind>(n) == code && *(n.add(MN_TABLE_KEY) as *const u32) == tk && str_eq(n.add(MN_KEY), name),
        )
    }
}

/// `m_table_mappings.find(alias)`
///
/// # Safety
///
/// `h` points to the live `m_table_mappings` and `alias` to a live
/// `std::string`.
unsafe fn table_map_find(h: *const u8, alias: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if ht::len(h) == 0 {
            return core::ptr::null_mut();
        }
        let code = string_hash(alias);
        let prev = ht::find_before_by::<TableMapKind>(h, code as usize % ht::bucket_count(h), |n| {
            ht::hash::<TableMapKind>(n) == code && str_eq(n.add(TN_KEY), alias)
        });
        if prev.is_null() {
            core::ptr::null_mut()
        } else {
            ht::next(prev)
        }
    }
}

/// `util::Optional<std::string>` into `ret`: `m_mapping`'s value for
/// `{tk, name}`, if any (`get_mapping`).
///
/// # Safety
///
/// `ret` is storage for a `util::Optional<std::string>`, `this` points to a live `KeyPathMapping` and
/// `name` to a live `std::string`.
unsafe fn get_mapping_into(ret: *mut u8, this: *const u8, tk: u32, name: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *ret.add(OPT_ENGAGED) = 0;
        let h = this.add(M_MAPPING);
        if ht::len(h) > 0 {
            let mut key = StrGuard::new();
            string_copy(key.p(), name);
            key.arm();
            let n = mapping_find(h, tk, key.p());
            // The temporary key dies at the end of the `find` statement.
            key.destroy();
            if !n.is_null() {
                string_copy(ret, n.add(MN_VALUE));
                *ret.add(OPT_ENGAGED) = 1;
            }
        }
    }
}

/// `util::Optional<std::string>` into `ret`: `m_table_mappings[alias]`, if any.
///
/// # Safety
///
/// `ret` is storage for a `util::Optional<std::string>`, `this` points to a live `KeyPathMapping` and
/// `alias` to a live `std::string`.
unsafe fn get_table_mapping_into(ret: *mut u8, this: *const u8, alias: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *ret.add(OPT_ENGAGED) = 0;
        let n = table_map_find(this.add(M_TABLE_MAPPINGS), alias);
        if !n.is_null() {
            string_copy(ret, n.add(TN_VALUE));
            *ret.add(OPT_ENGAGED) = 1;
        }
    }
}

/// `table->get_key()`
///
/// # Safety
///
/// `table` refers to a live table.
unsafe fn table_key_of(table: &TableRefRepr) -> u32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = table_ref_arrow(table);
        *(t.add(L::Table_m_key) as *const u32)
    }
}

// --- KeyPathMapping ----------------------------------------------------------

/// `std::size_t TableAndColHash::operator()(const std::pair<TableKey, std::string>&) const`
///
/// # Safety
///
/// `p` points to a live `std::pair<TableKey, std::string>`.
#[export_name = "_ZNK5realm12query_parser15TableAndColHashclERKSt4pairINS_8TableKeyENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEE"]
pub unsafe extern "C" fn table_and_col_hash(_this: *const u8, p: *const u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        mapping_hash(*(p as *const u32), p.add(8)) as usize
    }
}

/// `bool KeyPathMapping::add_mapping(ConstTableRef, const std::string& name, std::string alias)`
///
/// # Safety
///
/// `this` points to a live `KeyPathMapping`, `t_ptr`/`t_ver` form a live `ConstTableRef`,
/// and `name` and `alias` point to live `std::string`s.
#[export_name = "_ZN5realm12query_parser14KeyPathMapping11add_mappingENS_13ConstTableRefERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_"]
pub unsafe extern "C-unwind" fn kpm_add_mapping(this: *mut u8, t_ptr: *mut u8, t_ver: u64, name: *const u8, alias: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let table = TableRefRepr { table: t_ptr, version: t_ver };
        let tk = table_key_of(&table);
        let h = this.add(M_MAPPING);
        // {{table_key, name}, alias}: the inner pair, the outer pair's copy of
        // it, and the outer pair's copy of alias.
        let mut inner = StrGuard::new();
        string_copy(inner.p(), name);
        inner.arm();
        let mut first = StrGuard::new();
        string_copy(first.p(), inner.p());
        first.arm();
        let mut second = StrGuard::new();
        string_copy(second.p(), alias);
        second.arm();
        // The node: key copied (it is const in value_type), value moved.
        let node = crate::cxx::operator_new(MappingKind::NODE_SIZE);
        *(node as *mut *mut u8) = core::ptr::null_mut();
        *(node.add(MN_TABLE_KEY) as *mut u32) = tk;
        let raw = RawNode(node, MappingKind::NODE_SIZE);
        string_copy(node.add(MN_KEY), first.p());
        core::mem::forget(raw);
        string_move(node.add(MN_VALUE), second.p());
        let scoped = ht::ScopedNode::<MappingKind>(node, PhantomData);

        let code = mapping_hash(tk, node.add(MN_KEY));
        let bkt = code as usize % ht::bucket_count(h);
        let inserted = if ht::len(h) != 0
            && !ht::find_before_by::<MappingKind>(h, bkt, |n| {
                ht::hash::<MappingKind>(n) == code
                    && *(n.add(MN_TABLE_KEY) as *const u32) == tk
                    && str_eq(n.add(MN_KEY), node.add(MN_KEY))
            })
            .is_null()
        {
            drop(scoped);
            false
        } else {
            ht::insert_unique_node::<MappingKind>(h, bkt, code, node, 1);
            core::mem::forget(scoped);
            true
        };
        second.destroy();
        first.destroy();
        inner.destroy();
        inserted
    }
}

/// Frees a raw node allocation whose value is not built yet.
struct RawNode(*mut u8, usize);
impl Drop for RawNode {
    fn drop(&mut self) {
        // SAFETY: the guard owns the node allocation of that size.
        unsafe { crate::cxx::operator_delete(self.0, self.1) }
    }
}

/// `bool KeyPathMapping::remove_mapping(ConstTableRef, const std::string& name)`
///
/// # Safety
///
/// `this` points to a live `KeyPathMapping`, `t_ptr`/`t_ver` form a live `ConstTableRef`,
/// and `name` points to a live `std::string`.
#[export_name = "_ZN5realm12query_parser14KeyPathMapping14remove_mappingENS_13ConstTableRefERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn kpm_remove_mapping(this: *mut u8, t_ptr: *mut u8, t_ver: u64, name: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let table = TableRefRepr { table: t_ptr, version: t_ver };
        let tk = table_key_of(&table);
        let h = this.add(M_MAPPING);
        let mut key = StrGuard::new();
        string_copy(key.p(), name);
        key.arm();
        let mut erased = false;
        if ht::len(h) != 0 {
            let k = key.p();
            let code = mapping_hash(tk, k);
            let bkt = code as usize % ht::bucket_count(h);
            let prev = ht::find_before_by::<MappingKind>(h, bkt, |n| {
                ht::hash::<MappingKind>(n) == code && *(n.add(MN_TABLE_KEY) as *const u32) == tk && str_eq(n.add(MN_KEY), k)
            });
            if !prev.is_null() {
                ht::erase_at::<MappingKind>(h, bkt, prev, ht::next(prev));
                erased = true;
            }
        }
        key.destroy();
        erased
    }
}

/// `bool KeyPathMapping::has_mapping(ConstTableRef, const std::string& name) const`
///
/// # Safety
///
/// As for [`kpm_remove_mapping`].
#[export_name = "_ZNK5realm12query_parser14KeyPathMapping11has_mappingENS_13ConstTableRefERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn kpm_has_mapping(this: *const u8, t_ptr: *mut u8, t_ver: u64, name: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let h = this.add(M_MAPPING);
        if ht::len(h) == 0 {
            return false;
        }
        let table = TableRefRepr { table: t_ptr, version: t_ver };
        let tk = table_key_of(&table);
        let mut key = StrGuard::new();
        string_copy(key.p(), name);
        key.arm();
        let found = !mapping_find(h, tk, key.p()).is_null();
        key.destroy();
        found
    }
}

/// `util::Optional<std::string> KeyPathMapping::get_mapping(TableKey, const std::string& name) const`
///
/// # Safety
///
/// `ret` is storage for a `util::Optional<std::string>`, `this` points to a live `KeyPathMapping` and
/// `name` to a live `std::string`.
#[export_name = "_ZNK5realm12query_parser14KeyPathMapping11get_mappingENS_8TableKeyERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn kpm_get_mapping(ret: *mut u8, this: *const u8, tk: u32, name: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        get_mapping_into(ret, this, tk, name);
        ret
    }
}

/// `bool KeyPathMapping::add_table_mapping(ConstTableRef, const std::string& alias)`
///
/// # Safety
///
/// `this` points to a live `KeyPathMapping`, `t_ptr`/`t_ver` form a live `ConstTableRef`,
/// and `alias` points to a live `std::string`.
#[export_name = "_ZN5realm12query_parser14KeyPathMapping17add_table_mappingENS_13ConstTableRefERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn kpm_add_table_mapping(this: *mut u8, t_ptr: *mut u8, t_ver: u64, alias: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let table = TableRefRepr { table: t_ptr, version: t_ver };
        let t = table_ref_arrow(&table);
        let name = table_get_name(Table::from_ptr(t));
        let mut real = StrGuard::new();
        string_from_raw(real.p(), name.data, name.size);
        real.arm();
        if str_eq(alias, real.p()) {
            return false; // `real` is destroyed here
        }
        let h = this.add(M_TABLE_MAPPINGS);
        // {alias, real_table_name}: a pair<const string, string> temporary.
        let mut first = StrGuard::new();
        string_copy(first.p(), alias);
        first.arm();
        let mut second = StrGuard::new();
        string_copy(second.p(), real.p());
        second.arm();
        let node = crate::cxx::operator_new(TableMapKind::NODE_SIZE);
        *(node as *mut *mut u8) = core::ptr::null_mut();
        let raw = RawNode(node, TableMapKind::NODE_SIZE);
        string_copy(node.add(TN_KEY), first.p());
        core::mem::forget(raw);
        string_move(node.add(TN_VALUE), second.p());
        let scoped = ht::ScopedNode::<TableMapKind>(node, PhantomData);

        let k = node.add(TN_KEY);
        let exists = if ht::len(h) <= 20 {
            // Small-size linear scan (no hashing).
            let mut p = ht::begin(h);
            while !p.is_null() && !str_eq(p.add(TN_KEY), k) {
                p = ht::next(p);
            }
            !p.is_null()
        } else {
            false
        };
        let inserted = if exists {
            drop(scoped);
            false
        } else {
            let code = string_hash(k);
            let bkt = code as usize % ht::bucket_count(h);
            if ht::len(h) > 20
                && !ht::find_before_by::<TableMapKind>(h, bkt, |n| ht::hash::<TableMapKind>(n) == code && str_eq(n.add(TN_KEY), k))
                    .is_null()
            {
                drop(scoped);
                false
            } else {
                ht::insert_unique_node::<TableMapKind>(h, bkt, code, node, 1);
                core::mem::forget(scoped);
                true
            }
        };
        second.destroy();
        first.destroy();
        real.destroy();
        inserted
    }
}

/// `bool KeyPathMapping::remove_table_mapping(const std::string& alias)`
///
/// # Safety
///
/// `this` points to a live `KeyPathMapping` and `alias` to a live `std::string`.
#[export_name = "_ZN5realm12query_parser14KeyPathMapping20remove_table_mappingERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn kpm_remove_table_mapping(this: *mut u8, alias: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let h = this.add(M_TABLE_MAPPINGS);
        if ht::len(h) == 0 {
            return false;
        }
        let code = string_hash(alias);
        let bkt = code as usize % ht::bucket_count(h);
        let prev =
            ht::find_before_by::<TableMapKind>(h, bkt, |n| ht::hash::<TableMapKind>(n) == code && str_eq(n.add(TN_KEY), alias));
        if prev.is_null() {
            return false;
        }
        ht::erase_at::<TableMapKind>(h, bkt, prev, ht::next(prev));
        true
    }
}

/// `bool KeyPathMapping::has_table_mapping(const std::string& alias) const`
///
/// # Safety
///
/// `this` points to a live `KeyPathMapping` and `alias` to a live `std::string`.
#[export_name = "_ZNK5realm12query_parser14KeyPathMapping17has_table_mappingERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn kpm_has_table_mapping(this: *const u8, alias: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        !table_map_find(this.add(M_TABLE_MAPPINGS), alias).is_null()
    }
}

/// `util::Optional<std::string> KeyPathMapping::get_table_mapping(const std::string& alias) const`
///
/// # Safety
///
/// `ret` is storage for a `util::Optional<std::string>`; `this` points to a live `KeyPathMapping` and
/// `alias` to a live `std::string`.
#[export_name = "_ZNK5realm12query_parser14KeyPathMapping17get_table_mappingERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn kpm_get_table_mapping(ret: *mut u8, this: *const u8, alias: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        get_table_mapping_into(ret, this, alias);
        ret
    }
}

/// An `util::Optional<std::string>` local.
struct OptStr {
    buf: [u64; L::StdString_SIZE / 8 + 1],
}
impl OptStr {
    fn new() -> Self {
        OptStr { buf: [0; L::StdString_SIZE / 8 + 1] }
    }
    fn p(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    fn engaged(&mut self) -> bool {
        // SAFETY: the flag byte lies inside the buffer.
        unsafe { *self.p().add(OPT_ENGAGED) != 0 }
    }
}
impl Drop for OptStr {
    fn drop(&mut self) {
        self.destroy()
    }
}
impl OptStr {
    /// Destroy now, in place.
    fn destroy(&mut self) {
        if self.engaged() {
            // SAFETY: engaged means the buffer holds a built string.
            unsafe {
                *self.p().add(OPT_ENGAGED) = 0;
                std_string_dispose(self.p());
            }
        }
    }
}

/// `std::string KeyPathMapping::translate_table_name(std::string_view identifier)`
///
/// # Safety
///
/// `ret` is storage for a `std::string`, `this` points to a live `KeyPathMapping` and
/// `id_ptr` to `id_len` readable bytes (or is null with `id_len` 0).
#[export_name = "_ZN5realm12query_parser14KeyPathMapping20translate_table_nameB5cxx11ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn kpm_translate_table_name(ret: *mut u8, this: *mut u8, id_len: usize, id_ptr: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract; the result is destroyed by its guard if a lookup throws.
    unsafe {
        let mut substitutions = 0usize;
        // `alias` is the named return value.
        string_from_raw(ret, id_ptr, id_len);
        let mut alias = RetGuard(ret, true);
        loop {
            let mut mapped = OptStr::new();
            get_table_mapping_into(mapped.p(), this, ret);
            if !mapped.engaged() {
                break;
            }
            if substitutions > MAX_SUBSTITUTIONS {
                let m = mapped.p();
                throw_mapping_error(
                    c"Substitution loop detected while processing class name mapping from '%1' to '%2'.",
                    || [p_sd(id_ptr, id_len), p_str(m)],
                );
            }
            string_assign(ret, mapped.p());
            mapped.destroy();
            substitutions += 1;
        }
        if substitutions == 0 {
            // alias = Group::class_name_to_table_name(alias, buffer), through a
            // std::string temporary that is move-assigned.
            let mut buffer = [0u8; MAX_TABLE_NAME_LENGTH];
            let name = s_bytes(ret);
            let len = name.len().min(MAX_TABLE_NAME_LENGTH - CLASS_PREFIX.len());
            buffer[..CLASS_PREFIX.len()].copy_from_slice(CLASS_PREFIX);
            buffer[CLASS_PREFIX.len()..CLASS_PREFIX.len() + len].copy_from_slice(&name[..len]);
            let mut tmp = StrGuard::new();
            std_string_from_bytes(tmp.p(), &buffer[..CLASS_PREFIX.len() + len]);
            tmp.arm();
            string_move_assign(ret, tmp.p());
            tmp.destroy();
        }
        alias.1 = false;
        ret
    }
}

/// `std::string KeyPathMapping::translate(ConstTableRef, std::string_view identifier)`
///
/// # Safety
///
/// `ret` is storage for a `std::string`, `this` points to a live `KeyPathMapping`,
/// `t_ptr`/`t_ver` form a live `ConstTableRef`, and `id_ptr` points to `id_len`
/// readable bytes (or is null with `id_len` 0).
#[export_name = "_ZN5realm12query_parser14KeyPathMapping9translateB5cxx11ENS_13ConstTableRefESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn kpm_translate(
    ret: *mut u8,
    this: *mut u8,
    t_ptr: *mut u8,
    t_ver: u64,
    id_len: usize,
    id_ptr: *const u8,
) -> *mut u8 {
    // SAFETY: the caller's contract; the result is destroyed by its guard if a lookup throws.
    unsafe {
        let table = TableRefRepr { table: t_ptr, version: t_ver };
        let mut substitutions = 0usize;
        let tk = table_key_of(&table);
        string_from_raw(ret, id_ptr, id_len);
        let mut alias = RetGuard(ret, true);
        loop {
            let mut mapped = OptStr::new();
            get_mapping_into(mapped.p(), this, tk, ret);
            if !mapped.engaged() {
                break;
            }
            if substitutions > MAX_SUBSTITUTIONS {
                let m = mapped.p();
                throw_mapping_error(c"Substitution loop detected while processing '%1' -> '%2' found in type '%3'", || {
                    let t = table_ref_arrow(&table);
                    let cn = table_get_class_name(Table::from_ptr(t));
                    [p_str(ret), p_str(m), p_sd(cn.data, cn.size)]
                });
            }
            string_assign(ret, mapped.p());
            mapped.destroy();
            substitutions += 1;
        }
        alias.1 = false;
        ret
    }
}

/// `std::string KeyPathMapping::translate(const LinkChain&, std::string_view identifier)`
///
/// # Safety
///
/// As for [`kpm_translate`], with `link_chain` pointing to a live `LinkChain`
/// in place of the table.
#[export_name = "_ZN5realm12query_parser14KeyPathMapping9translateB5cxx11ERKNS_9LinkChainESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn kpm_translate_link_chain(
    ret: *mut u8,
    this: *mut u8,
    link_chain: *const u8,
    id_len: usize,
    id_ptr: *const u8,
) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let table = *(link_chain.add(LINK_CHAIN_CURRENT_TABLE) as *const TableRefRepr);
        let mut id = StrGuard::new();
        string_from_raw(id.p(), id_ptr, id_len);
        id.arm();
        let b = s_bytes(id.p());
        kpm_translate(ret, this, table.table, table.version, b.len(), b.as_ptr());
        id.destroy();
        ret
    }
}

// --- whole-object helpers (ParserDriver holds a copy) ------------------------

/// `sizeof(KeyPathMapping)`
pub(crate) const KPM_SIZE: usize = 2 * ht::TABLE_SIZE;

/// # Safety
///
/// `n` is a new `m_mapping` node and `src` a live one.
unsafe fn copy_mapping_node(n: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        string_copy(n.add(MN_KEY), src.add(MN_KEY));
        let g = RetGuard(n.add(MN_KEY), true);
        string_copy(n.add(MN_VALUE), src.add(MN_VALUE));
        core::mem::forget(g);
    }
}
/// # Safety
///
/// `n` is a new `m_table_mappings` node and `src` a live one.
unsafe fn copy_table_node(n: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        string_copy(n.add(TN_KEY), src.add(TN_KEY));
        let g = RetGuard(n.add(TN_KEY), true);
        string_copy(n.add(TN_VALUE), src.add(TN_VALUE));
        core::mem::forget(g);
    }
}

/// `KeyPathMapping()`
///
/// # Safety
///
/// `this` is storage for a `KeyPathMapping`.
pub(crate) unsafe fn kpm_init(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ht::init(this.add(M_MAPPING));
        ht::init(this.add(M_TABLE_MAPPINGS));
    }
}

/// `KeyPathMapping(const KeyPathMapping&)`: `m_mapping`, then
/// `m_table_mappings` (the first is destroyed if the second throws).
///
/// # Safety
///
/// `this` is storage for a `KeyPathMapping` and `other` points to a live one.
pub(crate) unsafe fn kpm_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract; the first map is destroyed by its guard if the second copy throws.
    unsafe {
        ht::copy_construct::<MappingKind>(this.add(M_MAPPING), other.add(M_MAPPING), copy_mapping_node);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the first map is built before the guard is made.
                unsafe { ht::destroy::<MappingKind>(self.0) }
            }
        }
        let g = G(this.add(M_MAPPING));
        ht::copy_construct::<TableMapKind>(this.add(M_TABLE_MAPPINGS), other.add(M_TABLE_MAPPINGS), copy_table_node);
        core::mem::forget(g);
    }
}

/// `~KeyPathMapping()`
///
/// # Safety
///
/// `this` points to a live `KeyPathMapping`, not used again.
pub(crate) unsafe fn kpm_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ht::destroy::<TableMapKind>(this.add(M_TABLE_MAPPINGS));
        ht::destroy::<MappingKind>(this.add(M_MAPPING));
    }
}
