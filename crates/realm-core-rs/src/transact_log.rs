//! Port of `realm/impl/transact_log.cpp`: the out-of-line members of
//! `TransactLogEncoder` (`select_table`, `select_collection`,
//! `encode_string`) and `TransactLogParser::parser_error`.
//!
//! The encoder appends instructions to the transaction log held by its
//! `TransactLogStream`. With in-realm history the log is stored in the file,
//! so the byte encoding below is part of the format: every integer uses the
//! variable-length scheme of `TransactLogEncoder::encode_int` (7 bits per
//! byte, high bit = "more", sign in bit 6 of the last byte). The space
//! reserved per instruction (`max_size_list`) decides when the stream is
//! asked to grow, so it is mirrored exactly too: 1 byte for an `Instruction`,
//! 10 for any other number.
//!
//! The header-inline template `append_simple_instr<...>` instances that the
//! C++ object emits as weak symbols are not exported; they are inlined here,
//! and every other object that uses them emits its own copy.
//!
//! Deviation (off every traced path): `parser_error` constructs its
//! `realm::Exception` through the out-of-line C++ constructor and reads the
//! type_info and destructor from the vtable that constructor installed,
//! instead of naming the weak `_ZTIN5realm9ExceptionE` / `~Exception`
//! symbols (which would make the linker pull in another archive member).
//! If that constructor throws (`std::bad_alloc`), the exception object
//! allocated by `__cxa_allocate_exception` is not freed.

use crate::abi::layout as L;

const MAX_ENC_BYTES_PER_INT: usize = 10;
const _: () = assert!(L::TransactLogEncoder_SIZE == 24);
const _: () = assert!(L::StableIndex_SIZE == 8);

#[repr(C)]
pub struct TransactLogEncoder {
    m_stream: *mut *const usize,
    m_transact_log_free_begin: *mut u8,
    m_transact_log_free_end: *mut u8,
}
const _: () = assert!(core::mem::size_of::<TransactLogEncoder>() == L::TransactLogEncoder_SIZE);
const _: () = assert!(core::mem::offset_of!(TransactLogEncoder, m_stream) == L::TransactLogEncoder_m_stream);
const _: () = assert!(
    core::mem::offset_of!(TransactLogEncoder, m_transact_log_free_begin)
        == L::TransactLogEncoder_m_transact_log_free_begin
);
const _: () = assert!(
    core::mem::offset_of!(TransactLogEncoder, m_transact_log_free_end) == L::TransactLogEncoder_m_transact_log_free_end
);

type ReserveFn = unsafe extern "C-unwind" fn(this: *mut *const usize, size: usize, b: *mut *mut u8, e: *mut *mut u8);

impl TransactLogEncoder {
    /// `TransactLogEncoder::reserve(size_t)`: ask the stream (virtual
    /// `transact_log_reserve`) only when the free region is too small.
    unsafe fn reserve(&mut self, n: usize) -> *mut u8 {
        let free = (self.m_transact_log_free_end as usize).wrapping_sub(self.m_transact_log_free_begin as usize);
        if free < n {
            let stream = self.m_stream;
            let vtable = *stream as *const u8;
            let f: ReserveFn = core::mem::transmute(*(vtable.add(L::TransactLogStream_vt_transact_log_reserve) as *const usize));
            f(stream, n, &mut self.m_transact_log_free_begin, &mut self.m_transact_log_free_end);
        }
        self.m_transact_log_free_begin
    }
}

/// `encode_int<T>` for an unsigned `T` whose `digits` give `max_bytes`
/// (`(1 + digits + 6) / 7`): 5 for `unsigned`, 10 for `size_t`.
unsafe fn encode_uint(mut ptr: *mut u8, mut value: u64, max_bytes: usize) -> *mut u8 {
    for _ in 0..max_bytes {
        if value >> 6 == 0 {
            break;
        }
        *ptr = (0x80 | (value & 0x7f)) as u8;
        ptr = ptr.add(1);
        value >>= 7;
    }
    *ptr = value as u8;
    ptr.add(1)
}

/// `encode_int<int64_t>`: a negative `v` is stored as `-(v + 1)` (`!v`) with
/// the sign bit (0x40) set in the last byte. `max_bytes` is 10.
unsafe fn encode_i64(mut ptr: *mut u8, v: i64) -> *mut u8 {
    let negative = v < 0;
    let mut value = if negative { !v } else { v } as u64;
    for _ in 0..MAX_ENC_BYTES_PER_INT {
        if value >> 6 == 0 {
            break;
        }
        *ptr = (0x80 | (value & 0x7f)) as u8;
        ptr = ptr.add(1);
        value >>= 7;
    }
    *ptr = if negative { 0x40 | value as u8 } else { value as u8 };
    ptr.add(1)
}

/// `bool TransactLogEncoder::select_table(TableKey)`:
/// `append_simple_instr(instr_SelectTable, size_t levels = 0, key.value)`.
#[export_name = "_ZN5realm5_impl18TransactLogEncoder12select_tableENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn select_table(this: *mut TransactLogEncoder, key: u32) -> bool {
    let this = &mut *this;
    let levels: u64 = 0;
    // max_size_list(Instruction, size_t, unsigned) = 1 + 10 + 10
    let ptr = this.reserve(1 + MAX_ENC_BYTES_PER_INT + MAX_ENC_BYTES_PER_INT);
    let ptr = encode_i64(ptr, L::Instruction_SelectTable);
    let ptr = encode_uint(ptr, levels, 10);
    let ptr = encode_uint(ptr, key as u64, 5);
    this.m_transact_log_free_begin = ptr;
    true
}

/// `bool TransactLogEncoder::select_collection(ColKey, ObjKey, const StablePath&)`.
#[export_name = "_ZN5realm5_impl18TransactLogEncoder17select_collectionENS_6ColKeyENS_6ObjKeyERKNS_10StablePathE"]
pub unsafe extern "C-unwind" fn select_collection(
    this: *mut TransactLogEncoder,
    col_key: i64,
    key: i64,
    path: *const [*const u8; 2],
) -> bool {
    let this = &mut *this;
    // StablePath is a std::vector<StableIndex>: { begin, end, end_of_storage }.
    let begin = (*path)[0];
    let end = (*path)[1];
    let path_size = (end as usize - begin as usize) / L::StableIndex_SIZE;
    let instr = if path_size > 1 { L::Instruction_SelectCollectionByPath } else { L::Instruction_SelectCollection };
    // append_simple_instr(instr, col_key, key.value): 1 + 10 + 10
    let ptr = this.reserve(1 + MAX_ENC_BYTES_PER_INT + MAX_ENC_BYTES_PER_INT);
    let ptr = encode_i64(ptr, instr);
    let ptr = encode_i64(ptr, col_key);
    let ptr = encode_i64(ptr, key);
    this.m_transact_log_free_begin = ptr;
    if path_size > 1 {
        // append_simple_instr(size_t path_size - 1)
        let ptr = this.reserve(MAX_ENC_BYTES_PER_INT);
        let ptr = encode_uint(ptr, (path_size - 1) as u64, 10);
        this.m_transact_log_free_begin = ptr;
        for n in 1..path_size {
            // append_simple_instr(int64_t path[n].get_salt()); m_salt is int32_t
            let salt = *(begin.add(n * L::StableIndex_SIZE + L::StableIndex_m_salt) as *const i32) as i64;
            let ptr = this.reserve(MAX_ENC_BYTES_PER_INT);
            let ptr = encode_i64(ptr, salt);
            this.m_transact_log_free_begin = ptr;
        }
    }
    true
}

/// `void TransactLogEncoder::encode_string(StringData)`: the size as a
/// `size_t`, then the bytes.
#[export_name = "_ZN5realm5_impl18TransactLogEncoder13encode_stringENS_10StringDataE"]
pub unsafe extern "C-unwind" fn encode_string(this: *mut TransactLogEncoder, data: *const u8, size: usize) {
    let this = &mut *this;
    let max_required_bytes = MAX_ENC_BYTES_PER_INT.wrapping_add(size);
    let ptr = this.reserve(max_required_bytes);
    let ptr = encode_uint(ptr, size as u64, 10);
    if size != 0 {
        core::ptr::copy_nonoverlapping(data, ptr, size);
    }
    this.m_transact_log_free_begin = ptr.add(size);
}

extern "C-unwind" {
    #[link_name = "_ZN5realm9ExceptionC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn exception_ctor_c1(this: *mut u8, code: i32, len: usize, ptr: *const u8);
    #[link_name = "__cxa_throw"]
    fn cxa_throw(obj: *mut u8, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> !;
}
extern "C" {
    #[link_name = "__cxa_allocate_exception"]
    fn cxa_allocate_exception(size: usize) -> *mut u8;
}

/// `[[noreturn]] void TransactLogParser::parser_error() const`:
/// `throw Exception(ErrorCodes::BadChangeset, "Bad transaction log");`
#[export_name = "_ZNK5realm5_impl17TransactLogParser12parser_errorEv"]
pub unsafe extern "C-unwind" fn parser_error(_this: *const u8) -> ! {
    let msg = b"Bad transaction log";
    let e = cxa_allocate_exception(L::Exception_SIZE);
    exception_ctor_c1(e, L::ErrorCodes_BadChangeset, msg.len(), msg.as_ptr());
    // vptr -> vtable + 16; the type_info pointer sits just before it and the
    // complete-object destructor is the first virtual slot.
    let vptr = *(e as *const *const usize);
    let tinfo = *vptr.sub(1) as *const u8;
    let dtor: unsafe extern "C" fn(*mut u8) = core::mem::transmute(*vptr);
    cxa_throw(e, tinfo, dtor)
}
