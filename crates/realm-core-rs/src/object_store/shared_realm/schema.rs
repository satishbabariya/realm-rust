//! `Realm`'s schema handling: reading the schema from the group,
//! `update_schema` (with the migration wrapper it hands to
//! `ObjectStore::apply_schema_changes`), `set_schema_subset`, the schema
//! change notification handler and the schema cache.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;
use crate::object_store::object_store::{
    apply_schema_changes as os_apply_schema_changes, invalid_schema_version_c1,
    needs_migration as os_needs_migration,
    verify_compatible_for_immutable_and_readonly as os_verify_compatible_for_immutable_and_readonly,
    verify_no_changes_required as os_verify_no_changes_required,
    verify_no_migration_required as os_verify_no_migration_required,
    verify_valid_additive_changes as os_verify_valid_additive_changes,
};
use crate::object_store::schema::schema_validate;
use crate::terminate::terminate as util_terminate;

core::arch::global_asm!(
    r#"

    .section .rodata.realm_rs_sr_names,"a"
    .p2align 4
realm_rs_sr_sch_impl_ts:
    .asciz "*N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZNS_5Realm25add_schema_change_handlerEvEUlvE_EE"
realm_rs_sr_wrapper_ts:
    .asciz "*ZN5realm5Realm13update_schemaENS_6SchemaEmSt8functionIFvSt10shared_ptrIS0_ES4_RS1_EES2_IFvS4_EEbEUlvE0_"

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
    .globl realm_rs_sr_wrapper_ti
    .hidden realm_rs_sr_wrapper_ti
realm_rs_sr_wrapper_ti:
    .quad _ZTVN10__cxxabiv117__class_type_infoE+16
    .quad realm_rs_sr_wrapper_ts
    .text
"#,
    options(att_syntax)
);

extern "C" {
    static realm_rs_sr_sch_impl_vtable: [*const u8; 5];
    static realm_rs_sr_wrapper_ti: [*const u8; 2];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_INPLACE_REALM_VTABLE: [*const u8; 0];
}

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt25__throw_bad_function_callv"]
    fn throw_bad_function_call() -> !;
}

static SHARED_REALM_CPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/shared_realm.cpp\0").as_bytes();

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

/// `SchemaValidationMode`
const VALIDATION_BASIC: i32 = 0;
const VALIDATION_REJECT_EMBEDDED_ORPHANS: i32 = 2;

/// `throw InvalidSchemaVersionException(old_version, new_version, must_exactly_equal)`
#[cold]
fn throw_invalid_schema_version(old_version: u64, new_version: u64, must_exactly_equal: bool) -> ! {
    use crate::exceptions::InvalidSchemaVersionException as T;
    /// The thrown object's destructor.
    ///
    /// # Safety
    /// `p` points to a live `InvalidSchemaVersionException`.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: the caller guarantees `p`.
        unsafe { T::d1(p) }
    }
    let pe = PendingException::new(crate::abi::layout::Exception_SIZE + 16);
    // SAFETY: `pe` holds room for the exception.
    unsafe { invalid_schema_version_c1(pe.ptr(), old_version, new_version, must_exactly_equal as u32) };
    // SAFETY: `pe` holds the constructed exception with that typeinfo and
    // destructor.
    unsafe { pe.throw(T::TI.as_ptr().cast(), d1) }
}

/// `void notify_schema_changed()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm21notify_schema_changedEv"]
pub unsafe extern "C-unwind" fn notify_schema_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b: *mut u8 = rd(this, R_BINDING);
        if !b.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) = core::mem::transmute(vslot(b, BC_SCHEMA_DID_CHANGE));
            f(b, schema(this));
        }
    }
}

/// `void set_schema(Schema const& reference, Schema schema)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `reference` points to a live object of its C++ type (see the signature). `new_schema` points to a live object of its C++ type (see the signature).
#[export_name = "_ZN5realm5Realm10set_schemaERKNS_6SchemaES1_"]
pub unsafe extern "C-unwind" fn set_schema(this: *mut u8, reference: *const u8, new_schema: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, R_DYNAMIC, 0u8);
        schema_copy_keys_from(new_schema, reference, subset(this));
        schema_move_assign(schema(this), new_schema);
        notify_schema_changed(this);
    }
}

/// `set_schema(reference, std::move(schema))`: the by-value argument is a
/// moved-from temporary destroyed after the call.
///
/// # Safety
///
/// `this` points to a live `Realm`. `reference` points to a live object of its C++ type (see the signature). `from` points to a live object of its C++ type (see the signature).
unsafe fn set_schema_moved(this: *mut u8, reference: *const u8, from: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut tmp = LocalSchema::uninit();
        let t = tmp.build(|p| schema_move(p, from));
        set_schema(this, reference, t);
    }
}

/// `void read_schema_from_group_if_needed()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm32read_schema_from_group_if_neededEv"]
pub unsafe extern "C-unwind" fn read_schema_from_group_if_needed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if immutable(this) {
            let s = schema(this);
            if rd::<*mut u8>(s, 0) == rd::<*mut u8>(s, 8) {
                let t = tr(this);
                wr(this, R_SCHEMA_VERSION, os_get_schema_version(t));
                let mut tmp = LocalSchema::uninit();
                let p = tmp.build(|p| {
                    os_schema_from_group(p, tr(this));
                });
                schema_move_assign(s, p);
                drop(tmp);
                wr(this, R_SCHEMA_TV, tr_version(tr(this)));
            }
            return;
        }

        let group = transaction(this);
        let current_version = tr_version(transaction(this));
        if rd::<u64>(this, R_SCHEMA_TV) == current_version {
            return;
        }
        wr(this, R_SCHEMA_TV, current_version);
        wr(this, R_SCHEMA_VERSION, os_get_schema_version(group));
        let mut tmp = LocalSchema::uninit();
        let new_schema = tmp.build(|p| {
            os_schema_from_group(p, group);
        });

        let c = coord(this);
        if !c.is_null() {
            coord_cache_schema(c, new_schema, rd(this, R_SCHEMA_VERSION), rd(this, R_SCHEMA_TV));
        }

        let s = schema(this);
        if rd::<u8>(this, R_DYNAMIC) != 0 {
            if schema_eq(s, new_schema) {
                // The structure of the schema hasn't changed. Bring the table
                // column indices up to date.
                schema_copy_keys_from(s, new_schema, 0);
            } else {
                // The structure of the schema has changed, so replace our copy.
                schema_move_assign(s, new_schema);
            }
        } else {
            let mut changes = LocalChanges::new();
            schema_compare(changes.0.ptr(), s, new_schema, mode(this) as u32, 0);
            os_verify_valid_external_changes(changes.0.ptr());
            drop(changes);
            schema_copy_keys_from(s, new_schema, subset(this));
        }
        notify_schema_changed(this);
    }
}

/// `bool reset_file(Schema& schema, std::vector<SchemaChange>& changes_required)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `target` points to a live object of its C++ type (see the signature). `required_changes` points to a live object of its C++ type (see the signature).
#[export_name = "_ZN5realm5Realm10reset_fileERNS_6SchemaERSt6vectorINS_12SchemaChangeESaIS4_EE"]
pub unsafe extern "C-unwind" fn reset_file(this: *mut u8, target: *mut u8, required_changes: *mut [*mut u8; 3]) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_reset(this.add(R_TR));
        coord_delete_and_reopen(coord(this));

        let s = schema(this);
        {
            let mut tmp = LocalSchema::uninit();
            let g = transaction(this);
            let p = tmp.build(|p| {
                os_schema_from_group(p, g);
            });
            schema_move_assign(s, p);
        }
        wr(this, R_SCHEMA_VERSION, os_get_schema_version(transaction(this)));
        // required_changes = m_schema.compare(schema, m_config.schema_mode);
        let mut changes = ChangesBuf::new();
        schema_compare(changes.ptr(), s, target, mode(this) as u32, 0);
        let old = *required_changes;
        *required_changes = changes.0;
        if !old[0].is_null() {
            operator_delete(old[0], old[2] as usize - old[0] as usize);
        }
        coord_clear_schema_cache_and_set_schema_version(coord(this), rd(this, R_SCHEMA_VERSION));
        false
    }
}

/// `bool schema_change_needs_write_transaction(Schema& schema,
/// std::vector<SchemaChange>& changes, uint64_t version)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `target` points to a live object of its C++ type (see the signature). `changes` points to a live object of its C++ type (see the signature).
#[export_name = "_ZN5realm5Realm37schema_change_needs_write_transactionERNS_6SchemaERSt6vectorINS_12SchemaChangeESaIS4_EEm"]
pub unsafe extern "C-unwind" fn schema_change_needs_write_transaction(
    this: *mut u8,
    target: *mut u8,
    changes: *mut [*mut u8; 3],
    version: u64,
) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let current: u64 = rd(this, R_SCHEMA_VERSION);
        if version == current && (*changes)[0] == (*changes)[1] {
            return false;
        }
        let ch = changes as *const u8;
        match mode(this) {
            MODE_AUTOMATIC => {
                verify_schema_version_not_decreasing(this, version);
                true
            }
            MODE_IMMUTABLE | MODE_READ_ONLY => {
                if mode(this) == MODE_IMMUTABLE && version != current {
                    throw_invalid_schema_version(current, version, true);
                }
                os_verify_compatible_for_immutable_and_readonly(ch);
                rd::<u64>(this, R_SCHEMA_VERSION) == NOT_VERSIONED
            }
            MODE_SOFT_RESET | MODE_HARD_RESET => {
                if mode(this) == MODE_SOFT_RESET {
                    if current == NOT_VERSIONED {
                        return true;
                    }
                    if current == version && !os_needs_migration(ch) {
                        return true;
                    }
                }
                reset_file(this, target, changes);
                true
            }
            MODE_ADDITIVE_DISCOVERED | MODE_ADDITIVE_EXPLICIT => {
                let will_apply_index_changes = version > current;
                if os_verify_valid_additive_changes(ch, will_apply_index_changes as u32) {
                    return true;
                }
                version != rd::<u64>(this, R_SCHEMA_VERSION)
            }
            MODE_MANUAL => {
                verify_schema_version_not_decreasing(this, version);
                if version == rd::<u64>(this, R_SCHEMA_VERSION) {
                    os_verify_no_changes_required(ch);
                    // changes is non-empty so the line above always throws
                    let mut list = [0usize; 2];
                    util_terminate(c"Unreachable code".as_ptr().cast(), SHARED_REALM_CPP.as_ptr(), 334, &mut list);
                }
                true
            }
            // REALM_COMPILER_HINT_UNREACHABLE()
            _ => core::hint::unreachable_unchecked(),
        }
    }
}

/// `void verify_schema_version_not_decreasing(uint64_t version)`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm36verify_schema_version_not_decreasingEm"]
pub unsafe extern "C-unwind" fn verify_schema_version_not_decreasing(this: *mut u8, version: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let current: u64 = rd(this, R_SCHEMA_VERSION);
        if version < current && current != NOT_VERSIONED {
            throw_invalid_schema_version(current, version, false);
        }
    }
}

/// `Schema get_full_schema()`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm15get_full_schemaEv"]
pub unsafe extern "C-unwind" fn get_full_schema(ret: *mut u8, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !immutable(this) {
            writes::do_refresh(this);
        }
        // If the user hasn't specified a schema previously then m_schema is
        // always the full schema if it's been read
        let s = schema(this);
        if rd::<u8>(this, R_DYNAMIC) != 0 && rd::<*mut u8>(s, 0) != rd::<*mut u8>(s, 8) {
            schema_copy(ret, s);
            return ret;
        }
        // Otherwise we may have a subset of the file's schema, so we need to get
        // the complete thing to calculate what changes to make
        let mut actual = LocalSchema::uninit();
        let a = actual.build(|p| schema_ctor(p));
        let mut actual_version: u64 = 0;
        let mut version: u64 = u64::MAX;
        let got_cached = coord_get_cached_schema(coord(this), a, &mut actual_version, &mut version);
        if !got_cached || version != tr_version(transaction(this)) {
            os_schema_from_group(ret, transaction(this));
        } else {
            schema_move(ret, a);
        }
        ret
    }
}

/// `void set_schema_subset(Schema schema)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `new_schema` points to a live object of its C++ type (see the signature).
#[export_name = "_ZN5realm5Realm17set_schema_subsetENS_6SchemaE"]
pub unsafe extern "C-unwind" fn set_schema_subset(this: *mut u8, new_schema: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        verify_open(this);
        let mut changes = LocalChanges::new();
        schema_compare(changes.0.ptr(), schema(this), new_schema, mode(this) as u32, 0);
        let ch = changes.0.ptr();
        match mode(this) {
            MODE_AUTOMATIC | MODE_SOFT_RESET | MODE_HARD_RESET => os_verify_no_migration_required(ch),
            MODE_IMMUTABLE | MODE_READ_ONLY => os_verify_compatible_for_immutable_and_readonly(ch),
            MODE_ADDITIVE_DISCOVERED | MODE_ADDITIVE_EXPLICIT => {
                os_verify_valid_additive_changes(ch, 0);
            }
            MODE_MANUAL => os_verify_no_changes_required(ch),
            _ => {}
        }
        set_schema_moved(this, schema(this), new_schema);
    }
}

/// `std::swap(Schema&, Schema&)`: move-construct a temporary, two move
/// assignments, then the temporary's destructor.
///
/// # Safety
///
/// `a` and `b` point to distinct live `Schema`s.
unsafe fn swap_schema(a: *mut u8, b: *mut u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        let mut tmp = LocalSchema::uninit();
        let t = tmp.build(|p| schema_move(p, a));
        schema_move_assign(a, b);
        schema_move_assign(b, t);
    }
}

/// The `[&]` lambda `update_schema` wraps the migration in: its captures
/// (`this`, `&migration_function`) fit in `std::function`'s local storage.
#[repr(C)]
struct Wrapper {
    realm: *mut u8,
    migration_function: *mut StdFunction,
}

/// `_Function_handler<void(), lambda#2>::_M_manager`
///
/// # Safety
///
/// `dest` and `src` are `std::function` functor storage as the manager protocol passes them for `op`.
unsafe extern "C-unwind" fn wrapper_manager(dest: *mut u8, src: *const u8, op: i32) -> bool {
    // SAFETY: the caller guarantees the pointers for `op`.
    unsafe {
        match op {
            // __get_type_info
            0 => wr(dest, 0, (&raw const realm_rs_sr_wrapper_ti) as *const u8),
            // __get_functor_ptr
            1 => wr(dest, 0, src),
            // __clone_functor
            2 => wr(dest, 0, rd::<[*mut u8; 2]>(src, 0)),
            // __destroy_functor: trivially destructible
            _ => {}
        }
        false
    }
}

/// `_Function_handler<void(), lambda#2>::_M_invoke`: the migration wrapper.
///
/// # Safety
///
/// `functor` points to the live in-place `Wrapper`.
unsafe extern "C-unwind" fn wrapper_invoke(functor: *const u8) {
    // SAFETY: the caller guarantees `functor`; its realm is live.
    unsafe {
        let w = &*(functor as *const Wrapper);
        let this = w.realm;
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
        if rd::<u8>(config, C_SCHEMA_ENGAGED) != 0 {
            wr(config, C_SCHEMA_ENGAGED, 0u8);
            schema_dtor(config.add(C_SCHEMA));
        }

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
        let f = &*w.migration_function;
        if f.manager.is_none() {
            throw_bad_function_call();
        }
        let invoke: unsafe extern "C-unwind" fn(*const StdFunction, *mut Sp, *mut Sp, *mut u8) = core::mem::transmute(f.invoker);
        invoke(f, &mut old_copy.0, &mut self_sp.0, schema(this));
        drop(old_copy);
        drop(self_sp);
        drop(old_realm);
    }
}

/// `void update_schema(Schema schema, uint64_t version = 0,
/// MigrationFunction migration_function = nullptr,
/// DataInitializationFunction initialization_function = nullptr,
/// bool in_transaction = false)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `target` points to a live object of its C++ type (see the signature). `migration_function` points to a live object of its C++ type (see the signature). `initialization_function` points to a live object of its C++ type (see the signature).
#[export_name = "_ZN5realm5Realm13update_schemaENS_6SchemaEmSt8functionIFvSt10shared_ptrIS0_ES4_RS1_EES2_IFvS4_EEb"]
pub unsafe extern "C-unwind" fn update_schema(
    this: *mut u8,
    target: *mut u8,
    version: u64,
    migration_function: *mut StdFunction,
    initialization_function: *mut StdFunction,
    in_transaction: u32,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let in_transaction = in_transaction as u8 != 0;
        let mut version = version;
        let mut validation_mode = VALIDATION_BASIC;
        if mode(this) == MODE_ADDITIVE_EXPLICIT {
            validation_mode |= VALIDATION_REJECT_EMBEDDED_ORPHANS;
        }
        schema_validate(target, validation_mode);

        let was_in_read_transaction = !tr(this).is_null();
        let mut actual = LocalSchema::uninit();
        let actual_schema = actual.build(|p| {
            get_full_schema(p, this);
        });

        // Frozen Realms never modify the schema on disk and we just need to
        // verify that the requested schema is compatible with what actually
        // exists on disk at that frozen version.
        if frozen(this) {
            let mut changes = LocalChanges::new();
            schema_compare(changes.0.ptr(), actual_schema, target, mode(this) as u32, 1);
            os_verify_compatible_for_immutable_and_readonly(changes.0.ptr());
            drop(changes);
            set_schema_moved(this, actual_schema, target);
            return;
        }

        let mut required = LocalChanges::new();
        let required_changes = required.0.ptr();
        schema_compare(required_changes, actual_schema, target, mode(this) as u32, 0);
        if !schema_change_needs_write_transaction(this, target, required_changes.cast(), version) {
            if !was_in_read_transaction {
                sp_reset(this.add(R_TR));
            }
            set_schema_moved(this, actual_schema, target);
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
            crate::transaction::Transaction::from_ptr(transaction(this)).promote_to_write(None);

            // Beginning the write transaction may have advanced the version and
            // left us with nothing to do if someone else initialized the schema
            // on disk
            if new_schema_engaged(this) {
                schema_copy_assign(actual_schema, this.add(R_NEW_SCHEMA));
                let mut changes = ChangesBuf::new();
                schema_compare(changes.ptr(), actual_schema, target, mode(this) as u32, 0);
                // required_changes = <new vector> (move assignment)
                let old: [*mut u8; 3] = rd(required_changes, 0);
                wr(required_changes, 0, changes.0);
                if !old[0].is_null() {
                    operator_delete(old[0], old[2] as usize - old[0] as usize);
                }
                if !schema_change_needs_write_transaction(this, target, required_changes.cast(), version) {
                    writes::cancel_transaction(this);
                    cache_new_schema(this);
                    set_schema_moved(this, actual_schema, target);
                    return;
                }
            }
            cache_new_schema(this);
        }

        schema_copy_keys_from(target, actual_schema, subset(this));

        let old_schema_version: u64 = rd(this, R_SCHEMA_VERSION);
        let m = mode(this);
        let additive = m == MODE_ADDITIVE_DISCOVERED || m == MODE_ADDITIVE_EXPLICIT || m == MODE_READ_ONLY;
        let backlinks = rd::<u8>(this, R_CONFIG + 0x141) as u32;
        if (*migration_function).manager.is_some() && !additive {
            let mut wrapper = StdFunction {
                functor: [this, migration_function.cast()],
                manager: Some(wrapper_manager),
                invoker: wrapper_invoke as *const u8,
            };

            // migration function needs to see the target schema on the "new" Realm
            swap_schema(schema(this), target);
            let pv = at::<u64>(this, R_SCHEMA_VERSION);
            core::mem::swap(&mut *pv, &mut version);
            wr(this, R_IN_MIGRATION, 1u8);
            let vp: *mut u64 = &mut version;
            let restore = OnExit(|| {
                noexcept(|| {
                    swap_schema(schema(this), target);
                    core::mem::swap(&mut *at::<u64>(this, R_SCHEMA_VERSION), &mut *vp);
                    wr(this, R_IN_MIGRATION, 0u8);
                })
            });

            let t = transaction(this);
            {
                struct FnGuard(*mut StdFunction);
                impl Drop for FnGuard {
                    fn drop(&mut self) {
                        // SAFETY: `self.0` is the frame's live `std::function`.
                        unsafe {
                            if let Some(mgr) = (*self.0).manager {
                                mgr(self.0.cast(), self.0.cast(), 3);
                            }
                        }
                    }
                }
                let _g = FnGuard(&mut wrapper);
                os_apply_schema_changes(
                    t,
                    *vp,
                    schema(this),
                    rd(this, R_SCHEMA_VERSION),
                    m as u32,
                    required_changes,
                    backlinks,
                    (&raw mut wrapper).cast(),
                );
            }
            drop(restore);
        } else {
            let mut empty = StdFunction { functor: [null_mut(); 2], manager: None, invoker: core::ptr::null() };
            let t = transaction(this);
            os_apply_schema_changes(
                t,
                rd(this, R_SCHEMA_VERSION),
                target,
                version,
                m as u32,
                required_changes,
                backlinks,
                (&raw mut empty).cast(),
            );
            if let Some(mgr) = empty.manager {
                mgr((&raw mut empty).cast(), (&raw mut empty).cast(), 3);
            }
        }

        if (*initialization_function).manager.is_some() && old_schema_version == NOT_VERSIONED {
            // Initialization function needs to see the latest schema
            let mut temp_version = os_get_schema_version(transaction(this));
            swap_schema(schema(this), target);
            core::mem::swap(&mut *at::<u64>(this, R_SCHEMA_VERSION), &mut temp_version);
            let tp: *mut u64 = &mut temp_version;
            let restore = OnExit(|| {
                noexcept(|| {
                    swap_schema(schema(this), target);
                    core::mem::swap(&mut *at::<u64>(this, R_SCHEMA_VERSION), &mut *tp);
                })
            });
            let mut self_sp = db_shared_from_this(this);
            let f = &*initialization_function;
            let invoke: unsafe extern "C-unwind" fn(*const StdFunction, *mut Sp) = core::mem::transmute(f.invoker);
            invoke(f, &mut self_sp.0);
            drop(self_sp);
            drop(restore);
        }

        schema_move_assign(schema(this), target);
        {
            let mut tmp = LocalSchema::uninit();
            let g = transaction(this);
            let p = tmp.build(|p| {
                os_schema_from_group(p, g);
            });
            assign_new_schema(this, p);
        }
        wr(this, R_SCHEMA_VERSION, os_get_schema_version(transaction(this)));
        wr(this, R_DYNAMIC, 0u8);
        coord_clear_schema_cache_and_set_schema_version(coord(this), version);

        if !in_transaction {
            coord_commit_write(coord(this), this, true);
            cache_new_schema(this);
        }

        notify_schema_changed(this);
    }
}

/// `m_new_schema = std::move(schema)` (optional assignment from a value).
///
/// # Safety
///
/// `this` points to a live `Realm`. `from` points to a live object of its C++ type (see the signature).
unsafe fn assign_new_schema(this: *mut u8, from: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if new_schema_engaged(this) {
            schema_move_assign(this.add(R_NEW_SCHEMA), from);
        } else {
            schema_move(this.add(R_NEW_SCHEMA), from);
            wr(this, R_NEW_SCHEMA_ENGAGED, 1u8);
        }
    }
}

/// `void rename_property(Schema schema, StringData object_type,
/// StringData old_name, StringData new_name)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `target` points to a live object of its C++ type (see the signature).
#[export_name = "_ZN5realm5Realm15rename_propertyENS_6SchemaENS_10StringDataES2_S2_"]
pub unsafe extern "C-unwind" fn rename_property(
    this: *mut u8,
    target: *mut u8,
    object_type: StringData,
    old_name: StringData,
    new_name: StringData,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        os_rename_property(transaction(this), target, object_type, old_name, new_name);
    }
}

// --- the schema change notification handler ------------------------------------

/// `sizeof(SpecificImpl<lambda>)`: vptr + `Realm* this`.
const SCH_IMPL_SIZE: usize = 0x10;

/// `void add_schema_change_handler()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm25add_schema_change_handlerEv"]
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
        {
            let mut tmp = LocalSchema::uninit();
            let g = transaction(this);
            let p = tmp.build(|p| {
                os_schema_from_group(p, g);
            });
            assign_new_schema(this, p);
        }
        wr(this, R_SCHEMA_VERSION, os_get_schema_version(transaction(this)));
        if rd::<u8>(this, R_DYNAMIC) != 0 {
            schema_copy_assign(schema(this), this.add(R_NEW_SCHEMA));
        } else {
            schema_copy_keys_from(schema(this), this.add(R_NEW_SCHEMA), subset(this));
        }
        notify_schema_changed(this);
    }
}

/// `void cache_new_schema()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm16cache_new_schemaEv"]
pub unsafe extern "C-unwind" fn cache_new_schema(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if is_closed(this) {
            return;
        }
        let new_version = tr_version(transaction(this));
        if new_schema_engaged(this) {
            coord_cache_schema(coord(this), this.add(R_NEW_SCHEMA), rd(this, R_SCHEMA_VERSION), new_version);
        } else {
            coord_advance_schema_cache(coord(this), rd(this, R_SCHEMA_TV), new_version);
        }
        wr(this, R_SCHEMA_TV, new_version);
        if new_schema_engaged(this) {
            wr(this, R_NEW_SCHEMA_ENGAGED, 0u8);
            schema_dtor(this.add(R_NEW_SCHEMA));
        }
    }
}

/// `void translate_schema_error()`: only called from inside a `catch`
/// handler, so the final `throw;` rethrows the caught exception.
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm22translate_schema_errorEv"]
pub unsafe extern "C-unwind" fn translate_schema_error(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // Read the new (incompatible) schema without changing our read transaction
        let mut new_schema = LocalSchema::uninit();
        {
            let mut t: Sp = [null_mut(); 2];
            coord_begin_read(&mut t, coord(this), u64::MAX, 0, 0);
            let tr_owner = owned(t);
            new_schema.build(|p| {
                os_schema_from_group(p, tr_owner.get());
            });
        }
        // Should always throw
        let mut changes = LocalChanges::new();
        schema_compare(changes.0.ptr(), schema(this), new_schema.ptr(), mode(this) as u32, 1);
        os_verify_valid_external_changes(changes.0.ptr());
        drop(changes);
        drop(new_schema);
        // Something strange happened so just rethrow the old exception
        cxa_rethrow();
    }
}

/// `void copy_schema_from(const Realm& source)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `source` points to a live object of its C++ type (see the signature).
#[export_name = "_ZN5realm5Realm16copy_schema_fromERKS0_"]
pub unsafe extern "C-unwind" fn copy_schema_from(this: *mut u8, source: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_copy_assign(schema(this), source.add(R_SCHEMA));
        wr(this, R_SCHEMA_VERSION, rd::<u64>(source, R_SCHEMA_VERSION));
        wr(this, R_SCHEMA_TV, rd::<u64>(this, R_FROZEN));
        wr(this, R_DYNAMIC, 0u8);
    }
}
