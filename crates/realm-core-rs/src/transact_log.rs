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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, MaybeUninit};
use core::ptr::{null_mut, slice_from_raw_parts_mut};

pub(crate) mod parser;

use crate::abi::layout as L;
use crate::cxx::PendingException;
use crate::exceptions::exception_c1;
use crate::libstdcxx::StdVec;
use crate::log_ints::{encode_i64, encode_u64, Encoded, MAX_BYTES};
use crate::types::StringData;

extern "C" {
    #[link_name = "_ZTIN5realm9ExceptionE"]
    static TYPEINFO_EXCEPTION: u8;
    #[link_name = "_ZN5realm9ExceptionD1Ev"]
    fn exception_d1(this: *mut u8);
}

/// The virtual functions of a `TransactLogStream`.
#[repr(C)]
pub(crate) struct StreamMethods {
    destroy: unsafe extern "C" fn(*mut TransactLogStream),
    delete: unsafe extern "C" fn(*mut TransactLogStream),
    /// Makes room for this many bytes, and sets the free region.
    transact_log_reserve: unsafe extern "C-unwind" fn(*mut TransactLogStream, usize, *mut *mut u8, *mut *mut u8),
}
const _: () =
    assert!(offset_of!(StreamMethods, transact_log_reserve) == L::TransactLogStream_vt_transact_log_reserve);

/// A C++ `TransactLogStream`.
#[repr(C)]
pub(crate) struct TransactLogStream {
    methods: *const StreamMethods,
}

/// A C++ `TransactLogEncoder`. The free region is a part of the stream's buffer that
/// nothing else uses.
#[repr(C)]
pub struct TransactLogEncoder {
    stream: *mut TransactLogStream,
    free_begin: *mut u8,
    free_end: *mut u8,
}
const _: () = {
    assert!(size_of::<TransactLogEncoder>() == L::TransactLogEncoder_SIZE);
    assert!(offset_of!(TransactLogEncoder, stream) == L::TransactLogEncoder_m_stream);
    assert!(offset_of!(TransactLogEncoder, free_begin) == L::TransactLogEncoder_m_transact_log_free_begin);
    assert!(offset_of!(TransactLogEncoder, free_end) == L::TransactLogEncoder_m_transact_log_free_end);
};

/// An operand of an instruction: keys and `int64_t` are encoded as `int64_t`, `size_t`
/// as unsigned.
#[derive(Clone, Copy)]
pub(crate) enum Arg {
    I(i64),
    U(u64),
}

impl Arg {
    fn encode(self) -> Encoded {
        match self {
            Arg::I(value) => encode_i64(value),
            Arg::U(value) => encode_u64(value),
        }
    }
}

impl TransactLogEncoder {
    /// An encoder without a free region.
    ///
    /// # Safety
    /// `stream` must be constructed before the first use, and outlive the encoder.
    pub(crate) unsafe fn new(stream: *mut TransactLogStream) -> Self {
        TransactLogEncoder { stream, free_begin: null_mut(), free_end: null_mut() }
    }

    /// Sets the free region.
    ///
    /// # Safety
    /// It must be a part of the stream's buffer that nothing else uses.
    pub(crate) unsafe fn set_buffer(&mut self, begin: *mut u8, end: *mut u8) {
        self.free_begin = begin;
        self.free_end = end;
    }

    /// Where the next instruction goes.
    pub(crate) fn write_position(&self) -> *mut u8 {
        self.free_begin
    }

    /// `TransactLogEncoder::reserve(size_t)`: the free region, with room for `n` bytes.
    /// Asks the stream only when the region is too small.
    fn reserve(&mut self, n: usize) -> &mut [MaybeUninit<u8>] {
        if self.free_end.addr() - self.free_begin.addr() < n {
            // SAFETY: the stream is constructed, and gives this encoder more room.
            unsafe {
                let reserve = (*(*self.stream).methods).transact_log_reserve;
                reserve(self.stream, n, &mut self.free_begin, &mut self.free_end); // Throws
            }
        }
        let len = self.free_end.addr() - self.free_begin.addr();
        if len == 0 {
            return &mut [];
        }
        // SAFETY: the type's invariant.
        unsafe { &mut *slice_from_raw_parts_mut(self.free_begin.cast(), len) }
    }

    /// Reserves `max_size` bytes, then appends the parts, which must fit in them.
    fn append<T: AsRef<[u8]>>(&mut self, max_size: usize, parts: impl IntoIterator<Item = T>) {
        let free = self.reserve(max_size); // Throws
        let mut size = 0;
        for part in parts {
            let part = part.as_ref();
            free[size..size + part.len()].write_copy_of_slice(part);
            size += part.len();
        }
        self.free_begin = self.free_begin.wrapping_add(size);
    }

    /// `append_simple_instr(instr, args...)`. `max_size_list` reserves one byte for the
    /// instruction and ten for each operand.
    pub(crate) fn append_instr(&mut self, instr: i64, args: &[Arg]) {
        let instr = Arg::I(instr);
        let numbers = core::iter::once(&instr).chain(args).map(|arg| arg.encode());
        self.append(1 + MAX_BYTES * args.len(), numbers); // Throws
    }

    /// `append_simple_instr(number)`, where the number continues an instruction.
    fn append_number(&mut self, number: Arg) {
        self.append(MAX_BYTES, [number.encode()]); // Throws
    }

}

/// `bool TransactLogEncoder::select_table(TableKey)`.
#[export_name = "_ZN5realm5_impl18TransactLogEncoder12select_tableENS_8TableKeyE"]
pub extern "C-unwind" fn select_table(this: &mut TransactLogEncoder, key: u32) -> bool {
    let levels = 0;
    this.append_instr(L::Instruction_SelectTable, &[Arg::U(levels), Arg::U(u64::from(key))]); // Throws
    true
}

/// A C++ `StableIndex`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StableIndex {
    is_column: bool,
    is_collection: bool,
    col_index: i16,
    salt: i32,
}

impl StableIndex {
    /// `StableIndex(col_key, salt)`
    pub(crate) fn column(col_key: i64, salt: i64) -> Self {
        StableIndex {
            is_column: true,
            is_collection: col_key >> 22 & i64::from(L::ColAttr_Collection) != 0,
            col_index: col_key as i16,
            salt: salt as i32,
        }
    }

    /// `StableIndex(salt)`
    pub(crate) fn element(salt: i64) -> Self {
        StableIndex { is_column: false, is_collection: false, col_index: 0, salt: salt as i32 }
    }

    /// The number in the constructor.
    pub(crate) fn salt(self) -> i64 {
        self.salt.into()
    }

    /// The bytes of the index, as `obj::stable_index` makes them.
    pub(crate) fn to_bits(self) -> u64 {
        let [index_low, index_high] = self.col_index.to_le_bytes();
        let [a, b, c, d] = self.salt.to_le_bytes();
        u64::from_le_bytes([self.is_column.into(), self.is_collection.into(), index_low, index_high, a, b, c, d])
    }
}

impl PartialEq for StableIndex {
    /// A column is compared by its index, an element by its key.
    fn eq(&self, other: &Self) -> bool {
        if self.is_column {
            self.col_index == other.col_index
        } else {
            self.salt == other.salt
        }
    }
}

const _: () = {
    assert!(size_of::<StableIndex>() == L::StableIndex_SIZE);
    assert!(offset_of!(StableIndex, is_column) == L::StableIndex_m_is_column);
    assert!(offset_of!(StableIndex, col_index) == L::StableIndex_m_col_index);
    assert!(offset_of!(StableIndex, salt) == L::StableIndex_m_salt);
};

/// `bool TransactLogEncoder::select_collection(ColKey, ObjKey, const StablePath&)`.
#[export_name = "_ZN5realm5_impl18TransactLogEncoder17select_collectionENS_6ColKeyENS_6ObjKeyERKNS_10StablePathE"]
pub(crate) extern "C-unwind" fn select_collection(
    this: &mut TransactLogEncoder,
    col_key: i64,
    key: i64,
    path: &StdVec<StableIndex>,
) -> bool {
    let nested = path.as_slice().get(1..).unwrap_or_default();
    let instr =
        if nested.is_empty() { L::Instruction_SelectCollection } else { L::Instruction_SelectCollectionByPath };
    this.append_instr(instr, &[Arg::I(col_key), Arg::I(key)]); // Throws
    if !nested.is_empty() {
        this.append_number(Arg::U(nested.len() as u64)); // Throws
        for index in nested {
            this.append_number(Arg::I(i64::from(index.salt))); // Throws
        }
    }
    true
}

/// `void TransactLogEncoder::encode_string(StringData)`: the size as a
/// `size_t`, then the bytes.
///
/// # Safety
/// `string` must be readable.
#[export_name = "_ZN5realm5_impl18TransactLogEncoder13encode_stringENS_10StringDataE"]
pub unsafe extern "C-unwind" fn encode_string(this: &mut TransactLogEncoder, string: StringData) {
    // SAFETY: same contract.
    let bytes = unsafe { string.as_bytes() }.unwrap_or_default();
    let size = Arg::U(bytes.len() as u64).encode();
    this.append(MAX_BYTES + bytes.len(), [size.as_ref(), bytes]); // Throws
}

/// `[[noreturn]] void TransactLogParser::parser_error() const`:
/// `throw Exception(ErrorCodes::BadChangeset, "Bad transaction log");`
#[export_name = "_ZNK5realm5_impl17TransactLogParser12parser_errorEv"]
pub extern "C-unwind" fn parser_error(_this: *const u8) -> ! {
    let msg = b"Bad transaction log";
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let e = PendingException::new(L::Exception_SIZE);
        exception_c1(e.ptr(), L::ErrorCodes_BadChangeset, msg.len(), msg.as_ptr()); // Throws
        e.throw(&raw const TYPEINFO_EXCEPTION, exception_d1)
    }
}
