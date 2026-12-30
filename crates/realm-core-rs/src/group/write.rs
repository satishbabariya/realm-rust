//! Writing a group to a stream, as a file of its own.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::{target_file_format_version, DestroyGuard, Group, HistoryVersion, TYPE_HAS_REFS, TYPE_NORMAL};
use crate::abi::array::{ArrayCell, LocalArray, HEADER_SIZE};
use crate::abi::layout as L;
use crate::alloc_slab::{Header, SlabAlloc, StreamingFooter};
use crate::cxx::with_object;
use crate::file::{page_size, set_encryption_key, File};
use crate::file_mapper::round_up_to_page_size;
use crate::file_stream::FileStream;
use crate::output_stream::OutputStream;

fn tagged(value: u64) -> i64 {
    ((value << 1) | 1) as i64
}

// ---------------------------------------------------------------------------
// The writers
// ---------------------------------------------------------------------------

/// `TableWriter::HistoryInfo`
#[derive(Default)]
struct HistoryInfo {
    history_ref: usize,
    history_type: i32,
    history_schema_version: i32,
    sync_file_id: u64,
}

/// What to write of the history of a group.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryPart {
    None,
    All,
    /// All but the number of this client. C++ has the class `NoClientFileIdWriter` for this.
    WithoutFileId,
}

impl Group {
    /// `DefaultTableWriter::write_history(out)`: nothing for a group without a history, or if the history is not
    /// wanted.
    fn write_history(&self, out: &OutputStream, part: HistoryPart) -> HistoryInfo {
        let mut info = HistoryInfo::default();
        let history_ref = self.history_ref();
        if history_ref != 0 {
            let HistoryVersion { history_type, history_schema_version, .. } = HistoryVersion::of(self.top());
            if part == HistoryPart::None || history_type == 0 {
                return info;
            }
            info.history_type = history_type;
            info.history_schema_version = history_schema_version;
            // SAFETY: the history is a tree of nodes in the allocator of the group.
            info.history_ref = unsafe {
                let history = LocalArray::new(self.slab_alloc().as_ptr());
                history.init_from_ref(history_ref);
                history.write_all(out, true) // Throws
            };
        }
        if part != HistoryPart::WithoutFileId {
            info.sync_file_id = self.sync_file_id();
        }
        info
    }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// `Array array(alloc); array.create(type); array.write(out, true)`, and frees the node at the end of the
/// scope that the guard is in.
fn write_empty_list(list: &ArrayCell, out: &OutputStream) -> usize {
    // SAFETY: the caller made the node, which has nothing below it.
    unsafe { list.write_all(out, true) } // Throws
}

/// Writes all but the header and the footer. Returns the ref of the top array, and the size of the file up
/// to its end.
fn write_nodes(out: &OutputStream, group: &Group, version: u64, part: HistoryPart) -> (usize, usize) {
    // SAFETY: the arrays of an attached group are trees of nodes.
    let (names_ref, tables_ref) =
        unsafe { (group.table_names().write_all(out, true), group.tables().write_all(out, true)) }; // Throws

    let write_top = |alloc: &SlabAlloc| {
        alloc.attach_empty(); // Throws
        // SAFETY: the allocator outlives the arrays.
        let new_array = || unsafe { LocalArray::new(alloc.as_ptr()) };
        let top = new_array();
        top.create(TYPE_HAS_REFS, false, 0, 0); // Throws
        // The nodes below it are only in the stream.
        let _guard = DestroyGuard(&top);
        top.push(names_ref as i64); // Throws
        top.push(tables_ref as i64); // Throws
        top.push(0); // Throws
        let mut top_len = 3;

        if version != 0 {
            let history = group.write_history(out, part); // Throws

            // The free list: the positions, sizes and versions of the free chunks.
            let lists = [new_array(), new_array(), new_array()];
            let [positions, sizes, versions] = &lists;
            positions.create(TYPE_NORMAL, false, 0, 0); // Throws
            let _positions_guard = DestroyGuard(positions);
            sizes.create(TYPE_NORMAL, false, 0, 0); // Throws
            let _sizes_guard = DestroyGuard(sizes);
            versions.create(TYPE_NORMAL, false, 0, 0); // Throws
            let _versions_guard = DestroyGuard(versions);
            for list_ref in lists.each_ref().map(|list| write_empty_list(list, out)) {
                top.push(list_ref as i64); // Throws
            }
            top.push(tagged(version)); // Throws
            top_len = 7;

            if history.history_type != 0 {
                top.push(tagged(history.history_type as u64)); // Throws
                top.push(history.history_ref as i64); // Throws
                top.push(tagged(history.history_schema_version as u64)); // Throws
                top.push(tagged(history.sync_file_id)); // Throws
                top_len = L::Group_s_group_max_size;
            }
        }

        // The size of the file is in the top array itself. Its elements are made wide enough for the
        // largest size that it can be, so that the size does not change any more.
        let top_ref = out.next_ref();
        let max_file_size = top_ref + HEADER_SIZE + top_len * size_of::<u64>();
        top.ensure_minimum_width(tagged(max_file_size as u64)); // Throws
        let file_size = top_ref + top.byte_size();
        top.set(L::Group_s_file_size_ndx, tagged(file_size as u64)); // Throws
        // SAFETY: the array is attached.
        unsafe { top.write_all(out, false) }; // Throws
        (top_ref, file_size)
    };
    // SAFETY: this constructs the allocator, and nothing uses its nodes afterwards.
    unsafe { with_object(|alloc| SlabAlloc::construct(alloc), |alloc| SlabAlloc::destroy(alloc), write_top) } // Throws
}

/// The bytes from here to the end of the last page, if the footer of the file is to be at that end.
fn padding_before_footer(file_size: usize) -> usize {
    let size = file_size + size_of::<StreamingFooter>();
    round_up_to_page_size(size) - size
}

impl Group {
    /// `write(out, pad_for_encryption, version, writer)`. Without a version, only the tables are written.
    fn write(&self, out: &OutputStream, pad_for_encryption: bool, version: u64, part: HistoryPart) {
        let has_top_array = self.top().is_attached();
        let file_format_version = match self.file_format_version() {
            _ if !has_top_array => 0,
            0 => target_file_format_version(0, 0),
            version => version,
        };
        out.write(Header::streaming(file_format_version).as_bytes()); // Throws

        let (top_ref, file_size) =
            if has_top_array { write_nodes(out, self, version, part) } else { (0, size_of::<Header>()) }; // Throws
        if pad_for_encryption {
            out.write(&vec![0; padding_before_footer(file_size)]); // Throws
        }

        // `StreamingFooter`
        let mut footer = [0; size_of::<StreamingFooter>()];
        footer[..8].copy_from_slice(&(top_ref as u64).to_ne_bytes());
        footer[8..].copy_from_slice(&L::SlabAlloc_footer_magic_cookie.to_ne_bytes());
        out.write(&footer); // Throws
    }

    /// `write(file, encryption_key, version, writer)`
    pub(crate) fn write_file(&self, file: &File, key: Option<&[u8; 64]>, version: u64, part: HistoryPart) {
        /// The largest buffer: 1/256 of the data, at most this.
        const MAX_BUFFER_SIZE: usize = 64 * 1024 * 1024;
        set_encryption_key(file, key); // Throws
        let min_size = (self.used_space() >> 8).min(MAX_BUFFER_SIZE);
        let mut buffer_size = page_size();
        while buffer_size < min_size {
            buffer_size <<= 1;
        }
        let out = OutputStream::new(FileStream::new(file, buffer_size));
        self.write(&out, key.is_some(), version, part); // Throws
        out.flush(); // Throws
    }

    /// `write(path, encryption_key, version, write_history)`: makes a new file.
    pub(crate) fn write_path(&self, path: &[u8], key: Option<&[u8; 64]>, version: u64, write_history: bool) {
        let part = if write_history { HistoryPart::All } else { HistoryPart::None };
        File::with_new(|file| {
            file.open(path, L::File_access_ReadWrite, L::File_create_Must, 0); // Throws
            self.write_file(file, key, version, part); // Throws
        });
    }
}
