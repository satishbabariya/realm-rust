//! The members of `Replication`, its header-inline constructor and destructor, and the
//! instructions that classes outside of `replication.cpp` add.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::mem::offset_of;
use core::ptr::null;

use crate::abi::layout as L;
use crate::char_buffer::Buffer;
use crate::collection::base::CollectionBase;
use crate::libstdcxx::{LocalVec, VecCell};
use crate::logger::Logger;
use crate::table::Table;
use crate::transact_log::{Arg, StableIndex, TransactLogEncoder};
use crate::types::{BinaryData, StringData};

/// `_impl::TransactLogBufferStream`, where the encoder writes.
#[repr(C)]
struct BufferStream {
    vptr: *const u8,
    buffer: Buffer,
}
const _: () = assert!(size_of::<BufferStream>() == L::TransactLogBufferStream_SIZE);
const _: () = assert!(offset_of!(BufferStream, buffer) == L::TransactLogBufferStream_m_buffer);

/// `Replication::CollectionId`: a collection of an object.
#[repr(C)]
pub(super) struct CollectionId {
    table_key: u32,
    object_key: i64,
    path: LocalVec<StableIndex>,
}
const _: () = assert!(size_of::<CollectionId>() == L::CollectionId_SIZE);
const _: () = assert!(offset_of!(CollectionId, table_key) == L::CollectionId_table_key);
const _: () = assert!(offset_of!(CollectionId, object_key) == L::CollectionId_object_key);
const _: () = assert!(offset_of!(CollectionId, path) == L::CollectionId_path);

impl CollectionId {
    /// `CollectionId()`: no collection.
    pub(super) const NULL: Self = CollectionId {
        table_key: L::TableKey_null_value,
        object_key: L::ObjKey_null_value,
        path: LocalVec::new(),
    };

    /// `CollectionId(collection)`
    pub(super) fn of(collection: &CollectionBase) -> Self {
        CollectionId {
            table_key: collection.table().key(), // Throws
            object_key: collection.owner_key(),
            path: collection.stable_path(), // Throws
        }
    }
}

impl PartialEq for CollectionId {
    fn eq(&self, other: &Self) -> bool {
        self.object_key == other.object_key && self.table_key == other.table_key && self.path[..] == other.path[..]
    }
}

/// The memory of a C++ `Replication`. The encoder has a pointer to the stream, so it must stay in
/// place. A reference to one is a promise that it is constructed. What changes is in cells.
#[repr(C)]
pub struct ReplicationBase {
    vptr: *const u8,
    /// Only the encoder changes this, while it adds an instruction.
    stream: UnsafeCell<BufferStream>,
    encoder: UnsafeCell<TransactLogEncoder>,
    /// Null, or a logger that outlives this.
    logger: Cell<*const Logger>,
    /// Only for comparison: the table can be gone.
    pub(super) selected_table: Cell<*const Table>,
    pub(super) selected_obj: Cell<i64>,
    pub(super) selected_obj_is_newly_created: Cell<bool>,
    pub(super) selected_collection: Cell<CollectionId>,
    /// For each table of the group, the object that was created last. It has null keys.
    pub(super) most_recently_created_object: VecCell<i64>,
}
const _: () = {
    assert!(size_of::<ReplicationBase>() == L::Replication_SIZE);
    assert!(offset_of!(ReplicationBase, stream) == L::Replication_m_stream);
    assert!(offset_of!(ReplicationBase, encoder) == L::Replication_m_encoder);
    assert!(offset_of!(ReplicationBase, logger) == L::Replication_m_logger);
    assert!(offset_of!(ReplicationBase, selected_table) == L::Replication_m_selected_table);
    assert!(offset_of!(ReplicationBase, selected_obj) == L::Replication_m_selected_obj);
    assert!(
        offset_of!(ReplicationBase, selected_obj_is_newly_created) == L::Replication_m_selected_obj_is_newly_created
    );
    assert!(offset_of!(ReplicationBase, selected_collection) == L::Replication_m_selected_collection);
    assert!(
        offset_of!(ReplicationBase, most_recently_created_object) == L::Replication_m_most_recently_created_object
    );
};

impl ReplicationBase {
    /// `Replication()`, for a class with the vptr `vptr`.
    ///
    /// # Safety
    /// `this` must point to memory for the object, where it stays.
    pub(crate) unsafe fn construct(this: *mut Self, vptr: *const u8) {
        extern "C" {
            #[link_name = "_ZTVN5realm5_impl23TransactLogBufferStreamE"]
            static VTABLE_TRANSACT_LOG_BUFFER_STREAM: [*const u8; 0];
        }
        // SAFETY: same contract.
        unsafe {
            this.write(ReplicationBase {
                vptr,
                stream: UnsafeCell::new(BufferStream {
                    vptr: (&raw const VTABLE_TRANSACT_LOG_BUFFER_STREAM).cast::<u8>().wrapping_add(16),
                    buffer: Buffer::new(),
                }),
                encoder: UnsafeCell::new(TransactLogEncoder::new((&raw mut (*this).stream).cast())),
                logger: Cell::new(null()),
                selected_table: Cell::new(null()),
                selected_obj: Cell::new(L::ObjKey_null_value),
                selected_obj_is_newly_created: Cell::new(false),
                selected_collection: Cell::new(CollectionId::NULL),
                most_recently_created_object: VecCell::new(),
            });
        }
    }

    /// `~Replication()`: destroys the members in reverse order.
    ///
    /// # Safety
    /// `this` must be a constructed `Replication` that is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (*this).most_recently_created_object.free();
            (&raw mut (*this).selected_collection).drop_in_place();
            (&raw mut (*this).stream).drop_in_place();
        }
    }

    pub(super) fn as_ptr(&self) -> *mut u8 {
        core::ptr::from_ref(self).cast_mut().cast()
    }

    /// Runs `f` with the encoder. It must not use this `Replication`.
    pub(super) fn encode<R>(&self, f: impl FnOnce(&mut TransactLogEncoder) -> R) -> R {
        // SAFETY: nothing else uses the encoder until `f` returns. The encoder reaches the stream
        // with its own pointer.
        f(unsafe { &mut *self.encoder.get() })
    }

    /// `m_encoder.append_simple_instr(instr, args...)`
    pub(super) fn append(&self, instr: i64, args: &[Arg]) {
        self.encode(|encoder| encoder.append_instr(instr, args)); // Throws
    }

    /// The buffer of the stream: its start, which is null if there is none, and its size.
    fn buffer(&self) -> (*mut u8, usize) {
        // SAFETY: the encoder does not run now.
        let buffer = unsafe { &(*self.stream.get()).buffer };
        (buffer.as_ptr(), buffer.as_slice().len())
    }

    /// Makes the encoder write from the start of the buffer.
    pub(super) fn reset_encoder(&self) {
        let (start, size) = self.buffer();
        // SAFETY: only the encoder uses the buffer.
        self.encode(|encoder| unsafe { encoder.set_buffer(start, start.wrapping_add(size)) });
    }

    /// `get_uncommitted_changes()`: what the encoder has written. It is there until the next change.
    pub(super) fn uncommitted_changes(&self) -> BinaryData {
        let (start, _) = self.buffer();
        let end = self.encode(|encoder| encoder.write_position());
        BinaryData { data: start, size: end.addr() - start.addr() }
    }

    /// # Safety
    /// `logger` must be null, or a logger for as long as this is used.
    pub(super) unsafe fn set_logger(&self, logger: *const Logger) {
        self.logger.set(logger);
    }

    /// `get_logger()`
    pub(super) fn logger(&self) -> Option<&Logger> {
        // SAFETY: the logger outlives this.
        unsafe { self.logger.get().as_ref() }
    }

    /// `would_log(level)`: the logger, if its own category has messages of this level.
    pub(super) fn would_log(&self, level: i32) -> Option<&Logger> {
        self.logger().filter(|logger| logger.would_log(logger.category(), level))
    }
}

/// `void Replication::rename_column(const Table*, ColKey, StringData)`
#[export_name = "_ZN5realm11Replication13rename_columnEPKNS_5TableENS_6ColKeyENS_10StringDataE"]
pub(crate) extern "C-unwind" fn rename_column(this: &ReplicationBase, table: &Table, col_key: i64, _name: StringData) {
    this.select_table(table); // Throws
    this.append(L::Instruction_RenameColumn, &[Arg::I(col_key)]); // Throws
}

/// `void Replication::typed_link_change(const Table*, ColKey, TableKey)`: the key is encoded as an
/// `int64_t`.
#[export_name = "_ZN5realm11Replication17typed_link_changeEPKNS_5TableENS_6ColKeyENS_8TableKeyE"]
pub(crate) extern "C-unwind" fn typed_link_change(
    this: &ReplicationBase,
    table: &Table,
    col_key: i64,
    destination: u32,
) {
    this.select_table(table); // Throws
    this.append(L::Instruction_TypedLinkChange, &[Arg::I(col_key), Arg::I(i64::from(destination))]); // Throws
}
