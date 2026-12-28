//! `DBLogger`: puts the number of the `DB` and the thread in front of its messages.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::array::vtable_fn;
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::libstdcxx::StdString;
use crate::logger::{logger_class, DoLog, LogCategory, Logger, CAT_STORAGE};
use crate::shared_ptr::{InPlaceBlock, SharedPtr};
use crate::to_string::{with_ostringstream_str, OStream};

#[repr(C)]
pub struct DbLogger {
    base: Logger,
    /// The number of the `DB`.
    hash: u32,
    base_logger: SharedPtr,
}
logger_class!(db_logger, DbLogger, "N5realm8DBLogger", "NS_4util11Log", 0x38);

impl DbLogger {
    /// `std::make_shared<DBLogger>(base_logger, hash)`. The base logger must not be null.
    pub(super) fn make_shared(base_logger: &SharedPtr, hash: u32) -> SharedPtr {
        assert!(!base_logger.get().is_null());
        // SAFETY: this constructs the logger, and the vtable is that of the control block. The
        // `shared_ptr` keeps the base logger, which has the thresholds, alive.
        unsafe {
            Block::make_shared(BLOCK_VTABLE.as_ptr().cast(), |this| {
                this.write(DbLogger {
                    base: Logger::with_thresholds_of(
                        &*base_logger.get().cast(),
                        address_point(&db_logger::VTABLE),
                        CAT_STORAGE.get(),
                    ),
                    hash,
                    base_logger: base_logger.clone(),
                })
            }) // Throws
        }
    }
}

impl DoLog for DbLogger {
    fn do_log(&self, category: &LogCategory, level: i32, message: &StdString) {
        unsafe extern "C" {
            safe fn pthread_self() -> u64;
        }
        let write = |out: &mut OStream| {
            out.write(b"DB: ").ulong(self.hash.into()).write(b" Thread "); // Throws
            match pthread_self() {
                0 => out.write(b"thread::id of a non-executing thread"),
                id => out.ulong(id),
            };
            out.write(b": ").write(message.as_bytes()); // Throws
        };
        // SAFETY: the `shared_ptr` keeps the logger alive.
        with_ostringstream_str(write, |text| unsafe {
            Logger::log(self.base_logger.get().cast(), category, level, text) // Throws
        })
    }

    unsafe fn destroy_members(&mut self) {
        self.base_logger.reset();
    }
}

// --- _Sp_counted_ptr_inplace<DBLogger> ------------------------------------------------

/// The control block of `std::make_shared<DBLogger>`.
type Block = InPlaceBlock<DbLogger>;
const _: () = assert!(size_of::<Block>() == 0x48);

/// Exports the members of the control block of `std::make_shared<$T>`, and makes its vtable. `$name`
/// is the mangled name of the class, and `$dispose` destroys the object.
macro_rules! in_place_block {
    ($vtable:ident, $T:ty, $name:literal, $dispose:expr) => {
        #[export_name = concat!("_ZTV", $name)]
        pub static $vtable: [Slot; 7] = {
            extern "C" {
                #[link_name = "_ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE"]
                static SP_COUNTED_BASE_TI: [u8; 0];
            }
            const NAME: &str = concat!($name, "\0");
            #[export_name = concat!("_ZTS", $name)]
            static TS: [u8; NAME.len()] = name_bytes(NAME);
            #[export_name = concat!("_ZTI", $name)]
            static TI: [Slot; 3] = si_class_type_info(&TS, (&raw const SP_COUNTED_BASE_TI).cast());

            #[export_name = concat!("_ZN", $name, "D2Ev")]
            extern "C" fn d2(_this: *mut u8) {}
            #[export_name = concat!("_ZN", $name, "D1Ev")]
            extern "C" fn d1(_this: *mut u8) {}
            #[export_name = concat!("_ZN", $name, "D0Ev")]
            unsafe extern "C" fn d0(this: *mut crate::shared_ptr::InPlaceBlock<$T>) {
                // SAFETY: C++ deletes the block once.
                unsafe { crate::shared_ptr::InPlaceBlock::free(this) }
            }
            #[export_name = concat!("_ZN", $name, "10_M_disposeEv")]
            unsafe extern "C-unwind" fn dispose(this: *mut crate::shared_ptr::InPlaceBlock<$T>) {
                // SAFETY: the last reference to the object is gone.
                unsafe { $dispose(crate::shared_ptr::InPlaceBlock::object(this)) }
            }
            #[export_name = concat!("_ZN", $name, "10_M_destroyEv")]
            unsafe extern "C" fn destroy(this: *mut crate::shared_ptr::InPlaceBlock<$T>) {
                // SAFETY: the last reference to the block is gone.
                unsafe { crate::shared_ptr::InPlaceBlock::free(this) }
            }
            #[export_name = concat!("_ZN", $name, "14_M_get_deleterERKSt9type_info")]
            unsafe extern "C" fn get_deleter(
                this: *mut crate::shared_ptr::InPlaceBlock<$T>,
                type_info: *const u8,
            ) -> *mut $T {
                // SAFETY: C++ passes a block and a `type_info`.
                unsafe { crate::shared_ptr::InPlaceBlock::get_deleter(this, type_info) }
            }
            [
                Slot::new(core::ptr::null()),
                Slot::new(TI.as_ptr().cast()),
                Slot::new(d1 as *const u8),
                Slot::new(d0 as *const u8),
                Slot::new(dispose as *const u8),
                Slot::new(destroy as *const u8),
                Slot::new(get_deleter as *const u8),
            ]
        };
    };
}
pub(super) use in_place_block;

/// The destructor of the logger, which is virtual.
///
/// # Safety
/// `logger` must be constructed, and is not used again.
unsafe fn destroy_logger(logger: *mut DbLogger) {
    type Destroy = unsafe extern "C-unwind" fn(*mut DbLogger);
    // SAFETY: same contract. The destructor is the first function.
    unsafe { vtable_fn::<Destroy>(logger.cast(), 0)(logger) }
}
in_place_block!(
    BLOCK_VTABLE,
    DbLogger,
    "St23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    destroy_logger
);
