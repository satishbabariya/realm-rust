//! What group.cpp does before `main`, at the time at which C++ does it.
//!
//! In the oracle, the initializers of group.o, db.o and transaction.o run back to back, followed (among
//! the C++ units that are still linked) by that of s2cellid.o. What they allocate has an effect on where
//! nodes are in memory, and with that on the file, so the time matters. Rust's own entry in `.init_array`
//! runs early, before the initializers of the harness. It looks for `_GLOBAL__sub_I_s2cellid.cc`, a local
//! symbol which only the symbol table of the executable has, and puts a function in its place that runs
//! the four initializers. This uses no heap. If the symbol is not there, because the executable is
//! stripped, the first three run immediately.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};
use core::ptr::null_mut;
use std::sync::OnceLock;

use super::accessors::init_table_recycler;

type InitFn = unsafe extern "C" fn(i32, *mut *mut u8, *mut *mut u8);

#[used]
#[link_section = ".init_array"]
static EARLY_INIT: InitFn = early_init;

/// The initializer that [`run_initializers`] replaces.
static NEXT_INIT: OnceLock<InitFn> = OnceLock::new();

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;

extern "C" {
    static __init_array_start: [InitFn; 0];
    static __init_array_end: [InitFn; 0];
    fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
    fn sysconf(name: i32) -> i64;
    fn open(path: *const c_char, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn lseek(fd: i32, off: i64, whence: i32) -> i64;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

/// The initializers of group.o, db.o and transaction.o.
///
/// # Safety
/// Only the start of the process may call this, once.
unsafe fn init_statics() {
    // SAFETY: same contract.
    unsafe {
        crate::utilities::cpuid_init();
        init_table_recycler();
        crate::db::init_statics();
        crate::transaction::init_statics();
    }
}

/// # Safety
/// Only the C library may call this, when it starts the process.
unsafe extern "C" fn early_init(_argc: i32, _argv: *mut *mut u8, _envp: *mut *mut u8) {
    let anchor = (c"_ZNK5realm5Group4sizeEv", super::tables::group_size as *const () as usize);
    let next = with_own_executable(|file| local_function(file, c"_GLOBAL__sub_I_s2cellid.cc", anchor)).flatten();
    // SAFETY: the linker puts the array between the two symbols.
    let slot = unsafe {
        let start = (&raw const __init_array_start).cast::<InitFn>().cast_mut();
        let len = (&raw const __init_array_end).cast::<InitFn>().offset_from(start).max(0) as usize;
        (0..len).map(|ndx| start.add(ndx)).find(|slot| next == Some(**slot as usize))
    };
    // SAFETY: this is the start of the process, and the slot is one of the array.
    unsafe {
        match slot {
            Some(slot) => replace_initializer(slot),
            None => init_statics(),
        }
    }
}

/// Puts [`run_initializers`] in a slot of the array. The C library reads the slot only when it gets there.
///
/// # Safety
/// `slot` must be one of `.init_array`, and no other thread may exist.
unsafe fn replace_initializer(slot: *mut InitFn) {
    const SC_PAGESIZE: i32 = 30;
    // SAFETY: same contract. The array is only readable, except while this changes it.
    unsafe {
        let page = slot.map_addr(|addr| addr & !(sysconf(SC_PAGESIZE) as usize - 1)).cast::<u8>();
        let len = slot.addr() + size_of::<InitFn>() - page.addr();
        if NEXT_INIT.set(*slot).is_err() || mprotect(page, len, PROT_READ | PROT_WRITE) != 0 {
            std::process::abort();
        }
        *slot = run_initializers;
        if mprotect(page, len, PROT_READ) != 0 {
            std::process::abort();
        }
    }
}

/// # Safety
/// As for [`early_init`], after that.
unsafe extern "C" fn run_initializers(argc: i32, argv: *mut *mut u8, envp: *mut *mut u8) {
    // SAFETY: same contract. This is at the place of the next initializer.
    unsafe {
        init_statics();
        if let Some(next) = NEXT_INIT.get() {
            next(argc, argv, envp);
        }
    }
}

/// Runs `f` with the bytes of the file that this process runs, if they can be read.
fn with_own_executable<R>(f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    const SEEK_END: i32 = 2;
    const MAP_PRIVATE: i32 = 2;
    // SAFETY: the file is open while it is mapped, and the mapping has its size.
    unsafe {
        let fd = open(c"/proc/self/exe".as_ptr(), 0);
        if fd < 0 {
            return None;
        }
        let len = usize::try_from(lseek(fd, 0, SEEK_END)).unwrap_or_default();
        let map = if len == 0 { null_mut() } else { mmap(null_mut(), len, PROT_READ, MAP_PRIVATE, fd, 0) };
        close(fd);
        if map.is_null() || map.addr() == usize::MAX {
            return None;
        }
        let result = f(core::slice::from_raw_parts(map, len));
        munmap(map, len);
        Some(result)
    }
}

/// The little-endian integer of `N` bytes at `pos`.
fn read<const N: usize>(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut value = [0; 8];
    value[..N].copy_from_slice(bytes.get(pos..)?.first_chunk::<N>()?);
    Some(usize::from_le_bytes(value))
}

/// The address at run time of the only function with this local symbol in a 64-bit ELF file. The address
/// of `anchor`, a global symbol, says where the file is loaded.
fn local_function(file: &[u8], name: &CStr, anchor: (&CStr, usize)) -> Option<usize> {
    const SECTION_HEADER_SIZE: usize = 64;
    const SHT_SYMTAB: usize = 2;
    const SYMBOL_SIZE: usize = 24;
    if !file.starts_with(b"\x7fELF\x02") || read::<2>(file, 0x3a)? != SECTION_HEADER_SIZE {
        return None;
    }
    let sections = file.get(read::<8>(file, 0x28)?..)?;
    let section = |ndx: usize| sections.get(ndx.checked_mul(SECTION_HEADER_SIZE)?..);
    let content = |header: &[u8]| {
        let pos = read::<8>(header, 0x18)?;
        file.get(pos..pos.checked_add(read::<8>(header, 0x20)?)?)
    };
    let is_symtab = |header: &&[u8]| read::<4>(header, 4) == Some(SHT_SYMTAB);
    let symtab = (0..read::<2>(file, 0x3c)?).filter_map(section).find(is_symtab)?;
    let strings = content(section(read::<4>(symtab, 0x28)?)?)?;

    let mut found = None;
    let mut anchor_value = None;
    for symbol in content(symtab)?.chunks_exact(SYMBOL_SIZE) {
        let value = read::<8>(symbol, 8)?;
        if value == 0 {
            continue;
        }
        let Some(symbol_name) = strings.get(read::<4>(symbol, 0)?..) else { continue };
        if symbol_name.starts_with(name.to_bytes_with_nul()) {
            if found.replace(value).is_some() {
                return None;
            }
        } else if anchor_value.is_none() && symbol_name.starts_with(anchor.0.to_bytes_with_nul()) {
            anchor_value = Some(value);
        }
    }
    Some(found?.wrapping_add(anchor.1.wrapping_sub(anchor_value?)))
}
