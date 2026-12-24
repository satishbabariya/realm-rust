//! `RealmConfig`'s copy and move constructors.
//!
//! They are inline (implicitly defined) and emitted weak by every object
//! that uses them. `shared_realm.o` sits before `realm_coordinator.o` in
//! the object-store archive, so a reference from this crate would extract
//! `shared_realm.o` again; they are defined here instead, member by member
//! in declaration order as GCC emits them.

use super::*;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

/// `std::function` at `off`: functor storage (16 bytes), manager, invoker.
const F_MANAGER: usize = 0x10;
const F_INVOKER: usize = 0x18;
const FN_SIZE: usize = 0x20;
const _: () = assert!(C_MIGRATION + FN_SIZE == C_INIT && C_INIT + FN_SIZE == C_COMPACT && C_COMPACT + FN_SIZE == C_CACHE);

/// The `std::string` move constructor: the buffer is stolen, or the local
/// buffer copied (`len + 1` bytes); the source is left empty.
unsafe fn string_move(dst: *mut u8, src: *mut u8) {
    let dst_local = dst.add(16);
    let src_local = src.add(16);
    wr(dst, 0, dst_local);
    let p: *mut u8 = rd(src, 0);
    let len: usize = rd(src, 8);
    if p == src_local {
        core::ptr::copy_nonoverlapping(src_local, dst_local, len + 1);
    } else {
        wr(dst, 0, p);
        wr(dst, 16, rd::<usize>(src, 16));
    }
    wr(dst, 8, len);
    wr(src, 0, src_local);
    wr(src, 8, 0usize);
    *src_local = 0;
}

/// The `std::function` move constructor.
unsafe fn function_move(dst: *mut u8, src: *mut u8) {
    wr(dst, 0, [0u64; 2]);
    wr(dst, F_MANAGER, 0usize);
    wr(dst, F_INVOKER, rd::<usize>(src, F_INVOKER));
    let mgr: usize = rd(src, F_MANAGER);
    if mgr != 0 {
        wr(dst, 0, rd::<[u64; 2]>(src, 0));
        wr(dst, F_MANAGER, mgr);
        wr(src, F_MANAGER, [0usize; 2]);
    }
}

/// `shared_ptr` move constructor.
unsafe fn sp_move(dst: *mut u8, src: *mut u8) {
    wr(dst, 0, rd::<Sp>(src, 0));
    wr(src, 0, [null_mut::<u8>(); 2]);
}

/// `RealmConfig(RealmConfig&&)`
unsafe fn config_move(this: *mut u8, other: *mut u8) {
    string_move(this.add(C_PATH), other.add(C_PATH));
    wr(this, C_REALM_DATA, rd::<[u64; 2]>(other, C_REALM_DATA));
    // encryption_key: std::vector<char>
    wr(this, C_ENC_KEY, rd::<[*mut u8; 3]>(other, C_ENC_KEY));
    wr(other, C_ENC_KEY, [null_mut::<u8>(); 3]);
    string_move(this.add(C_FIFO), other.add(C_FIFO));
    wr(this, C_IN_MEMORY, rd::<u16>(other, C_IN_MEMORY));
    wr(this, C_SUBSET, rd::<u8>(other, C_SUBSET));
    wr(this, C_SCHEMA_ENGAGED, 0u8);
    if rd::<u8>(other, C_SCHEMA_ENGAGED) != 0 {
        schema_move(this.add(C_SCHEMA), other.add(C_SCHEMA));
        wr(this, C_SCHEMA_ENGAGED, 1u8);
    }
    wr(this, C_SCHEMA_VERSION, rd::<u64>(other, C_SCHEMA_VERSION));
    function_move(this.add(C_MIGRATION), other.add(C_MIGRATION));
    function_move(this.add(C_INIT), other.add(C_INIT));
    function_move(this.add(C_COMPACT), other.add(C_COMPACT));
    wr(this, C_CACHE, rd::<u16>(other, C_CACHE));
    sp_move(this.add(C_SCHED), other.add(C_SCHED));
    sp_move(this.add(C_SYNC), other.add(C_SYNC));
    wr(this, C_FORCE_SYNC, rd::<u8>(other, C_FORCE_SYNC));
    sp_move(this.add(C_AUDIT), other.add(C_AUDIT));
    wr(this, C_MAX_VERSIONS, rd::<u64>(other, C_MAX_VERSIONS));
    wr(this, C_BACKUP, rd::<u32>(other, C_BACKUP));
}

#[export_name = "_ZN5realm11RealmConfigC1EOS0_"]
pub unsafe extern "C-unwind" fn realm_config_move_c1(this: *mut u8, other: *mut u8) {
    config_move(this, other)
}
#[export_name = "_ZN5realm11RealmConfigC2EOS0_"]
pub unsafe extern "C-unwind" fn realm_config_move_c2(this: *mut u8, other: *mut u8) {
    config_move(this, other)
}

/// `std::string` copy constructor.
unsafe fn string_copy(dst: *mut u8, src: *const u8) {
    std_string_from_bytes(dst, string_bytes(src))
}

/// The `std::function` copy constructor: the manager clones the functor.
unsafe fn function_copy(dst: *mut u8, src: *const u8) {
    wr(dst, 0, [0u64; 2]);
    wr(dst, F_MANAGER, [0usize; 2]);
    let mgr: Option<unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> bool> = rd(src, F_MANAGER);
    if let Some(m) = mgr {
        m(dst, src, 2);
        wr(dst, F_MANAGER, rd::<[usize; 2]>(src, F_MANAGER));
    }
}
/// `~function()`
unsafe fn function_destroy(f: *mut u8) {
    let mgr: Option<unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> bool> = rd(f, F_MANAGER);
    if let Some(m) = mgr {
        m(f, f, 3);
    }
}

/// `RealmConfig(RealmConfig const&)`. If a member's copy throws, the
/// members already built are destroyed in reverse order.
unsafe fn config_copy(this: *mut u8, other: *const u8) {
    struct Built(*mut u8, u32);
    impl Drop for Built {
        fn drop(&mut self) {
            unsafe {
                let t = self.0;
                let n = self.1;
                if n >= 6 {
                    function_destroy(t.add(C_INIT));
                }
                if n >= 5 {
                    function_destroy(t.add(C_MIGRATION));
                }
                if n >= 4 && rd::<u8>(t, C_SCHEMA_ENGAGED) != 0 {
                    wr(t, C_SCHEMA_ENGAGED, 0u8);
                    schema_dtor(t.add(C_SCHEMA));
                }
                if n >= 3 {
                    std_string_dispose(t.add(C_FIFO));
                }
                if n >= 2 {
                    let v: [*mut u8; 3] = rd(t, C_ENC_KEY);
                    if !v[0].is_null() {
                        operator_delete(v[0], v[2] as usize - v[0] as usize);
                    }
                }
                if n >= 1 {
                    std_string_dispose(t.add(C_PATH));
                }
            }
        }
    }
    let mut built = Built(this, 0);
    string_copy(this.add(C_PATH), other.add(C_PATH));
    built.1 = 1;
    wr(this, C_REALM_DATA, rd::<[u64; 2]>(other, C_REALM_DATA));
    // encryption_key: exactly size() bytes
    {
        let b: *const u8 = rd(other, C_ENC_KEY);
        let e: *const u8 = rd(other, C_ENC_KEY + 8);
        let n = e as usize - b as usize;
        wr(this, C_ENC_KEY, [null_mut::<u8>(); 3]);
        if n != 0 {
            let p = operator_new(n);
            wr(this, C_ENC_KEY, [p, p, p.add(n)]);
            core::ptr::copy(b, p, n);
            wr(this, C_ENC_KEY + 8, p.add(n));
        }
    }
    built.1 = 2;
    string_copy(this.add(C_FIFO), other.add(C_FIFO));
    built.1 = 3;
    wr(this, C_IN_MEMORY, rd::<u16>(other, C_IN_MEMORY));
    wr(this, C_SUBSET, rd::<u8>(other, C_SUBSET));
    wr(this, C_SCHEMA_ENGAGED, 0u8);
    if rd::<u8>(other, C_SCHEMA_ENGAGED) != 0 {
        schema_copy(this.add(C_SCHEMA), other.add(C_SCHEMA));
        wr(this, C_SCHEMA_ENGAGED, 1u8);
    }
    built.1 = 4;
    wr(this, C_SCHEMA_VERSION, rd::<u64>(other, C_SCHEMA_VERSION));
    function_copy(this.add(C_MIGRATION), other.add(C_MIGRATION));
    built.1 = 5;
    function_copy(this.add(C_INIT), other.add(C_INIT));
    built.1 = 6;
    function_copy(this.add(C_COMPACT), other.add(C_COMPACT));
    core::mem::forget(built);
    wr(this, C_CACHE, rd::<u16>(other, C_CACHE));
    wr(this, C_SCHED, sp_copy(other.add(C_SCHED)));
    wr(this, C_SYNC, sp_copy(other.add(C_SYNC)));
    wr(this, C_FORCE_SYNC, rd::<u8>(other, C_FORCE_SYNC));
    wr(this, C_AUDIT, sp_copy(other.add(C_AUDIT)));
    wr(this, C_MAX_VERSIONS, rd::<u64>(other, C_MAX_VERSIONS));
    wr(this, C_BACKUP, rd::<u32>(other, C_BACKUP));
}

#[export_name = "_ZN5realm11RealmConfigC1ERKS0_"]
pub unsafe extern "C-unwind" fn realm_config_copy_c1(this: *mut u8, other: *const u8) {
    config_copy(this, other)
}
#[export_name = "_ZN5realm11RealmConfigC2ERKS0_"]
pub unsafe extern "C-unwind" fn realm_config_copy_c2(this: *mut u8, other: *const u8) {
    config_copy(this, other)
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

#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub unsafe extern "C" fn sp_realm_d2(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub unsafe extern "C" fn sp_realm_d1(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn sp_realm_d0(this: *mut u8) {
    operator_delete(this, REALM_BLOCK);
}
/// `_M_dispose()`: `~Realm()`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn sp_realm_dispose(this: *mut u8) {
    realm_d1(this.add(16))
}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sp_realm_destroy(this: *mut u8) {
    operator_delete(this, REALM_BLOCK);
}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn sp_realm_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    crate::object_store::scheduler::realm_rs_sched_sp_get_deleter(this, ti)
}
