//! `RealmConfig`: how to open a realm. This is an ordinary Rust type.
//!
//! It leaves out what nothing can set through the C API: a buffer with the data of the realm, the configurations of the
//! sync client and of the audit, and `clear_on_invalid_file`. A backup is always made before the file format changes.
//!
//! The control block of `std::make_shared<Realm>` is here too.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::sync::Arc;

use super::*;
use crate::cxx::with_string;
use crate::object_store::object_schema::Name;

/// Gets the realm as it was before the migration, the realm that is being migrated, and its schema. Can throw.
pub(crate) type MigrationFunction = Arc<dyn Fn(&SharedPtr, &SharedPtr, &Schema) + Send + Sync>;
/// Gets a realm whose file is new. Can throw.
pub(crate) type InitializationFunction = Arc<dyn Fn(&SharedPtr) + Send + Sync>;
/// Gets the size of the file and the size of the data in it. Can throw.
pub(crate) type ShouldCompactFunction = Arc<dyn Fn(usize, usize) -> bool + Send + Sync>;

/// `realm::RealmConfig`
#[derive(Clone)]
pub(crate) struct RealmConfig {
    pub(crate) path: Name,
    /// Empty if the file is not encrypted.
    pub(crate) encryption_key: Vec<u8>,
    /// The directory for named pipes, if the file system of the realm cannot have them.
    pub(crate) fifo_files_fallback_path: Name,
    pub(crate) in_memory: bool,
    /// A `SchemaMode`.
    pub(crate) schema_mode: u8,
    pub(crate) schema_subset_mode: SubsetMode,
    pub(crate) schema: Option<Schema>,
    pub(crate) schema_version: u64,
    pub(crate) migration_function: Option<MigrationFunction>,
    pub(crate) initialization_function: Option<InitializationFunction>,
    pub(crate) should_compact_on_launch_function: Option<ShouldCompactFunction>,
    pub(crate) cache: bool,
    pub(crate) disable_format_upgrade: bool,
    /// Null for the default one.
    pub(crate) scheduler: SharedPtr,
    pub(crate) force_sync_history: bool,
    pub(crate) max_number_of_active_versions: u64,
    pub(crate) automatically_handle_backlinks_in_migrations: bool,
    pub(crate) automatic_change_notifications: bool,
}
const _: () = assert!(size_of::<RealmConfig>() <= CONFIG_SIZE && align_of::<RealmConfig>() == 8);

impl Default for RealmConfig {
    fn default() -> Self {
        RealmConfig {
            path: Name::default(),
            encryption_key: Vec::new(),
            fifo_files_fallback_path: Name::default(),
            in_memory: false,
            schema_mode: MODE_AUTOMATIC,
            schema_subset_mode: SubsetMode(0),
            schema: None,
            schema_version: NOT_VERSIONED,
            migration_function: None,
            initialization_function: None,
            should_compact_on_launch_function: None,
            cache: false,
            disable_format_upgrade: false,
            scheduler: SharedPtr::null(),
            force_sync_history: false,
            max_number_of_active_versions: u64::MAX,
            automatically_handle_backlinks_in_migrations: false,
            automatic_change_notifications: true,
        }
    }
}

impl RealmConfig {
    /// `needs_file_format_upgrade()`
    pub(crate) fn needs_file_format_upgrade(&self) -> bool {
        let key = &self.encryption_key;
        // SAFETY: the key has this length.
        with_string(&self.path, |path| unsafe { db_needs_file_format_upgrade(path, key.as_ptr(), key.len()) }) // Throws
    }

    /// The key as the storage wants it.
    pub(super) fn encryption_key_ptr(&self) -> *const u8 {
        if self.encryption_key.is_empty() { null_mut() } else { self.encryption_key.as_ptr() }
    }
}

// ---------------------------------------------------------------------------
// _Sp_counted_ptr_inplace<Realm> (the control block of make_shared<Realm>)
// ---------------------------------------------------------------------------

core::arch::global_asm!(
    r#"
    .section .rodata._ZTSSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE,"a"
    .globl _ZTSSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE
    .type _ZTSSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE,@object
_ZTSSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE:
    .asciz "St23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE"
    .size _ZTSSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE, .-_ZTSSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE

    .section .data.rel.ro._ZTISt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE,"aw"
    .p2align 3
    .globl _ZTISt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE
    .type _ZTISt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE,@object
    .size _ZTISt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE,24
_ZTISt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad _ZTSSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE
    .quad _ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE

    .section .data.rel.ro._ZTVSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE,"aw"
    .p2align 3
    .globl _ZTVSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE
    .type _ZTVSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE,@object
    .size _ZTVSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE,56
_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE:
    .quad 0
    .quad _ZTISt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE
    .quad _ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev
    .quad _ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev
    .quad _ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv
    .quad _ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv
    .quad _ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info
    .text
"#,
    options(att_syntax)
);

/// `sizeof(_Sp_counted_ptr_inplace<Realm>)`: the counts (16) + `Realm`.
const REALM_BLOCK: usize = 16 + REALM_SIZE;
const _: () = assert!(REALM_BLOCK == 0x2b8);

#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn sp_realm_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` is a `make_shared<Realm>` control block (0x2b8 bytes from
/// `operator new`) whose Realm is already destroyed.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn sp_realm_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the block.
    unsafe {
        operator_delete(this, REALM_BLOCK);
    }
}
/// `_M_dispose()`: `~Realm()`.
///
/// # Safety
///
/// `this` is a live `make_shared<Realm>` control block whose Realm is live.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn sp_realm_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the block; the Realm is at +16.
    unsafe {
        realm_d1(this.add(16))
    }
}
/// # Safety
///
/// As [`sp_realm_d0`].
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sp_realm_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the block.
    unsafe {
        operator_delete(this, REALM_BLOCK);
    }
}
/// # Safety
///
/// `this` is a live control block; `ti` points to a live `std::type_info`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn sp_realm_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees both.
    unsafe {
        crate::object_store::scheduler::realm_rs_sched_sp_get_deleter(this, ti)
    }
}
