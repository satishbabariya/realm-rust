//! Attaching the allocator to a file, a buffer or memory.

use core::mem::offset_of;
use core::ptr::{null, null_mut};

use super::header::{
    read_and_validate_header, throw_invalid_database, validate_header_of_buffer, Header, HEADER_SIZE,
};
use super::{align_to_section, AttachMode, FreeSpace, SlabAlloc};
use crate::abi::layout as L;
use crate::catch::{catch, FileAccessError, InvalidDatabase};
use crate::cxx::{with_string, OnDrop, PendingException, StdStringObj};
use crate::disable_sync_to_disk::get_disable_sync_to_disk;
use crate::error_codes::code;
use crate::exceptions::throw_file_access_error;
use crate::file::{
    file_sync, format_errno_into, get_size, page_size, prealloc, resize, set_encryption_key, File,
};
use crate::file_mapper::round_up_to_page_size;
use crate::group::handle::Group;
use crate::libstdcxx::StdString;
use crate::to_string::with_format;
use crate::types::Printable;

/// `SlabAlloc::Config`: how to open a file.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Config {
    /// The 64 bytes of the key, or null.
    pub(crate) encryption_key: *const u8,
    pub(crate) is_shared: bool,
    pub(crate) read_only: bool,
    pub(crate) no_create: bool,
    pub(crate) skip_validate: bool,
    pub(crate) session_initiator: bool,
    pub(crate) clear_file: bool,
    pub(crate) clear_file_on_error: bool,
    pub(crate) disable_sync: bool,
}
const _: () = {
    assert!(size_of::<Config>() == L::SlabAlloc_Config_SIZE);
    assert!(offset_of!(Config, encryption_key) == L::SlabAlloc_Config_encryption_key);
    assert!(offset_of!(Config, is_shared) == L::SlabAlloc_Config_is_shared);
    assert!(offset_of!(Config, read_only) == L::SlabAlloc_Config_read_only);
    assert!(offset_of!(Config, no_create) == L::SlabAlloc_Config_no_create);
    assert!(offset_of!(Config, skip_validate) == L::SlabAlloc_Config_skip_validate);
    assert!(offset_of!(Config, session_initiator) == L::SlabAlloc_Config_session_initiator);
    assert!(offset_of!(Config, clear_file) == L::SlabAlloc_Config_clear_file);
    assert!(offset_of!(Config, clear_file_on_error) == L::SlabAlloc_Config_clear_file_on_error);
    assert!(offset_of!(Config, disable_sync) == L::SlabAlloc_Config_disable_sync);
};

impl Config {
    pub(crate) const DEFAULT: Self = Config {
        encryption_key: null(),
        is_shared: false,
        read_only: false,
        no_create: false,
        skip_validate: false,
        session_initiator: false,
        clear_file: false,
        clear_file_on_error: false,
        disable_sync: false,
    };

    /// Whether changes to the file must be on the disk before others depend on them.
    pub(super) fn syncs_to_disk(&self) -> bool {
        !get_disable_sync_to_disk() && !self.disable_sync
    }
}

/// `throw SlabAlloc::Retry()`
#[cold]
fn throw_retry() -> ! {
    /// The class has no members.
    unsafe extern "C" fn destroy(_: *mut u8) {}
    // SAFETY: an object without members needs no constructor.
    unsafe { PendingException::new(1).throw(super::TI_RETRY.as_ptr().cast(), destroy) }
}

/// `throw FileAccessError(..)` for one that says why the file can't be opened.
#[cold]
fn throw_open_failed(path: &StdString, read_only: bool, (error, errno): (i32, i32)) -> ! {
    let mut message = StdStringObj::new();
    let path = path.as_bytes();
    let fmt = c"Failed to open Realm file at path '%2': %1";
    format_errno_into(&mut message, fmt, errno, &[Printable::bytes(path)]); // Throws
    if error == code::PermissionDenied {
        let mode: &[u8] = if read_only { b"read" } else { b"read-write" };
        let fmt = c". Please use a path where your app has %1 permissions.";
        with_format(fmt, &[Printable::bytes(mode)], |text| message.string().append(text)); // Throws
    }
    throw_file_access_error(error, message.string().as_bytes(), path, errno)
}

impl SlabAlloc {
    /// `attach_file(path, config, write_observer)`. Returns the ref of the top array, or 0. This sets
    /// `clear_file` if `clear_file_on_error` is set and there is an error.
    ///
    /// # Safety
    /// The key must be null or have 64 bytes. `write_observer` must be null, or a `WriteObserver`
    /// that exists until this is detached. Nothing may be attached.
    pub(crate) unsafe fn attach_file(&self, path: &StdString, config: &mut Config, write_observer: *mut u8) -> usize {
        self.config.set(*config);
        self.write_observer.set(write_observer);
        self.set_read_only(config.read_only);
        self.open_file(path, config); // Throws
        let file = self.file();
        let close = OnDrop::new(|| file.close());

        let mut physical_size = get_size(file); // Throws
        // SAFETY: same contract.
        set_encryption_key(file, unsafe { config.encryption_key.cast::<[u8; 64]>().as_ref() }); // Throws
        let Ok(mut size) = usize::try_from(get_size(file)) else {
            throw_invalid_database(b"Realm file too large", path) // Throws
        };
        // SAFETY: the file is open. The same contract for the observer.
        let read_header = |size| unsafe { read_and_validate_header(file, path, size, write_observer) }; // Throws
        if config.clear_file_on_error && config.session_initiator {
            if size == 0 && physical_size != 0 {
                config.clear_file = true;
            } else if size > 0 {
                let is_invalid = catch::<InvalidDatabase>(|| _ = read_header(size), |_| ()); // Throws
                config.clear_file |= is_invalid;
            }
        }
        if config.clear_file {
            resize(file, 0); // Throws
            size = 0;
            physical_size = 0;
        }
        if size == 0 && physical_size != 0 && !config.encryption_key.is_null() {
            // The file is too small for an encrypted one.
            throw_invalid_database(b"Attempt to open unencrypted file with encryption key", path);
        }
        if size == 0 {
            if config.read_only {
                throw_invalid_database(b"Read-only access to empty Realm file", path);
            }
            // The size is a multiple of the page size, so that all of the file can be mapped.
            prealloc(file, page_size() as i64); // Throws
            file.write(0, Header::EMPTY.as_bytes()); // Throws
            if config.syncs_to_disk() {
                file_sync(file); // Throws
            }
            size = get_size(file) as usize; // Throws
        }

        let top_ref = read_header(size); // Throws
        self.attach_mode.set(if config.is_shared { AttachMode::SharedFile } else { AttachMode::UnsharedFile });
        self.set_baseline(0);
        self.free_space.set(FreeSpace::Invalid);
        // SAFETY: nothing uses the file before this returns.
        let detach = OnDrop::new(|| unsafe { self.detach() });
        // SAFETY: there are no nodes yet.
        unsafe { self.reset_free_space_tracking() }; // Throws
        if !config.encryption_key.is_null() {
            // Another device, with pages of another size, can have written the file.
            size = round_up_to_page_size(size);
        }
        self.update_reader_view(size); // Throws
        self.data.set(self.first_mapping());
        self.refresh_start_of_file(); // Throws
        detach.cancel();
        close.cancel();
        top_ref
    }

    /// Opens the file. Throws `FileAccessError` if that fails.
    fn open_file(&self, path: &StdString, config: &Config) {
        let access = if config.read_only { L::File_access_ReadOnly } else { L::File_access_ReadWrite };
        let may_create = !config.read_only && !config.no_create;
        let create = if may_create { L::File_create_Auto } else { L::File_create_Never };
        // SAFETY: nothing uses a file that is not open.
        let file: &mut File = unsafe { &mut *self.file.get() };
        catch::<FileAccessError>(
            || file.open(path.c_str().to_bytes(), access, create, 0), // Throws
            |e| throw_open_failed(path, config.read_only, e.file_error()),
        ); // Throws
    }

    /// `align_filesize_for_mmap(top_ref, config)`: true if the size of the file changed, so that it
    /// must be attached again.
    ///
    /// # Safety
    /// If this is the session initiator, or the file is not shared, nothing else may have the file open or
    /// use a node of it. `top_ref` must be 0 or its top ref.
    pub(crate) unsafe fn align_filesize_for_mmap(&self, top_ref: usize, config: &Config) -> bool {
        if config.read_only {
            return false;
        }
        let size = get_size(self.file()) as usize; // Throws
        if top_ref != 0 {
            // The database can use less than the whole file.
            // SAFETY: same contract.
            let used = unsafe { self.with_top_array(top_ref, Group::logical_file_size_in) };
            let used = round_up_to_page_size(used);
            if config.session_initiator && used < size {
                // SAFETY: same contract.
                unsafe { self.detach_from(true) };
                resize(self.file(), used as i64); // Throws
                self.file().close();
                return true;
            }
        }
        if size == round_up_to_page_size(size) {
            return false;
        }
        if !config.session_initiator && config.is_shared {
            // Only the session initiator can make the file larger. Another try can find that it did.
            throw_retry();
        }
        // SAFETY: same contract.
        unsafe { self.detach_from(true) };
        prealloc(self.file(), round_up_to_page_size(size) as i64); // Throws
        self.file().close();
        true
    }

    /// `attach_buffer(data, size)`. Returns the ref of the top array, or 0.
    ///
    /// # Safety
    /// `data` must be readable for `size` bytes until this is detached. Nothing may be attached.
    pub(crate) unsafe fn attach_buffer(&self, data: *const u8, size: usize) -> usize {
        with_string(b"", |path| {
            // SAFETY: same contract.
            let top_ref = unsafe { validate_header_of_buffer(data, size, path) }; // Throws
            self.data.set(data.cast_mut());
            self.set_baseline(align_to_section(size));
            self.attach_mode.set(AttachMode::UsersBuffer);
            self.set_single_translation(data.cast_mut(), 0); // Throws
            top_ref
        })
    }

    /// `own_buffer()`: frees the attached buffer with this.
    ///
    /// # Safety
    /// The attached buffer must be from `new char[]`, and nothing else frees it.
    pub(crate) unsafe fn own_buffer(&self) {
        self.attach_mode.set(AttachMode::OwnedBuffer);
    }

    /// `init_in_memory_buffer()`: starts a database in memory. Nothing may be attached.
    pub(crate) fn init_in_memory_buffer(&self) {
        self.attach_mode.set(AttachMode::Heap);
        let (data, size) = self.add_memory(); // Throws
        self.data.set(data);
        self.virtual_file_size.set(HEADER_SIZE);
        // SAFETY: the memory has room for a header.
        unsafe { self.header().write_unaligned(Header::EMPTY) };
        self.set_baseline(HEADER_SIZE);
        self.set_single_translation(data, size); // Throws
    }

    /// `attach_empty()`: for new nodes only. Nothing may be attached.
    pub(crate) fn attach_empty(&self) {
        self.attach_mode.set(AttachMode::OwnedBuffer);
        self.data.set(null_mut());
        self.set_baseline(align_to_section(HEADER_SIZE));
        self.set_single_translation(null_mut(), 0); // Throws
    }
}

// --- C++ names -------------------------------------------------------------------------

/// `bool align_filesize_for_mmap(ref_type top_ref, Config& cfg)`
///
/// # Safety
/// As for [`SlabAlloc::align_filesize_for_mmap`].
#[export_name = "_ZN5realm9SlabAlloc23align_filesize_for_mmapEmRNS0_6ConfigE"]
pub unsafe extern "C-unwind" fn align_filesize_for_mmap(this: &SlabAlloc, top_ref: usize, config: &Config) -> bool {
    // SAFETY: same contract.
    unsafe { this.align_filesize_for_mmap(top_ref, config) } // Throws
}

/// `ref_type attach_file(const std::string& path, Config& cfg, util::WriteObserver*)`
///
/// # Safety
/// As for [`SlabAlloc::attach_file`].
#[export_name = "_ZN5realm9SlabAlloc11attach_fileERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERNS0_6ConfigEPNS_4util13WriteObserverE"]
pub unsafe extern "C-unwind" fn attach_file(
    this: &SlabAlloc,
    path: &StdString,
    config: &mut Config,
    write_observer: *mut u8,
) -> usize {
    // SAFETY: same contract.
    unsafe { this.attach_file(path, config, write_observer) } // Throws
}

/// `void convert_from_streaming_form(ref_type top_ref)`
///
/// # Safety
/// As for [`SlabAlloc::convert_from_streaming_form`].
#[export_name = "_ZN5realm9SlabAlloc27convert_from_streaming_formEm"]
pub unsafe extern "C-unwind" fn convert_from_streaming_form(this: &SlabAlloc, top_ref: usize) {
    // SAFETY: same contract.
    unsafe { this.convert_from_streaming_form(top_ref) } // Throws
}

/// `ref_type attach_buffer(const char* data, size_t size)`
///
/// # Safety
/// As for [`SlabAlloc::attach_buffer`].
#[export_name = "_ZN5realm9SlabAlloc13attach_bufferEPKcm"]
pub unsafe extern "C-unwind" fn attach_buffer(this: &SlabAlloc, data: *const u8, size: usize) -> usize {
    // SAFETY: same contract.
    unsafe { this.attach_buffer(data, size) } // Throws
}

/// `void init_in_memory_buffer()`
#[export_name = "_ZN5realm9SlabAlloc21init_in_memory_bufferEv"]
pub extern "C-unwind" fn init_in_memory_buffer(this: &SlabAlloc) {
    this.init_in_memory_buffer() // Throws
}

/// `void attach_empty()`
#[export_name = "_ZN5realm9SlabAlloc12attach_emptyEv"]
pub extern "C-unwind" fn attach_empty(this: &SlabAlloc) {
    this.attach_empty() // Throws
}
