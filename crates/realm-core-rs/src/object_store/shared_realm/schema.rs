//! `Realm`'s schema handling: reading the schema from the group,
//! `update_schema` (with the migration wrapper it hands to
//! `ObjectStore::apply_schema_changes`), `set_schema_subset`, the schema
//! change notification handler and the schema cache.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::swap;

use super::*;
use crate::error_codes::code;
use crate::group::Group;
use crate::object_store::object_schema::{VALIDATE_BASIC, VALIDATE_REJECT_EMBEDDED_ORPHANS};
use crate::object_store::object_store as os;
use crate::object_store::schema::{SchemaChange, SubsetMode};
use crate::throw::{throw_format, Class};
use crate::transaction::Transaction;

core::arch::global_asm!(
    r#"

    .section .rodata.realm_rs_sr_names,"a"
    .p2align 4
realm_rs_sr_sch_impl_ts:
    .asciz "*N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZNS_5Realm25add_schema_change_handlerEvEUlvE_EE"

    .section .data.rel.ro.realm_rs_sr_schema_rtti,"aw"
    .p2align 3
realm_rs_sr_sch_impl_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_sr_sch_impl_ts
    .quad _ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE
    .globl realm_rs_sr_sch_impl_vtable
    .hidden realm_rs_sr_sch_impl_vtable
realm_rs_sr_sch_impl_vtable:
    .quad 0
    .quad realm_rs_sr_sch_impl_ti
    .quad realm_rs_sr_sch_impl_d1
    .quad realm_rs_sr_sch_impl_d0
    .quad realm_rs_sr_sch_impl_call
    .text
"#,
    options(att_syntax)
);

extern "C" {
    static realm_rs_sr_sch_impl_vtable: [*const u8; 5];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_INPLACE_REALM_VTABLE: [*const u8; 0];
}

/// `std::function<void()>` (and the other `std::function`s: functor storage,
/// manager, invoker).
#[repr(C)]
pub(crate) struct StdFunction {
    functor: [*mut u8; 2],
    manager: Option<unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> bool>,
    invoker: *const u8,
}
impl StdFunction {
    /// A default-constructed (empty) `std::function`, which owns nothing.
    pub(crate) fn empty() -> Self {
        StdFunction { functor: [core::ptr::null_mut(); 2], manager: None, invoker: core::ptr::null() }
    }
}
const _: () = assert!(core::mem::size_of::<StdFunction>() == crate::abi::layout::StdFunction_SIZE);

/// `throw InvalidSchemaVersionException(old_version, new_version, must_exactly_equal)`
#[cold]
fn throw_invalid_schema_version(old_version: u64, new_version: u64, must_exactly_equal: bool) -> ! {
    let format = if must_exactly_equal {
        c"Provided schema version %1 does not equal last set version %2."
    } else {
        c"Provided schema version %1 is less than last set version %2."
    };
    throw_format(Class::LogicError, code::InvalidSchemaVersion, format, &[p_uint(new_version), p_uint(old_version)])
}

/// The group of the read transaction, which is begun if there is none.
///
/// # Safety
/// `this` must be a `Realm`. Its transaction must not end during `'a`.
unsafe fn group<'a>(this: *mut u8) -> &'a Group {
    // SAFETY: same contract. A transaction starts with its group.
    unsafe { Group::at(transaction(this)) } // Throws
}

/// The changes that make `from` into `target`, for the schema mode of the realm.
///
/// # Safety
/// `this` must be a `Realm`.
unsafe fn compare<'a>(this: *const u8, from: &'a Schema, target: &'a Schema, include_removals: bool) -> Vec<SchemaChange<'a>> {
    // SAFETY: same contract.
    from.compare(target, unsafe { mode(this) } == MODE_ADDITIVE_DISCOVERED, include_removals)
}

/// `notify_schema_changed()`
///
/// # Safety
/// `this` must be a `Realm`.
unsafe fn notify_schema_changed(this: *mut u8) {
    // SAFETY: same contract. The slot of the binding context has this signature.
    unsafe {
        let b: *mut u8 = rd(this, R_BINDING);
        if !b.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, *const Schema) = core::mem::transmute(vslot(b, BC_SCHEMA_DID_CHANGE));
            f(b, schema_ptr(this));
        }
    }
}

/// `set_schema(reference, schema)`: takes the keys of the tables and columns from `reference`.
///
/// # Safety
/// `this` must be a `Realm`.
unsafe fn set_schema(this: *mut u8, reference: &Schema, mut new_schema: Schema) {
    // SAFETY: same contract.
    unsafe {
        wr(this, R_DYNAMIC, 0u8);
        new_schema.copy_keys_from(reference, subset(this));
        *schema_ptr(this) = new_schema;
        notify_schema_changed(this);
    }
}

/// `read_schema_from_group_if_needed()`
///
/// # Safety
/// `this` must be a `Realm`.
pub(super) unsafe fn read_schema_from_group_if_needed(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        if immutable(this) {
            if schema_of(this).is_empty() {
                let group = Group::at(tr(this));
                wr(this, R_SCHEMA_VERSION, os::schema_version(group));
                *schema_ptr(this) = os::schema_from_group(group);
                wr(this, R_SCHEMA_TV, tr_version(tr(this)));
            }
            return;
        }

        let group = group(this);
        let current_version = tr_version(transaction(this));
        if rd::<u64>(this, R_SCHEMA_TV) == current_version {
            return;
        }
        wr(this, R_SCHEMA_TV, current_version);
        wr(this, R_SCHEMA_VERSION, os::schema_version(group));
        let new_schema = os::schema_from_group(group);

        let c = coord(this);
        if !c.is_null() {
            coord_cache_schema(c, &new_schema, rd(this, R_SCHEMA_VERSION), rd(this, R_SCHEMA_TV));
        }

        let schema = &mut *schema_ptr(this);
        if rd::<u8>(this, R_DYNAMIC) != 0 {
            if *schema == new_schema {
                // The structure of the schema hasn't changed. Bring the table
                // column indices up to date.
                schema.copy_keys_from(&new_schema, SubsetMode::STRICT);
            } else {
                // The structure of the schema has changed, so replace our copy.
                *schema = new_schema;
            }
        } else {
            os::verify_valid_external_changes(&compare(this, schema, &new_schema, false));
            schema.copy_keys_from(&new_schema, subset(this));
        }
        notify_schema_changed(this);
    }
}

/// `reset_file(schema, changes_required)`: deletes the file, and makes a new one. The result is the schema of that.
///
/// # Safety
/// `this` must be a `Realm`.
unsafe fn reset_file(this: *mut u8) -> Schema {
    // SAFETY: same contract.
    unsafe {
        sp_reset(this.add(R_TR));
        coord_delete_and_reopen(coord(this));

        let schema = os::schema_from_group(group(this));
        *schema_ptr(this) = schema.clone();
        wr(this, R_SCHEMA_VERSION, os::schema_version(group(this)));
        coord_clear_schema_cache_and_set_schema_version(coord(this), rd(this, R_SCHEMA_VERSION));
        schema
    }
}

/// `schema_change_needs_write_transaction(schema, changes, version)`. If this makes a new file, it sets `reset` to the
/// schema of that, and the changes are those from there.
///
/// # Safety
/// `this` must be a `Realm`.
unsafe fn needs_write_transaction(this: *mut u8, changes: &[SchemaChange], version: u64, reset: &mut Option<Schema>) -> bool {
    // SAFETY: same contract.
    unsafe {
        let current: u64 = rd(this, R_SCHEMA_VERSION);
        if version == current && changes.is_empty() {
            return false;
        }
        match mode(this) {
            MODE_AUTOMATIC => {
                verify_schema_version_not_decreasing(this, version);
                true
            }
            MODE_IMMUTABLE | MODE_READ_ONLY => {
                if mode(this) == MODE_IMMUTABLE && version != current {
                    throw_invalid_schema_version(current, version, true);
                }
                os::verify_compatible_for_immutable_and_readonly(changes);
                current == NOT_VERSIONED
            }
            MODE_SOFT_RESET if current == NOT_VERSIONED || (current == version && !os::needs_migration(changes)) => true,
            MODE_SOFT_RESET | MODE_HARD_RESET => {
                *reset = Some(reset_file(this));
                true
            }
            MODE_ADDITIVE_DISCOVERED | MODE_ADDITIVE_EXPLICIT => {
                os::verify_valid_additive_changes(changes, version > current) || version != current
            }
            MODE_MANUAL => {
                verify_schema_version_not_decreasing(this, version);
                if version == current {
                    // There are changes, so this always throws
                    os::verify_no_changes_required(changes);
                }
                true
            }
            mode => unreachable!("schema mode {mode}"),
        }
    }
}

/// `verify_schema_version_not_decreasing(version)`
///
/// # Safety
/// `this` must be a `Realm`.
unsafe fn verify_schema_version_not_decreasing(this: *mut u8, version: u64) {
    // SAFETY: same contract.
    let current: u64 = unsafe { rd(this, R_SCHEMA_VERSION) };
    if version < current && current != NOT_VERSIONED {
        throw_invalid_schema_version(current, version, false);
    }
}

/// `get_full_schema()`: all classes and properties of the file.
///
/// # Safety
/// `this` must be a `Realm`.
unsafe fn get_full_schema(this: *mut u8) -> Schema {
    // SAFETY: same contract.
    unsafe {
        if !immutable(this) {
            writes::do_refresh(this);
        }
        // If the user hasn't specified a schema previously then m_schema is
        // always the full schema if it's been read
        let schema = &*schema_ptr(this);
        if rd::<u8>(this, R_DYNAMIC) != 0 && !schema.is_empty() {
            return schema.clone();
        }
        // Otherwise we may have a subset of the file's schema, so we need to get
        // the complete thing to calculate what changes to make
        match coord_get_cached_schema(coord(this)) {
            Some(cached) if cached.transaction_version == tr_version(transaction(this)) => cached.schema,
            _ => os::schema_from_group(group(this)),
        }
    }
}

/// Exchanges the schema and the version of the realm with others.
///
/// # Safety
/// `this` must be a `Realm`.
unsafe fn swap_schema(this: *mut u8, schema: &mut Schema, version: &mut u64) {
    // SAFETY: same contract.
    unsafe {
        swap(&mut *schema_ptr(this), schema);
        swap(&mut *at::<u64>(this, R_SCHEMA_VERSION), version);
    }
}

/// Calls the migration function of the user, with a realm that has the version of the file before the migration.
///
/// # Safety
/// `this` must be a `Realm`, and the function a `MigrationFunction`.
unsafe fn call_migration_function(this: *mut u8, function: &StdFunction) {
    // SAFETY: same contract. The configs and the new realm are constructed here, and dropped once.
    unsafe {
        // auto config = m_config;
        let mut cfg = ConfigBuf([0; CONFIG_SIZE / 8]);
        let config: *mut u8 = cfg.0.as_mut_ptr().cast();
        realm_config_copy(config, this.add(R_CONFIG));
        struct Cfg(*mut u8);
        impl Drop for Cfg {
            fn drop(&mut self) {
                // SAFETY: `self.0` holds the constructed config copy.
                unsafe { realm_config_dtor(self.0) }
            }
        }
        let _cfg = Cfg(config);
        wr(config, C_MODE, MODE_READ_ONLY);
        *config_schema(config) = None;

        // auto old_realm = std::make_shared<Realm>(std::move(config), none, m_coordinator, Private());
        let cb = operator_new(0x10 + REALM_SIZE);
        struct Block(*mut u8, bool);
        impl Drop for Block {
            fn drop(&mut self) {
                if self.1 {
                    // SAFETY: armed while the block holds no constructed `Realm`.
                    unsafe { operator_delete(self.0, 0x10 + REALM_SIZE) }
                }
            }
        }
        let mut block = Block(cb, true);
        wr(cb, 8, 0x0000_0001_0000_0001u64);
        wr(cb, 0, (&raw const SP_INPLACE_REALM_VTABLE as *const u8).add(16));
        let realm = cb.add(0x10);
        {
            let mut c = sp_copy(this.add(R_COORD));
            struct CoordGuard(*mut Sp);
            impl Drop for CoordGuard {
                fn drop(&mut self) {
                    // SAFETY: `self.0` is the frame's live `shared_ptr` copy.
                    unsafe {
                        let cb = (*self.0)[1];
                        if !cb.is_null() {
                            sp_release(cb);
                        }
                    }
                }
            }
            let _c = CoordGuard(&mut c);
            let mut moved = ConfigBuf([0; CONFIG_SIZE / 8]);
            let m: *mut u8 = moved.0.as_mut_ptr().cast();
            realm_config_move(m, config);
            let _m = Cfg(m);
            realm_c1(realm, m, OptVersionId { version: 0, index: 0, engaged: 0 }, &mut c);
        }
        block.1 = false;
        // enable_shared_from_this: hook the new owner into the weak_this slot.
        let weak_cb: *mut u8 = rd(realm, R_WEAK + 8);
        if weak_cb.is_null() || crate::db::sp_counts(weak_cb, crate::db::SP_USE).load(core::sync::atomic::Ordering::Relaxed) == 0 {
            wr(realm, R_WEAK, realm);
            crate::db::sp_weak_add_ref(cb);
            if !weak_cb.is_null() {
                crate::db::sp_weak_release(weak_cb);
            }
            wr(realm, R_WEAK + 8, cb);
        }
        let old_realm = owned([realm, cb]);
        // block autorefresh for the old realm
        wr(realm, R_AUTO_REFRESH, 0u8);

        // migration_function(old_realm, shared_from_this(), m_schema);
        let mut self_sp = db_shared_from_this(this);
        let mut old_copy = owned(sp_copy((&raw const old_realm.0).cast()));
        let invoke: unsafe extern "C-unwind" fn(*const StdFunction, *mut Sp, *mut Sp, *mut u8) = core::mem::transmute(function.invoker);
        invoke(function, &mut old_copy.0, &mut self_sp.0, schema_ptr(this).cast());
        drop(old_copy);
        drop(self_sp);
        drop(old_realm);
    }
}

/// `update_schema(schema, version, migration_function, initialization_function, in_transaction)`
///
/// # Safety
/// `this` must be a `Realm`. The functions must be a `MigrationFunction` and a `DataInitializationFunction`, or empty.
pub(crate) unsafe fn update_schema(
    this: *mut u8,
    mut target: Schema,
    version: u64,
    migration_function: &StdFunction,
    initialization_function: &StdFunction,
    in_transaction: bool,
) {
    // SAFETY: same contract.
    unsafe {
        let mode = mode(this);
        let mut validation_mode = VALIDATE_BASIC;
        if mode == MODE_ADDITIVE_EXPLICIT {
            validation_mode |= VALIDATE_REJECT_EMBEDDED_ORPHANS;
        }
        os::verify_valid(&target.validate(validation_mode)); // Throws

        let was_in_read_transaction = !tr(this).is_null();
        let mut actual = get_full_schema(this);

        // Frozen Realms never modify the schema on disk and we just need to
        // verify that the requested schema is compatible with what actually
        // exists on disk at that frozen version.
        if frozen(this) {
            os::verify_compatible_for_immutable_and_readonly(&compare(this, &actual, &target, true));
            set_schema(this, &actual, target);
            return;
        }

        // The schema of a new file, if the old one had to be deleted
        let mut reset = None;
        if !needs_write_transaction(this, &compare(this, &actual, &target, false), version, &mut reset) {
            if !was_in_read_transaction {
                sp_reset(this.add(R_TR));
            }
            set_schema(this, &actual, target);
            return;
        }
        // Either the schema version has changed or we need to do non-migration
        // changes.

        // Cancel the write transaction if we exit this function before
        // committing it (noexcept).
        let _cleanup = OnExit(|| {
            noexcept(|| {
                // When in_transaction is true, caller is responsible to cancel
                // the transaction.
                if !in_transaction && is_in_transaction(this) {
                    writes::cancel_transaction(this);
                }
                if !was_in_read_transaction {
                    sp_reset(this.add(R_TR));
                }
            })
        });

        if !in_transaction {
            Transaction::from_ptr(transaction(this)).promote_to_write(None);

            // Beginning the write transaction may have advanced the version and
            // left us with nothing to do if someone else initialized the schema
            // on disk
            if let Some(new_schema) = &*new_schema_ptr(this) {
                actual = new_schema.clone();
                reset = None;
                if !needs_write_transaction(this, &compare(this, &actual, &target, false), version, &mut reset) {
                    writes::cancel_transaction(this);
                    cache_new_schema(this);
                    set_schema(this, &actual, target);
                    return;
                }
            }
            cache_new_schema(this);
        }

        // The changes are for the schema that the user asked for, without what the subset mode adds to it
        let asked = target.clone();
        let changes = compare(this, reset.as_ref().unwrap_or(&actual), &asked, false);
        target.copy_keys_from(&actual, subset(this));

        let old_schema_version: u64 = rd(this, R_SCHEMA_VERSION);
        let additive = mode == MODE_ADDITIVE_DISCOVERED || mode == MODE_ADDITIVE_EXPLICIT || mode == MODE_READ_ONLY;
        let mut run_migration = |target: &mut Schema| {
            // migration function needs to see the target schema on the "new" Realm
            let mut other_version = version;
            swap_schema(this, target, &mut other_version);
            wr(this, R_IN_MIGRATION, 1u8);
            let _restore = OnExit(|| {
                swap_schema(this, target, &mut other_version);
                wr(this, R_IN_MIGRATION, 0u8);
            });
            call_migration_function(this, migration_function); // Throws
        };
        let has_migration = migration_function.manager.is_some() && !additive;
        os::apply_schema_changes(
            Transaction::from_ptr(transaction(this)),
            &mut target,
            &changes,
            os::Migration {
                from_version: old_schema_version,
                to_version: version,
                mode,
                handle_backlinks: rd::<u8>(this, R_CONFIG + 0x141) != 0,
                function: if has_migration { Some(&mut run_migration) } else { None },
            },
        ); // Throws

        if initialization_function.manager.is_some() && old_schema_version == NOT_VERSIONED {
            // Initialization function needs to see the latest schema
            let mut other_version = os::schema_version(group(this));
            swap_schema(this, &mut target, &mut other_version);
            let _restore = OnExit(|| swap_schema(this, &mut target, &mut other_version));
            let mut self_sp = db_shared_from_this(this);
            let invoke: unsafe extern "C-unwind" fn(*const StdFunction, *mut Sp) =
                core::mem::transmute(initialization_function.invoker);
            invoke(initialization_function, &mut self_sp.0); // Throws
        }

        *schema_ptr(this) = target;
        *new_schema_ptr(this) = Some(os::schema_from_group(group(this)));
        wr(this, R_SCHEMA_VERSION, os::schema_version(group(this)));
        wr(this, R_DYNAMIC, 0u8);
        coord_clear_schema_cache_and_set_schema_version(coord(this), version);

        if !in_transaction {
            coord_commit_write(coord(this), this, true);
            cache_new_schema(this);
        }

        notify_schema_changed(this);
    }
}

/// `rename_property(schema, object_type, old_name, new_name)`
///
/// # Safety
/// `this` must be a `Realm`.
pub(crate) unsafe fn rename_property(this: *mut u8, target: &mut Schema, class: &[u8], old_name: &[u8], new_name: &[u8]) {
    // SAFETY: same contract.
    os::rename_property(unsafe { group(this) }, target, class, old_name, new_name); // Throws
}

// --- the schema change notification handler ------------------------------------

/// `sizeof(SpecificImpl<lambda>)`: vptr + `Realm* this`.
const SCH_IMPL_SIZE: usize = 0x10;

/// `void add_schema_change_handler()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn add_schema_change_handler(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if immutable(this) {
            return;
        }
        let t = tr(this);
        let p = operator_new(SCH_IMPL_SIZE);
        wr(p, 0, (&raw const realm_rs_sr_sch_impl_vtable as *const *const u8).add(2));
        wr(p, 8, this);
        // m_transaction->set_schema_change_notification_handler(...)
        let old: *mut u8 = rd(t, T_SCHEMA_HANDLER);
        wr(t, T_SCHEMA_HANDLER, p);
        uf_delete(old);
    }
}

/// # Safety
///
/// `this` points to the live handler implementation, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_sr_sch_impl_d1(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        wr(this, 0, (&raw const realm_rs_sr_sch_impl_vtable as *const *const u8).add(2));
    }
}
/// # Safety
///
/// `this` points to the live heap handler implementation, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_sr_sch_impl_d0(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        operator_delete(this, SCH_IMPL_SIZE);
    }
}
/// The handler: re-read the schema from the group.
///
/// # Safety
///
/// `impl_` points to the live handler implementation, whose realm is live.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_sr_sch_impl_call(impl_: *mut u8) {
    // SAFETY: the caller guarantees `impl_`.
    unsafe {
        let this: *mut u8 = rd(impl_, 8);
        let new_schema = os::schema_from_group(group(this));
        wr(this, R_SCHEMA_VERSION, os::schema_version(group(this)));
        let schema = &mut *schema_ptr(this);
        if rd::<u8>(this, R_DYNAMIC) != 0 {
            schema.clone_from(&new_schema);
        } else {
            schema.copy_keys_from(&new_schema, subset(this));
        }
        *new_schema_ptr(this) = Some(new_schema);
        notify_schema_changed(this);
    }
}

/// `cache_new_schema()`
///
/// # Safety
/// `this` must be a `Realm`.
pub(super) unsafe fn cache_new_schema(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        if is_closed(this) {
            return;
        }
        let new_version = tr_version(transaction(this));
        if let Some(new_schema) = (*new_schema_ptr(this)).take() {
            coord_cache_schema(coord(this), &new_schema, rd(this, R_SCHEMA_VERSION), new_version);
        } else {
            coord_advance_schema_cache(coord(this), rd(this, R_SCHEMA_TV), new_version);
        }
        wr(this, R_SCHEMA_TV, new_version);
    }
}

/// `translate_schema_error()`: only called from inside a `catch` handler, so the final `throw;` rethrows the caught
/// exception.
///
/// # Safety
/// `this` must be a `Realm`.
pub(super) unsafe fn translate_schema_error(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        // Read the new (incompatible) schema without changing our read transaction
        let new_schema = {
            let mut t: Sp = [null_mut(); 2];
            coord_begin_read(&mut t, coord(this), u64::MAX, 0, 0);
            let transaction = owned(t);
            os::schema_from_group(Group::at(transaction.get()))
        };
        // Should always throw
        os::verify_valid_external_changes(&compare(this, &*schema_ptr(this), &new_schema, true));
        // Something strange happened so just rethrow the old exception
        drop(new_schema);
        cxa_rethrow();
    }
}

/// `copy_schema_from(source)`
///
/// # Safety
/// `this` and `source` must be `Realm`s.
pub(super) unsafe fn copy_schema_from(this: *mut u8, source: *const u8) {
    // SAFETY: same contract.
    unsafe {
        *schema_ptr(this) = (*schema_ptr(source)).clone();
        wr(this, R_SCHEMA_VERSION, rd::<u64>(source, R_SCHEMA_VERSION));
        wr(this, R_SCHEMA_TV, rd::<u64>(this, R_FROZEN));
        wr(this, R_DYNAMIC, 0u8);
    }
}
