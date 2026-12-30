//! Port of `realm/impl/transact_log.cpp` and of the header with its templates: the encoder of the transaction log, and in
//! `parser` what reads one.
//!
//! The log of a commit is stored in the history in the file, so its bytes are part of the format. See `log_ints.rs` for
//! those of an integer.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;

pub(crate) mod parser;

use crate::abi::layout as L;
use crate::error_codes::code::BadChangeset;
use crate::log_ints::{encode_i64, encode_u64, Encoded};
use crate::throw::{throw, Class};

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

/// `TransactLogEncoder` and its stream: the instructions of a write transaction.
#[derive(Default)]
pub(crate) struct TransactLog(Vec<u8>);

impl TransactLog {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// `append_simple_instr(instr, args...)`
    pub(crate) fn append(&mut self, instr: i64, args: &[Arg]) {
        self.append_number(Arg::I(instr));
        args.iter().for_each(|&arg| self.append_number(arg));
    }

    /// `append_simple_instr(number)`, where the number continues an instruction.
    fn append_number(&mut self, number: Arg) {
        self.0.extend_from_slice(number.encode().as_ref());
    }

    /// `select_table(key)`
    pub(crate) fn select_table(&mut self, key: u32) {
        let levels = 0;
        self.append(L::Instruction_SelectTable, &[Arg::U(levels), Arg::U(u64::from(key))]);
    }

    /// `select_collection(col_key, key, path)`
    pub(crate) fn select_collection(&mut self, col_key: i64, key: i64, path: &[StableIndex]) {
        let nested = path.get(1..).unwrap_or_default();
        let instr =
            if nested.is_empty() { L::Instruction_SelectCollection } else { L::Instruction_SelectCollectionByPath };
        self.append(instr, &[Arg::I(col_key), Arg::I(key)]);
        if !nested.is_empty() {
            self.append_number(Arg::U(nested.len() as u64));
            for index in nested {
                self.append_number(Arg::I(i64::from(index.salt)));
            }
        }
    }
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

    /// The index with these bytes, as [`to_bits`](Self::to_bits) gives them.
    pub(crate) fn from_bits(bits: u64) -> Self {
        let [is_column, is_collection, index_low, index_high, a, b, c, d] = bits.to_le_bytes();
        StableIndex {
            is_column: is_column != 0,
            is_collection: is_collection != 0,
            col_index: i16::from_le_bytes([index_low, index_high]),
            salt: i32::from_le_bytes([a, b, c, d]),
        }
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

/// `TransactLogParser::parser_error()`
fn parser_error() -> ! {
    throw(Class::Exception, BadChangeset, b"Bad transaction log")
}
