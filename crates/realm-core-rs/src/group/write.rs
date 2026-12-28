//! Writing a group to a stream, as a file of its own.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::mem::offset_of;
use core::ptr::null;

use super::{target_file_format_version, DestroyGuard, Group, HistoryVersion, TYPE_HAS_REFS, TYPE_NORMAL};
use crate::abi::array::{vtable_fn, ArrayCell, LocalArray, HEADER_SIZE};
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, class_type_info, name_bytes, si_class_type_info, Slot};
use crate::alloc_slab::{Header, SlabAlloc, StreamingFooter};
use crate::char_buffer::CharArray;
use crate::cxx::{operator_delete, with_object, with_object_mut};
use crate::error_codes::code;
use crate::file::{page_size, set_encryption_key, File};
use crate::file_mapper::round_up_to_page_size;
use crate::file_stream::FileStreambuf;
use crate::libstdcxx::StdString;
use crate::memory_output_stream::{MemoryOutputStream, Ostream};
use crate::output_stream::OutputStream;
use crate::throw::{throw, Class};
use crate::types::StringData;

fn tagged(value: u64) -> i64 {
    ((value << 1) | 1) as i64
}

// ---------------------------------------------------------------------------
// The writers
// ---------------------------------------------------------------------------

/// `TableWriter::HistoryInfo`
#[repr(C)]
#[derive(Default)]
pub struct HistoryInfo {
    history_ref: usize,
    history_type: i32,
    history_schema_version: i32,
    sync_file_id: u64,
}
const _: () = {
    assert!(size_of::<HistoryInfo>() == L::Group_HistoryInfo_SIZE);
    assert!(offset_of!(HistoryInfo, sync_file_id) == 16);
};

impl HistoryInfo {
    pub(crate) fn without_file_id(self) -> Self {
        HistoryInfo { sync_file_id: 0, ..self }
    }
}

/// `Group::TableWriter`: writes the parts of a group. A derived class says what it writes.
#[repr(C)]
pub struct TableWriter {
    vptr: *const u8,
    group: Cell<*const Group>,
}
const _: () = assert!(offset_of!(TableWriter, group) == L::Group_TableWriter_m_group);

impl TableWriter {
    fn as_ptr(&self) -> *const u8 {
        (&raw const *self).cast()
    }

    /// `write_names(out)`, which is virtual. Returns the ref of what it wrote. So do the next two.
    fn write_names(&self, out: &mut OutputStream) -> usize {
        type Write = extern "C-unwind" fn(&TableWriter, &mut OutputStream) -> usize;
        // SAFETY: a writer has a vtable with this function.
        unsafe { vtable_fn::<Write>(self.as_ptr(), L::TableWriter_write_names_VSLOT)(self, out) } // Throws
    }

    /// `write_tables(out)`, which is virtual.
    fn write_tables(&self, out: &mut OutputStream) -> usize {
        type Write = extern "C-unwind" fn(&TableWriter, &mut OutputStream) -> usize;
        // SAFETY: as above.
        unsafe { vtable_fn::<Write>(self.as_ptr(), L::TableWriter_write_tables_VSLOT)(self, out) } // Throws
    }

    /// `write_history(out)`, which is virtual.
    fn write_history(&self, out: &mut OutputStream) -> HistoryInfo {
        type Write = extern "C-unwind" fn(&TableWriter, &mut OutputStream) -> HistoryInfo;
        // SAFETY: as above.
        unsafe { vtable_fn::<Write>(self.as_ptr(), L::TableWriter_write_history_VSLOT)(self, out) } // Throws
    }
}

/// `Group::DefaultTableWriter`, or a class with the same members that derives from it.
#[repr(C)]
pub struct DefaultTableWriter {
    base: TableWriter,
    should_write_history: bool,
}
const _: () = {
    assert!(size_of::<DefaultTableWriter>() == L::Group_DefaultTableWriter_SIZE);
    assert!(
        offset_of!(DefaultTableWriter, should_write_history) == L::Group_DefaultTableWriter_m_should_write_history
    );
};

impl DefaultTableWriter {
    pub(crate) fn new(should_write_history: bool) -> Self {
        // SAFETY: the vtable is that of the class.
        unsafe { Self::with_vtable(&VTABLE_DEFAULT_TABLE_WRITER, should_write_history) }
    }

    /// # Safety
    /// The vtable must have the functions of this class, or others with the same parameters.
    pub(crate) unsafe fn with_vtable(vtable: &'static [Slot; 7], should_write_history: bool) -> Self {
        let base = TableWriter { vptr: address_point(vtable), group: Cell::new(null()) };
        DefaultTableWriter { base, should_write_history }
    }

    /// The group that is written.
    fn group(&self) -> &Group {
        // SAFETY: a group sets this before it uses the writer.
        unsafe { self.base.group.get().as_ref() }.expect("the writer has a group")
    }

    /// `write_history(out)`: nothing for a group without a history, or if the history is not wanted.
    pub(crate) fn write_history(&self, out: &mut OutputStream) -> HistoryInfo {
        let group = self.group();
        let mut info = HistoryInfo::default();
        let history_ref = group.history_ref();
        if history_ref != 0 {
            let HistoryVersion { history_type, history_schema_version, .. } = HistoryVersion::of(group.top());
            if !self.should_write_history || history_type == 0 {
                return info;
            }
            info.history_type = history_type;
            info.history_schema_version = history_schema_version;
            // SAFETY: the history is a tree of nodes in the allocator of the group.
            info.history_ref = unsafe {
                let history = LocalArray::new(group.slab_alloc().as_ptr());
                history.init_from_ref(history_ref);
                history.write_all(out, true) // Throws
            };
        }
        info.sync_file_id = group.sync_file_id();
        info
    }
}

#[export_name = "_ZTSN5realm5Group11TableWriterE"]
pub static TS_TABLE_WRITER: [u8; 28] = name_bytes("N5realm5Group11TableWriterE\0");
#[export_name = "_ZTIN5realm5Group11TableWriterE"]
pub static TI_TABLE_WRITER: [Slot; 2] = class_type_info(&TS_TABLE_WRITER);

#[export_name = "_ZTSN5realm5Group18DefaultTableWriterE"]
pub static TS_DEFAULT_TABLE_WRITER: [u8; 35] = name_bytes("N5realm5Group18DefaultTableWriterE\0");
#[export_name = "_ZTIN5realm5Group18DefaultTableWriterE"]
pub static TI_DEFAULT_TABLE_WRITER: [Slot; 3] =
    si_class_type_info(&TS_DEFAULT_TABLE_WRITER, TI_TABLE_WRITER.as_ptr().cast());
#[export_name = "_ZTVN5realm5Group18DefaultTableWriterE"]
pub static VTABLE_DEFAULT_TABLE_WRITER: [Slot; 7] = [
    Slot::new(null()),
    Slot::new(TI_DEFAULT_TABLE_WRITER.as_ptr().cast()),
    Slot::new(default_table_writer_write_names as *const u8),
    Slot::new(default_table_writer_write_tables as *const u8),
    Slot::new(default_table_writer_write_history as *const u8),
    Slot::new(default_table_writer_d1 as *const u8),
    Slot::new(default_table_writer_d0 as *const u8),
];

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// `Array array(alloc); array.create(type); array.write(out, true)`, and frees the node at the end of the
/// scope that the guard is in.
fn write_empty_list(list: &ArrayCell, out: &mut OutputStream) -> usize {
    // SAFETY: the caller made the node, which has nothing below it.
    unsafe { list.write_all(out, true) } // Throws
}

/// Writes all but the header and the footer. Returns the ref of the top array, and the size of the file up
/// to its end.
fn write_nodes(out: &mut OutputStream, writer: &TableWriter, version: u64) -> (usize, usize) {
    let names_ref = writer.write_names(out); // Throws
    let tables_ref = writer.write_tables(out); // Throws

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
            let history = writer.write_history(out); // Throws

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

/// `Group::write(out, file_format_version, table_writer, no_top_array, pad_for_encryption, version)`
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
unsafe fn write_stream(
    out: *mut u8,
    file_format_version: i32,
    writer: &TableWriter,
    no_top_array: bool,
    pad_for_encryption: bool,
    version: u64,
) {
    // SAFETY: same contract.
    let mut out = unsafe { OutputStream::new(out) };
    let file_format_version = match file_format_version {
        _ if no_top_array => 0,
        0 => target_file_format_version(0, 0),
        version => version,
    };
    out.write(Header::streaming(file_format_version).as_bytes()); // Throws

    let (top_ref, file_size) =
        if no_top_array { (0, size_of::<Header>()) } else { write_nodes(&mut out, writer, version) }; // Throws

    if pad_for_encryption {
        let size = file_size + size_of::<StreamingFooter>();
        let padding_size = round_up_to_page_size(size) - size;
        if padding_size != 0 {
            let padding = CharArray::zeroed(padding_size); // Throws
            // SAFETY: the array has this size.
            out.write(unsafe { core::slice::from_raw_parts(padding.as_ptr(), padding_size) }); // Throws
        }
    }

    // `StreamingFooter`
    let mut footer = [0; size_of::<StreamingFooter>()];
    footer[..8].copy_from_slice(&(top_ref as u64).to_ne_bytes());
    footer[8..].copy_from_slice(&L::SlabAlloc_footer_magic_cookie.to_ne_bytes());
    out.write(&footer); // Throws
}

impl Group {
    /// `write(out, pad, version, writer)`
    ///
    /// # Safety
    /// `out` must be a constructed `std::ostream`.
    unsafe fn write(&self, out: *mut u8, pad: bool, version: u64, writer: &TableWriter) {
        writer.group.set(self);
        let no_top_array = !self.top().is_attached();
        // SAFETY: same contract.
        unsafe { write_stream(out, self.file_format_version(), writer, no_top_array, pad, version) } // Throws
    }

    /// `write(file, encryption_key, version, writer)`
    pub(crate) fn write_file(&self, file: &File, key: Option<&[u8; 64]>, version: u64, writer: &DefaultTableWriter) {
        self.write_file_with(file, key, version, &writer.base) // Throws
    }

    fn write_file_with(&self, file: &File, key: Option<&[u8; 64]>, version: u64, writer: &TableWriter) {
        /// The largest buffer: 1/256 of the data, at most this.
        const MAX_BUFFER_SIZE: usize = 64 * 1024 * 1024;
        set_encryption_key(file, key); // Throws
        let min_size = (self.used_space() >> 8).min(MAX_BUFFER_SIZE);
        let mut buffer_size = page_size();
        while buffer_size < min_size {
            buffer_size <<= 1;
        }
        // SAFETY: this constructs the buffer and then the stream, which are used only here.
        unsafe {
            let construct = |streambuf| FileStreambuf::construct(streambuf, file, buffer_size); // Throws
            with_object_mut(construct, |streambuf| FileStreambuf::destroy(streambuf), |streambuf| {
                let streambuf = &raw mut *streambuf;
                let construct = |out| Ostream::construct(out, streambuf.cast());
                with_object_mut(construct, |out| Ostream::destroy(out), |out| {
                    out.ios().set_exceptions(L::IosBase_failbit_badbit);
                    self.write(out.as_ptr(), key.is_some(), version, writer); // Throws
                    (*streambuf).flush(); // Throws
                });
            });
        }
    }

    /// `write(path, encryption_key, version, write_history)`: makes a new file.
    pub(crate) fn write_path(&self, path: &[u8], key: Option<&[u8; 64]>, version: u64, write_history: bool) {
        File::with_new(|file| {
            file.open(path, L::File_access_ReadWrite, L::File_create_Must, 0); // Throws
            self.write_file(file, key, version, &DefaultTableWriter::new(write_history)); // Throws
        });
    }

    /// `write_to_mem()`: the file, and its size.
    pub(crate) fn write_to_mem(&self) -> (CharArray, usize) {
        extern "C" {
            #[link_name = "_ZSt7nothrow"]
            static NOTHROW: [u8; 0];
            #[link_name = "_ZnamRKSt9nothrow_t"]
            fn operator_new_array_nothrow(size: usize, tag: *const [u8; 0]) -> *mut u8;
        }
        // The file is never larger than the nodes in the allocator.
        let max_size = self.slab_alloc().total_size();
        // SAFETY: the array is from `new char[]`, and has room for the file.
        unsafe {
            let buffer = operator_new_array_nothrow(max_size, &raw const NOTHROW);
            if buffer.is_null() {
                throw(Class::Exception, code::OutOfMemory, b"Could not allocate memory while dumping to memory");
            }
            let buffer = CharArray::from_raw(buffer);
            let construct = |out| MemoryOutputStream::construct(out);
            let size = with_object_mut(construct, |out| MemoryOutputStream::destroy(out), |out| {
                out.set_buffer(buffer.as_ptr(), max_size);
                self.write(out.as_ostream(), false, 0, &DefaultTableWriter::new(true).base); // Throws
                out.size()
            });
            (buffer, size)
        }
    }
}

// ---------------------------------------------------------------------------
// C++ names
// ---------------------------------------------------------------------------

/// `ref_type Group::DefaultTableWriter::write_names(_impl::OutputStream&)`
#[export_name = "_ZN5realm5Group18DefaultTableWriter11write_namesERNS_5_impl12OutputStreamE"]
pub extern "C-unwind" fn default_table_writer_write_names(this: &DefaultTableWriter, out: &mut OutputStream) -> usize {
    // SAFETY: the array of an attached group is a tree of nodes.
    unsafe { this.group().table_names().write_all(out, true) } // Throws
}

/// `ref_type Group::DefaultTableWriter::write_tables(_impl::OutputStream&)`
#[export_name = "_ZN5realm5Group18DefaultTableWriter12write_tablesERNS_5_impl12OutputStreamE"]
pub extern "C-unwind" fn default_table_writer_write_tables(this: &DefaultTableWriter, out: &mut OutputStream) -> usize {
    // SAFETY: as above.
    unsafe { this.group().tables().write_all(out, true) } // Throws
}

/// `HistoryInfo Group::DefaultTableWriter::write_history(_impl::OutputStream&)`
#[export_name = "_ZN5realm5Group18DefaultTableWriter13write_historyERNS_5_impl12OutputStreamE"]
pub extern "C-unwind" fn default_table_writer_write_history(
    this: &DefaultTableWriter,
    out: &mut OutputStream,
) -> HistoryInfo {
    this.write_history(out) // Throws
}

/// `~DefaultTableWriter()`: nothing to do.
#[export_name = "_ZN5realm5Group18DefaultTableWriterD1Ev"]
pub extern "C" fn default_table_writer_d1(_this: *mut DefaultTableWriter) {}
#[export_name = "_ZN5realm5Group18DefaultTableWriterD2Ev"]
pub extern "C" fn default_table_writer_d2(_this: *mut DefaultTableWriter) {}

/// The deleting destructor.
///
/// # Safety
/// `this` must be from `new`, and is not used again.
#[export_name = "_ZN5realm5Group18DefaultTableWriterD0Ev"]
pub unsafe extern "C" fn default_table_writer_d0(this: *mut DefaultTableWriter) {
    // SAFETY: same contract.
    unsafe { operator_delete(this.cast(), size_of::<DefaultTableWriter>()) }
}

/// `static void Group::write(std::ostream&, int file_format_version, TableWriter&, bool no_top_array, bool
/// pad_for_encryption, uint_fast64_t version_number)`
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
#[export_name = "_ZN5realm5Group5writeERSoiRNS0_11TableWriterEbbm"]
pub unsafe extern "C-unwind" fn write_stream_export(
    out: *mut u8,
    file_format_version: i32,
    writer: &TableWriter,
    no_top_array: u32,
    pad_for_encryption: u32,
    version: u64,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let (no_top_array, pad) = (no_top_array as u8 != 0, pad_for_encryption as u8 != 0);
    // SAFETY: same contract.
    unsafe { write_stream(out, file_format_version, writer, no_top_array, pad, version) } // Throws
}

/// `void Group::write(std::ostream&, bool pad_for_encryption, uint_fast64_t version_number, TableWriter&) const`
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
#[export_name = "_ZNK5realm5Group5writeERSobmRNS0_11TableWriterE"]
pub unsafe extern "C-unwind" fn write_ostream_writer(
    this: &Group,
    out: *mut u8,
    pad: u32,
    version: u64,
    writer: &TableWriter,
) {
    // SAFETY: same contract.
    unsafe { this.write(out, pad as u8 != 0, version, writer) } // Throws
}

/// `void Group::write(std::ostream&, bool pad = false) const`
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
#[export_name = "_ZNK5realm5Group5writeERSob"]
pub unsafe extern "C-unwind" fn write_ostream(this: &Group, out: *mut u8, pad: u32) {
    // SAFETY: same contract.
    unsafe { this.write(out, pad as u8 != 0, 0, &DefaultTableWriter::new(true).base) } // Throws
}

/// `void Group::write(util::File&, const char* encryption_key, uint_fast64_t version_number, TableWriter&)
/// const`. The key is null or has 64 bytes.
#[export_name = "_ZNK5realm5Group5writeERNS_4util4FileEPKcmRNS0_11TableWriterE"]
pub extern "C-unwind" fn write_file(
    this: &Group,
    file: &File,
    encryption_key: Option<&[u8; 64]>,
    version: u64,
    writer: &TableWriter,
) {
    this.write_file_with(file, encryption_key, version, writer) // Throws
}

/// `void Group::write(const std::string& path, const char* encryption_key, uint64_t version_number, bool
/// write_history) const`. The key is null or has 64 bytes.
#[export_name = "_ZNK5realm5Group5writeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPKcmb"]
pub extern "C-unwind" fn write_path(
    this: &Group,
    path: &StdString,
    encryption_key: Option<&[u8; 64]>,
    version: u64,
    write_history: u32,
) {
    this.write_path(path.as_bytes(), encryption_key, version, write_history as u8 != 0) // Throws
}

/// `BinaryData Group::write_to_mem() const`: the caller owns the array.
#[export_name = "_ZNK5realm5Group12write_to_memEv"]
pub extern "C-unwind" fn write_to_mem(this: &Group) -> StringData {
    let (buffer, size) = this.write_to_mem(); // Throws
    let data = buffer.as_ptr();
    core::mem::forget(buffer);
    StringData { data, size }
}
