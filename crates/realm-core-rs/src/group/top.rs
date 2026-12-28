//! The top array of a group: its checks, and what it has besides the tables.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::sync::atomic::{AtomicI32, Ordering};

use super::Group;
use crate::abi::array::{destroy_deep_ref, ArrayCell, LocalArray};
use crate::abi::layout as L;
use crate::alloc_slab::SlabAlloc;
use crate::bplustree::TreeRef;
use crate::cxx::with_string;
use crate::error_codes::code;
use crate::exceptions::{
    file_access_error_c1, invalid_database_construct, throw_new, FileAccessError, FileError, InvalidDatabase,
};
use crate::libstdcxx::StdString;
use crate::to_string::{with_format, OStream, Ostream};
use crate::types::Printable;

const TABLE_NAMES_NDX: usize = L::Group_s_table_name_ndx;
const TABLE_REFS_NDX: usize = L::Group_s_table_refs_ndx;
const FILE_SIZE_NDX: usize = L::Group_s_file_size_ndx;
const FREE_SIZE_NDX: usize = L::Group_s_free_size_ndx;
const VERSION_NDX: usize = L::Group_s_version_ndx;
const HISTORY_TYPE_NDX: usize = L::Group_s_hist_type_ndx;
const HISTORY_NDX: usize = L::Group_s_hist_ref_ndx;
const HISTORY_VERSION_NDX: usize = L::Group_s_hist_version_ndx;
const SYNC_FILE_ID_NDX: usize = L::Group_s_sync_file_id_ndx;

/// `Replication::hist_SyncServer`
const HISTORY_SYNC_SERVER: i32 = 3;

/// The tagged integer at an index. The array of an older file, or of a group that is not attached, does not
/// have all of them.
fn tagged_at(top: &ArrayCell, ndx: usize) -> Option<u64> {
    if top.is_attached() { top.try_get(ndx).map(|value| value as u64 >> 1) } else { None }
}

/// Calls `f` with the array whose ref is at an index, if the top array has that index.
fn with_child<R>(top: &ArrayCell, ndx: usize, f: impl FnOnce(&ArrayCell) -> R) -> Option<R> {
    if !top.is_attached() || top.len() <= ndx {
        return None;
    }
    // SAFETY: the top array has the ref of a node in its allocator.
    let child = unsafe {
        let child = LocalArray::new(top.allocator());
        child.init_from_ref(top.get_ref(ndx));
        child
    };
    Some(f(&child))
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

/// Prints an `std::optional<size_t>`, as `Printable` does.
///
/// # Safety
/// `out` must be a constructed `std::ostream`, and `value` an `Option<u64>`.
unsafe extern "C-unwind" fn print_optional(out: *mut Ostream, value: *const u8) {
    // SAFETY: same contract.
    let (out, value) = unsafe { (OStream::from_raw(out), &*value.cast::<Option<u64>>()) };
    match value {
        Some(value) => out.write(b"some(").ulong(*value).write(b")"), // Throws
        None => out.write(b"none"),                                   // Throws
    };
}

/// `throw InvalidDatabase(util::format(fmt, args...), "")`
#[cold]
fn throw_invalid_database(fmt: &CStr, args: &[Printable]) -> ! {
    with_format(fmt, args, |message| {
        with_string(b"", |path| {
            // SAFETY: this constructs the class.
            unsafe {
                throw_new::<FileError>(&InvalidDatabase::TI, InvalidDatabase::d1, |this| {
                    invalid_database_construct(this, message, path) // Throws
                })
            }
        })
    })
}

/// `validate_top_array(top, alloc, read_lock_file_size, read_lock_version)`: throws `InvalidDatabase` if this
/// can not be the top array of a group.
pub(crate) fn validate_top_array(
    top: &ArrayCell,
    alloc: &SlabAlloc,
    read_lock_file_size: Option<u64>,
    read_lock_version: Option<u64>,
) {
    let uint = |value: usize| Printable::uint(value as u64);
    let optional = |value: &Option<u64>| Printable::callback(core::ptr::from_ref(value).cast(), print_optional);
    let read_lock = [optional(&read_lock_file_size), optional(&read_lock_version)];

    let logical_file_size = Group::logical_file_size_in(top);
    if !matches!(top.len(), 3 | 5 | 7 | 9 | 10 | 11 | 12) {
        let args = [uint(top.node_ref()), uint(top.len()), uint(logical_file_size), read_lock[0], read_lock[1]];
        let fmt = c"Invalid top array size (ref: %1, array size: %2) file size: %3, read lock size: %4, read lock version: %5";
        throw_invalid_database(fmt, &args);
    }
    let file_size = alloc.baseline();
    if logical_file_size > file_size {
        let args = [uint(logical_file_size), uint(file_size), read_lock[0], read_lock[1]];
        let fmt = c"Invalid logical file size: %1, actual file size: %2, read lock file size: %3, read lock version: %4";
        throw_invalid_database(fmt, &args);
    }
    let refs = [TABLE_NAMES_NDX, TABLE_REFS_NDX].map(|ndx| top.get(ndx) as u64 as usize);
    if refs.iter().any(|r#ref| *r#ref == 0 || r#ref % 8 != 0 || *r#ref > logical_file_size) {
        let args = [uint(top.node_ref()), uint(refs[0]), uint(refs[1]), read_lock[0], read_lock[1]];
        let fmt = c"Invalid top array (top_ref, [0], [1]): %1, %2, %3, read lock size: %4, read lock version: %5";
        throw_invalid_database(fmt, &args);
    }
}

/// `read_only_version_check(alloc, top_ref, path)`: the format of the attached file. Throws
/// `FileAccessError` if it can only be opened after an upgrade.
pub(crate) fn read_only_version_check(alloc: &SlabAlloc, top_ref: usize, path: &StdString) -> i32 {
    let version = alloc.committed_file_format_version();
    let is_empty_file = version == 0 && top_ref == 0;
    if is_empty_file || version == L::Group_g_current_file_format_version {
        return version;
    }
    let path = path.as_bytes();
    // SAFETY: this constructs the class.
    unsafe {
        throw_new::<FileError>(&FileAccessError::TI, FileAccessError::d1, |this| {
            let args = [Printable::bytes(path), Printable::int(version.into())];
            let fmt = c"Realm file at path '%1' cannot be opened in read-only mode because it has a file format version (%2) which requires an upgrade";
            // Throws
            with_format(fmt, &args, |message| {
                let (len, data) = (message.len(), message.as_ptr());
                file_access_error_c1(this, code::FileFormatUpgradeRequired, len, data, path.len(), path.as_ptr(), 0)
            })
        })
    }
}

// ---------------------------------------------------------------------------
// The version of the file format
// ---------------------------------------------------------------------------

/// `std::optional<int> Group::fake_target_file_format`: the value, then if there is one. A test sets it
/// before it opens a file.
#[export_name = "_ZN5realm5Group23fake_target_file_formatE"]
pub static FAKE_TARGET_FILE_FORMAT: [AtomicI32; 2] = [const { AtomicI32::new(0) }; 2];

/// The file format that a test wants as the newest one.
pub(crate) fn fake_target_file_format() -> Option<i32> {
    let [version, is_set] = &FAKE_TARGET_FILE_FORMAT;
    (is_set.load(Ordering::Relaxed) as u8 != 0).then(|| version.load(Ordering::Relaxed))
}

/// `get_target_file_format_version_for_session(current, history_type)`: the version of the file format that
/// a session with this history needs.
pub(crate) fn target_file_format_version(current: i32, history_type: i32) -> i32 {
    fake_target_file_format().unwrap_or(match (history_type, current) {
        (0, 24) => current,
        _ => L::Group_g_current_file_format_version,
    })
}

// ---------------------------------------------------------------------------
// The history and the sizes
// ---------------------------------------------------------------------------

/// What `get_version_and_history_info` gets from a top array. What is missing there is 0, except for the
/// version, which is at least 1.
pub(crate) struct HistoryVersion {
    pub(crate) version: u64,
    pub(crate) history_type: i32,
    pub(crate) history_schema_version: i32,
}

impl HistoryVersion {
    pub(crate) fn of(top: &ArrayCell) -> Self {
        let int_at = |ndx| tagged_at(top, ndx).unwrap_or_default();
        HistoryVersion {
            version: int_at(VERSION_NDX).max(1),
            history_type: int_at(HISTORY_TYPE_NDX) as i32,
            history_schema_version: int_at(HISTORY_VERSION_NDX) as i32,
        }
    }
}

impl Group {
    /// `get_history_ref(top)`: the ref of the history in the top array of a group, or 0.
    pub(crate) fn history_ref_in(top: &ArrayCell) -> usize {
        if top.is_attached() && top.len() > HISTORY_TYPE_NDX { top.get_ref(HISTORY_NDX) } else { 0 }
    }

    /// The ref of the history of this group, or 0.
    pub(crate) fn history_ref(&self) -> usize {
        Self::history_ref_in(&self.top)
    }

    /// Makes the group the parent of the root of its history.
    ///
    /// # Safety
    /// `root` must not be used after the group is destroyed.
    pub(crate) unsafe fn set_history_parent(&self, root: TreeRef<'_>) {
        // SAFETY: same contract.
        unsafe { root.set_parent(self.top.as_array_parent(), HISTORY_NDX) }
    }

    /// `get_history_schema_version()`
    pub(crate) fn history_schema_version(&self) -> i32 {
        tagged_at(&self.top, HISTORY_VERSION_NDX).unwrap_or_default() as i32
    }

    /// `set_history_schema_version(version)`. The group must be in a write transaction.
    pub(crate) fn set_history_schema_version(&self, version: i32) {
        assert!(self.top.is_attached());
        while self.top.len() <= HISTORY_VERSION_NDX {
            self.top.push(0); // Throws
        }
        self.top.set(HISTORY_VERSION_NDX, (i64::from(version as u32) << 1) | 1); // Throws
    }

    /// `get_sync_file_id()`
    pub(crate) fn sync_file_id(&self) -> u64 {
        tagged_at(&self.top, SYNC_FILE_ID_NDX).unwrap_or_else(|| {
            let is_server = self.repl().is_some_and(|repl| repl.history_type() == HISTORY_SYNC_SERVER);
            u64::from(is_server)
        })
    }

    /// `prepare_top_for_history(type, schema_version, file_ident)`. The group must be in a write
    /// transaction.
    pub(crate) fn prepare_top_for_history(&self, r#type: i32, schema_version: i32, file_ident: u64) {
        let top = &self.top;
        assert!(top.is_attached());
        let tagged = |value: i32| (i64::from(value) << 1) | 1;
        while top.len() < HISTORY_TYPE_NDX {
            top.push(0); // Throws
        }
        if top.len() > HISTORY_VERSION_NDX {
            top.set(HISTORY_TYPE_NDX, tagged(r#type)); // Throws
            top.set(HISTORY_VERSION_NDX, tagged(schema_version)); // Throws
        } else {
            top.push(tagged(r#type)); // Throws
            top.push(0); // Throws
            top.push(tagged(schema_version)); // Throws
        }
        if top.len() > SYNC_FILE_ID_NDX {
            top.set_tagged(SYNC_FILE_ID_NDX, file_ident); // Throws
        } else {
            top.push(((file_ident << 1) | 1) as i64); // Throws
        }
    }

    /// `clear_history()`. The group must be in a write transaction.
    pub(crate) fn clear_history(&self) {
        let top = &self.top;
        if top.is_attached() && top.len() > HISTORY_TYPE_NDX {
            // SAFETY: the history is a tree of nodes, whose ref is replaced below.
            unsafe { destroy_deep_ref(top.get_ref(HISTORY_NDX), top.allocator()) };
            top.set_tagged(HISTORY_TYPE_NDX, 0); // Throws
            top.set_tagged(HISTORY_VERSION_NDX, 0); // Throws
            top.set(HISTORY_NDX, 0); // Throws
        }
    }

    /// `get_logical_file_size(top)`: the size of the file, from the top array of a group, or 0.
    pub(crate) fn logical_file_size_in(top: &ArrayCell) -> usize {
        tagged_at(top, FILE_SIZE_NDX).unwrap_or_default() as usize
    }

    /// `get_logical_file_size()`
    pub(crate) fn logical_file_size(&self) -> usize {
        Self::logical_file_size_in(&self.top)
    }

    /// `get_free_space_size(top)`: how much of the file is free.
    pub(crate) fn free_space_size_in(top: &ArrayCell) -> usize {
        with_child(top, FREE_SIZE_NDX, ArrayCell::sum).unwrap_or_default() as usize
    }

    /// `get_history_size(top)`: how much of the file is the history.
    pub(crate) fn history_size_in(top: &ArrayCell) -> usize {
        with_child(top, HISTORY_NDX, |history| {
            let mut size = 0;
            // SAFETY: the array is attached to a tree of nodes.
            unsafe { crate::array::mem_usage(history.as_ptr().0, &mut size) };
            size
        })
        .unwrap_or_default()
    }

    /// `get_used_space()`: how much of the file is not free.
    pub(super) fn used_space(&self) -> usize {
        self.logical_file_size().wrapping_sub(Self::free_space_size_in(&self.top))
    }
}

// ---------------------------------------------------------------------------
// C++ names
// ---------------------------------------------------------------------------

/// `static void Group::validate_top_array(const Array&, const SlabAlloc&, std::optional<size_t>
/// read_lock_file_size, std::optional<uint_fast64_t> read_lock_version)`: each optional is in two registers.
#[export_name = "_ZN5realm5Group18validate_top_arrayERKNS_5ArrayERKNS_9SlabAllocESt8optionalImES8_"]
pub extern "C-unwind" fn validate_top_array_export(
    top: &ArrayCell,
    alloc: &SlabAlloc,
    file_size: u64,
    has_file_size: u32,
    version: u64,
    has_version: u64,
) {
    let file_size = (has_file_size as u8 != 0).then_some(file_size);
    let version = (has_version as u8 != 0).then_some(version);
    validate_top_array(top, alloc, file_size, version) // Throws
}

/// `static int Group::read_only_version_check(SlabAlloc&, ref_type top_ref, const std::string& path)`
#[export_name = "_ZN5realm5Group23read_only_version_checkERNS_9SlabAllocEmRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn read_only_version_check_export(alloc: &SlabAlloc, top_ref: usize, path: &StdString) -> i32 {
    read_only_version_check(alloc, top_ref, path) // Throws
}

/// `void _impl::GroupFriend::fake_target_file_format(std::optional<int>) noexcept`: the optional is in one
/// register, with the value in the lower half.
#[export_name = "_ZN5realm5_impl11GroupFriend23fake_target_file_formatESt8optionalIiE"]
pub extern "C" fn group_friend_fake_target_file_format(format: u64) {
    let [version, is_set] = &FAKE_TARGET_FILE_FORMAT;
    version.store(format as i32, Ordering::Relaxed);
    is_set.store(((format >> 32) & 0xff) as i32, Ordering::Relaxed);
}

/// `static int Group::get_target_file_format_version_for_session(int, int) noexcept`
#[export_name = "_ZN5realm5Group42get_target_file_format_version_for_sessionEii"]
pub extern "C" fn get_target_file_format_version_for_session(current: i32, history_type: i32) -> i32 {
    target_file_format_version(current, history_type)
}

/// `static void Group::get_version_and_history_info(const Array& top, version_type&, int& history_type,
/// int& history_schema_version) noexcept`
#[export_name = "_ZN5realm5Group28get_version_and_history_infoERKNS_5ArrayERmRiS5_"]
pub extern "C" fn get_version_and_history_info(
    top: &ArrayCell,
    version: &mut u64,
    history_type: &mut i32,
    history_schema_version: &mut i32,
) {
    let info = HistoryVersion::of(top);
    *version = info.version;
    *history_type = info.history_type;
    *history_schema_version = info.history_schema_version;
}

/// `int Group::get_history_schema_version() noexcept`
#[export_name = "_ZN5realm5Group26get_history_schema_versionEv"]
pub extern "C" fn get_history_schema_version(this: &Group) -> i32 {
    this.history_schema_version()
}

/// `uint64_t Group::get_sync_file_id() const noexcept`
#[export_name = "_ZNK5realm5Group16get_sync_file_idEv"]
pub extern "C-unwind" fn get_sync_file_id(this: &Group) -> u64 {
    this.sync_file_id()
}

/// `static size_t Group::get_free_space_size(const Array& top) noexcept`
#[export_name = "_ZN5realm5Group19get_free_space_sizeERKNS_5ArrayE"]
pub extern "C" fn get_free_space_size(top: &ArrayCell) -> usize {
    Group::free_space_size_in(top)
}

/// `static size_t Group::get_history_size(const Array& top) noexcept`
#[export_name = "_ZN5realm5Group16get_history_sizeERKNS_5ArrayE"]
pub extern "C" fn get_history_size(top: &ArrayCell) -> usize {
    Group::history_size_in(top)
}

/// `void Group::prepare_top_for_history(int history_type, int history_schema_version, uint64_t file_ident)`
#[export_name = "_ZN5realm5Group23prepare_top_for_historyEiim"]
pub extern "C-unwind" fn prepare_top_for_history(this: &Group, r#type: i32, schema_version: i32, file_ident: u64) {
    this.prepare_top_for_history(r#type, schema_version, file_ident) // Throws
}

/// `void Group::clear_history()`
#[export_name = "_ZN5realm5Group13clear_historyEv"]
pub extern "C-unwind" fn clear_history(this: &Group) {
    this.clear_history() // Throws
}

/// `size_t Group::get_used_space() const noexcept`
#[export_name = "_ZNK5realm5Group14get_used_spaceEv"]
pub extern "C" fn get_used_space(this: &Group) -> usize {
    this.used_space()
}
