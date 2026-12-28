//! The header of a file, and the checks of it.

use core::ffi::CStr;
use core::fmt::Write;
use core::mem::offset_of;
use core::ptr::null;

use super::SlabAlloc;
use crate::abi::layout as L;
use crate::catch::{catch, StdException};
use crate::cxx::with_string;
use crate::exceptions::{invalid_database_construct, throw_new, DecryptionFailed, FileError, InvalidDatabase};
use crate::file::{mapbase_map, page_size, File, MapBase};
use crate::libstdcxx::StdString;
use crate::to_string::{format_into, with_built, with_format};
use crate::types::Printable;

/// `SlabAlloc::Header`: the start of a file.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Header {
    /// The refs of two top arrays, of which the flags select one.
    pub(crate) top_refs: [u64; 2],
    mnemonic: [u8; 4],
    /// The file format for each of the top arrays.
    pub(crate) file_formats: [u8; 2],
    reserved: u8,
    pub(crate) flags: u8,
}
const _: () = {
    assert!(size_of::<Header>() == L::SlabAlloc_Header_SIZE);
    assert!(offset_of!(Header, top_refs) == L::SlabAlloc_Header_m_top_ref);
    assert!(offset_of!(Header, file_formats) == L::SlabAlloc_Header_m_file_format);
    assert!(offset_of!(Header, flags) == L::SlabAlloc_Header_m_flags);
};

/// `SlabAlloc::StreamingFooter`: the end of a file that was written in one pass.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StreamingFooter {
    pub(crate) top_ref: u64,
    pub(crate) magic_cookie: u64,
}
const _: () = assert!(size_of::<StreamingFooter>() == L::SlabAlloc_StreamingFooter_SIZE);

pub(super) const HEADER_SIZE: usize = size_of::<Header>();
const FOOTER_SIZE: usize = size_of::<StreamingFooter>();
const MNEMONIC: [u8; 4] = *b"T-DB";
/// The ref in the header of a file with a footer.
const STREAMING: u64 = u64::MAX;

impl Header {
    /// `empty_file_header`
    pub(super) const EMPTY: Self =
        Header { top_refs: [0; 2], mnemonic: MNEMONIC, file_formats: [0; 2], reserved: 0, flags: 0 };

    /// The header of a file that is written in one pass, with a footer.
    pub(crate) const fn streaming(file_format_version: i32) -> Self {
        Header { top_refs: [STREAMING, 0], file_formats: [file_format_version as u8, 0], ..Self::EMPTY }
    }

    pub(crate) fn as_bytes(&self) -> &[u8; HEADER_SIZE] {
        // SAFETY: the struct has only integers, and no padding.
        unsafe { &*(&raw const *self).cast() }
    }

    /// Which of the top refs is the current one.
    pub(crate) fn slot(&self) -> usize {
        usize::from(self.flags & L::SlabAlloc_flags_SelectBit != 0)
    }

    pub(super) fn file_format_version(&self) -> i32 {
        i32::from(self.file_formats[self.slot()])
    }

    /// `is_file_on_streaming_form(header)`: the top ref is in the footer.
    pub(super) fn is_streaming(&self) -> bool {
        self.slot() == 0 && self.top_refs[0] == STREAMING
    }
}

/// Text in a buffer of a fixed size. What does not fit is lost, as with `snprintf`.
struct FixedText {
    bytes: [u8; 255],
    len: usize,
}

impl Write for FixedText {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let free = &mut self.bytes[self.len..];
        let len = text.len().min(free.len());
        free[..len].copy_from_slice(&text.as_bytes()[..len]);
        self.len += len;
        Ok(())
    }
}

/// `throw InvalidDatabase(util::format(fmt, args...), path)`
#[cold]
fn throw_invalid_database_format(fmt: &CStr, args: &[Printable], path: &StdString) -> ! {
    // SAFETY: this constructs the class.
    unsafe {
        throw_new::<FileError>(&InvalidDatabase::TI, InvalidDatabase::d1, |this| {
            with_format(fmt, args, |message| invalid_database_construct(this, message, path)) // Throws
        })
    }
}

/// `throw InvalidDatabase(message, path)`
#[cold]
pub(super) fn throw_invalid_database(message: &[u8], path: &StdString) -> ! {
    // SAFETY: this constructs the class.
    unsafe {
        throw_new::<FileError>(&InvalidDatabase::TI, InvalidDatabase::d1, |this| {
            with_string(message, |message| invalid_database_construct(this, message.as_bytes(), path)) // Throws
        })
    }
}

/// `validate_header(header, footer, size, path, is_encrypted)`: throws `InvalidDatabase` if this is not the
/// header of a file with this size. Returns the top ref.
///
/// # Safety
/// `header` must be readable if there are as many bytes, and `footer` too if there are as many and the header
/// says that there is one.
unsafe fn validate_header(
    header: *const Header,
    footer: *const StreamingFooter,
    size: usize,
    path: &StdString,
    is_encrypted: bool,
) -> usize {
    let size_arg = Printable::uint(size as u64);
    if size < HEADER_SIZE {
        let fmt = c"file is non-empty but too small (%1 bytes) to be a valid Realm.";
        throw_invalid_database_format(fmt, &[size_arg], path);
    }
    if !size.is_multiple_of(8) {
        throw_invalid_database_format(c"file has an invalid size (%1).", &[size_arg], path);
    }
    // SAFETY: same contract.
    let header = unsafe { header.read_unaligned() };
    let throw = |message: &[u8]| -> ! {
        with_string(message, |message| throw_header_exception(message, &header, path)) // Throws
    };
    if header.mnemonic != MNEMONIC {
        throw(if is_encrypted {
            b"header has invalid mnemonic. The file does not appear to be Realm file."
        } else {
            b"header has invalid mnemonic. The file is either not a Realm file, is an encrypted Realm file but no \
              encryption key was supplied, or is corrupted."
        });
    }

    let mut top_ref = header.top_refs[header.slot()];
    if header.is_streaming() {
        if size < HEADER_SIZE + FOOTER_SIZE {
            let fmt = c"file is in streaming format but too small (%1 bytes) to be a valid Realm.";
            throw_invalid_database_format(fmt, &[size_arg], path);
        }
        // SAFETY: same contract.
        let footer = unsafe { footer.read_unaligned() };
        top_ref = footer.top_ref;
        if footer.magic_cookie != L::SlabAlloc_footer_magic_cookie {
            let fmt =
                c"file is in streaming format but has an invalid footer cookie (%1). The file is probably truncated.";
            throw_invalid_database_format(fmt, &[Printable::uint(footer.magic_cookie)], path);
        }
    }
    if top_ref % 8 != 0 {
        throw(b"top ref is not aligned");
    }
    if top_ref >= size as u64 {
        let fmt = c"top ref is outside of the file (size: %1, top_ref: %2). The file has probably been truncated.";
        let args = [size_arg, Printable::uint(top_ref)];
        // SAFETY: this constructs the string.
        unsafe {
            with_built(
                |message| format_into(message, fmt, &args),
                |message| throw_header_exception(message, &header, path),
            )
        }
    }
    top_ref as usize
}

impl File {
    /// A new map of a part of the file, for reading. Its pages are decrypted.
    ///
    /// # Safety
    /// `write_observer` must be null, or a `WriteObserver` that exists longer than the map.
    unsafe fn map_part(&self, offset: usize, size: usize, write_observer: *mut u8) -> MapBase {
        let mut map = MapBase::new();
        // SAFETY: same contract.
        unsafe { mapbase_map(&mut map, self, L::File_access_ReadOnly, size, offset as i64, write_observer) }; // Throws
        map
    }
}

/// `read_and_validate_header(file, path, size, session_initiator, write_observer)`: throws
/// `InvalidDatabase` if the file is not a database. Returns the top ref.
///
/// # Safety
/// The file must be open and have this size. `write_observer` must be null or a `WriteObserver`.
pub(super) unsafe fn read_and_validate_header(
    file: &File,
    path: &StdString,
    size: usize,
    write_observer: *mut u8,
) -> usize {
    let mut top_ref = 0;
    let read = || {
        // SAFETY: same contract. The maps end in here. The header is in the first one, and the footer in the
        // second one if there is a footer.
        unsafe {
            let map = file.map_part(0, HEADER_SIZE, write_observer); // Throws
            map.read_barrier(); // Throws
            let header = map.addr().cast::<Header>();
            let mut footer_map = MapBase::new();
            let mut footer = null();
            if (*header).is_streaming() && size >= FOOTER_SIZE + HEADER_SIZE {
                let footer_ref = size - FOOTER_SIZE;
                let offset = footer_ref % page_size();
                footer_map = file.map_part(footer_ref - offset, FOOTER_SIZE + offset, write_observer); // Throws
                footer_map.read_barrier_at(offset, FOOTER_SIZE); // Throws
                footer = footer_map.addr().wrapping_add(offset).cast();
            }
            top_ref = validate_header(header, footer, size, path, file.encryption().is_some()); // Throws
            drop(footer_map);
        }
    };
    // C++ also has a `catch (...)`, but nothing in here throws anything else.
    catch::<StdException>(read, |e| {
        let class = e.type_info();
        if class == InvalidDatabase::TI.as_ptr().cast() {
            e.rethrow();
        }
        let what = e.what().to_bytes();
        if class == DecryptionFailed::TI.as_ptr().cast() {
            throw_invalid_database_format(c"Realm file decryption failed (%1)", &[Printable::bytes(what)], path);
        }
        throw_invalid_database(what, path)
    }); // Throws
    top_ref
}

impl SlabAlloc {
    /// The header of the attached file, or null. It is part of the memory that is attached.
    pub(super) fn header(&self) -> *mut Header {
        self.data.get().cast()
    }

    /// `get_committed_file_format_version()`. Something must be attached.
    pub(crate) fn committed_file_format_version(&self) -> i32 {
        assert!(!self.data.get().is_null());
        {
            let _lock = self.mapping_mutex.lock(); // Throws
            self.refresh_start_of_file(); // Throws
        }
        // SAFETY: what is attached starts with a header.
        unsafe { self.header().read_unaligned() }.file_format_version()
    }

    /// `convert_from_streaming_form(top_ref)`: moves the top ref from the footer to the header. A file must
    /// be attached.
    ///
    /// # Safety
    /// This process must be the only one that has the file open, and `top_ref` must be its top ref.
    pub(crate) unsafe fn convert_from_streaming_form(&self, top_ref: usize) {
        // SAFETY: the attached file starts with a header.
        if !unsafe { *self.header() }.is_streaming() {
            return;
        }
        let mut map = MapBase::new();
        map.map(self.file(), L::File_access_ReadWrite, HEADER_SIZE, 0); // Throws
        let header = map.addr().cast::<Header>();
        let change = |change: &dyn Fn(&mut Header)| {
            map.read_barrier(); // Throws
            // SAFETY: the map has the header, which nothing else uses now.
            change(unsafe { &mut *header });
            map.write_barrier();
            map.sync(); // Throws
        };
        // The new top ref must be on the disk before it is selected.
        change(&|header| {
            header.top_refs[1] = top_ref as u64;
            header.file_formats[1] = header.file_formats[0];
        });
        change(&|header| header.flags |= L::SlabAlloc_flags_SelectBit);
        self.refresh_start_of_file(); // Throws
    }
}

// --- C++ names -------------------------------------------------------------------------

/// `static void init_streaming_header(Header*, int file_format_version)`
///
/// # Safety
/// `header` must be writable.
#[export_name = "_ZN5realm9SlabAlloc21init_streaming_headerEPNS0_6HeaderEi"]
pub unsafe extern "C" fn init_streaming_header(header: *mut Header, file_format_version: i32) {
    // SAFETY: same contract.
    unsafe { header.write(Header::streaming(file_format_version)) }
}

/// `int get_committed_file_format_version() noexcept`
#[export_name = "_ZN5realm9SlabAlloc33get_committed_file_format_versionEv"]
pub extern "C" fn get_committed_file_format_version(this: &SlabAlloc) -> i32 {
    crate::cxx::noexcept(|| this.committed_file_format_version())
}

/// `static bool is_file_on_streaming_form(const Header&)`
#[export_name = "_ZN5realm9SlabAlloc25is_file_on_streaming_formERKNS0_6HeaderE"]
pub extern "C" fn is_file_on_streaming_form(header: &Header) -> bool {
    header.is_streaming()
}

/// `static ref_type get_top_ref(const char* buffer, size_t len)`
///
/// # Safety
/// `buffer` must be readable for `len` bytes, and start with a valid header.
#[export_name = "_ZN5realm9SlabAlloc11get_top_refEPKcm"]
pub unsafe extern "C" fn get_top_ref(buffer: *const u8, len: usize) -> usize {
    // SAFETY: same contract. A file on streaming form ends with a footer.
    unsafe {
        let header = buffer.cast::<Header>().read_unaligned();
        if header.is_streaming() {
            let footer = buffer.add(len - FOOTER_SIZE).cast::<StreamingFooter>().read_unaligned();
            return footer.top_ref as usize;
        }
        header.top_refs[header.slot()] as usize
    }
}

/// `static void throw_header_exception(std::string msg, const Header&, const std::string& path)`
#[export_name = "_ZN5realm9SlabAlloc22throw_header_exceptionENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS0_6HeaderERKS6_"]
pub extern "C-unwind" fn throw_header_exception(message: &mut StdString, header: &Header, path: &StdString) -> ! {
    let mut text = FixedText { bytes: [0; 255], len: 0 };
    let Header { top_refs, mnemonic, file_formats, flags, .. } = header;
    let _ = write!(text, " top_ref[0]: {:X}, top_ref[1]: {:X}, mnemonic:", top_refs[0], top_refs[1]);
    mnemonic.iter().for_each(|byte| {
        let _ = write!(text, " {byte:X}");
    });
    let _ = write!(text, ", fmt[0]: {}, fmt[1]: {}, flags: {flags:X}", file_formats[0], file_formats[1]);
    message.append(&text.bytes[..text.len]); // Throws
    let message = message.as_bytes();
    // SAFETY: this constructs the class.
    unsafe {
        throw_new::<FileError>(&InvalidDatabase::TI, InvalidDatabase::d1, |this| {
            invalid_database_construct(this, message, path) // Throws
        })
    }
}

/// `static ref_type validate_header(const char* data, size_t len, const std::string& path)`
///
/// # Safety
/// `data` must be readable for `size` bytes.
#[export_name = "_ZN5realm9SlabAlloc15validate_headerEPKcmRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn validate_header_of_buffer(data: *const u8, size: usize, path: &StdString) -> usize {
    let footer = data.wrapping_add(size).wrapping_sub(FOOTER_SIZE).cast();
    // SAFETY: same contract.
    unsafe { validate_header(data.cast(), footer, size, path, false) } // Throws
}

/// `static ref_type validate_header(const Header*, const StreamingFooter*, size_t size, const std::string& path,
/// bool is_encrypted)`
///
/// # Safety
/// As for [`validate_header`].
#[export_name = "_ZN5realm9SlabAlloc15validate_headerEPKNS0_6HeaderEPKNS0_15StreamingFooterEmRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEb"]
pub unsafe extern "C-unwind" fn validate_header_export(
    header: *const Header,
    footer: *const StreamingFooter,
    size: usize,
    path: &StdString,
    is_encrypted: u32,
) -> usize {
    // SAFETY: same contract.
    unsafe { validate_header(header, footer, size, path, is_encrypted as u8 != 0) } // Throws
}

/// `static ref_type read_and_validate_header(util::File&, const std::string& path, size_t size,
/// bool session_initiator, util::WriteObserver*)`
///
/// # Safety
/// As for [`read_and_validate_header`].
#[export_name = "_ZN5realm9SlabAlloc24read_and_validate_headerERNS_4util4FileERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEmbPNS1_13WriteObserverE"]
pub unsafe extern "C-unwind" fn read_and_validate_header_export(
    file: &File,
    path: &StdString,
    size: usize,
    _session_initiator: u32,
    write_observer: *mut u8,
) -> usize {
    // SAFETY: same contract.
    unsafe { read_and_validate_header(file, path, size, write_observer) } // Throws
}
