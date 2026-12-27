//! `object-store/c_api/logging.cpp`: `realm_set_log_callback` and its
//! anonymous-namespace `CLogger`, and the level / category entry points.
//!
//! `CLogger` (0x38 bytes) is a `Logger` (vptr, thresholds buffer 8, level
//! thresholds 0x10, category 0x18) followed by a `UserdataPtr`
//! (`unique_ptr<void, free_func>`: deleter 0x20, pointer 0x28) and the log
//! callback 0x30. `std::make_shared` puts it in a 0x48
//! `_Sp_counted_ptr_inplace` block. The anonymous vtables and typeinfo are
//! local, named with a leading `*`, as in the oracle; the control block reuses
//! unit 106's trivial members and `_M_get_deleter`.
//!
//! `logging.o` was also the first archive definer of `util::Logger`'s own
//! vtable, typeinfo and typeinfo name (header-inline, so weak in every user),
//! which `logger.rs` references; dropping the object needs them here
//! (`logging_rtti.s`, copied by `gen_rtti.py`; the abstract class's
//! destructor slots are null in the oracle too).
//!
//! Every entry point but `realm_get_category_names` is `noexcept`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::{noexcept, operator_delete, operator_new};
use crate::db::sp_release;
use crate::logger::{
    log_category_get_category, log_category_get_category_names, log_category_set_default_level_threshold,
    logger_base_ctor, logger_base_dtor, logger_get_default_logger, logger_set_default_logger, CAT_REALM,
};

const CLOGGER_SIZE: usize = 0x38;
const CLOGGER_BLOCK: usize = 0x48;
const SP_OBJECT: usize = 0x10;
const CL_FREE: usize = 0x20;
const CL_USERDATA: usize = 0x28;
const CL_CALLBACK: usize = 0x30;
const _: () = assert!(L::Logger_SIZE == CL_FREE);

type FreeFn = unsafe extern "C-unwind" fn(*mut u8);
type LogFn = unsafe extern "C-unwind" fn(*mut u8, *const u8, i32, *const u8);

core::arch::global_asm!(include_str!("logging_rtti.s"), options(att_syntax));

extern "C" {
    static realm_rs_clogger_vt: [*const u8; 5];
    static realm_rs_clogger_vt_sp: [*const u8; 7];
}

core::arch::global_asm!(
    r#"
    .weak _ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE

    .section .rodata.realm_rs_clogger_names,"a"
    .p2align 4
realm_rs_clogger_ts:
    .asciz "*N5realm5c_api12_GLOBAL__N_17CLoggerE"
    .p2align 4
realm_rs_clogger_ts_sp:
    .asciz "*St23_Sp_counted_ptr_inplaceIN5realm5c_api12_GLOBAL__N_17CLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE"

    .section .data.rel.ro.realm_rs_clogger_rtti,"aw"
    .p2align 3
realm_rs_clogger_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_clogger_ts
    .quad _ZTIN5realm4util6LoggerE
realm_rs_clogger_ti_sp:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_clogger_ts_sp
    .quad _ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE

    .globl realm_rs_clogger_vt
    .hidden realm_rs_clogger_vt
realm_rs_clogger_vt:
    .quad 0
    .quad realm_rs_clogger_ti
    .quad realm_rs_clogger_d1
    .quad realm_rs_clogger_d0
    .quad realm_rs_clogger_do_log
    .globl realm_rs_clogger_vt_sp
    .hidden realm_rs_clogger_vt_sp
realm_rs_clogger_vt_sp:
    .quad 0
    .quad realm_rs_clogger_ti_sp
    .quad realm_rs_sched_nop
    .quad realm_rs_clogger_sp_free
    .quad realm_rs_clogger_sp_dispose
    .quad realm_rs_clogger_sp_free
    .quad realm_rs_sched_sp_get_deleter
    .text
"#,
    options(att_syntax)
);

/// The address of the member at `off` (computing it reads nothing).
#[inline]
fn fld<T>(p: *const u8, off: usize) -> *mut T {
    p.wrapping_add(off) as *mut T
}

/// A vtable's address point: two words in (offset-to-top, typeinfo).
#[inline]
fn vptr_of<const N: usize>(vt: *const [*const u8; N]) -> *const u8 {
    (vt as *const *const u8).wrapping_add(2) as *const u8
}

// ---- CLogger ----

/// `do_log(category, level, message)`:
/// `m_log_callback(m_userdata.get(), category.get_name().c_str(), level, message.c_str())`.
///
/// # Safety
///
/// `this` points to a live `CLogger`; `category` to a live `LogCategory`; `message` to
/// a live `std::string`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_clogger_do_log(this: *mut u8, category: *const u8, level: i32, message: *const u8) {
    // SAFETY: the caller guarantees all three; the callback and userdata were stored by
    // `realm_set_log_callback`.
    unsafe {
        let cb: LogFn = *fld::<LogFn>(this, CL_CALLBACK);
        let name = *fld::<*const u8>(category, L::LogCategory_m_name + L::StdString_ptr);
        let msg = *fld::<*const u8>(message, L::StdString_ptr);
        cb(*fld::<*mut u8>(this, CL_USERDATA), name, level, msg)
    }
}

/// `~CLogger()`: the `UserdataPtr` (its deleter runs only for a non-null
/// pointer and a non-null deleter), then `~Logger()`.
///
/// # Safety
///
/// `this` points to a live `CLogger` that is not used again.
unsafe fn clogger_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees a live logger destroyed once.
    unsafe {
        *fld::<*const u8>(this, 0) = vptr_of(&raw const realm_rs_clogger_vt);
        let ud = *fld::<*mut u8>(this, CL_USERDATA);
        if !ud.is_null() {
            if let Some(f) = *fld::<Option<FreeFn>>(this, CL_FREE) {
                f(ud);
            }
        }
        logger_base_dtor(this);
    }
}

/// # Safety
///
/// As [`clogger_destroy`].
#[no_mangle]
pub unsafe extern "C" fn realm_rs_clogger_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        clogger_destroy(this)
    }
}

/// # Safety
///
/// As [`clogger_destroy`]; the logger's block came from `operator new`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_clogger_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the logger and its 0x38-byte block.
    unsafe {
        clogger_destroy(this);
        operator_delete(this, CLOGGER_SIZE);
    }
}

/// Control block `_M_dispose()`: `~CLogger()` on the object.
///
/// # Safety
///
/// `this` is a live CLogger control block whose logger is live.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_clogger_sp_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the block; the logger is at +0x10.
    unsafe {
        clogger_destroy(this.add(SP_OBJECT))
    }
}

/// Control block deleting destructor and `_M_destroy()`.
///
/// # Safety
///
/// `this` is a CLogger control block (0x48 bytes from `operator new`) whose
/// logger is already destroyed.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_clogger_sp_free(this: *mut u8) {
    // SAFETY: the caller guarantees the block.
    unsafe {
        operator_delete(this, CLOGGER_BLOCK);
    }
}

// ---- entry points ----

/// `void realm_set_log_callback(callback, userdata, userdata_free) noexcept`:
/// `make_shared<CLogger>` (block first, then the `Logger` base with its
/// thresholds buffer) for a non-null callback, else an empty pointer; then
/// `Logger::set_default_logger`, and the local `shared_ptr` is released.
///
/// # Safety
/// `callback` and `userdata_free`, if given, are callable with `userdata`
/// for as long as the logger lives (the C API contract).
#[no_mangle]
pub unsafe extern "C" fn realm_set_log_callback(callback: Option<LogFn>, userdata: *mut u8, userdata_free: Option<FreeFn>) {
    // SAFETY: the block is a fresh 0x48-byte allocation; the CLogger is built
    // in it at +0x10 with this file's vtables before the shared_ptr is
    // handed to set_default_logger, and the local reference is released once.
    noexcept(|| unsafe {
        let mut sp: [*mut u8; 2] = [core::ptr::null_mut(); 2];
        if let Some(cb) = callback {
            let block = operator_new(CLOGGER_BLOCK);
            *fld::<[u32; 2]>(block, 8) = [1, 1];
            *fld::<*const u8>(block, 0) = vptr_of(&raw const realm_rs_clogger_vt_sp);
            let obj = block.add(SP_OBJECT);
            logger_base_ctor(obj);
            *fld::<*const u8>(obj, 0) = vptr_of(&raw const realm_rs_clogger_vt);
            *fld::<Option<FreeFn>>(obj, CL_FREE) = userdata_free;
            *fld::<*mut u8>(obj, CL_USERDATA) = userdata;
            *fld::<LogFn>(obj, CL_CALLBACK) = cb;
            sp = [obj, block];
        }
        logger_set_default_logger(&sp);
        if !sp[1].is_null() {
            sp_release(sp[1]);
        }
    })
}

/// `void realm_set_log_level(realm_log_level_e) noexcept`:
/// `LogCategory::realm.set_default_level_threshold(level)`.
///
/// # Safety
/// `level` is a `realm_log_level_e`.
#[no_mangle]
pub unsafe extern "C" fn realm_set_log_level(level: i32) {
    // SAFETY: `CAT_REALM` is the live static root category.
    noexcept(|| unsafe { log_category_set_default_level_threshold((&raw mut CAT_REALM).cast(), level) })
}

/// The default logger's threshold for `cat` (`get_level_threshold`, inline):
/// `m_level_thresholds[cat.get_index()]`, a relaxed atomic load.
///
/// # Safety
///
/// `cat` points to a live `LogCategory`.
unsafe fn default_threshold(cat: *const u8) -> i32 {
    // SAFETY: the caller guarantees the category; the default logger is live and its
    // thresholds buffer has an entry per category index.
    unsafe {
        let logger = (*logger_get_default_logger())[0];
        let thresholds = *fld::<*const core::sync::atomic::AtomicI32>(logger, L::Logger_m_level_thresholds);
        let idx = *fld::<usize>(cat, L::LogCategory_m_index);
        (*thresholds.add(idx)).load(core::sync::atomic::Ordering::Relaxed)
    }
}

/// # Safety
///
/// `name` is a NUL-terminated string.
unsafe fn category_named(name: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the terminator.
    unsafe {
        let len = core::ffi::CStr::from_ptr(name.cast()).to_bytes().len();
        log_category_get_category(len, name)
    }
}

/// `realm_log_level_e realm_set_log_level_category(name, level) noexcept`:
/// returns the default logger's previous threshold for the category.
///
/// # Safety
/// `category_name` is a NUL-terminated string; `level` is a `realm_log_level_e`.
#[no_mangle]
pub unsafe extern "C" fn realm_set_log_level_category(category_name: *const u8, level: i32) -> i32 {
    // SAFETY: the caller guarantees the name; the category found is a live static.
    noexcept(|| unsafe {
        let cat = category_named(category_name);
        let prev = default_threshold(cat);
        log_category_set_default_level_threshold(cat, level);
        prev
    })
}

/// `realm_log_level_e realm_get_log_level_category(name) noexcept`
///
/// # Safety
/// `category_name` is a NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn realm_get_log_level_category(category_name: *const u8) -> i32 {
    // SAFETY: the caller guarantees the name; the category found is a live static.
    noexcept(|| unsafe { default_threshold(category_named(category_name)) })
}

/// `size_t realm_get_category_names(num_values, out_values)`: copies up to
/// `num_values` name pointers (all of them counted when `num_values` is 0).
///
/// # Safety
///
/// `out_values` points to `num_values` writable pointers (unused when
/// `num_values` is 0).
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_category_names(num_values: usize, out_values: *mut *const u8) -> usize {
    // SAFETY: the caller guarantees the output array; the names vector is local and
    // holds `size` 16-byte string_view entries.
    unsafe {
        let mut vec = [0usize; 3];
        log_category_get_category_names(vec.as_mut_ptr().cast());
        let begin = vec[0] as *const [usize; 2];
        let size = (vec[1] - vec[0]) / 16;
        let mut n = size;
        if num_values > 0 {
            if n > num_values {
                n = num_values;
            }
            for i in 0..n {
                *out_values.add(i) = (*begin.add(i))[1] as *const u8;
            }
        }
        if !begin.is_null() {
            operator_delete(begin as *mut u8, vec[2] - vec[0]);
        }
        n
    }
}
