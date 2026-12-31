//! Attaching the allocator to a file, a buffer or memory.

use crate::error::{Error, OrThrow};
use crate::file::{Access, Create};
use crate::throw::{file_access_error, Class};
use core::ptr::{null, null_mut};
use std::sync::Arc;

use super::header::{invalid_database, read_and_validate_header, Header, HEADER_SIZE};
use super::{align_to_section, AttachMode, FreeSpace, SlabAlloc};
use crate::cxx::OnDrop;
use crate::db::WriteMonitor;
use crate::error_codes::code;
use crate::file::{c_str_bytes, 
    file_sync, format_errno, get_size, page_size, prealloc, resize, set_encryption_key, File,
};
use crate::file_mapper::round_up_to_page_size;
use crate::group::Group;
use crate::to_string::format;
use crate::types::Printable;

/// `SlabAlloc::Config`: how to open a file.
#[derive(Clone, Copy)]
pub struct Config {
    /// The 64 bytes of the key, or null.
    pub(crate) encryption_key: *const u8,
    pub(crate) is_shared: bool,
    pub(crate) read_only: bool,
    pub(crate) no_create: bool,
    pub(crate) session_initiator: bool,
    pub(crate) clear_file: bool,
    pub(crate) clear_file_on_error: bool,
    pub(crate) disable_sync: bool,
}

impl Config {
    pub(crate) const DEFAULT: Self = Config {
        encryption_key: null(),
        is_shared: false,
        read_only: false,
        no_create: false,
        session_initiator: false,
        clear_file: false,
        clear_file_on_error: false,
        disable_sync: false,
    };

    /// Whether changes to the file must be on the disk before others depend on them.
    pub(super) fn syncs_to_disk(&self) -> bool {
        !self.disable_sync
    }
}

/// `SlabAlloc::Retry()`
fn retry() -> Error {
    Error::foreign(Class::Retry, b"")
}

/// `FileAccessError(..)` for one that says why the file can't be opened.
fn open_failed(path: &[u8], read_only: bool, (error, errno): (i32, i32)) -> Error {
    let fmt = c_text!("Failed to open database file at path '%2': %1");
    let mut message = format_errno(fmt, errno, &[Printable::bytes(path)]);
    if error == code::PermissionDenied {
        let mode: &[u8] = if read_only { b"read" } else { b"read-write" };
        let fmt = c". Please use a path where your app has %1 permissions.";
        message.extend(format(fmt, &[Printable::bytes(mode)]));
    }
    file_access_error(error, &message, path, errno)
}

impl SlabAlloc {
    /// `attach_file(path, config, monitor)`. Returns the ref of the top array, or 0. This sets
    /// `clear_file` if `clear_file_on_error` is set and there is an error.
    ///
    /// # Safety
    /// The key must be null or have 64 bytes. Nothing may be attached.
    pub(crate) unsafe fn attach_file(
        &self,
        path: &[u8],
        config: &mut Config,
        monitor: Option<&Arc<WriteMonitor>>,
    ) -> Result<usize, Error> {
        self.config.set(*config);
        self.set_write_monitor(monitor.cloned());
        self.set_read_only(config.read_only);
        self.open_file(path, config)?;
        let file = self.file();
        let close = OnDrop::new(|| file.close().or_throw());

        let mut physical_size = get_size(file)?;
        // SAFETY: same contract.
        set_encryption_key(file, unsafe { config.encryption_key.cast::<[u8; 64]>().as_ref() })?;
        let Ok(mut size) = usize::try_from(get_size(file)?) else {
            return Err(invalid_database(text!("Database file too large").as_bytes(), path));
        };
        // SAFETY: the file is open. The same contract for the observer.
        let read_header = |size| unsafe { read_and_validate_header(file, path, size, monitor) };
        if config.clear_file_on_error && config.session_initiator {
            if size == 0 && physical_size != 0 {
                config.clear_file = true;
            } else if size > 0 {
                match read_header(size) {
                    Err(error) if error.is_a(Class::InvalidDatabase) => config.clear_file = true,
                    Err(error) => return Err(error),
                    Ok(_) => {}
                }
            }
        }
        if config.clear_file {
            resize(file, 0)?;
            size = 0;
            physical_size = 0;
        }
        if size == 0 && physical_size != 0 && !config.encryption_key.is_null() {
            // The file is too small for an encrypted one.
            return Err(
                invalid_database(b"Attempt to open unencrypted file with encryption key", path).with_wrong_key()
            );
        }
        if size == 0 {
            if config.read_only {
                return Err(invalid_database(text!("Read-only access to empty database file").as_bytes(), path));
            }
            // The size is a multiple of the page size, so that all of the file can be mapped.
            prealloc(file, page_size() as i64)?;
            file.write(0, Header::EMPTY.as_bytes())?;
            if config.syncs_to_disk() {
                file_sync(file)?;
            }
            size = get_size(file)? as usize;
        }

        let top_ref = read_header(size)?;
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
        self.update_reader_view(size)?;
        self.data.set(self.first_mapping());
        self.refresh_start_of_file()?;
        detach.cancel();
        close.cancel();
        Ok(top_ref)
    }

    /// Opens the file. Fails with `FileAccessError`.
    fn open_file(&self, path: &[u8], config: &Config) -> Result<(), Error> {
        let access = if config.read_only { Access::ReadOnly } else { Access::ReadWrite };
        let may_create = !config.read_only && !config.no_create;
        let create = if may_create { Create::Auto } else { Create::Never };
        // SAFETY: nothing uses a file that is not open.
        let file: &mut File = unsafe { &mut *self.file.get() };
        file.open(c_str_bytes(path), access, create).map_err(|error| match error.is_a(Class::FileAccessError) {
            true => open_failed(path, config.read_only, (error.code(), error.errno())),
            false => error,
        })
    }

    /// `align_filesize_for_mmap(top_ref, config)`: true if the size of the file changed, so that it
    /// must be attached again.
    ///
    /// # Safety
    /// If this is the session initiator, or the file is not shared, nothing else may have the file open or
    /// use a node of it. `top_ref` must be 0 or its top ref.
    pub(crate) unsafe fn align_filesize_for_mmap(&self, top_ref: usize, config: &Config) -> Result<bool, Error> {
        if config.read_only {
            return Ok(false);
        }
        let size = get_size(self.file())? as usize;
        if top_ref != 0 {
            // The database can use less than the whole file.
            // SAFETY: same contract.
            let used = unsafe { self.with_top_array(top_ref, Group::logical_file_size_in) };
            let used = round_up_to_page_size(used);
            if config.session_initiator && used < size {
                // SAFETY: same contract.
                unsafe { self.detach_from(true) };
                resize(self.file(), used as i64)?;
                self.file().close()?;
                return Ok(true);
            }
        }
        if size == round_up_to_page_size(size) {
            return Ok(false);
        }
        if !config.session_initiator && config.is_shared {
            // Only the session initiator can make the file larger. Another try can find that it did.
            return Err(retry());
        }
        // SAFETY: same contract.
        unsafe { self.detach_from(true) };
        prealloc(self.file(), round_up_to_page_size(size) as i64)?;
        self.file().close()?;
        Ok(true)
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
        self.attach_mode.set(AttachMode::Empty);
        self.data.set(null_mut());
        self.set_baseline(align_to_section(HEADER_SIZE));
        self.set_single_translation(null_mut(), 0); // Throws
    }
}

// --- C++ names -------------------------------------------------------------------------
