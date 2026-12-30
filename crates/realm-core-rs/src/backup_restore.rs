//! Port of `realm/backup_restore.cpp`: `BackupHandler`, which `DB::open` uses to restore a backup and to
//! remove old ones on every open, and to make one before an upgrade of the file format.
//!
//! What it does goes to `<path>.backup-log`. C++ keeps that open in an `util::AppendToFileLogger`; here each
//! line opens it.
//!
//! Deviation: the prefix of an empty path is `.`. C++ reads the byte before the path to decide that.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};
use core::mem::MaybeUninit;

use crate::abi::layout as L;
use crate::cxx::with_string;
use crate::error::attempt;
use crate::file::{
    file_copy, file_exists, file_move, file_remove, file_try_remove, get_file_pos, get_free_space,
    get_size_static_path, last_write_time, File,
};
use crate::libstdcxx::StdString;
use crate::logger::{level_prefix, LogCategory};
use crate::time::util_gmtime;
use crate::to_string::{format_into, with_built_string};
use crate::types::Printable;
use crate::utilities::Tm;

extern "C" {
    fn time(t: *mut i64) -> i64;
    fn strftime(s: *mut u8, max: usize, fmt: *const c_char, tm: *const Tm) -> usize;
}

/// The versions of the file format that can be opened.
const ACCEPTED_VERSIONS: [i32; 7] = [24, 23, 22, 21, 20, 11, 10];

/// The versions whose backups are deleted after some time, which is the same for all.
const VERSIONS_TO_DELETE: [i32; 6] = [23, 22, 21, 20, 11, 10];
const MAX_AGE: f64 = (3 * 31 * 24 * 60 * 60) as f64;

/// The current time.
fn now() -> i64 {
    // SAFETY: the result needs no place.
    unsafe { time(core::ptr::null_mut()) }
}

/// The current time as text.
fn time_text() -> Vec<u8> {
    let mut text = [0u8; 100];
    let mut tm = MaybeUninit::uninit();
    // SAFETY: `util_gmtime` writes the time, and the buffer has this size.
    let len = unsafe {
        util_gmtime(tm.as_mut_ptr(), now()); // Throws
        strftime(text.as_mut_ptr(), text.len(), c"%c".as_ptr(), tm.as_ptr())
    };
    text[..len].to_vec()
}

/// Whether files of this version can be opened.
pub(crate) fn is_accepted_file_format(version: i32) -> bool {
    ACCEPTED_VERSIONS.contains(&version)
}

/// `BackupHandler`: the backups of the file at a path.
pub(crate) struct BackupHandler<'a> {
    path: &'a StdString,
}

impl<'a> BackupHandler<'a> {
    pub(crate) fn new(path: &'a StdString) -> Self {
        BackupHandler { path }
    }

    /// The start of the names of the backups: the path without `realm`, and with a dot at its end.
    fn prefix(&self) -> Vec<u8> {
        let path = self.path.as_bytes();
        match path {
            [_, .., b'.', b'r', b'e', b'a', b'l', b'm'] => path[..path.len() - 5].to_vec(),
            [.., b'.'] => path.to_vec(),
            _ => [path, b"."].concat(),
        }
    }

    /// Calls `f` with the path of the backup of this version.
    fn with_backup<R>(&self, version: i32, f: impl FnOnce(&StdString) -> R) -> R {
        let name = [&self.prefix(), format!("v{version}.backup.realm").as_bytes()].concat();
        with_string(&name, |name| f(name)) // Throws
    }

    /// The first accepted version that has a backup.
    fn accepted_backup(&self) -> Option<i32> {
        ACCEPTED_VERSIONS.into_iter().find(|version| self.with_backup(*version, file_exists)) // Throws
    }

    /// Adds a line to the log, if a new logger logs this level. `fmt` gets the time, the name and the age.
    fn log(&self, level: i32, fmt: &CStr, name: &StdString, age: Option<f64>) {
        let log_path = [self.path.as_bytes(), b".backup-log"].concat();
        File::with_open(&log_path, L::File_mode_Append, |file| {
            let time = time_text(); // Throws
            if LogCategory::Storage.default_level() > level {
                return;
            }
            let age_arg = age.map_or(Printable::EMPTY, Printable::double);
            let args = [Printable::bytes(&time), Printable::bytes(name.as_bytes()), age_arg];
            let args = if age.is_some() { &args[..] } else { &args[..2] };
            let write = |message: &[u8]| {
                let line = [level_prefix(level).as_bytes(), message, b"\n"].concat();
                file.write(get_file_pos(file), &line); // Throws
            };
            // SAFETY: this constructs the string.
            unsafe { with_built_string(|message| format_into(message, fmt, args), write) } // Throws
        }) // Throws
    }

    /// `must_restore_from_backup(current_version)`
    pub(crate) fn must_restore(&self, current_version: i32) -> bool {
        current_version != 0 && !is_accepted_file_format(current_version) && self.accepted_backup().is_some() // Throws
    }

    /// `restore_from_backup()`
    pub(crate) fn restore(&self) {
        // Throws
        if let Some(version) = self.accepted_backup() {
            self.with_backup(version, |name| {
                self.log(L::LogLevel_info, c"%1 : Restoring from backup: %2", name, None); // Throws
                file_move(name, self.path); // Throws
            });
        }
    }

    /// `cleanup_backups()`: every failure is ignored.
    pub(crate) fn delete_old_backups(&self) {
        let now = now();
        for version in VERSIONS_TO_DELETE {
            _ = attempt(|| {
                self.with_backup(version, |name| {
                    // Throws
                    if !file_exists(name) {
                        return;
                    }
                    let age = now.wrapping_sub(last_write_time(name)) as f64; // Throws
                    if age > MAX_AGE {
                        let fmt = c"%1 : Removing old backup: %2   (age %3)";
                        self.log(L::LogLevel_info, fmt, name, Some(age)); // Throws
                        file_remove(name); // Throws
                    }
                });
            });
        }
    }

    /// `backup_realm_if_needed(current_version, target_version)`
    pub(crate) fn back_up_if_needed(&self, current: i32, target: i32) {
        if current != 0 && current < target {
            self.with_backup(current, |name| self.back_up(name)); // Throws
        }
    }

    /// Copies the file to `name`, if there is no such file and enough space.
    fn back_up(&self, name: &StdString) {
        // Throws
        if file_exists(name) {
            return;
        }
        let mut insufficient = false;
        _ = attempt(|| {
            let free = get_free_space(self.path); // Throws
            if free < get_size_static_path(self.path).wrapping_mul(2) {
                self.log(L::LogLevel_error, c"%1 : Insufficient free space for backup: %2", name, None); // Throws
                insufficient = true;
            }
        });
        if insufficient {
            return;
        }
        self.log(L::LogLevel_info, c"%1 : Creating backup: %2", name, None); // Throws
        with_string(&[name.as_bytes(), b".part"].concat(), |part| {
            let copied = attempt(|| {
                file_copy(self.path, part, 1); // Throws
                file_move(part, name); // Throws
                self.log(L::LogLevel_info, c"%1 : Completed backup: %2", name, None); // Throws
            });
            if copied.is_err() {
                _ = attempt(|| {
                    file_try_remove(part); // Throws
                    file_try_remove(name); // Throws
                });
            }
        }) // Throws
    }
}
