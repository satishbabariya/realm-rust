//! The members of `Replication`, its header-inline constructor and destructor, and the
//! instructions that classes outside of `replication.cpp` add.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;
use core::ptr::null_mut;

use super::do_select_table;
use crate::abi::layout as L;
use crate::char_buffer::Buffer;
use crate::libstdcxx::StdVec;
use crate::transact_log::{Arg, StableIndex, TransactLogEncoder};
use crate::types::StringData;

/// `_impl::TransactLogBufferStream`, where the encoder writes.
#[repr(C)]
struct BufferStream {
    vptr: *const u8,
    buffer: Buffer,
}
const _: () = assert!(size_of::<BufferStream>() == L::TransactLogBufferStream_SIZE);
const _: () = assert!(offset_of!(BufferStream, buffer) == L::TransactLogBufferStream_m_buffer);

/// `Replication::CollectionId`
#[repr(C)]
struct CollectionId {
    table_key: u32,
    object_key: i64,
    path: StdVec<StableIndex>,
}
const _: () = assert!(size_of::<CollectionId>() == L::CollectionId_SIZE);
const _: () = assert!(offset_of!(CollectionId, table_key) == L::CollectionId_table_key);
const _: () = assert!(offset_of!(CollectionId, object_key) == L::CollectionId_object_key);
const _: () = assert!(offset_of!(CollectionId, path) == L::CollectionId_path);

/// The memory of a C++ `Replication`. The encoder has a pointer to the stream, so it must stay in
/// place.
#[repr(C)]
pub struct ReplicationBase {
    vptr: *const u8,
    stream: BufferStream,
    encoder: TransactLogEncoder,
    logger: *mut u8,
    selected_table: *const u8,
    selected_obj: i64,
    selected_obj_is_newly_created: bool,
    selected_collection: CollectionId,
    most_recently_created_object: StdVec<i64>,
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
                stream: BufferStream {
                    vptr: (&raw const VTABLE_TRANSACT_LOG_BUFFER_STREAM).cast::<u8>().wrapping_add(16),
                    buffer: Buffer::new(),
                },
                encoder: TransactLogEncoder::new((&raw mut (*this).stream).cast()),
                logger: null_mut(),
                selected_table: null_mut(),
                selected_obj: L::ObjKey_null_value,
                selected_obj_is_newly_created: false,
                selected_collection: CollectionId {
                    table_key: L::TableKey_null_value,
                    object_key: L::ObjKey_null_value,
                    path: StdVec::EMPTY,
                },
                most_recently_created_object: StdVec::EMPTY,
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
            (*this).selected_collection.path.free();
            (&raw mut (*this).stream.buffer).drop_in_place();
        }
    }

    /// `select_table(table)`, then an instruction for that.
    ///
    /// # Safety
    /// `this` must be a constructed `Replication`, and `table` a constructed `Table`.
    unsafe fn append_table_instr(this: *mut Self, table: *const u8, instr: i64, args: &[Arg]) {
        // SAFETY: same contract. The stream does not use the encoder.
        unsafe {
            if table != (*this).selected_table {
                do_select_table(this.cast(), table); // Throws
            }
            (*this).encoder.append_instr(instr, args); // Throws
        }
    }
}

/// `void Replication::rename_column(const Table*, ColKey, StringData)`
///
/// # Safety
/// `this` must be a constructed `Replication`, and `table` a constructed `Table`.
#[export_name = "_ZN5realm11Replication13rename_columnEPKNS_5TableENS_6ColKeyENS_10StringDataE"]
pub(crate) unsafe extern "C-unwind" fn rename_column(
    this: *mut ReplicationBase,
    table: *const u8,
    col_key: i64,
    _name: StringData,
) {
    // SAFETY: same contract.
    unsafe {
        ReplicationBase::append_table_instr(this, table, L::Instruction_RenameColumn, &[Arg::I(col_key)]) // Throws
    }
}

/// `void Replication::typed_link_change(const Table*, ColKey, TableKey)`: the key is encoded as an
/// `int64_t`.
///
/// # Safety
/// As for [`rename_column`].
#[export_name = "_ZN5realm11Replication17typed_link_changeEPKNS_5TableENS_6ColKeyENS_8TableKeyE"]
pub(crate) unsafe extern "C-unwind" fn typed_link_change(
    this: *mut ReplicationBase,
    table: *const u8,
    col_key: i64,
    destination: u32,
) {
    let args = [Arg::I(col_key), Arg::I(i64::from(destination))];
    // SAFETY: same contract.
    unsafe { ReplicationBase::append_table_instr(this, table, L::Instruction_TypedLinkChange, &args) } // Throws
}
