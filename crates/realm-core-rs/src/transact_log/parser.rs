//! `TransactLogParser`, which reads the instructions of a transaction log, and the streams that it
//! reads from.

use core::marker::PhantomData;
use core::ptr::null;

use super::{parser_error, StableIndex};
use crate::abi::layout as L;
use crate::format::Header;
use crate::char_buffer::Buffer;
use crate::column_binary::BinaryIterator;
use crate::compression::InputStream;
use crate::cxx::with_string;
use crate::history::handle::HistoryRef;
use crate::libstdcxx::{LocalVec, StdString};
use crate::log_ints::{self, Int};

/// A `util::InputStream`, with blocks that stay readable during `'a`.
pub(crate) trait BlockStream<'a> {
    /// `next_block()`: an empty block is the end.
    fn next_block(&mut self) -> &'a [u8];
}

/// A stream that is a C++ object.
pub(crate) struct CxxStream<'a>(InputStream, PhantomData<&'a [u8]>);

impl CxxStream<'_> {
    /// # Safety
    /// The stream must be constructed, and used by nothing else during `'a`, in which all its blocks
    /// must stay readable.
    pub(crate) unsafe fn new(stream: InputStream) -> Self {
        CxxStream(stream, PhantomData)
    }
}

impl<'a> BlockStream<'a> for CxxStream<'a> {
    fn next_block(&mut self) -> &'a [u8] {
        // SAFETY: `new` requires this.
        unsafe { self.0.next_block() } // Throws
    }
}

/// `util::SimpleInputStream`: a stream with this one block.
pub(crate) struct OneBlock<'a>(pub(crate) &'a [u8]);

impl<'a> BlockStream<'a> for OneBlock<'a> {
    fn next_block(&mut self) -> &'a [u8] {
        core::mem::take(&mut self.0)
    }
}

const BUFFERS: usize = 8;

/// `_impl::ChangesetInputStream`: the changesets of a history, of which it gets [`BUFFERS`] at a
/// time.
pub(crate) struct ChangesetStream<'a> {
    history: HistoryRef<'a>,
    /// The versions whose changesets it did not get yet.
    begin_version: u64,
    end_version: u64,
    /// The first `len` are changesets, of which those from `next` on are not read yet.
    changesets: [BinaryIterator<'a>; BUFFERS],
    next: usize,
    len: usize,
}

impl<'a> ChangesetStream<'a> {
    /// The changesets that lead from version `begin` to `end`.
    ///
    /// # Safety
    /// The history must have them, and must not change during `'a`.
    pub(crate) unsafe fn new(history: HistoryRef<'a>, begin: u64, end: u64) -> Self {
        let mut stream = ChangesetStream {
            history,
            begin_version: begin,
            end_version: end,
            changesets: [BinaryIterator::EMPTY; BUFFERS],
            next: 0,
            len: 0,
        };
        stream.get_changesets();
        stream
    }

    fn get_changesets(&mut self) {
        self.len = self.end_version.wrapping_sub(self.begin_version).min(BUFFERS as u64) as usize;
        self.next = 0;
        if self.len != 0 {
            // SAFETY: `new` requires the history to have them.
            unsafe { self.history.get_changesets(self.begin_version, &mut self.changesets[..self.len]) };
            self.begin_version = self.begin_version.wrapping_add(self.len as u64);
        }
    }
}

impl<'a> BlockStream<'a> for ChangesetStream<'a> {
    fn next_block(&mut self) -> &'a [u8] {
        while self.next < self.len {
            let chunk = self.changesets[self.next].get_next();
            if !chunk.is_empty() {
                return chunk;
            }
            self.next += 1;
            if self.next == self.len {
                self.get_changesets();
            }
        }
        &[]
    }
}

/// `InstructionHandler`: what to do for the instructions. The functions of all handlers in C++
/// return `true` or throw, so these return nothing.
///
/// # Safety
/// The arguments are from the log, and the functions need them to be right: that a table which is
/// selected or changed exists, for example.
pub(crate) trait InstructionHandler {
    unsafe fn select_table(&mut self, key: u32);
    unsafe fn modify_object(&mut self, col: i64, key: i64);
    unsafe fn create_object(&mut self, key: i64);
    unsafe fn remove_object(&mut self, key: i64);
    unsafe fn collection_set(&mut self, ndx: usize);
    unsafe fn collection_insert(&mut self, ndx: usize);
    unsafe fn collection_move(&mut self, from: usize, to: usize);
    unsafe fn collection_erase(&mut self, ndx: usize);
    unsafe fn collection_clear(&mut self, old_size: usize);
    /// `path` is a `StablePath` (`std::vector<StableIndex>`).
    unsafe fn select_collection(&mut self, col: i64, key: i64, path: *const u8);
    unsafe fn insert_column(&mut self, col: i64);
    unsafe fn erase_column(&mut self, col: i64);
    unsafe fn rename_column(&mut self, col: i64);
    unsafe fn insert_group_level_table(&mut self, key: u32);
    unsafe fn erase_class(&mut self, key: u32);
    unsafe fn rename_class(&mut self, key: u32);
    unsafe fn typed_link_change(&mut self, col: i64, dest: u32);
    unsafe fn parse_complete(&mut self);
}

/// An instruction with its operands. Those for sets and dictionaries are read as the ones for
/// lists that do the same.
enum Instruction {
    SelectTable { key: u32 },
    ModifyObject { col: i64, key: i64 },
    CreateObject { key: i64 },
    RemoveObject { key: i64 },
    CollectionSet { ndx: usize },
    CollectionInsert { ndx: usize },
    CollectionMove { from: usize, to: usize },
    CollectionErase { ndx: usize },
    CollectionClear { old_size: usize },
    SelectCollection { col: i64, key: i64, path: LocalVec<StableIndex> },
    InsertColumn { col: i64 },
    EraseColumn { col: i64 },
    RenameColumn { col: i64 },
    InsertGroupLevelTable { key: u32 },
    EraseGroupLevelTable { key: u32 },
    RenameGroupLevelTable { key: u32 },
    TypedLinkChange { col: i64, dest: u32 },
}

impl Instruction {
    /// Whether it changes the schema.
    fn is_schema_change(&self) -> bool {
        matches!(
            self,
            Instruction::InsertColumn { .. }
                | Instruction::EraseColumn { .. }
                | Instruction::RenameColumn { .. }
                | Instruction::InsertGroupLevelTable { .. }
                | Instruction::EraseGroupLevelTable { .. }
                | Instruction::RenameGroupLevelTable { .. }
        )
    }

    /// # Safety
    /// As the handler says.
    unsafe fn apply<H: InstructionHandler>(self, handler: &mut H) {
        // SAFETY: same contract.
        unsafe {
            // Throws
            match self {
                Instruction::SelectTable { key } => handler.select_table(key),
                Instruction::ModifyObject { col, key } => handler.modify_object(col, key),
                Instruction::CreateObject { key } => handler.create_object(key),
                Instruction::RemoveObject { key } => handler.remove_object(key),
                Instruction::CollectionSet { ndx } => handler.collection_set(ndx),
                Instruction::CollectionInsert { ndx } => handler.collection_insert(ndx),
                Instruction::CollectionMove { from, to } => handler.collection_move(from, to),
                Instruction::CollectionErase { ndx } => handler.collection_erase(ndx),
                Instruction::CollectionClear { old_size } => handler.collection_clear(old_size),
                Instruction::SelectCollection { col, key, path } => {
                    handler.select_collection(col, key, (&raw const path).cast())
                }
                Instruction::InsertColumn { col } => handler.insert_column(col),
                Instruction::EraseColumn { col } => handler.erase_column(col),
                Instruction::RenameColumn { col } => handler.rename_column(col),
                Instruction::InsertGroupLevelTable { key } => handler.insert_group_level_table(key),
                Instruction::EraseGroupLevelTable { key } => handler.erase_class(key),
                Instruction::RenameGroupLevelTable { key } => handler.rename_class(key),
                Instruction::TypedLinkChange { col, dest } => handler.typed_link_change(col, dest),
            }
        }
    }
}

const SET_INSERT: i64 = 40;
const SET_ERASE: i64 = 41;
const SET_CLEAR: i64 = 42;
const DICTIONARY_INSERT: i64 = 37;
const DICTIONARY_SET: i64 = 38;
const DICTIONARY_ERASE: i64 = 39;
const DICTIONARY_CLEAR: i64 = 44;

/// `Table::max_string_size`
const MAX_STRING_SIZE: usize = 0xFF_FFF8 - size_of::<Header>() - 1;

fn error() -> ! {
    parser_error(null()) // Throws
}

/// The parser. All its functions throw if the log is not valid.
struct Parser<'s, 'a> {
    stream: &'s mut dyn BlockStream<'a>,
    /// What is left of the block.
    block: &'a [u8],
    string_buffer: &'s mut StdString,
}

impl Parser<'_, '_> {
    /// `next_input_buffer()`: whether there is another block.
    fn next_block(&mut self) -> bool {
        self.block = self.stream.next_block(); // Throws
        !self.block.is_empty()
    }

    fn has_next(&mut self) -> bool {
        !self.block.is_empty() || self.next_block()
    }

    /// `read_char`: `None` at the end.
    fn byte(&mut self) -> Option<u8> {
        if !self.has_next() {
            return None;
        }
        let (&byte, rest) = self.block.split_first()?;
        self.block = rest;
        Some(byte)
    }

    /// `read_int<T>()`
    fn int<T: Int>(&mut self) -> T {
        log_ints::decode(|| self.byte()).unwrap_or_else(|| error())
    }

    fn ndx(&mut self) -> usize {
        self.int::<u64>() as usize
    }

    /// `read_string(m_string_buffer)`, without the result.
    fn skip_string(&mut self) {
        let size = self.ndx();
        if size > MAX_STRING_SIZE {
            error()
        }
        if let Some((_, rest)) = self.block.split_at_checked(size) {
            self.block = rest;
            return;
        }
        // C++ reads a string that is in more than one block into the buffer.
        self.string_buffer.clear();
        self.string_buffer.resize(size, 0); // Throws
        let mut rest = size;
        while rest > self.block.len() {
            rest -= self.block.len();
            if !self.next_block() {
                error()
            }
        }
        self.block = &self.block[rest..];
    }

    /// The index of an instruction for a dictionary, after the type and the key.
    fn dictionary_ndx(&mut self) -> usize {
        self.int::<i32>();
        self.skip_string();
        self.ndx()
    }

    /// The first part of `parse_one`.
    fn instruction(&mut self) -> Instruction {
        let instruction = i64::from(self.byte().unwrap_or_else(|| error()));
        match instruction {
            L::Instruction_Set => Instruction::ModifyObject { col: self.int(), key: self.int() },
            L::Instruction_CreateObject => Instruction::CreateObject { key: self.int() },
            L::Instruction_RemoveObject => Instruction::RemoveObject { key: self.int() },
            L::Instruction_SelectTable => {
                self.int::<i32>(); // levels
                Instruction::SelectTable { key: self.int() }
            }
            L::Instruction_CollectionSet => Instruction::CollectionSet { ndx: self.ndx() },
            L::Instruction_CollectionInsert | SET_INSERT => Instruction::CollectionInsert { ndx: self.ndx() },
            L::Instruction_CollectionMove => Instruction::CollectionMove { from: self.ndx(), to: self.ndx() },
            L::Instruction_CollectionErase | SET_ERASE => Instruction::CollectionErase { ndx: self.ndx() },
            L::Instruction_CollectionClear | SET_CLEAR | DICTIONARY_CLEAR => {
                Instruction::CollectionClear { old_size: self.ndx() }
            }
            DICTIONARY_INSERT => Instruction::CollectionInsert { ndx: self.dictionary_ndx() },
            DICTIONARY_SET => Instruction::CollectionSet { ndx: self.dictionary_ndx() },
            DICTIONARY_ERASE => Instruction::CollectionErase { ndx: self.dictionary_ndx() },
            L::Instruction_SelectCollection | L::Instruction_SelectCollectionByPath => {
                let (col, key) = (self.int(), self.int());
                let is_nested = instruction == L::Instruction_SelectCollectionByPath;
                let nesting_level = if is_nested { self.int::<u32>() } else { 0 };
                let mut path = LocalVec::new();
                path.push(StableIndex::column(col, 0)); // Throws
                for _ in 0..nesting_level {
                    path.push(StableIndex::element(self.int())); // Throws
                }
                Instruction::SelectCollection { col, key, path }
            }
            L::Instruction_InsertColumn => Instruction::InsertColumn { col: self.int() },
            L::Instruction_EraseColumn => Instruction::EraseColumn { col: self.int() },
            L::Instruction_RenameColumn => Instruction::RenameColumn { col: self.int() },
            L::Instruction_InsertGroupLevelTable => Instruction::InsertGroupLevelTable { key: self.int() },
            L::Instruction_EraseGroupLevelTable => Instruction::EraseGroupLevelTable { key: self.int() },
            L::Instruction_RenameGroupLevelTable => Instruction::RenameGroupLevelTable { key: self.int() },
            L::Instruction_TypedLinkChange => Instruction::TypedLinkChange { col: self.int(), dest: self.int() },
            // `instr_SetDefault` is never in a log.
            _ => error(),
        }
    }
}

/// Runs `f` with a parser for `stream`.
fn with_parser<'a>(stream: &mut dyn BlockStream<'a>, f: impl FnOnce(&mut Parser<'_, 'a>)) {
    // C++ has a buffer of this size, which it does not use.
    let mut input_buffer = Buffer::new();
    input_buffer.reserve(0, 1024); // Throws
    with_string(b"", |string_buffer| f(&mut Parser { stream, block: &[], string_buffer })) // Throws
}

/// `parse_transact_log(is, handler)`
///
/// # Safety
/// As the handler says.
pub(crate) unsafe fn parse_transact_log<H: InstructionHandler>(stream: &mut dyn BlockStream<'_>, handler: &mut H) {
    with_parser(stream, |parser| {
        while parser.has_next() {
            // SAFETY: same contract.
            unsafe { parser.instruction().apply(handler) } // Throws
        }
        // SAFETY: same contract.
        unsafe { handler.parse_complete() } // Throws
    })
}

/// `TransactLogParser().parse(is, advancer)` with a `TransactAdvancer`: whether the log changes the
/// schema.
pub(crate) fn has_schema_change(stream: &mut dyn BlockStream<'_>) -> bool {
    let mut result = false;
    with_parser(stream, |parser| {
        while parser.has_next() {
            result |= parser.instruction().is_schema_change(); // Throws
        }
    });
    result
}
