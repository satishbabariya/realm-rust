//! The header of a file, and the checks of it.

use crate::error::Error;
use crate::file::Access;
use crate::throw::{format, Class};
use core::ffi::CStr;
use core::fmt::Write;
use core::mem::offset_of;
use core::ptr::null;
use std::sync::Arc;

use super::SlabAlloc;
use crate::abi::layout as L;
use crate::db::WriteMonitor;
use crate::file::{mapbase_map, page_size, read_raw, File, MapBase};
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

/// `InvalidDatabase(util::format(fmt, args...), path)`
fn invalid_database_format(fmt: &CStr, args: &[Printable], path: &[u8]) -> Error {
    invalid_database(&format(fmt, args), path)
}

/// `InvalidDatabase(message, path)`
pub(crate) fn invalid_database(message: &[u8], path: &[u8]) -> Error {
    crate::throw::invalid_database(message, path)
}

/// `validate_header(header, footer, size, path, is_encrypted)`: fails with `InvalidDatabase` if this is not the
/// header of a file with this size. Returns the top ref.
///
/// # Safety
/// `header` must be readable if there are as many bytes, and `footer` too if there are as many and the header
/// says that there is one.
unsafe fn validate_header(
    header: *const Header,
    footer: *const StreamingFooter,
    size: usize,
    path: &[u8],
    is_encrypted: bool,
) -> Result<usize, Error> {
    let size_arg = Printable::uint(size as u64);
    if size < HEADER_SIZE {
        let fmt = c_text!("file is non-empty but too small (%1 bytes) to be a valid database.");
        return Err(invalid_database_format(fmt, &[size_arg], path));
    }
    if !size.is_multiple_of(8) {
        return Err(invalid_database_format(c"file has an invalid size (%1).", &[size_arg], path));
    }
    // SAFETY: same contract.
    let header = unsafe { header.read_unaligned() };
    let error = |message: &[u8]| header_exception(message, &header, path);
    if header.mnemonic != MNEMONIC {
        return Err(error(if is_encrypted {
            text!("header has invalid mnemonic. The file does not appear to be a database file.").as_bytes()
        } else {
            text!("header has invalid mnemonic. The file is either not a database file, is an encrypted database file but no \
              encryption key was supplied, or is corrupted.").as_bytes()
        }));
    }

    let mut top_ref = header.top_refs[header.slot()];
    if header.is_streaming() {
        if size < HEADER_SIZE + FOOTER_SIZE {
            let fmt = c_text!("file is in streaming format but too small (%1 bytes) to be a valid database.");
            return Err(invalid_database_format(fmt, &[size_arg], path));
        }
        // SAFETY: same contract.
        let footer = unsafe { footer.read_unaligned() };
        top_ref = footer.top_ref;
        if footer.magic_cookie != L::SlabAlloc_footer_magic_cookie {
            let fmt =
                c"file is in streaming format but has an invalid footer cookie (%1). The file is probably truncated.";
            return Err(invalid_database_format(fmt, &[Printable::uint(footer.magic_cookie)], path));
        }
    }
    if top_ref % 8 != 0 {
        return Err(error(b"top ref is not aligned"));
    }
    if top_ref >= size as u64 {
        let fmt = c"top ref is outside of the file (size: %1, top_ref: %2). The file has probably been truncated.";
        let args = [size_arg, Printable::uint(top_ref)];
        return Err(header_exception(&format(fmt, &args), &header, path));
    }
    Ok(top_ref as usize)
}

impl File {
    /// A new map of a part of the file, for reading. Its pages are decrypted.
    fn map_part(&self, offset: usize, size: usize, monitor: Option<&Arc<WriteMonitor>>) -> Result<MapBase, Error> {
        let mut map = MapBase::new();
        mapbase_map(&mut map, self, Access::ReadOnly, size, offset as i64, monitor)?;
        Ok(map)
    }
}

/// `read_and_validate_header(file, path, size, session_initiator, monitor)`: fails with
/// `InvalidDatabase` if the file is not a database. Returns the top ref.
///
/// # Safety
/// The file must be open and have this size.
pub(super) unsafe fn read_and_validate_header(
    file: &File,
    path: &[u8],
    size: usize,
    monitor: Option<&Arc<WriteMonitor>>,
) -> Result<usize, Error> {
    let read = || -> Result<usize, Error> {
        // SAFETY: same contract. The maps end in here. The header is in the first one, and the footer in the
        // second one if there is a footer.
        unsafe {
            let map = file.map_part(0, HEADER_SIZE, monitor)?;
            map.read_barrier()?;
            let header = map.addr().cast::<Header>();
            let footer_map;
            let mut footer = null();
            if (*header).is_streaming() && size >= FOOTER_SIZE + HEADER_SIZE {
                let footer_ref = size - FOOTER_SIZE;
                let offset = footer_ref % page_size();
                footer_map = file.map_part(footer_ref - offset, FOOTER_SIZE + offset, monitor)?;
                footer_map.read_barrier_at(offset, FOOTER_SIZE)?;
                footer = footer_map.addr().wrapping_add(offset).cast();
            }
            validate_header(header, footer, size, path, file.encryption().is_some())
        }
    };
    let result = read().map_err(|error| match error.class() {
        Class::InvalidDatabase => error,
        Class::DecryptionFailed => {
            let args = [Printable::bytes(error.what())];
            invalid_database_format(c_text!("Database file decryption failed (%1)"), &args, path).with_wrong_key()
        }
        _ => invalid_database(error.what(), path),
    });
    // The start of a file that is not encrypted can look like that of an encrypted one that a crash interrupted.
    result.map_err(|error| if is_plain_file_with_key(file) { error.with_wrong_key() } else { error })
}

/// Whether there is a key for this file, but the file is a database that is not encrypted.
fn is_plain_file_with_key(file: &File) -> bool {
    let mut mnemonic = [0; MNEMONIC.len()];
    let is_read = file.encryption().is_some() && read_raw(file, offset_of!(Header, mnemonic) as i64, &mut mnemonic).is_ok();
    is_read && mnemonic == MNEMONIC
}

impl SlabAlloc {
    /// The header of the attached file, or null. It is part of the memory that is attached.
    pub(super) fn header(&self) -> *mut Header {
        self.data.get().cast()
    }

    /// The header as it is now, for the case that another process changed it. Something must be attached.
    ///
    /// `header()` is the start of the mapping that the file was attached with. If the file has grown, that mapping can be gone.
    fn current_header(&self) -> Result<Header, Error> {
        let _lock = self.mapping_mutex.lock(); // Throws
        self.refresh_start_of_file()?;
        let start = self.mappings.get(0, |first| first.primary.addr()).unwrap_or(self.data.get());
        assert!(!start.is_null());
        // SAFETY: what is attached starts with a header, and stays mapped while this has the mutex.
        Ok(unsafe { start.cast::<Header>().read_unaligned() })
    }

    /// `get_committed_file_format_version()`. Something must be attached.
    pub(crate) fn committed_file_format_version(&self) -> Result<i32, Error> {
        Ok(self.current_header()?.file_format_version())
    }

    /// The top ref in the header of the attached file.
    pub(crate) fn current_top_ref(&self) -> Result<usize, Error> {
        let header = self.current_header()?;
        Ok(header.top_refs[header.slot()] as usize)
    }

    /// `convert_from_streaming_form(top_ref)`: moves the top ref from the footer to the header. A file must
    /// be attached.
    ///
    /// # Safety
    /// This process must be the only one that has the file open, and `top_ref` must be its top ref.
    pub(crate) unsafe fn convert_from_streaming_form(&self, top_ref: usize) -> Result<(), Error> {
        // SAFETY: the attached file starts with a header.
        if !unsafe { *self.header() }.is_streaming() {
            return Ok(());
        }
        let mut map = MapBase::new();
        map.map(self.file(), Access::ReadWrite, HEADER_SIZE, 0)?;
        let header = map.addr().cast::<Header>();
        let change = |change: &dyn Fn(&mut Header)| -> Result<(), Error> {
            map.read_barrier()?;
            // SAFETY: the map has the header, which nothing else uses now.
            change(unsafe { &mut *header });
            map.write_barrier();
            map.sync()
        };
        // The new top ref must be on the disk before it is selected.
        change(&|header| {
            header.top_refs[1] = top_ref as u64;
            header.file_formats[1] = header.file_formats[0];
        })?;
        change(&|header| header.flags |= L::SlabAlloc_flags_SelectBit)?;
        self.refresh_start_of_file()?;
        Ok(())
    }
}

// --- C++ names -------------------------------------------------------------------------

/// `static void throw_header_exception(std::string msg, const Header&, const std::string& path)`
pub fn header_exception(message: &[u8], header: &Header, path: &[u8]) -> Error {
    let mut text = FixedText { bytes: [0; 255], len: 0 };
    let Header { top_refs, mnemonic, file_formats, flags, .. } = header;
    let _ = write!(text, " top_ref[0]: {:X}, top_ref[1]: {:X}, mnemonic:", top_refs[0], top_refs[1]);
    mnemonic.iter().for_each(|byte| {
        let _ = write!(text, " {byte:X}");
    });
    let _ = write!(text, ", fmt[0]: {}, fmt[1]: {}, flags: {flags:X}", file_formats[0], file_formats[1]);
    invalid_database(&[message, &text.bytes[..text.len]].concat(), path)
}
