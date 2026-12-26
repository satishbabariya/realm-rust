//! Port of `realm/group.cpp`: the `Group` accessor (the root of a Realm's
//! node structure: `m_top`, the table name list and the table ref list),
//! table accessor management (including the process-wide table recycler),
//! attach/detach, `Group::write` (streaming form) and the transaction-log
//! driven `advance_transact`.
//!
//! group.o is the first archive member to emit a number of comdats that later
//! members also emit (the `MemoryInputStream` / `MemoryOutputStream` class
//! objects, `Replication::rename_class`, `TransactLogParser::read_int<T>`,
//! the `Group` / `TableWriter` RTTI...). Any of them left to C++ would pull
//! group.o back into the link, so this module defines them all.
//!
//! Release build: `REALM_ASSERT[_3]` compile to nothing, `REALM_DEBUG` is off
//! (`verify()` is empty), `REALM_ASSERT_RELEASE[_EX]` and `REALM_UNREACHABLE`
//! call `util::terminate`.
//!
//! The static initializer (`cpuid_init()`, then `new TableRecycler` twice and
//! `new std::mutex`) runs at the oracle's position in the `.init_array` pass:
//! after the harness's initializers and immediately before db.o's (see
//! `init_statics` and JOURNAL unit 85), because the startup heap history
//! reaches the file.

#![allow(clippy::missing_safety_doc)]

use crate::abi::layout as L;
use core::ptr;

#[inline(always)]
unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off).cast_mut().cast()
}

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZNSt6localeD1Ev"]
    fn locale_d1(this: *mut u8);
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNSt8ios_baseD2Ev"]
    fn ios_base_d2(this: *mut u8);
    #[link_name = "_ZTVSt15basic_streambufIcSt11char_traitsIcEE"]
    static BASIC_STREAMBUF_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt9basic_iosIcSt11char_traitsIcEE"]
    static BASIC_IOS_VTABLE: [*const u8; 0];
}

// ---------------------------------------------------------------------------
// MemoryInputStream / MemoryOutputStream class objects (first emitted by
// group.o in archive order). Byte-for-byte copies of the oracle's comdats.
// ---------------------------------------------------------------------------

core::arch::global_asm!(
    ".pushsection .data.rel.ro,\"aw\"",
    ".p2align 3",
    // --- MemoryOutputStreambuf
    ".globl _ZTVN5realm4util21MemoryOutputStreambufE",
    "_ZTVN5realm4util21MemoryOutputStreambufE:",
    ".quad 0",
    ".quad _ZTIN5realm4util21MemoryOutputStreambufE",
    ".quad _ZN5realm4util21MemoryOutputStreambufD1Ev",
    ".quad _ZN5realm4util21MemoryOutputStreambufD0Ev",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE5imbueERKSt6locale",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE6setbufEPcl",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE7seekoffElSt12_Ios_SeekdirSt13_Ios_Openmode",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE7seekposESt4fposI11__mbstate_tESt13_Ios_Openmode",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE4syncEv",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE9showmanycEv",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE6xsgetnEPcl",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE9underflowEv",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE5uflowEv",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE9pbackfailEi",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE6xsputnEPKcl",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE8overflowEi",
    ".globl _ZTIN5realm4util21MemoryOutputStreambufE",
    "_ZTIN5realm4util21MemoryOutputStreambufE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm4util21MemoryOutputStreambufE",
    ".quad _ZTISt15basic_streambufIcSt11char_traitsIcEE",
    // --- MemoryInputStreambuf
    ".globl _ZTVN5realm4util20MemoryInputStreambufE",
    "_ZTVN5realm4util20MemoryInputStreambufE:",
    ".quad 0",
    ".quad _ZTIN5realm4util20MemoryInputStreambufE",
    ".quad _ZN5realm4util20MemoryInputStreambufD1Ev",
    ".quad _ZN5realm4util20MemoryInputStreambufD0Ev",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE5imbueERKSt6locale",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE6setbufEPcl",
    ".quad _ZN5realm4util20MemoryInputStreambuf7seekoffElSt12_Ios_SeekdirSt13_Ios_Openmode",
    ".quad _ZN5realm4util20MemoryInputStreambuf7seekposESt4fposI11__mbstate_tESt13_Ios_Openmode",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE4syncEv",
    ".quad _ZN5realm4util20MemoryInputStreambuf9showmanycEv",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE6xsgetnEPcl",
    ".quad _ZN5realm4util20MemoryInputStreambuf9underflowEv",
    ".quad _ZN5realm4util20MemoryInputStreambuf5uflowEv",
    ".quad _ZN5realm4util20MemoryInputStreambuf9pbackfailEi",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE6xsputnEPKcl",
    ".quad _ZNSt15basic_streambufIcSt11char_traitsIcEE8overflowEi",
    ".globl _ZTIN5realm4util20MemoryInputStreambufE",
    "_ZTIN5realm4util20MemoryInputStreambufE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm4util20MemoryInputStreambufE",
    ".quad _ZTISt15basic_streambufIcSt11char_traitsIcEE",
    // --- MemoryOutputStream (std::ostream with virtual basic_ios at +0x48)
    ".globl _ZTVN5realm4util18MemoryOutputStreamE",
    "_ZTVN5realm4util18MemoryOutputStreamE:",
    ".quad 0x48, 0",
    ".quad _ZTIN5realm4util18MemoryOutputStreamE",
    ".quad _ZN5realm4util18MemoryOutputStreamD1Ev",
    ".quad _ZN5realm4util18MemoryOutputStreamD0Ev",
    ".quad -0x48, -0x48",
    ".quad _ZTIN5realm4util18MemoryOutputStreamE",
    ".quad _ZTv0_n24_N5realm4util18MemoryOutputStreamD1Ev",
    ".quad _ZTv0_n24_N5realm4util18MemoryOutputStreamD0Ev",
    ".globl _ZTTN5realm4util18MemoryOutputStreamE",
    "_ZTTN5realm4util18MemoryOutputStreamE:",
    ".quad _ZTVN5realm4util18MemoryOutputStreamE+0x18",
    ".quad _ZTCN5realm4util18MemoryOutputStreamE0_So+0x18",
    ".quad _ZTCN5realm4util18MemoryOutputStreamE0_So+0x40",
    ".quad _ZTVN5realm4util18MemoryOutputStreamE+0x40",
    ".globl _ZTCN5realm4util18MemoryOutputStreamE0_So",
    "_ZTCN5realm4util18MemoryOutputStreamE0_So:",
    ".quad 0x48, 0",
    ".quad _ZTISo",
    ".quad 0, 0",
    ".quad -0x48, -0x48",
    ".quad _ZTISo",
    ".quad 0, 0",
    ".globl _ZTIN5realm4util18MemoryOutputStreamE",
    "_ZTIN5realm4util18MemoryOutputStreamE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm4util18MemoryOutputStreamE",
    ".quad _ZTISo",
    // --- MemoryInputStream (std::istream with virtual basic_ios at +0x68)
    ".globl _ZTVN5realm4util17MemoryInputStreamE",
    "_ZTVN5realm4util17MemoryInputStreamE:",
    ".quad 0x68, 0",
    ".quad _ZTIN5realm4util17MemoryInputStreamE",
    ".quad _ZN5realm4util17MemoryInputStreamD1Ev",
    ".quad _ZN5realm4util17MemoryInputStreamD0Ev",
    ".quad -0x68, -0x68",
    ".quad _ZTIN5realm4util17MemoryInputStreamE",
    ".quad _ZTv0_n24_N5realm4util17MemoryInputStreamD1Ev",
    ".quad _ZTv0_n24_N5realm4util17MemoryInputStreamD0Ev",
    ".globl _ZTTN5realm4util17MemoryInputStreamE",
    "_ZTTN5realm4util17MemoryInputStreamE:",
    ".quad _ZTVN5realm4util17MemoryInputStreamE+0x18",
    ".quad _ZTCN5realm4util17MemoryInputStreamE0_Si+0x18",
    ".quad _ZTCN5realm4util17MemoryInputStreamE0_Si+0x40",
    ".quad _ZTVN5realm4util17MemoryInputStreamE+0x40",
    ".globl _ZTCN5realm4util17MemoryInputStreamE0_Si",
    "_ZTCN5realm4util17MemoryInputStreamE0_Si:",
    ".quad 0x68, 0",
    ".quad _ZTISi",
    ".quad 0, 0",
    ".quad -0x68, -0x68",
    ".quad _ZTISi",
    ".quad 0, 0",
    ".globl _ZTIN5realm4util17MemoryInputStreamE",
    "_ZTIN5realm4util17MemoryInputStreamE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm4util17MemoryInputStreamE",
    ".quad _ZTISi",
    ".popsection",
    ".pushsection .rodata,\"a\"",
    ".globl _ZTSN5realm4util21MemoryOutputStreambufE",
    "_ZTSN5realm4util21MemoryOutputStreambufE: .asciz \"N5realm4util21MemoryOutputStreambufE\"",
    ".globl _ZTSN5realm4util20MemoryInputStreambufE",
    "_ZTSN5realm4util20MemoryInputStreambufE: .asciz \"N5realm4util20MemoryInputStreambufE\"",
    ".globl _ZTSN5realm4util18MemoryOutputStreamE",
    "_ZTSN5realm4util18MemoryOutputStreamE: .asciz \"N5realm4util18MemoryOutputStreamE\"",
    ".globl _ZTSN5realm4util17MemoryInputStreamE",
    "_ZTSN5realm4util17MemoryInputStreamE: .asciz \"N5realm4util17MemoryInputStreamE\"",
    ".popsection",
);

extern "C" {
    #[link_name = "_ZTVN5realm4util18MemoryOutputStreamE"]
    static MOS_VTABLE: [usize; 10];
    #[link_name = "_ZTCN5realm4util18MemoryOutputStreamE0_So"]
    static MOS_CTV: [usize; 10];
    #[link_name = "_ZTVN5realm4util17MemoryInputStreamE"]
    static MIS_VTABLE: [usize; 10];
    #[link_name = "_ZTCN5realm4util17MemoryInputStreamE0_Si"]
    static MIS_CTV: [usize; 10];
}

#[inline(always)]
unsafe fn vt(base: *const [usize; 10], off: usize) -> usize {
    base.cast::<u8>().add(off) as usize
}
#[inline(always)]
unsafe fn streambuf_vptr() -> usize {
    (&raw const BASIC_STREAMBUF_VTABLE).cast::<u8>().add(16) as usize
}
#[inline(always)]
unsafe fn basic_ios_vptr() -> usize {
    (&raw const BASIC_IOS_VTABLE).cast::<u8>().add(16) as usize
}

/// `MemoryOutputStreambuf::~MemoryOutputStreambuf()` (D1/D2)
#[export_name = "_ZN5realm4util21MemoryOutputStreambufD1Ev"]
pub unsafe extern "C" fn memory_output_streambuf_d1(this: *mut u8) {
    *fld::<usize>(this, 0) = streambuf_vptr();
    locale_d1(this.add(0x38));
}
#[export_name = "_ZN5realm4util21MemoryOutputStreambufD2Ev"]
pub unsafe extern "C" fn memory_output_streambuf_d2(this: *mut u8) {
    memory_output_streambuf_d1(this)
}
#[export_name = "_ZN5realm4util21MemoryOutputStreambufD0Ev"]
pub unsafe extern "C" fn memory_output_streambuf_d0(this: *mut u8) {
    memory_output_streambuf_d1(this);
    operator_delete(this, L::MemoryOutputStreambuf_SIZE);
}
#[export_name = "_ZN5realm4util20MemoryInputStreambufD1Ev"]
pub unsafe extern "C" fn memory_input_streambuf_d1(this: *mut u8) {
    *fld::<usize>(this, 0) = streambuf_vptr();
    locale_d1(this.add(0x38));
}
#[export_name = "_ZN5realm4util20MemoryInputStreambufD2Ev"]
pub unsafe extern "C" fn memory_input_streambuf_d2(this: *mut u8) {
    memory_input_streambuf_d1(this)
}
#[export_name = "_ZN5realm4util20MemoryInputStreambufD0Ev"]
pub unsafe extern "C" fn memory_input_streambuf_d0(this: *mut u8) {
    memory_input_streambuf_d1(this);
    operator_delete(this, L::MemoryInputStreambuf_SIZE);
}

/// Complete-object destructor body of `MemoryOutputStream` (ostream at 0,
/// streambuf member at 8, virtual `basic_ios` at 0x48).
unsafe fn mos_destroy(this: *mut u8) {
    *fld::<usize>(this, 0x48) = vt(&raw const MOS_VTABLE, 0x40);
    *fld::<usize>(this, 0) = vt(&raw const MOS_VTABLE, 0x18);
    *fld::<usize>(this, 8) = streambuf_vptr();
    locale_d1(this.add(0x40));
    *fld::<usize>(this, 0) = vt(&raw const MOS_CTV, 0x18);
    *fld::<usize>(this, 0x48) = basic_ios_vptr();
    ios_base_d2(this.add(0x48));
}
#[export_name = "_ZN5realm4util18MemoryOutputStreamD1Ev"]
pub unsafe extern "C" fn memory_output_stream_d1(this: *mut u8) {
    mos_destroy(this)
}
#[export_name = "_ZN5realm4util18MemoryOutputStreamD0Ev"]
pub unsafe extern "C" fn memory_output_stream_d0(this: *mut u8) {
    mos_destroy(this);
    operator_delete(this, L::MemoryOutputStream_SIZE);
}
#[inline(always)]
unsafe fn virtual_thunk_adjust(this: *mut u8) -> *mut u8 {
    let vptr = *(this as *const *const isize);
    this.offset(*vptr.offset(-3))
}
#[export_name = "_ZTv0_n24_N5realm4util18MemoryOutputStreamD1Ev"]
pub unsafe extern "C" fn memory_output_stream_d1_thunk(this: *mut u8) {
    mos_destroy(virtual_thunk_adjust(this))
}
#[export_name = "_ZTv0_n24_N5realm4util18MemoryOutputStreamD0Ev"]
pub unsafe extern "C" fn memory_output_stream_d0_thunk(this: *mut u8) {
    let this = virtual_thunk_adjust(this);
    mos_destroy(this);
    operator_delete(this, L::MemoryOutputStream_SIZE);
}

const MIS_SIZE: usize = 0x170;
/// Complete-object destructor body of `MemoryInputStream` (istream at 0 with
/// `_M_gcount` at 8, streambuf member at 0x10, virtual `basic_ios` at 0x68).
unsafe fn mis_destroy(this: *mut u8) {
    *fld::<usize>(this, 0) = vt(&raw const MIS_VTABLE, 0x18);
    *fld::<usize>(this, 0x68) = vt(&raw const MIS_VTABLE, 0x40);
    *fld::<usize>(this, 0x10) = streambuf_vptr();
    locale_d1(this.add(0x48));
    *fld::<usize>(this, 8) = 0;
    *fld::<usize>(this, 0) = vt(&raw const MIS_CTV, 0x18);
    *fld::<usize>(this, 0x68) = basic_ios_vptr();
    ios_base_d2(this.add(0x68));
}
#[export_name = "_ZN5realm4util17MemoryInputStreamD1Ev"]
pub unsafe extern "C" fn memory_input_stream_d1(this: *mut u8) {
    mis_destroy(this)
}
#[export_name = "_ZN5realm4util17MemoryInputStreamD0Ev"]
pub unsafe extern "C" fn memory_input_stream_d0(this: *mut u8) {
    mis_destroy(this);
    operator_delete(this, MIS_SIZE);
}
#[export_name = "_ZTv0_n24_N5realm4util17MemoryInputStreamD1Ev"]
pub unsafe extern "C" fn memory_input_stream_d1_thunk(this: *mut u8) {
    mis_destroy(virtual_thunk_adjust(this))
}
#[export_name = "_ZTv0_n24_N5realm4util17MemoryInputStreamD0Ev"]
pub unsafe extern "C" fn memory_input_stream_d0_thunk(this: *mut u8) {
    let this = virtual_thunk_adjust(this);
    mis_destroy(this);
    operator_delete(this, MIS_SIZE);
}

// ---------------------------------------------------------------------------
// Group / TableWriter / DefaultTableWriter class objects
// ---------------------------------------------------------------------------

core::arch::global_asm!(
    ".pushsection .data.rel.ro,\"aw\"",
    ".p2align 3",
    ".globl _ZTVN5realm5GroupE",
    "_ZTVN5realm5GroupE:",
    ".quad 0",
    ".quad _ZTIN5realm5GroupE",
    ".quad _ZN5realm5GroupD1Ev",
    ".quad _ZN5realm5GroupD0Ev",
    ".quad _ZNK5realm5Group13get_child_refEm",
    ".quad _ZN5realm5Group16update_child_refEmm",
    ".quad _ZNK5realm5Group9is_frozenEv",
    ".quad _ZNK5realm5Group8get_replEv",
    ".globl _ZTIN5realm5GroupE",
    "_ZTIN5realm5GroupE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm5GroupE",
    ".quad _ZTIN5realm11ArrayParentE",
    ".globl _ZTVN5realm5Group18DefaultTableWriterE",
    "_ZTVN5realm5Group18DefaultTableWriterE:",
    ".quad 0",
    ".quad _ZTIN5realm5Group18DefaultTableWriterE",
    ".quad _ZN5realm5Group18DefaultTableWriter11write_namesERNS_5_impl12OutputStreamE",
    ".quad _ZN5realm5Group18DefaultTableWriter12write_tablesERNS_5_impl12OutputStreamE",
    ".quad _ZN5realm5Group18DefaultTableWriter13write_historyERNS_5_impl12OutputStreamE",
    ".quad _ZN5realm5Group18DefaultTableWriterD1Ev",
    ".quad _ZN5realm5Group18DefaultTableWriterD0Ev",
    ".globl _ZTIN5realm5Group18DefaultTableWriterE",
    "_ZTIN5realm5Group18DefaultTableWriterE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm5Group18DefaultTableWriterE",
    ".quad _ZTIN5realm5Group11TableWriterE",
    ".globl _ZTIN5realm5Group11TableWriterE",
    "_ZTIN5realm5Group11TableWriterE:",
    ".quad _ZTVN10__cxxabiv117__class_type_infoE+16",
    ".quad _ZTSN5realm5Group11TableWriterE",
    ".popsection",
    ".pushsection .rodata,\"a\"",
    ".globl _ZTSN5realm5GroupE",
    "_ZTSN5realm5GroupE: .asciz \"N5realm5GroupE\"",
    ".globl _ZTSN5realm5Group18DefaultTableWriterE",
    "_ZTSN5realm5Group18DefaultTableWriterE: .asciz \"N5realm5Group18DefaultTableWriterE\"",
    ".globl _ZTSN5realm5Group11TableWriterE",
    "_ZTSN5realm5Group11TableWriterE: .asciz \"N5realm5Group11TableWriterE\"",
    ".popsection",
);

extern "C" {
    #[link_name = "_ZTVN5realm5GroupE"]
    static GROUP_VTABLE: [usize; 8];
    #[link_name = "_ZTVN5realm5Group18DefaultTableWriterE"]
    static DEFAULT_TABLE_WRITER_VTABLE: [usize; 7];
    #[link_name = "_ZTVN5realm16ArrayStringShortE"]
    static ARRAY_STRING_SHORT_VTABLE: [*const u8; 0];
    #[link_name = "_ZN5realm5Table19g_dummy_replicationE"]
    static mut TABLE_G_DUMMY_REPLICATION: *mut u8;
}

/// `Group::is_frozen()` (inline virtual)
#[export_name = "_ZNK5realm5Group9is_frozenEv"]
pub unsafe extern "C" fn group_is_frozen(_this: *const u8) -> bool {
    false
}
/// `Group::get_repl()` (inline virtual)
#[export_name = "_ZNK5realm5Group8get_replEv"]
pub unsafe extern "C" fn group_get_repl(_this: *const u8) -> *const *mut u8 {
    &raw const TABLE_G_DUMMY_REPLICATION
}
/// `Group::get_child_ref(size_t)` (inline virtual): `m_tables.get_as_ref(ndx)`.
#[export_name = "_ZNK5realm5Group13get_child_refEm"]
pub unsafe extern "C" fn group_get_child_ref(this: *const u8, ndx: usize) -> usize {
    tables(this).get(ndx) as usize
}
/// `Group::update_child_ref(size_t, ref_type)` (inline virtual)
#[export_name = "_ZN5realm5Group16update_child_refEmm"]
pub unsafe extern "C-unwind" fn group_update_child_ref(this: *mut u8, ndx: usize, r#ref: usize) {
    crate::array::set(tables(this).0, ndx, r#ref as i64)
}

#[export_name = "_ZN5realm5Group18DefaultTableWriterD1Ev"]
pub unsafe extern "C" fn default_table_writer_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm5Group18DefaultTableWriterD2Ev"]
pub unsafe extern "C" fn default_table_writer_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm5Group18DefaultTableWriterD0Ev"]
pub unsafe extern "C" fn default_table_writer_d0(this: *mut u8) {
    operator_delete(this, L::Group_DefaultTableWriter_SIZE);
}

// ---------------------------------------------------------------------------
// Externals
// ---------------------------------------------------------------------------

use crate::abi::array::{construct_array_at, create_static, stack_array, ArrayPtr};
use crate::cxx::{operator_new, PendingException};
use crate::table_ref::TableRefRepr as TableRef;

extern "C" {
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    fn memset(p: *mut u8, c: i32, n: usize) -> *mut u8;
}

extern "C-unwind" {
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(err: i32) -> !;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;

    #[link_name = "_ZN5realm5TableC1EPKPNS_11ReplicationERNS_9AllocatorE"]
    fn table_c1(this: *mut u8, repl: *const *mut u8, alloc: *mut u8);
    #[link_name = "_ZN5realm5TableD1Ev"]
    fn table_d1(this: *mut u8);
    #[link_name = "_ZN5realm5Table4initEmPNS_11ArrayParentEmbb"]
    fn table_init(this: *mut u8, r#ref: usize, parent: *mut u8, ndx: usize, writable: bool, frozen: bool);
    #[link_name = "_ZN5realm5Table23refresh_index_accessorsEv"]
    fn table_refresh_index_accessors(this: *mut u8);
    #[link_name = "_ZN5realm5Table12fully_detachEv"]
    fn table_fully_detach(this: *mut u8);
    #[link_name = "_ZN5realm5Table6detachENS0_15LifeCycleCookieE"]
    fn table_detach(this: *mut u8, cookie: i32);
    #[link_name = "_ZN5realm5Table14get_key_directERNS_9AllocatorEm"]
    fn table_get_key_direct(alloc: *mut u8, r#ref: usize) -> u32;
    #[link_name = "_ZN5realm5Table18create_empty_tableERNS_9AllocatorENS_8TableKeyE"]
    fn table_create_empty_table(alloc: *mut u8, key: u32) -> usize;
    #[link_name = "_ZN5realm5Table17do_set_table_typeENS0_4TypeE"]
    fn table_do_set_table_type(this: *mut u8, t: i32);
    #[link_name = "_ZN5realm5Table16generate_col_keyENS_10ColumnTypeENS_14ColumnAttrMaskE"]
    fn table_generate_col_key(this: *mut u8, ty: i32, attr: i32) -> i64;
    #[link_name = "_ZN5realm5Table21do_insert_root_columnENS_6ColKeyENS_10ColumnTypeENS_10StringDataENS_8DataTypeE"]
    fn table_do_insert_root_column(this: *mut u8, col: i64, ty: i32, name: StringData, key_type: i32) -> i64;
    #[link_name = "_ZN5realm5Table25do_set_primary_key_columnENS_6ColKeyE"]
    fn table_do_set_primary_key_column(this: *mut u8, col: i64);
    #[link_name = "_ZN5realm5Table14remove_columnsEv"]
    fn table_remove_columns(this: *mut u8);
    #[link_name = "_ZNK5realm5Table26is_cross_table_link_targetEv"]
    fn table_is_cross_table_link_target(this: *const u8) -> bool;
    #[link_name = "_ZNK5realm5Table8get_nameEv"]
    fn table_get_name(this: *const u8) -> StringData;
    #[link_name = "_ZN5realm5Table18update_from_parentEv"]
    fn table_update_from_parent(this: *mut u8);
    #[link_name = "_ZN5realm5Table21refresh_accessor_treeEv"]
    fn table_refresh_accessor_tree(this: *mut u8);
    #[link_name = "_ZN5realm5Table16flush_for_commitEv"]
    fn table_flush_for_commit(this: *mut u8);
    #[link_name = "_ZN5realm5Table23validate_primary_columnEv"]
    fn table_validate_primary_column(this: *mut u8);
    #[link_name = "_ZN5realm9Allocator20get_instance_versionEv"]
    fn allocator_get_instance_version(this: *mut u8) -> u64;

    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(this: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefdeEv"]
    fn table_ref_deref(this: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRefptEv"]
    fn const_table_ref_arrow(this: *const TableRef) -> *mut u8;


    #[link_name = "_ZNK5realm11ClusterTree3getENS_6ObjKeyE"]
    fn cluster_tree_get(ret: *mut u8, ct: *const u8, key: i64);
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ClusterTree7try_getENS_6ObjKeyE"]
    fn cluster_tree_try_get(ret: *mut u8, ct: *const u8, key: i64);
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    fn cluster_tree_get_table_ref(ct: *const u8) -> TableRef;
    #[link_name = "_ZNK5realm11ClusterTree8is_validENS_6ObjKeyE"]
    fn cluster_tree_is_valid(ct: *const u8, key: i64) -> bool;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_c1(this: *mut u8, t: *mut u8, tv: u64, mem_addr: *mut u8, mem_ref: usize, key: i64, row: usize);

    #[link_name = "_ZN5realm9SlabAlloc6detachEb"]
    fn slab_detach(this: *mut u8, keep_file_open: bool);
    #[link_name = "_ZN5realm9SlabAlloc18update_reader_viewEm"]
    fn slab_update_reader_view(this: *mut u8, file_size: usize);
    #[link_name = "_ZN5realm9SlabAlloc33get_committed_file_format_versionEv"]
    fn slab_get_committed_file_format_version(this: *mut u8) -> i32;
}

use crate::array_string_short::{find_first as ass_find_first, insert as ass_insert, set as ass_set, StringData};

// ---------------------------------------------------------------------------
// Member access
// ---------------------------------------------------------------------------

const _: () = assert!(
    L::Group_m_top == 32
        && L::Group_m_tables == 144
        && L::Group_m_table_names == 256
        && L::Table_m_repl == 0x510
        && L::Table_m_own_ref == 0x520
        && L::Table_m_key == 0x398
        && L::Table_m_alloc == 0
        && L::WrappedAllocator_m_alloc == 0x40
        && L::TableKeyIterator_m_table_key == 24
        && L::ClusterNodeState_SIZE == 32
        && L::Obj_SIZE == 64
);

#[inline(always)]
unsafe fn top(g: *const u8) -> ArrayPtr {
    ArrayPtr(g.add(L::Group_m_top).cast_mut())
}
#[inline(always)]
unsafe fn tables(g: *const u8) -> ArrayPtr {
    ArrayPtr(g.add(L::Group_m_tables).cast_mut())
}
#[inline(always)]
unsafe fn table_names(g: *const u8) -> ArrayPtr {
    ArrayPtr(g.add(L::Group_m_table_names).cast_mut())
}
#[inline(always)]
unsafe fn alloc(g: *const u8) -> *mut u8 {
    *fld::<*mut u8>(g, L::Group_m_alloc)
}
#[inline(always)]
unsafe fn accessors(g: *const u8) -> *mut u8 {
    g.add(L::Group_m_table_accessors).cast_mut()
}
#[inline(always)]
unsafe fn is_attached(g: *const u8) -> bool {
    *fld::<bool>(g, L::Group_m_attached)
}
#[inline(always)]
unsafe fn is_writable(g: *const u8) -> bool {
    *fld::<bool>(g, L::Group_m_is_writable)
}
#[inline(always)]
unsafe fn table_key(t: *const u8) -> u32 {
    *fld::<u32>(t, L::Table_m_key)
}
#[inline(always)]
unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    let vptr = *(obj as *const *const u8);
    *(vptr.add(slot) as *const *const u8)
}
/// `virtual Replication* const* get_repl() const`
#[inline(always)]
unsafe fn get_repl(g: *const u8) -> *const *mut u8 {
    let f: unsafe extern "C" fn(*const u8) -> *const *mut u8 = core::mem::transmute(vfn(g, L::Group_get_repl_VSLOT));
    f(g)
}
/// `virtual bool is_frozen() const noexcept`
#[inline(always)]
unsafe fn group_frozen(g: *const u8) -> bool {
    let f: unsafe extern "C" fn(*const u8) -> bool = core::mem::transmute(vfn(g, L::Group_is_frozen_VSLOT));
    f(g)
}
/// `Array::get_as_ref_or_tagged(ndx)`: the raw slot value.
#[inline(always)]
unsafe fn rot(a: ArrayPtr, ndx: usize) -> u64 {
    a.get(ndx) as u64
}
#[inline(always)]
fn is_ref(v: u64) -> bool {
    v & 1 == 0
}
#[inline(always)]
fn make_tagged(v: u64) -> i64 {
    ((v << 1) | 1) as i64
}
#[inline(always)]
fn tagged_int(v: u64) -> u64 {
    v >> 1
}

// --- std::vector<T> (trivially copyable T) over a raw object ---------------

#[inline(always)]
unsafe fn v_start<T>(v: *const u8) -> *mut T {
    *fld::<*mut T>(v, 0)
}
#[inline(always)]
unsafe fn v_finish<T>(v: *const u8) -> *mut T {
    *fld::<*mut T>(v, 8)
}
#[inline(always)]
unsafe fn v_eos<T>(v: *const u8) -> *mut T {
    *fld::<*mut T>(v, 16)
}
#[inline(always)]
unsafe fn v_len<T>(v: *const u8) -> usize {
    v_finish::<T>(v).offset_from(v_start::<T>(v)) as usize
}
#[inline(always)]
unsafe fn v_set<T>(v: *mut u8, s: *mut T, f: *mut T, e: *mut T) {
    *fld::<*mut T>(v, 0) = s;
    *fld::<*mut T>(v, 8) = f;
    *fld::<*mut T>(v, 16) = e;
}
#[inline(always)]
unsafe fn v_deallocate(v: *const u8) {
    let s = v_start::<u8>(v);
    if !s.is_null() {
        operator_delete(s, v_eos::<u8>(v).offset_from(s) as usize);
    }
}

/// `push_back` / `emplace_back` (`_M_realloc_insert` growth:
/// `n + max(n, 1)`; allocate, construct, relocate, free).
unsafe fn v_push<T: Copy>(v: *mut u8, x: T) {
    let fin = v_finish::<T>(v);
    if fin != v_eos::<T>(v) {
        ptr::write(fin, x);
        *fld::<*mut T>(v, 8) = fin.add(1);
        return;
    }
    let sz = core::mem::size_of::<T>();
    let max = isize::MAX as usize / sz;
    let n = v_len::<T>(v);
    if n == max {
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut len = n.wrapping_add(if n > 1 { n } else { 1 });
    if len < n || len > max {
        len = max;
    }
    let new_start = if len != 0 { operator_new(len * sz) as *mut T } else { ptr::null_mut() };
    ptr::write(new_start.add(n), x);
    if n > 0 {
        ptr::copy(v_start::<T>(v), new_start, n);
    }
    v_deallocate(v);
    v_set(v, new_start, new_start.add(n + 1), new_start.add(len));
}

/// `resize(size() + n)` growth: `_M_default_append(n)` of null pointers.
unsafe fn v_default_append_ptr(v: *mut u8, n: usize) {
    if n == 0 {
        return;
    }
    let size = v_len::<usize>(v);
    let room = v_eos::<usize>(v).offset_from(v_finish::<usize>(v)) as usize;
    if room >= n {
        let f = v_finish::<usize>(v);
        memset(f.cast(), 0, n * 8);
        *fld::<*mut usize>(v, 8) = f.add(n);
        return;
    }
    let max = isize::MAX as usize / 8;
    if max - size < n {
        throw_length_error(c"vector::_M_default_append".as_ptr().cast());
    }
    let mut len = size + if size < n { n } else { size };
    if len > max {
        len = max;
    }
    let new_start = operator_new(len * 8) as *mut usize;
    memset(new_start.add(size).cast(), 0, n * 8);
    if size > 0 {
        ptr::copy(v_start::<usize>(v), new_start, size);
    }
    v_deallocate(v);
    v_set(v, new_start, new_start.add(size + n), new_start.add(len));
}

// --- std::mutex ----------------------------------------------------------------

struct MutexGuard(*mut u8);
impl MutexGuard {
    unsafe fn lock(m: *mut u8) -> Self {
        let r = pthread_mutex_lock(m);
        if r != 0 {
            throw_system_error(r);
        }
        MutexGuard(m)
    }
}
impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            pthread_mutex_unlock(self.0);
        }
    }
}

// --- exceptions -------------------------------------------------------------------

unsafe fn throw_invalid_argument_class(
    code: i32,
    msg: &[u8],
    vtable: *const u8,
    ti: *const u8,
    d1: unsafe extern "C" fn(*mut u8),
) -> ! {
    let pe = PendingException::new(L::Exception_SIZE);
    crate::exceptions::invalid_argument_c1(pe.ptr(), code, msg.len(), msg.as_ptr());
    *(pe.ptr() as *mut *const u8) = vtable.wrapping_add(16);
    pe.throw(ti, d1)
}
unsafe fn throw_logic_error_class(
    code: i32,
    msg: &[u8],
    vtable: *const u8,
    ti: *const u8,
    d1: unsafe extern "C" fn(*mut u8),
) -> ! {
    let pe = PendingException::new(L::Exception_SIZE);
    crate::exceptions::logic_error_c1(pe.ptr(), code, msg.len(), msg.as_ptr());
    *(pe.ptr() as *mut *const u8) = vtable.wrapping_add(16);
    pe.throw(ti, d1)
}

/// `throw NoSuchTable()`
#[cold]
pub(crate) unsafe fn throw_no_such_table() -> ! {
    use crate::exceptions::NoSuchTable as C;
    unsafe extern "C" fn d1(p: *mut u8) {
        C::d1(p)
    }
    throw_invalid_argument_class(
        crate::error_codes::code::NoSuchTable,
        b"No such table exists",
        C::VTABLE.as_ptr().cast(),
        C::TI.as_ptr().cast(),
        d1,
    )
}
/// `throw TableNameInUse()`
#[cold]
pub(crate) unsafe fn throw_table_name_in_use() -> ! {
    use crate::exceptions::TableNameInUse as C;
    unsafe extern "C" fn d1(p: *mut u8) {
        C::d1(p)
    }
    throw_invalid_argument_class(
        crate::error_codes::code::TableNameInUse,
        b"The specified table name is already in use",
        C::VTABLE.as_ptr().cast(),
        C::TI.as_ptr().cast(),
        d1,
    )
}
/// `throw LogicError(ErrorCodes::ReadOnlyDB, "Database not writable")`
#[cold]
unsafe fn throw_read_only_db() -> ! {
    use crate::exceptions::LogicError as C;
    unsafe extern "C" fn d1(p: *mut u8) {
        C::d1(p)
    }
    throw_logic_error_class(
        crate::error_codes::code::ReadOnlyDB,
        b"Database not writable",
        C::VTABLE.as_ptr().cast(),
        C::TI.as_ptr().cast(),
        d1,
    )
}
/// `throw IllegalOperation(msg)`
#[cold]
unsafe fn throw_illegal_operation(msg: &[u8]) -> ! {
    use crate::exceptions::IllegalOperation as C;
    unsafe extern "C" fn d1(p: *mut u8) {
        C::d1(p)
    }
    throw_logic_error_class(
        crate::error_codes::code::IllegalOperation,
        msg,
        C::VTABLE.as_ptr().cast(),
        C::TI.as_ptr().cast(),
        d1,
    )
}
/// `throw InvalidArgument(ErrorCodes::KeyNotFound, "Target object not found")`
#[cold]
unsafe fn throw_target_not_found() -> ! {
    use crate::exceptions::InvalidArgument as C;
    unsafe extern "C" fn d1(p: *mut u8) {
        C::d1(p)
    }
    throw_invalid_argument_class(
        crate::error_codes::code::KeyNotFound,
        b"Target object not found",
        C::VTABLE.as_ptr().cast(),
        C::TI.as_ptr().cast(),
        d1,
    )
}
#[inline(always)]
unsafe fn check_attached(g: *const u8) {
    if !is_attached(g) {
        crate::serializer::throw_stale_accessor();
    }
}

// ---------------------------------------------------------------------------
// Statics
// ---------------------------------------------------------------------------

/// `std::optional<int> Group::fake_target_file_format` (value, engaged flag at +4)
#[export_name = "_ZN5realm5Group23fake_target_file_formatE"]
pub static mut FAKE_TARGET_FILE_FORMAT: [i32; 2] = [0, 0];

/// `auto& g_table_recycler_1 = *new TableRecycler;` (a `std::vector<Table*>`)
static mut G_TABLE_RECYCLER_1: *mut u8 = ptr::null_mut();
/// `auto& g_table_recycler_2 = *new TableRecycler;`
static mut G_TABLE_RECYCLER_2: *mut u8 = ptr::null_mut();
/// `auto& g_table_recycler_mutex = *new std::mutex;`
static mut G_TABLE_RECYCLER_MUTEX: *mut u8 = ptr::null_mut();
const G_TABLE_RECYCLING_DELAY: usize = 100;
const STD_MUTEX_SIZE: usize = 40;

/// `_GLOBAL__sub_I_group.cpp`
unsafe fn init_statics() {
    crate::utilities::cpuid_init();
    let r1 = operator_new(24);
    memset(r1, 0, 24);
    G_TABLE_RECYCLER_1 = r1;
    let r2 = operator_new(24);
    memset(r2, 0, 24);
    G_TABLE_RECYCLER_2 = r2;
    let m = operator_new(STD_MUTEX_SIZE);
    memset(m, 0, STD_MUTEX_SIZE);
    G_TABLE_RECYCLER_MUTEX = m;
}

// --- running init_statics at the oracle's place in the .init_array pass ----------
//
// In the oracle, group.o's, db.o's and transaction.o's initializers run back
// to back, followed (among C++ units still linked) by s2cellid.o's:
// query_value and object_id, in between, are ported. Rust's own `.init_array`
// entry runs early (before the harness's C++ initializers, which allocate),
// so it locates `_GLOBAL__sub_I_s2cellid.cc` (a local symbol: only the
// executable's `.symtab` names it) and redirects that slot to a trampoline
// that runs group's, db's and transaction's `init_statics` and then
// s2cellid's initializer. No heap is used. If the symbol or slot cannot be
// found (stripped executable), all three run immediately.

type InitFn = unsafe extern "C" fn(i32, *mut *mut u8, *mut *mut u8);

#[used]
#[link_section = ".init_array"]
static GROUP_EARLY_INIT: InitFn = group_early_init;

static mut DB_INIT: Option<InitFn> = None;

extern "C" {
    static __init_array_start: [InitFn; 0];
    static __init_array_end: [InitFn; 0];
    fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
    fn sysconf(name: i32) -> i64;
    fn abort() -> !;
    fn open(path: *const core::ffi::c_char, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn lseek(fd: i32, off: i64, whence: i32) -> i64;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

/// The run-time address of the local function symbol `name` in the running
/// executable, from its `.symtab`; the load bias comes from `anchor`, a global
/// symbol whose run-time address is known.
pub(crate) unsafe fn find_local_function(name: &[u8], anchor: &[u8], anchor_addr: usize) -> Option<usize> {
    let fd = open(c"/proc/self/exe".as_ptr(), 0);
    if fd < 0 {
        return None;
    }
    let size = lseek(fd, 0, 2);
    if size <= 64 {
        close(fd);
        return None;
    }
    let size = size as usize;
    let map = mmap(ptr::null_mut(), size, 1, 2, fd, 0);
    close(fd);
    if map as isize == -1 {
        return None;
    }
    let base = map as *const u8;
    let rd = |off: usize, n: usize| -> u64 {
        let mut v = 0u64;
        ptr::copy_nonoverlapping(base.add(off), (&raw mut v).cast::<u8>(), n);
        v
    };
    let mut result = None;
    'scan: {
        if *(base as *const [u8; 4]) != *b"\x7fELF" || *base.add(4) != 2 {
            break 'scan;
        }
        let shoff = rd(0x28, 8) as usize;
        let shentsize = rd(0x3a, 2) as usize;
        let shnum = rd(0x3c, 2) as usize;
        if shentsize != 64 || shoff + shnum * 64 > size {
            break 'scan;
        }
        for i in 0..shnum {
            let sh = shoff + i * 64;
            if rd(sh + 4, 4) != 2 {
                continue; // SHT_SYMTAB
            }
            let sym_off = rd(sh + 0x18, 8) as usize;
            let sym_size = rd(sh + 0x20, 8) as usize;
            let link = rd(sh + 0x28, 4) as usize;
            if link >= shnum || sym_off + sym_size > size {
                break 'scan;
            }
            let str_sh = shoff + link * 64;
            let str_off = rd(str_sh + 0x18, 8) as usize;
            let str_size = rd(str_sh + 0x20, 8) as usize;
            if str_off + str_size > size {
                break 'scan;
            }
            let name_eq = |off: usize, want: &[u8]| -> bool {
                off + want.len() < str_size
                    && core::slice::from_raw_parts(base.add(str_off + off), want.len()) == want
                    && *base.add(str_off + off + want.len()) == 0
            };
            let mut target = None;
            let mut anchor_value = None;
            let mut count = 0;
            for s in 0..sym_size / 24 {
                let e = sym_off + s * 24;
                let st_name = rd(e, 4) as usize;
                let st_value = rd(e + 8, 8) as usize;
                if st_value == 0 {
                    continue;
                }
                if name_eq(st_name, name) {
                    target = Some(st_value);
                    count += 1;
                } else if anchor_value.is_none() && name_eq(st_name, anchor) {
                    anchor_value = Some(st_value);
                }
            }
            if let (Some(t), Some(a), 1) = (target, anchor_value, count) {
                result = Some(t.wrapping_add(anchor_addr.wrapping_sub(a)));
            }
            break 'scan;
        }
    }
    munmap(map, size);
    result
}

unsafe extern "C" fn group_early_init(_argc: i32, _argv: *mut *mut u8, _envp: *mut *mut u8) {
    let anchor_addr = group_size as *const () as usize;
    let db_init = find_local_function(b"_GLOBAL__sub_I_s2cellid.cc", b"_ZNK5realm5Group4sizeEv", anchor_addr);
    let start = (&raw const __init_array_start).cast::<InitFn>().cast_mut();
    let end = (&raw const __init_array_end).cast::<InitFn>();
    let n = end.offset_from(start);
    let mut slot = None;
    if let Some(addr) = db_init {
        for i in 0..n.max(0) {
            if *start.offset(i) as usize == addr {
                slot = Some(start.offset(i));
                break;
            }
        }
    }
    let Some(slot) = slot else {
        init_statics();
        crate::db::init_statics();
        crate::transaction::init_statics();
        return;
    };
    DB_INIT = Some(*slot);
    let page = sysconf(30) as usize;
    let base = (slot as usize) & !(page - 1);
    let len = (slot as usize) + core::mem::size_of::<InitFn>() - base;
    if mprotect(base as *mut u8, len, 3) != 0 {
        abort();
    }
    *slot = run_group_then_db_init;
    if mprotect(base as *mut u8, len, 1) != 0 {
        abort();
    }
}

unsafe extern "C" fn run_group_then_db_init(argc: i32, argv: *mut *mut u8, envp: *mut *mut u8) {
    init_statics();
    crate::db::init_statics();
    crate::transaction::init_statics();
    if let Some(f) = DB_INIT {
        f(argc, argv, envp);
    }
}

// ---------------------------------------------------------------------------
// Construction / destruction
// ---------------------------------------------------------------------------

/// The member initializers shared by every constructor, plus
/// `init_array_parents()`. `local_alloc` may be null.
unsafe fn construct_members(g: *mut u8, local_alloc: *mut u8, alloc: *mut u8) {
    *(g as *mut *const u8) = (&raw const GROUP_VTABLE).cast::<u8>().add(16);
    *fld::<*mut u8>(g, L::Group_m_local_alloc) = local_alloc;
    *fld::<*mut u8>(g, L::Group_m_alloc) = alloc;
    let avt = (&raw const crate::abi::array::ARRAY_VTABLE).cast::<u8>();
    construct_array_at(top(g).0, avt.add(L::Array_VT_NODE), avt.add(L::Array_VT_PARENT), alloc);
    construct_array_at(tables(g).0, avt.add(L::Array_VT_NODE), avt.add(L::Array_VT_PARENT), alloc);
    let svt = (&raw const ARRAY_STRING_SHORT_VTABLE).cast::<u8>();
    construct_array_at(
        table_names(g).0,
        svt.add(L::ArrayStringShort_VT_NODE),
        svt.add(L::ArrayStringShort_VT_PARENT),
        alloc,
    );
    *table_names(g).0.add(L::ArrayStringShort_m_nullable) = 0;
    *fld::<u64>(g, L::Group_m_last_seen_mapping_version) = 0;
    memset(accessors(g), 0, 24);
    memset(g.add(L::Group_m_accessor_mutex), 0, STD_MUTEX_SIZE);
    *fld::<u32>(g, L::Group_m_num_tables) = 0;
    *fld::<u8>(g, L::Group_m_attached) = 0;
    *fld::<u8>(g, L::Group_m_is_writable) = 1;
    *fld::<*mut u8>(g, L::Group_m_notify_handler) = ptr::null_mut();
    *fld::<*mut u8>(g, L::Group_m_schema_change_handler) = ptr::null_mut();
    // std::set<TableKey> m_tables_to_clear: empty header.
    let header = g.add(L::Group_m_tables_to_clear + 8);
    *fld::<u32>(header, 0) = 0;
    *fld::<*mut u8>(header, 8) = ptr::null_mut();
    *fld::<*mut u8>(header, 16) = header;
    *fld::<*mut u8>(header, 24) = header;
    *fld::<usize>(header, 32) = 0;
    // init_array_parents()
    let top_parent = top(g).as_array_parent();
    table_names(g).set_parent(top_parent, 0);
    tables(g).set_parent(top_parent, 1);
}

/// `std::set<TableKey>::_M_erase(node)`
unsafe fn tables_to_clear_erase(mut x: *mut u8) {
    while !x.is_null() {
        tables_to_clear_erase(*fld::<*mut u8>(x, 24));
        let y = *fld::<*mut u8>(x, 16);
        operator_delete(x, 0x28);
        x = y;
    }
}

/// Virtual deleting destructor (vtable slot 1) of a polymorphic object.
#[inline(always)]
unsafe fn delete_virtual(p: *mut u8) {
    let f: unsafe extern "C" fn(*mut u8) = core::mem::transmute(vfn(p, 8));
    f(p)
}

/// The member destructors, in reverse declaration order (what runs after the
/// body of `~Group()`, and on unwind out of a constructor).
unsafe fn destroy_members(g: *mut u8) {
    tables_to_clear_erase(*fld::<*mut u8>(g, L::Group_m_tables_to_clear + 8 + 8));
    for off in [L::Group_m_schema_change_handler, L::Group_m_notify_handler] {
        let h = *fld::<*mut u8>(g, off);
        if !h.is_null() {
            delete_virtual(h);
        }
    }
    v_deallocate(accessors(g));
    let la = *fld::<*mut u8>(g, L::Group_m_local_alloc);
    if !la.is_null() {
        delete_virtual(la);
    }
}

/// Unwind guard for a constructor body: the members are destroyed.
struct CtorGuard(*mut u8);
impl Drop for CtorGuard {
    fn drop(&mut self) {
        unsafe { destroy_members(self.0) }
    }
}

/// `Group::Group(SlabAlloc*)`
#[export_name = "_ZN5realm5GroupC1EPNS_9SlabAllocE"]
pub unsafe extern "C" fn group_c1_slab(this: *mut u8, alloc: *mut u8) {
    construct_members(this, ptr::null_mut(), alloc);
}
#[export_name = "_ZN5realm5GroupC2EPNS_9SlabAllocE"]
pub unsafe extern "C" fn group_c2_slab(this: *mut u8, alloc: *mut u8) {
    construct_members(this, ptr::null_mut(), alloc);
}

/// `m_local_alloc(new SlabAlloc)`: allocated and constructed before any
/// other member.
unsafe fn new_slab_alloc() -> *mut u8 {
    let p = operator_new(L::SlabAlloc_SIZE);
    struct Free(*mut u8);
    impl Drop for Free {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, L::SlabAlloc_SIZE) }
        }
    }
    let free = Free(p);
    crate::alloc_slab::slab_alloc_c1(p);
    core::mem::forget(free);
    p
}

/// `Group::Group()`
#[export_name = "_ZN5realm5GroupC1Ev"]
pub unsafe extern "C-unwind" fn group_c1(this: *mut u8) {
    let la = new_slab_alloc();
    construct_members(this, la, la);
    let guard = CtorGuard(this);
    crate::alloc_slab::attach_empty(la);
    *fld::<i32>(this, L::Group_m_file_format_version) = get_target_file_format_version_for_session(0, 0);
    group_attach(this, 0, (true) as u32, (true) as u32, usize::MAX, u64::MAX);
    core::mem::forget(guard);
}
#[export_name = "_ZN5realm5GroupC2Ev"]
pub unsafe extern "C-unwind" fn group_c2(this: *mut u8) {
    group_c1(this)
}

/// `Group::~Group()`
#[export_name = "_ZN5realm5GroupD1Ev"]
pub unsafe extern "C" fn group_d1(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const GROUP_VTABLE).cast::<u8>().add(16);
    if top(this).is_attached() {
        group_detach(this);
        let la = *fld::<*mut u8>(this, L::Group_m_local_alloc);
        if !la.is_null() {
            slab_detach(la, false);
        }
    }
    destroy_members(this);
}
#[export_name = "_ZN5realm5GroupD2Ev"]
pub unsafe extern "C" fn group_d2(this: *mut u8) {
    group_d1(this)
}
#[export_name = "_ZN5realm5GroupD0Ev"]
pub unsafe extern "C" fn group_d0(this: *mut u8) {
    group_d1(this);
    operator_delete(this, L::Group_SIZE);
}

// ---------------------------------------------------------------------------
// Table keys
// ---------------------------------------------------------------------------

const NULL_TABLE_KEY: u32 = 0x7fff_ffff;

/// `void TableKeyIterator::load_key()`
#[export_name = "_ZN5realm16TableKeyIterator8load_keyEv"]
pub unsafe extern "C" fn table_key_iterator_load_key(this: *mut u8) {
    let g = *fld::<*const u8>(this, L::TableKeyIterator_m_group);
    let idx = fld::<usize>(this, L::TableKeyIterator_m_index_in_group);
    let key = fld::<u32>(this, L::TableKeyIterator_m_table_key);
    let max_index = table_names(g).size();
    while *idx < max_index {
        let r = rot(tables(g), *idx);
        if is_ref(r) {
            let acc = accessors(g);
            let t = if *idx < v_len::<*mut u8>(acc) { acc_load(g, *idx) } else { ptr::null_mut() };
            *key = if !t.is_null() { table_key(t) } else { table_get_key_direct(tables(g).alloc_ptr().cast_mut(), r as usize) };
            return;
        }
        *idx += 1;
    }
    *key = NULL_TABLE_KEY;
}

/// `TableKeyIterator& TableKeyIterator::operator++()`
#[export_name = "_ZN5realm16TableKeyIteratorppEv"]
pub unsafe extern "C" fn table_key_iterator_inc(this: *mut u8) -> *mut u8 {
    *fld::<usize>(this, L::TableKeyIterator_m_pos) += 1;
    *fld::<usize>(this, L::TableKeyIterator_m_index_in_group) += 1;
    table_key_iterator_load_key(this);
    this
}

/// `TableKey TableKeyIterator::operator*()`
#[export_name = "_ZN5realm16TableKeyIteratordeEv"]
pub unsafe extern "C" fn table_key_iterator_deref(this: *mut u8) -> u32 {
    if *fld::<u32>(this, L::TableKeyIterator_m_table_key) == NULL_TABLE_KEY {
        table_key_iterator_load_key(this);
    }
    *fld::<u32>(this, L::TableKeyIterator_m_table_key)
}

/// `TableKey TableKeys::operator[](size_t p) const` (`TableKeys` holds one
/// mutable `TableKeyIterator`).
#[export_name = "_ZNK5realm9TableKeysixEm"]
pub unsafe extern "C" fn table_keys_index(this: *mut u8, p: usize) -> u32 {
    let it = this;
    if p < *fld::<usize>(it, L::TableKeyIterator_m_pos) {
        *fld::<usize>(it, L::TableKeyIterator_m_pos) = 0;
        *fld::<usize>(it, L::TableKeyIterator_m_index_in_group) = 0;
        *fld::<u32>(it, L::TableKeyIterator_m_table_key) = NULL_TABLE_KEY;
    }
    while *fld::<usize>(it, L::TableKeyIterator_m_pos) < p {
        table_key_iterator_inc(it);
    }
    table_key_iterator_deref(it)
}

// ---------------------------------------------------------------------------
// Size, keys and indexes
// ---------------------------------------------------------------------------

/// `size_t Group::size() const noexcept`
#[export_name = "_ZNK5realm5Group4sizeEv"]
pub unsafe extern "C" fn group_size(this: *const u8) -> usize {
    *fld::<u32>(this, L::Group_m_num_tables) as i32 as isize as usize
}

/// `void Group::set_size() const noexcept`
#[export_name = "_ZNK5realm5Group8set_sizeEv"]
pub unsafe extern "C" fn group_set_size(this: *const u8) {
    let mut retval: i32 = 0;
    if is_attached(this) && table_names(this).is_attached() {
        let t = tables(this);
        let max_index = t.size();
        for j in 0..max_index {
            let r = rot(t, j);
            if is_ref(r) && r != 0 {
                retval += 1;
            }
        }
    }
    *fld::<i32>(this, L::Group_m_num_tables) = retval;
}

/// `TableKey Group::ndx2key(size_t ndx) const`
#[export_name = "_ZNK5realm5Group7ndx2keyEm"]
pub unsafe extern "C-unwind" fn group_ndx2key(this: *const u8, ndx: usize) -> u32 {
    let t = acc_load(this, ndx);
    if !t.is_null() {
        return table_key(t);
    }
    let r = rot(tables(this), ndx);
    if !is_ref(r) {
        throw_no_such_table();
    }
    table_get_key_direct(tables(this).alloc_ptr().cast_mut(), r as usize)
}

/// `size_t Group::key2ndx_checked(TableKey key) const`
#[export_name = "_ZNK5realm5Group15key2ndx_checkedENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn group_key2ndx_checked(this: *const u8, key: u32) -> usize {
    let idx = (key & 0xffff) as usize;
    let acc = accessors(this);
    if idx < v_len::<*mut u8>(acc) {
        let t = acc_load(this, idx);
        if !t.is_null() && table_key(t) == key {
            return idx;
        }
    }
    let t = tables(this);
    if t.is_attached() && idx < t.size() {
        let r = rot(t, idx);
        if is_ref(r) && r != 0 && table_get_key_direct(alloc(this), r as usize) == key {
            return idx;
        }
    }
    throw_no_such_table()
}

/// `int Group::get_file_format_version() const noexcept`
#[export_name = "_ZNK5realm5Group23get_file_format_versionEv"]
pub unsafe extern "C" fn get_file_format_version(this: *const u8) -> i32 {
    *fld::<i32>(this, L::Group_m_file_format_version)
}
/// `void Group::set_file_format_version(int) noexcept`
#[export_name = "_ZN5realm5Group23set_file_format_versionEi"]
pub unsafe extern "C" fn set_file_format_version(this: *mut u8, v: i32) {
    *fld::<i32>(this, L::Group_m_file_format_version) = v;
}
/// `int Group::get_committed_file_format_version() const noexcept`
#[export_name = "_ZNK5realm5Group33get_committed_file_format_versionEv"]
pub unsafe extern "C" fn get_committed_file_format_version(this: *const u8) -> i32 {
    slab_get_committed_file_format_version(alloc(this))
}
/// `void _impl::GroupFriend::fake_target_file_format(std::optional<int>) noexcept`
/// (the optional arrives packed in one register: value low, engaged byte 32).
#[export_name = "_ZN5realm5_impl11GroupFriend23fake_target_file_formatESt8optionalIiE"]
pub unsafe extern "C" fn group_friend_fake_target_file_format(format: u64) {
    FAKE_TARGET_FILE_FORMAT = [format as u32 as i32, ((format >> 32) & 0xff) as i32];
}
/// `static int Group::get_target_file_format_version_for_session(int, int) noexcept`
#[export_name = "_ZN5realm5Group42get_target_file_format_version_for_sessionEii"]
pub unsafe extern "C" fn get_target_file_format_version_for_session(current: i32, requested_history_type: i32) -> i32 {
    let f = &raw const FAKE_TARGET_FILE_FORMAT;
    if *(f as *const u8).add(4) != 0 {
        return (*f)[0];
    }
    if requested_history_type == 0 && current == 24 {
        return current;
    }
    L::Group_g_current_file_format_version as i32
}

// ---------------------------------------------------------------------------
// Attach / detach
// ---------------------------------------------------------------------------

/// `void Group::recycle_table_accessor(Table*)`
#[export_name = "_ZN5realm5Group22recycle_table_accessorEPNS_5TableE"]
pub unsafe extern "C-unwind" fn recycle_table_accessor(_this: *mut u8, t: *mut u8) {
    let _lg = MutexGuard::lock(G_TABLE_RECYCLER_MUTEX);
    v_push::<*mut u8>(G_TABLE_RECYCLER_1, t);
}

/// `void Group::detach_table_accessors() noexcept`
#[export_name = "_ZN5realm5Group22detach_table_accessorsEv"]
pub unsafe extern "C-unwind" fn detach_table_accessors(this: *mut u8) {
    let acc = accessors(this);
    let mut p = v_start::<*mut u8>(acc);
    let end = v_finish::<*mut u8>(acc);
    while p != end {
        let t = *p;
        if !t.is_null() {
            table_detach(t, L::Table_cookie_transaction_ended as i32);
            recycle_table_accessor(this, t);
            *p = ptr::null_mut();
        }
        p = p.add(1);
    }
}

/// `void Group::detach() noexcept`
#[export_name = "_ZN5realm5Group6detachEv"]
pub unsafe extern "C-unwind" fn group_detach(this: *mut u8) {
    detach_table_accessors(this);
    let acc = accessors(this);
    *fld::<*mut u8>(acc, 8) = v_start::<u8>(acc);
    table_names(this).detach();
    tables(this).detach();
    top(this).detach();
    *fld::<u8>(this, L::Group_m_attached) = 0;
}

/// `Table::update_allocator_wrapper(bool)` (inline):
/// `WrappedAllocator::update_from_underlying_allocator(writable)`.
#[inline(always)]
unsafe fn wrapped_update_from_underlying(t: *mut u8, writable: bool) {
    let a = *fld::<*mut u8>(t, L::WrappedAllocator_m_alloc);
    *fld::<u64>(t, L::Allocator_m_baseline) = *fld::<u64>(a, L::Allocator_m_baseline);
    *fld::<u64>(t, L::Allocator_m_debug_watch) = 0;
    let rt = *fld::<u64>(*fld::<*mut u8>(t, L::WrappedAllocator_m_alloc), L::Allocator_m_ref_translation_ptr);
    (*(fld::<u64>(t, L::Allocator_m_ref_translation_ptr) as *const core::sync::atomic::AtomicU64))
        .swap(rt, core::sync::atomic::Ordering::SeqCst);
    *fld::<u8>(t, L::Allocator_m_is_read_only) = !writable as u8;
}

/// `void Group::update_allocator_wrappers(bool writable)`
#[export_name = "_ZN5realm5Group25update_allocator_wrappersEb"]
pub unsafe extern "C" fn update_allocator_wrappers(this: *mut u8, writable: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let writable: bool = writable as u8 != 0;
    *fld::<u8>(this, L::Group_m_is_writable) = writable as u8;
    let acc = accessors(this);
    let mut i = 0;
    while i < v_len::<*mut u8>(acc) {
        let t = *v_start::<*mut u8>(acc).add(i);
        if !t.is_null() {
            wrapped_update_from_underlying(t, writable);
        }
        i += 1;
    }
}

/// `void Group::attach(ref_type, bool writable, bool create_group_when_missing,
/// size_t file_size, uint_fast64_t version)`
#[export_name = "_ZN5realm5Group6attachEmbbmm"]
pub unsafe extern "C-unwind" fn group_attach(
    this: *mut u8,
    top_ref: usize,
    writable: u32,
    create_group_when_missing: u32,
    file_size: usize,
    version: u64,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let writable: bool = writable as u8 != 0;
    let create_group_when_missing: bool = create_group_when_missing as u8 != 0;
    tables(this).detach();
    table_names(this).detach();
    *fld::<u8>(this, L::Group_m_is_writable) = writable as u8;
    if top_ref != 0 {
        top(this).init_from_ref(top_ref);
        validate_top_array(top(this).0, alloc(this), file_size as u64, 1, version, 1);
        table_names(this).init_from_parent();
        tables(this).init_from_parent();
    } else if create_group_when_missing {
        create_empty_group(this);
    }
    *fld::<u8>(this, L::Group_m_attached) = 1;
    group_set_size(this);

    let sz = if tables(this).is_attached() { tables(this).size() } else { 0 };
    let acc = accessors(this);
    while v_len::<*mut u8>(acc) > sz {
        let back = v_finish::<*mut u8>(acc).sub(1);
        let t = *back;
        if !t.is_null() {
            table_detach(t, L::Table_cookie_void as i32);
            recycle_table_accessor(this, t);
        }
        *fld::<*mut *mut u8>(acc, 8) = back;
    }
    while v_len::<*mut u8>(acc) < sz {
        v_push::<*mut u8>(acc, ptr::null_mut());
    }
}

/// `void Group::attach_shared(ref_type, size_t, bool, VersionID)`
#[export_name = "_ZN5realm5Group13attach_sharedEmmbNS_9VersionIDE"]
pub unsafe extern "C-unwind" fn attach_shared(
    this: *mut u8,
    new_top_ref: usize,
    new_file_size: usize,
    writable: u32,
    version: u64,
    _version_index: u64,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let writable: bool = writable as u8 != 0;
    slab_update_reader_view(alloc(this), new_file_size);
    update_allocator_wrappers(this, (writable) as u32);
    group_attach(this, new_top_ref, (writable) as u32, (writable) as u32, new_file_size, version);
}

/// `void Group::update_refs(ref_type top_ref) noexcept`
#[export_name = "_ZN5realm5Group11update_refsEm"]
pub unsafe extern "C-unwind" fn update_refs(this: *mut u8, top_ref: usize) {
    top(this).init_from_ref(top_ref);
    table_names(this).init_from_parent();
    tables(this).init_from_parent();
    let acc = accessors(this);
    let mut p = v_start::<*mut u8>(acc);
    let end = v_finish::<*mut u8>(acc);
    while p != end {
        if !(*p).is_null() {
            table_update_from_parent(*p);
        }
        p = p.add(1);
    }
}

/// `void Group::remap_and_update_refs(ref_type, size_t, bool)`
#[export_name = "_ZN5realm5Group21remap_and_update_refsEmmb"]
pub unsafe extern "C-unwind" fn remap_and_update_refs(this: *mut u8, new_top_ref: usize, new_file_size: usize, writable: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let writable: bool = writable as u8 != 0;
    slab_update_reader_view(alloc(this), new_file_size);
    update_allocator_wrappers(this, (writable) as u32);
    let mv = *fld::<u64>(alloc(this), L::SlabAlloc_m_mapping_version);
    if mv != *fld::<u64>(this, L::Group_m_last_seen_mapping_version) {
        *fld::<u64>(this, L::Group_m_last_seen_mapping_version) = mv;
    }
    update_refs(this, new_top_ref);
}

/// `_impl::DestroyGuard<Array>` / `DeepArrayDestroyGuard`: on unwind,
/// `destroy()` / `destroy_deep()` the accessor if still attached.
struct ArrayDestroyGuard {
    a: ArrayPtr,
    deep: bool,
}
impl Drop for ArrayDestroyGuard {
    fn drop(&mut self) {
        unsafe {
            if self.a.is_attached() {
                if self.deep {
                    self.a.destroy_deep();
                } else {
                    self.a.destroy();
                }
            }
        }
    }
}

const TYPE_NORMAL: i32 = 0;
const TYPE_HAS_REFS: i32 = 2;

/// `void Group::create_empty_group()`
#[export_name = "_ZN5realm5Group18create_empty_groupEv"]
pub unsafe extern "C-unwind" fn create_empty_group(this: *mut u8) {
    let t = top(this);
    t.create(TYPE_HAS_REFS, false);
    let dg_top = ArrayDestroyGuard { a: t, deep: true };
    {
        let names = table_names(this);
        // ArrayStringShort::create() (inline): an empty type_Normal array
        // with wtype_Multiply.
        names.init_from_mem(create_static(TYPE_NORMAL, false, L::NodeHeader_wtype_Multiply, 0, 0, names.alloc_ptr()));
        let dg = ArrayDestroyGuard { a: names, deep: false };
        t.add(names.r#ref() as i64);
        core::mem::forget(dg);
    }
    {
        let tb = tables(this);
        tb.create(TYPE_HAS_REFS, false);
        let dg = ArrayDestroyGuard { a: tb, deep: false };
        t.add(tb.r#ref() as i64);
        core::mem::forget(dg);
    }
    t.add(make_tagged(L::SlabAlloc_Header_SIZE as u64));
    core::mem::forget(dg_top);
}

// ---------------------------------------------------------------------------
// Table accessors
// ---------------------------------------------------------------------------

/// `Table* Group::create_table_accessor(size_t table_ndx)`
#[export_name = "_ZN5realm5Group21create_table_accessorEm"]
pub unsafe extern "C-unwind" fn create_table_accessor(this: *mut u8, table_ndx: usize) -> *mut u8 {
    let r#ref = rot(tables(this), table_ndx) as usize;
    if r#ref == 0 {
        throw_no_such_table();
    }
    let mut table: *mut u8 = ptr::null_mut();
    {
        let lg = MutexGuard::lock(G_TABLE_RECYCLER_MUTEX);
        let r1 = G_TABLE_RECYCLER_1;
        let r2 = G_TABLE_RECYCLER_2;
        if v_len::<*mut u8>(r2) == 0 {
            while v_len::<*mut u8>(r1) != 0 {
                let back = v_finish::<*mut u8>(r1).sub(1);
                let t = *back;
                *fld::<*mut *mut u8>(r1, 8) = back;
                v_push::<*mut u8>(r2, t);
            }
        }
        if v_len::<*mut u8>(r2) + v_len::<*mut u8>(r1) > G_TABLE_RECYCLING_DELAY {
            table = *v_finish::<*mut u8>(r2).sub(1);
            table_fully_detach(table);
            *fld::<*mut *mut u8>(r2, 8) = v_finish::<*mut u8>(r2).sub(1);
        }
        drop(lg);
    }
    if !table.is_null() {
        // table->revive(get_repl(), m_alloc, m_is_writable)
        let a = alloc(this);
        let writable = is_writable(this);
        let repl = get_repl(this);
        let t = table;
        *fld::<*mut u8>(t, L::WrappedAllocator_m_alloc) = a;
        wrapped_update_from_underlying(t, writable);
        *fld::<*const *mut u8>(t, L::Table_m_repl) = repl;
        *fld::<u8>(t, L::Allocator_m_is_read_only) = !writable as u8;
        let v = allocator_get_instance_version(t);
        *fld::<*mut u8>(t, L::Table_m_own_ref) = t;
        *fld::<u64>(t, L::Table_m_own_ref + 8) = v;
        (*(fld::<u64>(t, L::Allocator_m_content_versioning_counter) as *const core::sync::atomic::AtomicU64))
            .fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        (*(fld::<u64>(t, L::Allocator_m_storage_versioning_counter) as *const core::sync::atomic::AtomicU64))
            .fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        table_init(t, r#ref, this, table_ndx, is_writable(this), group_frozen(this));
    } else {
        let t = operator_new(L::Table_SIZE);
        struct Free(*mut u8);
        impl Drop for Free {
            fn drop(&mut self) {
                unsafe { operator_delete(self.0, L::Table_SIZE) }
            }
        }
        let free = Free(t);
        let a = alloc(this);
        table_c1(t, get_repl(this), a);
        core::mem::forget(free);
        // std::unique_ptr<Table>: deleted if init() throws.
        struct Owned(*mut u8);
        impl Drop for Owned {
            fn drop(&mut self) {
                unsafe {
                    table_d1(self.0);
                    operator_delete(self.0, L::Table_SIZE);
                }
            }
        }
        let owned = Owned(t);
        table_init(t, r#ref, this, table_ndx, is_writable(this), group_frozen(this));
        core::mem::forget(owned);
        table = t;
    }
    table_refresh_index_accessors(table);
    acc_store(this, table_ndx, table);
    table
}

/// `Table* Group::do_get_table(size_t table_ndx)`
#[export_name = "_ZN5realm5Group12do_get_tableEm"]
pub unsafe extern "C-unwind" fn do_get_table(this: *mut u8, table_ndx: usize) -> *mut u8 {
    let mut table = acc_load(this, table_ndx);
    if table.is_null() {
        let _lock = MutexGuard::lock(this.add(L::Group_m_accessor_mutex));
        table = acc_load(this, table_ndx);
        if table.is_null() {
            table = create_table_accessor(this, table_ndx);
        }
    }
    table
}

/// `Table* Group::do_get_table(StringData name)`
#[export_name = "_ZN5realm5Group12do_get_tableENS_10StringDataE"]
pub unsafe extern "C-unwind" fn do_get_table_by_name(this: *mut u8, name_data: *const u8, name_size: usize) -> *mut u8 {
    let names = table_names(this);
    if !names.is_attached() {
        return ptr::null_mut();
    }
    let ndx = ass_find_first(names.0, StringData { data: name_data, size: name_size }, 0, usize::MAX);
    if ndx == usize::MAX {
        return ptr::null_mut();
    }
    do_get_table(this, ndx)
}

/// `void Group::flush_accessors_for_commit()`
#[export_name = "_ZN5realm5Group26flush_accessors_for_commitEv"]
pub unsafe extern "C-unwind" fn flush_accessors_for_commit(this: *mut u8) {
    let acc = accessors(this);
    let mut p = v_start::<*mut u8>(acc);
    let end = v_finish::<*mut u8>(acc);
    while p != end {
        if !(*p).is_null() {
            table_flush_for_commit(*p);
        }
        p = p.add(1);
    }
}

/// `void Group::refresh_dirty_accessors()`
#[export_name = "_ZN5realm5Group23refresh_dirty_accessorsEv"]
pub unsafe extern "C-unwind" fn refresh_dirty_accessors(this: *mut u8) {
    let acc = accessors(this);
    if !tables(this).is_attached() {
        *fld::<*mut u8>(acc, 8) = v_start::<u8>(acc);
        return;
    }
    let n = tables(this).size();
    let cur = v_len::<*mut u8>(acc);
    if n > cur {
        v_default_append_ptr(acc, n - cur);
    }
    let mut i = 0;
    while i < v_len::<*mut u8>(acc) {
        let slot = v_start::<*mut u8>(acc).add(i);
        let t = *slot;
        if !t.is_null() {
            let r = rot(tables(this), i);
            let mut same_table = false;
            if is_ref(r) {
                let new_key = table_get_key_direct(alloc(this), r as usize);
                if new_key == table_key(t) {
                    same_table = true;
                }
            }
            if same_table {
                table_refresh_accessor_tree(t);
            } else {
                table_detach(t, L::Table_cookie_removed as i32);
                recycle_table_accessor(this, t);
                *v_start::<*mut u8>(acc).add(i) = ptr::null_mut();
            }
        }
        i += 1;
    }
}

// ---------------------------------------------------------------------------
// Adding, removing and renaming tables
// ---------------------------------------------------------------------------

extern "C-unwind" {
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(out: *mut u8, fmt: *const u8, list: *const u8, len: usize);
}

/// `util::format(fmt, StringData)` into the (unconstructed) string `out`;
/// the `Printable` is built by its out-of-line constructor, as in C++.
unsafe fn format_name(out: *mut u8, fmt: &core::ffi::CStr, name: StringData) {
    let mut p = [0u64; L::Printable_SIZE / 8];
    crate::to_string::printable_ctor_c1(p.as_mut_ptr().cast(), name.data, name.size);
    util_format(out, fmt.as_ptr().cast(), p.as_ptr().cast(), 1);
}

/// `throw <Class>(code, util::format(fmt, name))` where the class's
/// constructor is `base_ctor` (`LogicError` / `InvalidArgument`) and its
/// vtable then becomes `vtable`. The exception is allocated first, then the
/// message built, the exception constructed and the message destroyed.
#[cold]
unsafe fn throw_formatted_name(
    size: usize,
    base_ctor: unsafe extern "C-unwind" fn(*mut u8, i32, usize, *const u8),
    code: i32,
    fmt: &core::ffi::CStr,
    name: impl FnOnce() -> StringData,
    vtable: *const u8,
    ti: *const u8,
    d1: unsafe extern "C" fn(*mut u8),
) -> ! {
    let pe = PendingException::new(size);
    let name = name();
    let mut msg = crate::cxx::StdStringObj::new();
    format_name(msg.ptr(), fmt, name);
    msg.constructed(crate::unicode::std_string_dispose);
    let m = crate::serializer::s_bytes(msg.ptr());
    base_ctor(pe.ptr(), code, m.len(), m.as_ptr());
    msg.destroy();
    if !vtable.is_null() {
        *(pe.ptr() as *mut *const u8) = vtable.wrapping_add(16);
    }
    pe.throw(ti, d1)
}

/// `check_table_name_uniqueness(name)` (inline)
#[inline]
unsafe fn check_table_name_uniqueness(g: *const u8, name: StringData) {
    if ass_find_first(table_names(g).0, name, 0, usize::MAX) != usize::MAX {
        throw_table_name_in_use();
    }
}

/// `TableRef(table, table->m_alloc.get_instance_version())`
#[inline]
unsafe fn table_ref_of(t: *mut u8) -> TableRef {
    TableRef { m_table: t, m_instance_version: allocator_get_instance_version(t) }
}

/// `TableRef Group::get_table(TableKey) const` (inline): `check_attached()`,
/// `key2ndx_checked`, `do_get_table`.
#[inline]
unsafe fn get_table_by_key(g: *mut u8, key: u32) -> TableRef {
    check_attached(g);
    let ndx = group_key2ndx_checked(g, key);
    let t = do_get_table(g, ndx);
    table_ref_of(t)
}

/// `TableRef Group::add_table_with_primary_key(StringData name, DataType,
/// StringData pk_name, bool nullable, Table::Type)`
#[export_name = "_ZN5realm5Group26add_table_with_primary_keyENS_10StringDataENS_8DataTypeES1_bNS_5Table4TypeE"]
pub unsafe extern "C-unwind" fn add_table_with_primary_key(
    this: *mut u8,
    name: StringData,
    pk_type: i32,
    pk_name: StringData,
    nullable: u32,
    table_type: i32,
) -> TableRef {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let nullable: bool = nullable as u8 != 0;
    check_attached(this);
    check_table_name_uniqueness(this, name);
    let table = do_add_table(this, name, table_type, (false) as u32);
    let attr = (nullable as i32) << 4; // col_attr_Nullable
    let pk_col = table_generate_col_key(table, pk_type, attr);
    table_do_insert_root_column(table, pk_col, pk_type, pk_name, 0);
    table_do_set_primary_key_column(table, pk_col);
    let repl = *get_repl(this);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, u32, StringData, i32, StringData, bool, i32) =
            core::mem::transmute(vfn(repl, L::Replication_add_class_with_primary_key_VSLOT));
        f(repl, table_key(table), name, pk_type, pk_name, nullable, table_type);
    }
    table_ref_of(table)
}

/// `Table* Group::do_add_table(StringData name, Table::Type, bool do_repl)`
#[export_name = "_ZN5realm5Group12do_add_tableENS_10StringDataENS_5Table4TypeEb"]
pub unsafe extern "C-unwind" fn do_add_table(this: *mut u8, name: StringData, table_type: i32, do_repl: u32) -> *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let do_repl: bool = do_repl as u8 != 0;
    if !is_writable(this) {
        throw_read_only_db();
    }
    let tb = tables(this);
    let mut j: u32 = 0;
    let mut r: u64 = make_tagged(0) as u64;
    while (j as usize) < tb.size() {
        r = rot(tb, j as usize);
        if !is_ref(r) {
            break;
        }
        j += 1;
    }
    let gen_null_tag = j as usize == tb.size();
    let tag: u32 = if gen_null_tag { 0 } else { tagged_int(r) as u32 };
    let key: u32 = (tag << 16) | j;

    if name.size > L::Group_max_table_name_length {
        use crate::exceptions::InvalidArgument as C;
        unsafe extern "C" fn d1(p: *mut u8) {
            C::d1(p)
        }
        throw_formatted_name(
            L::Exception_SIZE,
            crate::exceptions::invalid_argument_c1,
            crate::error_codes::code::InvalidName,
            c"Name too long: %1",
            || name,
            ptr::null(),
            C::TI.as_ptr().cast(),
            d1,
        );
    }

    let table_ndx = (key & 0xffff) as usize;
    let r#ref = table_create_empty_table(alloc(this), key);
    let acc = accessors(this);
    if table_ndx == tb.size() {
        tb.add(r#ref as i64);
        let names = table_names(this);
        ass_insert(names.0, names.size(), name);
        v_push::<*mut u8>(acc, ptr::null_mut());
    } else {
        crate::array::set(tb.0, table_ndx, r#ref as i64);
        ass_set(table_names(this).0, table_ndx, name);
    }

    let repl = *get_repl(this);
    if do_repl && !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, u32, StringData, i32) =
            core::mem::transmute(vfn(repl, L::Replication_add_class_VSLOT));
        f(repl, key, name, table_type);
    }

    *fld::<i32>(this, L::Group_m_num_tables) += 1;

    let table = create_table_accessor(this, j as usize);
    table_do_set_table_type(table, table_type);
    table
}

/// `void Group::remove_table(StringData name)`
#[export_name = "_ZN5realm5Group12remove_tableENS_10StringDataE"]
pub unsafe extern "C-unwind" fn remove_table_by_name(this: *mut u8, name: StringData) {
    check_attached(this);
    let ndx = ass_find_first(table_names(this).0, name, 0, usize::MAX);
    if ndx == usize::MAX {
        throw_no_such_table();
    }
    let key = group_ndx2key(this, ndx);
    remove_table_at(this, ndx, key);
}

/// `void Group::remove_table(TableKey key)`
#[export_name = "_ZN5realm5Group12remove_tableENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn remove_table_by_key(this: *mut u8, key: u32) {
    check_attached(this);
    let ndx = group_key2ndx_checked(this, key);
    remove_table_at(this, ndx, key);
}

/// `Table::DisableReplication` (restores `m_repl` on scope exit).
struct DisableReplication {
    table: *mut u8,
    saved: *const *mut u8,
}
impl Drop for DisableReplication {
    fn drop(&mut self) {
        unsafe { *fld::<*const *mut u8>(self.table, L::Table_m_repl) = self.saved }
    }
}

/// `void Group::remove_table(size_t table_ndx, TableKey key)`
#[export_name = "_ZN5realm5Group12remove_tableEmNS_8TableKeyE"]
pub unsafe extern "C-unwind" fn remove_table_at(this: *mut u8, table_ndx: usize, key: u32) {
    if !is_writable(this) {
        throw_read_only_db();
    }
    let table = get_table_by_key(this, key);
    if table_is_cross_table_link_target(table_ref_arrow(&table)) {
        use crate::exceptions::CrossTableLinkTarget as C;
        unsafe extern "C" fn d1(p: *mut u8) {
            C::d1(p)
        }
        throw_formatted_name(
            L::Exception_SIZE,
            crate::exceptions::logic_error_c1,
            crate::error_codes::code::CrossTableLinkTarget,
            c"Cannot remove %1 that is target of outside links",
            || table_get_name(table_ref_arrow(&table)),
            C::VTABLE.as_ptr().cast(),
            C::TI.as_ptr().cast(),
            d1,
        );
    }
    {
        let t = table_ref_deref(&table);
        let dr = DisableReplication { table: t, saved: *fld::<*const *mut u8>(t, L::Table_m_repl) };
        *fld::<*const *mut u8>(t, L::Table_m_repl) = &raw const TABLE_G_DUMMY_REPLICATION;
        table_remove_columns(table_ref_arrow(&table));
        drop(dr);
    }

    let tb = tables(this);
    let prior_num_tables = tb.size();
    let repl = *get_repl(this);
    if !repl.is_null() {
        let name = table_get_name(table_ref_arrow(&table));
        let f: unsafe extern "C-unwind" fn(*mut u8, u32, StringData, usize) =
            core::mem::transmute(vfn(repl, L::Replication_erase_class_VSLOT));
        f(repl, key, name, prior_num_tables);
    }

    let r#ref = tb.get(table_ndx) as usize;
    let tag = make_tagged(((1 + (key >> 16)) & 0x7fff) as u64);
    crate::array::set(tb.0, table_ndx, tag);
    ass_set(table_names(this).0, table_ndx, StringData::NULL);
    acc_store(this, table_ndx, ptr::null_mut());
    *fld::<i32>(this, L::Group_m_num_tables) -= 1;

    table_detach(table_ref_arrow(&table), L::Table_cookie_removed as i32);
    crate::abi::array::destroy_deep_ref(r#ref, alloc(this));
    recycle_table_accessor(this, table.m_table);
}

/// `void Group::rename_table(StringData name, StringData new_name, bool)`
#[export_name = "_ZN5realm5Group12rename_tableENS_10StringDataES1_b"]
pub unsafe extern "C-unwind" fn rename_table_by_name(this: *mut u8, name: StringData, new_name: StringData, require_unique_name: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let require_unique_name: bool = require_unique_name as u8 != 0;
    check_attached(this);
    let ndx = ass_find_first(table_names(this).0, name, 0, usize::MAX);
    if ndx == usize::MAX {
        throw_no_such_table();
    }
    let key = group_ndx2key(this, ndx);
    rename_table_by_key(this, key, new_name, (require_unique_name) as u32);
}

/// `void Group::rename_table(TableKey key, StringData new_name, bool)`
#[export_name = "_ZN5realm5Group12rename_tableENS_8TableKeyENS_10StringDataEb"]
pub unsafe extern "C-unwind" fn rename_table_by_key(this: *mut u8, key: u32, new_name: StringData, require_unique_name: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let require_unique_name: bool = require_unique_name as u8 != 0;
    check_attached(this);
    if !is_writable(this) {
        throw_read_only_db();
    }
    if require_unique_name {
        // has_table(new_name): find_table_index (inline)
        let names = table_names(this);
        if names.is_attached() && ass_find_first(names.0, new_name, 0, usize::MAX) != usize::MAX {
            throw_table_name_in_use();
        }
    }
    let ndx = group_key2ndx_checked(this, key);
    ass_set(table_names(this).0, ndx, new_name);
    let repl = *get_repl(this);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, u32, StringData) =
            core::mem::transmute(vfn(repl, L::Replication_rename_class_VSLOT));
        f(repl, key, new_name);
    }
}

// ---------------------------------------------------------------------------
// Objects by link
// ---------------------------------------------------------------------------

const TABLE_TYPE_TOP_LEVEL_ASYMMETRIC: u8 = 2;

/// `ObjKey::is_unresolved()`
#[inline(always)]
fn is_unresolved(key: i64) -> bool {
    key <= -2
}

/// The cluster tree holding `key`: the tombstones for an unresolved key.
#[inline]
unsafe fn tree_for(t: *mut u8, key: i64) -> *mut u8 {
    if is_unresolved(key) {
        *fld::<*mut u8>(t, L::Table_m_tombstones)
    } else {
        t.add(L::Table_m_clusters)
    }
}

/// `Obj Group::get_object(ObjLink link)`
#[export_name = "_ZN5realm5Group10get_objectENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn get_object(ret: *mut u8, this: *mut u8, obj_key: i64, table_key_v: u32) -> *mut u8 {
    let target = get_table_by_key(this, table_key_v);
    let ct = tree_for(table_ref_arrow(&target), obj_key);
    cluster_tree_get(ret, ct, obj_key);
    ret
}

/// `Obj Group::try_get_object(ObjLink link) noexcept`
#[export_name = "_ZN5realm5Group14try_get_objectENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn try_get_object(ret: *mut u8, this: *mut u8, obj_key: i64, table_key_v: u32) -> *mut u8 {
    let target = get_table_by_key(this, table_key_v);
    let ct = tree_for(table_ref_arrow(&target), obj_key);
    let mut state = [0u64; L::ClusterNodeState_SIZE / 8];
    cluster_tree_try_get(state.as_mut_ptr().cast(), ct, obj_key);
    let index = state[L::ClusterNodeState_index / 8];
    if index == u64::MAX {
        let o = ret as *mut u64;
        for (i, v) in [0, 0, u64::MAX, 0, 0, u64::MAX, u64::MAX, 0].into_iter().enumerate() {
            *o.add(i) = v;
        }
        return ret;
    }
    let tr = cluster_tree_get_table_ref(ct);
    let mem_addr = state[L::ClusterNodeState_mem / 8] as *mut u8;
    let mem_ref = state[L::ClusterNodeState_mem / 8 + 1] as usize;
    obj_c1(ret, tr.m_table, tr.m_instance_version, mem_addr, mem_ref, obj_key, index as usize);
    ret
}

/// `void Group::validate(ObjLink link) const`
#[export_name = "_ZNK5realm5Group8validateENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn validate(this: *mut u8, obj_key: i64, tk: u32) {
    if tk == NULL_TABLE_KEY {
        return;
    }
    let target = get_table_by_key(this, tk);
    let ct = tree_for(const_table_ref_arrow(&target), obj_key);
    if !cluster_tree_is_valid(ct, obj_key) {
        throw_target_not_found();
    }
    if *fld::<u8>(const_table_ref_arrow(&target), L::Table_m_table_type) == L::Table_Type_Embedded {
        throw_illegal_operation(b"Cannot link to embedded object");
    }
    if *fld::<u8>(const_table_ref_arrow(&target), L::Table_m_table_type) == TABLE_TYPE_TOP_LEVEL_ASYMMETRIC {
        throw_illegal_operation(b"Cannot link to ephemeral object");
    }
}

// ---------------------------------------------------------------------------
// Top array validation, opening
// ---------------------------------------------------------------------------

/// `Printable(const std::optional<size_t>&)`'s callback
/// (`stream_possible_optional`).
unsafe extern "C-unwind" fn print_optional_size(out: *mut u8, opt: *const u8) {
    if *opt.add(8) != 0 {
        let o = ostream_insert(out, c"some(".as_ptr().cast(), 5);
        let o = ostream_insert_ulong(o, *(opt as *const u64));
        ostream_insert(o, c")".as_ptr().cast(), 1);
    } else {
        ostream_insert(out, c"none".as_ptr().cast(), 4);
    }
}

extern "C-unwind" {
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(out: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertImEERSoT_"]
    fn ostream_insert_ulong(out: *mut u8, v: u64) -> *mut u8;
}

fn p_uint(v: u64) -> [u64; 3] {
    [L::Printable_Type_Uint as u32 as u64, v, 0]
}
fn p_optional(opt: *const [u64; 2]) -> [u64; 3] {
    [L::Printable_Type_Callback as u32 as u64, opt as u64, print_optional_size as *const () as u64]
}

/// `throw InvalidDatabase(err, "")` with `err` already built: the exception
/// is allocated after the message (a named local), which is destroyed only
/// while the exception propagates.
#[cold]
unsafe fn throw_invalid_database_err(values: &[[u64; 3]], fmt: &core::ffi::CStr) -> ! {
    let mut err = crate::cxx::StdStringObj::new();
    util_format(err.ptr(), fmt.as_ptr().cast(), values.as_ptr().cast(), values.len());
    err.constructed(crate::unicode::std_string_dispose);
    let pe = PendingException::new(L::InvalidDatabase_SIZE);
    // The `""` path argument: an empty (short) std::string temporary.
    let mut path = [0u64; 4];
    let pp = path.as_mut_ptr().cast::<u8>();
    *(pp as *mut *mut u8) = pp.add(16);
    crate::exceptions::invalid_database_construct(pe.ptr(), crate::serializer::s_bytes(err.ptr()), pp);
    unsafe extern "C" fn d1(p: *mut u8) {
        crate::exceptions::InvalidDatabase::d1(p)
    }
    pe.throw(crate::exceptions::InvalidDatabase::TI.as_ptr().cast(), d1)
}

/// `static void Group::validate_top_array(const Array&, const SlabAlloc&,
/// std::optional<size_t> read_lock_file_size, std::optional<uint_fast64_t>
/// read_lock_version)`
#[export_name = "_ZN5realm5Group18validate_top_arrayERKNS_5ArrayERKNS_9SlabAllocESt8optionalImES8_"]
pub unsafe extern "C-unwind" fn validate_top_array(
    arr: *const u8,
    alloc: *const u8,
    fs_value: u64,
    fs_engaged: u64,
    ver_value: u64,
    ver_engaged: u64,
) {
    let a = ArrayPtr(arr.cast_mut());
    let read_lock_file_size: [u64; 2] = [fs_value, fs_engaged & 0xff];
    let read_lock_version: [u64; 2] = [ver_value, ver_engaged & 0xff];
    let top_size = a.size();
    let top_ref = a.r#ref() as u64;
    match top_size {
        3 | 5 | 7 | 9 | 10 | 11 | 12 => {
            let table_names_ref = rot(a, L::Group_s_table_name_ndx);
            let tables_ref = rot(a, L::Group_s_table_refs_ndx);
            let logical_file_size = tagged_int(rot(a, L::Group_s_file_size_ndx));
            let file_size = *fld::<u64>(alloc, L::Allocator_m_baseline);
            if logical_file_size > file_size {
                throw_invalid_database_err(
                    &[
                        p_uint(logical_file_size),
                        p_uint(file_size),
                        p_optional(&read_lock_file_size),
                        p_optional(&read_lock_version),
                    ],
                    c"Invalid logical file size: %1, actual file size: %2, read lock file size: %3, read lock version: %4",
                );
            }
            let invalid_ref = |r: u64| r == 0 || r & 7 != 0 || r > logical_file_size;
            if invalid_ref(table_names_ref) || invalid_ref(tables_ref) {
                throw_invalid_database_err(
                    &[
                        p_uint(top_ref),
                        p_uint(table_names_ref),
                        p_uint(tables_ref),
                        p_optional(&read_lock_file_size),
                        p_optional(&read_lock_version),
                    ],
                    c"Invalid top array (top_ref, [0], [1]): %1, %2, %3, read lock size: %4, read lock version: %5",
                );
            }
        }
        _ => {
            let logical_file_size = tagged_int(rot(a, L::Group_s_file_size_ndx));
            throw_invalid_database_err(
                &[
                    p_uint(top_ref),
                    p_uint(top_size as u64),
                    p_uint(logical_file_size),
                    p_optional(&read_lock_file_size),
                    p_optional(&read_lock_version),
                ],
                c"Invalid top array size (ref: %1, array size: %2) file size: %3, read lock size: %4, read lock version: %5",
            );
        }
    }
}

/// `static int Group::read_only_version_check(SlabAlloc&, ref_type top_ref,
/// const std::string& path)`
#[export_name = "_ZN5realm5Group23read_only_version_checkERNS_9SlabAllocEmRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn read_only_version_check(alloc: *mut u8, top_ref: usize, path: *const u8) -> i32 {
    let file_format_version = slab_get_committed_file_format_version(alloc);
    let ok = match file_format_version {
        0 => top_ref == 0,
        v if v == L::Group_g_current_file_format_version => true,
        _ => false,
    };
    if !ok {
        let pe = PendingException::new(L::FileAccessError_SIZE);
        let p = crate::serializer::s_bytes(path);
        let values = [
            [L::Printable_Type_String as u32 as u64, p.len() as u64, p.as_ptr() as u64],
            [L::Printable_Type_Int as u32 as u64, file_format_version as i64 as u64, 0],
        ];
        let mut msg = crate::cxx::StdStringObj::new();
        util_format(
            msg.ptr(),
            c"Realm file at path '%1' cannot be opened in read-only mode because it has a file format version (%2) which requires an upgrade"
                .as_ptr()
                .cast(),
            values.as_ptr().cast(),
            values.len(),
        );
        msg.constructed(crate::unicode::std_string_dispose);
        let m = crate::serializer::s_bytes(msg.ptr());
        crate::exceptions::file_access_error_c1(
            pe.ptr(),
            crate::error_codes::code::FileFormatUpgradeRequired,
            m.len(),
            m.as_ptr(),
            p.len(),
            p.as_ptr(),
            0,
        );
        msg.destroy();
        unsafe extern "C" fn d1(p: *mut u8) {
            crate::exceptions::FileAccessError::d1(p)
        }
        pe.throw(crate::exceptions::FileAccessError::TI.as_ptr().cast(), d1);
    }
    file_format_version
}

/// `SlabAlloc::DetachGuard`
struct SlabDetachGuard(*mut u8);
impl Drop for SlabDetachGuard {
    fn drop(&mut self) {
        unsafe { slab_detach(self.0, false) }
    }
}

/// `void Group::open(ref_type top_ref, const std::string& file_path)`
#[export_name = "_ZN5realm5Group4openEmRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn group_open(this: *mut u8, top_ref: usize, file_path: *const u8) {
    let a = alloc(this);
    let dg = SlabDetachGuard(a);
    let v = read_only_version_check(a, top_ref, file_path);
    *fld::<i32>(this, L::Group_m_file_format_version) = v;
    let target = get_target_file_format_version_for_session(v, 0);
    if v == 0 {
        *fld::<i32>(this, L::Group_m_file_format_version) = target;
    }
    crate::alloc_slab::reset_free_space_tracking(a);
    group_attach(this, top_ref, (true) as u32, (true) as u32, usize::MAX, u64::MAX);
    core::mem::forget(dg);
}

/// `Group::Group(const std::string& file_path, const char* encryption_key)`
#[export_name = "_ZN5realm5GroupC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPKc"]
pub unsafe extern "C-unwind" fn group_c1_path(this: *mut u8, file_path: *const u8, encryption_key: *const u8) {
    let la = new_slab_alloc();
    construct_members(this, la, la);
    let guard = CtorGuard(this);
    // SlabAlloc::Config cfg; cfg.read_only = true; cfg.no_create = true;
    // cfg.encryption_key = encryption_key;
    let mut cfg: [u64; 2] = [encryption_key as u64, 0x10100];
    let top_ref = crate::alloc_slab::attach_file(la, file_path, cfg.as_mut_ptr().cast(), ptr::null_mut());
    *fld::<u8>(la, L::Allocator_m_is_read_only) = 0; // m_alloc.set_read_only(false)
    group_open(this, top_ref, file_path);
    core::mem::forget(guard);
}
#[export_name = "_ZN5realm5GroupC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPKc"]
pub unsafe extern "C-unwind" fn group_c2_path(this: *mut u8, file_path: *const u8, encryption_key: *const u8) {
    group_c1_path(this, file_path, encryption_key)
}

/// `Group::Group(BinaryData buffer, bool take_ownership)`
#[export_name = "_ZN5realm5GroupC1ENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn group_c1_buffer(this: *mut u8, data: *const u8, size: usize, take_ownership: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let take_ownership: bool = take_ownership as u8 != 0;
    let la = new_slab_alloc();
    construct_members(this, la, la);
    let guard = CtorGuard(this);
    let top_ref = crate::alloc_slab::attach_buffer(la, data, size);
    {
        // open(top_ref, {}): an empty std::string temporary.
        let mut path = [0u64; 4];
        let pp = path.as_mut_ptr().cast::<u8>();
        *(pp as *mut *mut u8) = pp.add(16);
        group_open(this, top_ref, pp);
    }
    if take_ownership {
        *fld::<i32>(la, L::SlabAlloc_m_attach_mode) = L::SlabAlloc_attach_OwnedBuffer; // own_buffer()
    }
    core::mem::forget(guard);
}
#[export_name = "_ZN5realm5GroupC2ENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn group_c2_buffer(this: *mut u8, data: *const u8, size: usize, take_ownership: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let take_ownership: bool = take_ownership as u8 != 0;
    group_c1_buffer(this, data, size, (take_ownership) as u32)
}

// ---------------------------------------------------------------------------
// History / free-space information in the top array
// ---------------------------------------------------------------------------

/// `static void Group::get_version_and_history_info(const Array& top,
/// version_type&, int& history_type, int& history_schema_version) noexcept`
#[export_name = "_ZN5realm5Group28get_version_and_history_infoERKNS_5ArrayERmRiS5_"]
pub unsafe extern "C" fn get_version_and_history_info(
    top_arr: *const u8,
    version: *mut u64,
    history_type: *mut i32,
    history_schema_version: *mut i32,
) {
    let t = ArrayPtr(top_arr.cast_mut());
    let mut version_2: u64 = 0;
    let mut history_type_2 = 0;
    let mut history_schema_version_2 = 0;
    if t.is_attached() {
        if t.size() > L::Group_s_version_ndx {
            version_2 = tagged_int(rot(t, L::Group_s_version_ndx));
        }
        if t.size() > L::Group_s_hist_type_ndx {
            history_type_2 = tagged_int(rot(t, L::Group_s_hist_type_ndx)) as i32;
        }
        if t.size() > L::Group_s_hist_version_ndx {
            history_schema_version_2 = tagged_int(rot(t, L::Group_s_hist_version_ndx)) as i32;
        }
    }
    if version_2 == 0 {
        version_2 = 1;
    }
    *version = version_2;
    *history_type = history_type_2;
    *history_schema_version = history_schema_version_2;
}

/// `int Group::get_history_schema_version() noexcept`
#[export_name = "_ZN5realm5Group26get_history_schema_versionEv"]
pub unsafe extern "C" fn get_history_schema_version(this: *mut u8) -> i32 {
    let t = top(this);
    if t.is_attached() && t.size() > L::Group_s_hist_version_ndx {
        return tagged_int(rot(t, L::Group_s_hist_version_ndx)) as i32;
    }
    0
}

/// `uint64_t Group::get_sync_file_id() const noexcept`
#[export_name = "_ZNK5realm5Group16get_sync_file_idEv"]
pub unsafe extern "C-unwind" fn get_sync_file_id(this: *const u8) -> u64 {
    let t = top(this);
    if t.is_attached() && t.size() > L::Group_s_sync_file_id_ndx {
        return tagged_int(rot(t, L::Group_s_sync_file_id_ndx));
    }
    let repl = *get_repl(this);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*const u8) -> i32 =
            core::mem::transmute(vfn(repl, L::Replication_get_history_type_VSLOT));
        if f(repl) == HIST_SYNC_SERVER {
            return 1;
        }
    }
    0
}
const HIST_SYNC_SERVER: i32 = 3;

/// `static size_t Group::get_free_space_size(const Array& top) noexcept`
#[export_name = "_ZN5realm5Group19get_free_space_sizeERKNS_5ArrayE"]
pub unsafe extern "C" fn get_free_space_size(top_arr: *const u8) -> usize {
    let t = ArrayPtr(top_arr.cast_mut());
    if t.is_attached() && t.size() > L::Group_s_free_size_ndx {
        let r = t.get_as_ref(L::Group_s_free_size_ndx);
        let mut a = stack_array(t.alloc_ptr());
        let a = a.ptr();
        a.init_from_ref(r);
        return crate::array::sum(a.0, 0, usize::MAX) as usize;
    }
    0
}

/// `static size_t Group::get_history_size(const Array& top) noexcept`
#[export_name = "_ZN5realm5Group16get_history_sizeERKNS_5ArrayE"]
pub unsafe extern "C" fn get_history_size(top_arr: *const u8) -> usize {
    let t = ArrayPtr(top_arr.cast_mut());
    if t.is_attached() && t.size() > L::Group_s_hist_ref_ndx {
        let r = t.get_as_ref(L::Group_s_hist_ref_ndx);
        let mut a = stack_array(t.alloc_ptr());
        let a = a.ptr();
        a.init_from_ref(r);
        let mut mem = 0usize;
        crate::array::mem_usage(a.0, &mut mem);
        return mem;
    }
    0
}

/// `void Group::prepare_top_for_history(int history_type, int
/// history_schema_version, uint64_t file_ident)`
#[export_name = "_ZN5realm5Group23prepare_top_for_historyEiim"]
pub unsafe extern "C-unwind" fn prepare_top_for_history(this: *mut u8, history_type: i32, history_schema_version: i32, file_ident: u64) {
    let t = top(this);
    while t.size() < L::Group_s_hist_type_ndx {
        t.add(0);
    }
    if t.size() > L::Group_s_hist_version_ndx {
        crate::array::set(t.0, L::Group_s_hist_type_ndx, make_tagged(history_type as i64 as u64));
        crate::array::set(t.0, L::Group_s_hist_version_ndx, make_tagged(history_schema_version as i64 as u64));
    } else {
        t.add(make_tagged(history_type as i64 as u64));
        t.add(0); // RefOrTagged::make_ref(0)
        t.add(make_tagged(history_schema_version as i64 as u64));
    }
    if t.size() > L::Group_s_sync_file_id_ndx {
        crate::array::set(t.0, L::Group_s_sync_file_id_ndx, make_tagged(file_ident));
    } else {
        t.add(make_tagged(file_ident));
    }
}

/// `void Group::clear_history()`
#[export_name = "_ZN5realm5Group13clear_historyEv"]
pub unsafe extern "C-unwind" fn clear_history(this: *mut u8) {
    let t = top(this);
    if t.is_attached() && t.size() > L::Group_s_hist_type_ndx {
        let hist_ref = t.get_as_ref(L::Group_s_hist_ref_ndx);
        crate::abi::array::destroy_deep_ref(hist_ref, t.alloc_ptr());
        crate::array::set(t.0, L::Group_s_hist_type_ndx, make_tagged(0));
        crate::array::set(t.0, L::Group_s_hist_version_ndx, make_tagged(0));
        crate::array::set(t.0, L::Group_s_hist_ref_ndx, 0);
    }
}

/// `size_t Group::get_used_space() const noexcept`
#[export_name = "_ZNK5realm5Group14get_used_spaceEv"]
pub unsafe extern "C" fn get_used_space(this: *const u8) -> usize {
    let t = top(this);
    if !t.is_attached() {
        return 0;
    }
    let mut used_space = (t.get(2) as usize) >> 1;
    if t.size() > 4 {
        let mut a = stack_array(alloc(this));
        let a = a.ptr();
        a.init_from_ref(t.get(4) as usize);
        used_space = used_space.wrapping_sub(crate::array::sum(a.0, 0, usize::MAX) as usize);
    }
    used_space
}

/// `void Group::verify() const`: empty in a release build.
#[export_name = "_ZNK5realm5Group6verifyEv"]
pub unsafe extern "C" fn group_verify(_this: *const u8) {}

/// `void Group::validate_primary_columns()`
#[export_name = "_ZN5realm5Group24validate_primary_columnsEv"]
pub unsafe extern "C-unwind" fn validate_primary_columns(this: *mut u8) {
    // for (auto tk : get_table_keys())
    let mut it = [0u64; L::TableKeyIterator_SIZE / 8];
    let itp = it.as_mut_ptr().cast::<u8>();
    *fld::<*const u8>(itp, L::TableKeyIterator_m_group) = this;
    *fld::<u32>(itp, L::TableKeyIterator_m_table_key) = NULL_TABLE_KEY;
    let end = group_size(this);
    while *fld::<usize>(itp, L::TableKeyIterator_m_pos) != end {
        let tk = table_key_iterator_deref(itp);
        let table = get_table_by_key(this, tk);
        table_validate_primary_column(table_ref_arrow(&table));
        table_key_iterator_inc(itp);
    }
}

extern "C-unwind" {
    #[link_name = "_ZNK5realm13ConstTableRefcvbEv"]
    fn const_table_ref_bool(this: *const TableRef) -> bool;
    #[link_name = "_ZNK5realm13ConstTableRefdeEv"]
    fn const_table_ref_deref(this: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    fn table_get_primary_key_column(this: *const u8) -> i64;
    #[link_name = "_ZNK5realm5TableeqERKS0_"]
    fn table_eq(this: *const u8, other: *const u8) -> bool;
}

/// `StringData Group::get_table_name(TableKey key) const`
///
/// # Safety
/// `g` is a live `Group`.
pub(crate) unsafe fn get_table_name(g: *const u8, key: u32) -> crate::array_string_short::StringData {
    check_attached(g);
    let ndx = group_key2ndx_checked(g, key);
    crate::array_string_short::get(table_names(g).0, ndx)
}

/// `bool Group::operator==(const Group& g) const`
#[export_name = "_ZNK5realm5GroupeqERKS0_"]
pub unsafe extern "C-unwind" fn group_eq(this: *mut u8, g: *mut u8) -> bool {
    let mut it = [0u64; L::TableKeyIterator_SIZE / 8];
    let itp = it.as_mut_ptr().cast::<u8>();
    *fld::<*const u8>(itp, L::TableKeyIterator_m_group) = this;
    *fld::<u32>(itp, L::TableKeyIterator_m_table_key) = NULL_TABLE_KEY;
    let end = group_size(this);
    while *fld::<usize>(itp, L::TableKeyIterator_m_pos) != end {
        let tk = table_key_iterator_deref(itp);
        // get_table_name(tk)
        check_attached(this);
        let ndx = group_key2ndx_checked(this, tk);
        let table_name = crate::array_string_short::get(table_names(this).0, ndx);
        let table_1 = get_table_by_key(this, tk);
        // g.get_table(table_name)
        check_attached(g);
        let t2 = do_get_table_by_name(g, table_name.data, table_name.size);
        let table_2 = if t2.is_null() { TableRef { m_table: ptr::null_mut(), m_instance_version: 0 } } else { table_ref_of(t2) };
        if !const_table_ref_bool(&table_2) {
            return false;
        }
        let pk1 = table_get_primary_key_column(const_table_ref_arrow(&table_1));
        let pk2 = table_get_primary_key_column(const_table_ref_arrow(&table_2));
        if (pk1 >> 16) & 0x3f != (pk2 >> 16) & 0x3f {
            return false;
        }
        let e1 = *fld::<u8>(const_table_ref_arrow(&table_1), L::Table_m_table_type) == L::Table_Type_Embedded;
        let e2 = *fld::<u8>(const_table_ref_arrow(&table_2), L::Table_m_table_type) == L::Table_Type_Embedded;
        if e1 != e2 {
            return false;
        }
        if !(*fld::<u8>(const_table_ref_arrow(&table_1), L::Table_m_table_type) == L::Table_Type_Embedded)
            && !table_eq(const_table_ref_deref(&table_1), const_table_ref_deref(&table_2))
        {
            return false;
        }
        table_key_iterator_inc(itp);
    }
    true
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// `ref_type Array::write(ArrayWriterBase&, bool deep, bool only_if_modified)`
/// (inline), with `only_if_modified == false`.
#[inline]
unsafe fn array_write(a: ArrayPtr, out: *mut u8, deep: bool) -> usize {
    if !deep || !a.has_refs() {
        crate::array::do_write_shallow(a.0, out)
    } else {
        crate::array::do_write_deep(a.0, out, (false) as u32)
    }
}

#[inline(always)]
unsafe fn writer_group(w: *const u8) -> *mut u8 {
    *fld::<*mut u8>(w, L::Group_TableWriter_m_group)
}

/// `ref_type Group::DefaultTableWriter::write_names(_impl::OutputStream&)`
#[export_name = "_ZN5realm5Group18DefaultTableWriter11write_namesERNS_5_impl12OutputStreamE"]
pub unsafe extern "C-unwind" fn default_table_writer_write_names(this: *mut u8, out: *mut u8) -> usize {
    array_write(table_names(writer_group(this)), out, true)
}

/// `ref_type Group::DefaultTableWriter::write_tables(_impl::OutputStream&)`
#[export_name = "_ZN5realm5Group18DefaultTableWriter12write_tablesERNS_5_impl12OutputStreamE"]
pub unsafe extern "C-unwind" fn default_table_writer_write_tables(this: *mut u8, out: *mut u8) -> usize {
    array_write(tables(writer_group(this)), out, true)
}

/// `Group::TableWriter::HistoryInfo` (24 bytes, returned through `ret`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HistoryInfo {
    r#ref: usize,
    r#type: i32,
    version: i32,
    sync_file_id: u64,
}
const _: () = assert!(core::mem::size_of::<HistoryInfo>() == L::Group_HistoryInfo_SIZE);

/// `HistoryInfo Group::DefaultTableWriter::write_history(_impl::OutputStream&)`
#[export_name = "_ZN5realm5Group18DefaultTableWriter13write_historyERNS_5_impl12OutputStreamE"]
pub unsafe extern "C-unwind" fn default_table_writer_write_history(ret: *mut u8, this: *mut u8, out: *mut u8) -> *mut u8 {
    let g = writer_group(this);
    let t = top(g);
    // GroupFriend::get_history_ref(*m_group)
    let history_ref = if t.is_attached() && t.size() > L::Group_s_hist_type_ndx {
        t.get_as_ref(L::Group_s_hist_ref_ndx)
    } else {
        0
    };
    let mut info = HistoryInfo::default();
    if history_ref != 0 {
        let mut version = 0u64;
        let mut history_type = 0i32;
        let mut history_schema_version = 0i32;
        {
            // GroupFriend::get_version_and_history_info(alloc, m_top.get_ref(), ...)
            let mut top2 = stack_array(alloc(g));
            let top2 = top2.ptr();
            let top_ref = t.r#ref();
            if top_ref != 0 {
                top2.init_from_ref(top_ref);
            }
            get_version_and_history_info(top2.0, &mut version, &mut history_type, &mut history_schema_version);
        }
        if *fld::<u8>(this, L::Group_DefaultTableWriter_m_should_write_history) == 0 || history_type == 0 {
            *(ret as *mut HistoryInfo) = info;
            return ret;
        }
        info.r#type = history_type;
        info.version = history_schema_version;
        let mut history = stack_array(alloc(g));
        let history = history.ptr();
        history.init_from_ref(history_ref);
        info.r#ref = array_write(history, out, true);
    }
    info.sync_file_id = get_sync_file_id(g);
    *(ret as *mut HistoryInfo) = info;
    ret
}

extern "C-unwind" {
    #[link_name = "_ZN5realm4util21round_up_to_page_sizeEm"]
    fn round_up_to_page_size(size: usize) -> usize;
    #[link_name = "_ZN5realm9SlabAllocD1Ev"]
    fn slab_alloc_d1(this: *mut u8);
}

/// `_impl::ShallowArrayDestroyGuard` / `DeepArrayDestroyGuard` that can be
/// disarmed in place (`reset(nullptr)` destroys now).
struct ArrayGuard {
    a: Option<ArrayPtr>,
    deep: bool,
}
impl ArrayGuard {
    unsafe fn destroy_now(&mut self) {
        if let Some(a) = self.a.take() {
            if self.deep {
                a.destroy_deep();
            } else {
                a.destroy();
            }
        }
    }
}
impl Drop for ArrayGuard {
    fn drop(&mut self) {
        unsafe { self.destroy_now() }
    }
}

/// A `SlabAlloc` on the Rust stack (constructed in place, destroyed on
/// scope exit or unwind).
#[repr(C, align(16))]
struct StackSlabAlloc {
    buf: [u8; L::SlabAlloc_SIZE],
    live: bool,
}
impl Drop for StackSlabAlloc {
    fn drop(&mut self) {
        if self.live {
            unsafe { slab_alloc_d1(self.buf.as_mut_ptr()) }
        }
    }
}

/// `static void Group::write(std::ostream&, int file_format_version,
/// TableWriter&, bool no_top_array, bool pad_for_encryption, uint_fast64_t
/// version_number)`
#[export_name = "_ZN5realm5Group5writeERSoiRNS0_11TableWriterEbbm"]
pub unsafe extern "C-unwind" fn write_stream(
    out: *mut u8,
    mut file_format_version: i32,
    table_writer: *mut u8,
    no_top_array: u32,
    pad_for_encryption: u32,
    version_number: u64,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let no_top_array: bool = no_top_array as u8 != 0;
    let pad_for_encryption: bool = pad_for_encryption as u8 != 0;
    // _impl::OutputStream out_2(out);
    let mut out_2: [usize; 3] = [
        (&raw const OUTPUT_STREAM_VTABLE).cast::<u8>().add(16) as usize,
        0,
        out as usize,
    ];
    let o2 = out_2.as_mut_ptr().cast::<u8>();

    let mut streaming_header = [0u8; L::SlabAlloc_Header_SIZE];
    if no_top_array {
        file_format_version = 0;
    } else if file_format_version == 0 {
        file_format_version = get_target_file_format_version_for_session(0, 0);
    }
    crate::alloc_slab::init_streaming_header(streaming_header.as_mut_ptr(), file_format_version);
    crate::output_stream::write(o2, streaming_header.as_ptr(), streaming_header.len());

    let mut top_ref: usize = 0;
    let mut final_file_size = L::SlabAlloc_Header_SIZE;
    if !no_top_array {
        let names_ref = vcall_writer(table_writer, L::TableWriter_write_names_VSLOT, o2);
        let tables_ref = vcall_writer(table_writer, L::TableWriter_write_tables_VSLOT, o2);
        let mut new_alloc = StackSlabAlloc { buf: [0; L::SlabAlloc_SIZE], live: false };
        let na = new_alloc.buf.as_mut_ptr();
        crate::alloc_slab::slab_alloc_c1(na);
        new_alloc.live = true;
        crate::alloc_slab::attach_empty(na);
        let mut top_arr = stack_array(na);
        let top_a = top_arr.ptr();
        top_a.create(TYPE_HAS_REFS, false);
        let mut dg_top = ArrayGuard { a: Some(top_a), deep: false };
        top_a.add(names_ref as i64);
        top_a.add(tables_ref as i64);
        top_a.add(0);

        let mut top_size: usize = 3;
        if version_number != 0 {
            let mut history_info = HistoryInfo::default();
            {
                let f: unsafe extern "C-unwind" fn(*mut HistoryInfo, *mut u8, *mut u8) -> *mut HistoryInfo =
                    core::mem::transmute(vfn(table_writer, L::TableWriter_write_history_VSLOT));
                f(&mut history_info, table_writer, o2);
            }
            let mut free_list = stack_array(na);
            let mut size_list = stack_array(na);
            let mut version_list = stack_array(na);
            let fl = free_list.ptr();
            let sl = size_list.ptr();
            let vl = version_list.ptr();
            fl.create(TYPE_NORMAL, false);
            let _dg_1 = ArrayGuard { a: Some(fl), deep: true };
            sl.create(TYPE_NORMAL, false);
            let _dg_2 = ArrayGuard { a: Some(sl), deep: true };
            vl.create(TYPE_NORMAL, false);
            let _dg_3 = ArrayGuard { a: Some(vl), deep: true };
            let free_list_ref = array_write(fl, o2, true);
            let size_list_ref = array_write(sl, o2, true);
            let version_list_ref = array_write(vl, o2, true);
            top_a.add(free_list_ref as i64);
            top_a.add(size_list_ref as i64);
            top_a.add(version_list_ref as i64);
            top_a.add(make_tagged(version_number));
            top_size = 7;

            if history_info.r#type != 0 {
                top_a.add(make_tagged(history_info.r#type as i64 as u64));
                top_a.add(history_info.r#ref as i64);
                top_a.add(make_tagged(history_info.version as i64 as u64));
                top_a.add(make_tagged(history_info.sync_file_id));
                top_size = L::Group_s_group_max_size;
            }
            // _dg_3, _dg_2, _dg_1 destroy the three lists here.
        }
        top_ref = *fld::<usize>(o2, L::OutputStream_m_next_ref);

        let max_top_byte_size = crate::abi::array::HEADER_SIZE + top_size * 8;
        let max_final_file_size = top_ref + max_top_byte_size;
        crate::array::ensure_minimum_width(top_a.0, make_tagged(max_final_file_size as u64));

        let top_byte_size = crate::array::get_byte_size(top_a.0);
        final_file_size = top_ref + top_byte_size;
        crate::array::set(top_a.0, 2, make_tagged(final_file_size as u64));

        array_write(top_a, o2, false);

        dg_top.destroy_now();
        drop(dg_top);
        new_alloc.destroy();
    }

    if pad_for_encryption {
        let unrounded_size = final_file_size + L::SlabAlloc_StreamingFooter_SIZE;
        let rounded_size = round_up_to_page_size(unrounded_size);
        if rounded_size != unrounded_size {
            let n = rounded_size - unrounded_size;
            let buffer = crate::cxx::operator_new_array(n);
            memset(buffer, 0, n);
            struct DelArr(*mut u8);
            impl Drop for DelArr {
                fn drop(&mut self) {
                    unsafe { operator_delete_array(self.0) }
                }
            }
            let buf = DelArr(buffer);
            crate::output_stream::write(o2, buffer, n);
            drop(buf);
        }
    }

    let footer: [u64; 2] = [top_ref as u64, L::SlabAlloc_footer_magic_cookie];
    crate::output_stream::write(o2, footer.as_ptr().cast(), 16);
}

extern "C" {
    #[link_name = "_ZTVN5realm5_impl12OutputStreamE"]
    static OUTPUT_STREAM_VTABLE: [usize; 0];
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
}

#[inline]
unsafe fn vcall_writer(w: *mut u8, slot: usize, out: *mut u8) -> usize {
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> usize = core::mem::transmute(vfn(w, slot));
    f(w, out)
}

/// `void Group::write(std::ostream&, bool pad_for_encryption, uint_fast64_t
/// version_number, TableWriter&) const`
#[export_name = "_ZNK5realm5Group5writeERSobmRNS0_11TableWriterE"]
pub unsafe extern "C-unwind" fn write_ostream_writer(this: *const u8, out: *mut u8, pad: u32, version_number: u64, writer: *mut u8) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let pad: bool = pad as u8 != 0;
    *fld::<*const u8>(writer, L::Group_TableWriter_m_group) = this; // writer.set_group(this)
    let no_top_array = !top(this).is_attached();
    write_stream(out, get_file_format_version(this), writer, (no_top_array) as u32, (pad) as u32, version_number);
}

/// `DefaultTableWriter table_writer(should_write_history)` on the Rust stack.
#[repr(C)]
struct StackDefaultTableWriter {
    vptr: *const u8,
    group: *const u8,
    should_write_history: u64,
}
const _: () = assert!(core::mem::size_of::<StackDefaultTableWriter>() == L::Group_DefaultTableWriter_SIZE);
impl StackDefaultTableWriter {
    unsafe fn new(should_write_history: bool) -> Self {
        StackDefaultTableWriter {
            vptr: (&raw const DEFAULT_TABLE_WRITER_VTABLE).cast::<u8>().add(16),
            group: ptr::null(),
            should_write_history: should_write_history as u64,
        }
    }
}

/// `void Group::write(std::ostream&, bool pad = false) const`
#[export_name = "_ZNK5realm5Group5writeERSob"]
pub unsafe extern "C-unwind" fn write_ostream(this: *const u8, out: *mut u8, pad: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let pad: bool = pad as u8 != 0;
    let mut w = StackDefaultTableWriter::new(true);
    write_ostream_writer(this, out, (pad) as u32, 0, (&raw mut w).cast());
}

// --- std::ostream / File::Streambuf / MemoryOutputStream on the Rust stack ----

extern "C-unwind" {
    #[link_name = "_ZNSt8ios_baseC2Ev"]
    fn ios_base_c2(this: *mut u8);
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE4initEPSt15basic_streambufIcS1_E"]
    fn basic_ios_init(this: *mut u8, sb: *mut u8);
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5clearESt12_Ios_Iostate"]
    fn ios_clear(ios: *mut u8, state: i32);
    #[link_name = "_ZNSt6localeC1Ev"]
    fn locale_c1(l: *mut u8);
    #[link_name = "_ZnamRKSt9nothrow_t"]
    fn operator_new_array_nothrow(n: usize, nt: *const u8) -> *mut u8;
}
extern "C" {
    #[link_name = "_ZTVSo"]
    static OSTREAM_VTABLE: [u8; 0];
    #[link_name = "_ZTVN5realm4util4File9StreambufE"]
    static FILE_STREAMBUF_VTABLE: [u8; 0];
    #[link_name = "_ZSt7nothrow"]
    static STD_NOTHROW: u8;
}

const SB_PBASE: usize = 32;
const SB_PPTR: usize = 40;
const SB_EPPTR: usize = 48;
const SB_LOCALE: usize = 56;
const IOS_TIE: usize = L::StdIosBase_SIZE;
const IOS_STREAMBUF: usize = L::StdIosBase_SIZE + 16;
const OSTREAM_IOS: usize = 8;

/// `basic_streambuf()` (inline): null area pointers, default locale.
unsafe fn streambuf_base_construct(sb: *mut u8) {
    *(sb as *mut *const u8) = (&raw const BASIC_STREAMBUF_VTABLE).cast::<u8>().add(16);
    memset(sb.add(8), 0, 48);
    locale_c1(sb.add(SB_LOCALE));
}

/// `std::ostream out(sb)` (inline constructor of the complete object).
unsafe fn ostream_construct(os: *mut u8, sb: *mut u8) {
    let ios = os.add(OSTREAM_IOS);
    ios_base_c2(ios);
    let vt = (&raw const OSTREAM_VTABLE).cast::<u8>();
    *(os as *mut *const u8) = vt.add(24);
    *(ios as *mut *const u8) = vt.add(64);
    *fld::<usize>(ios, IOS_TIE) = 0;
    *fld::<u16>(ios, L::BasicIos_M_fill) = 0;
    memset(ios.add(IOS_STREAMBUF), 0, 32);
    basic_ios_init(ios, sb);
}

/// `~ostream()` of the complete object.
unsafe fn ostream_destroy(os: *mut u8) {
    let ios = os.add(OSTREAM_IOS);
    *(os as *mut *const u8) = (&raw const OSTREAM_VTABLE).cast::<u8>().add(24);
    *(ios as *mut *const u8) = (&raw const BASIC_IOS_VTABLE).cast::<u8>().add(16);
    ios_base_d2(ios);
}

/// `File::Streambuf::flush()` (inline)
unsafe fn file_streambuf_flush(sb: *mut u8) {
    let pbase = *fld::<*mut u8>(sb, SB_PBASE);
    let n = (*fld::<*mut u8>(sb, SB_PPTR)).offset_from(pbase) as usize;
    if n > 0 {
        let file = *fld::<*mut u8>(sb, L::FileStreambuf_m_file);
        let pos = crate::file::get_file_pos(file);
        crate::file::file_write(file, pos, pbase, n);
        let buf = *fld::<*mut u8>(sb, L::FileStreambuf_m_buffer);
        *fld::<*mut u8>(sb, SB_PBASE) = buf;
        *fld::<*mut u8>(sb, SB_PPTR) = buf;
        crate::file::seek(file, pos + n as i64);
    }
}

/// `File::Streambuf` on the Rust stack; `~Streambuf()` on scope exit.
#[repr(C, align(16))]
struct StackFileStreambuf {
    buf: [u8; L::FileStreambuf_SIZE],
    live: bool,
}
impl StackFileStreambuf {
    /// `File::Streambuf(File*, size_t)` (inline)
    unsafe fn construct(&mut self, file: *mut u8, buffer_size: usize) {
        let sb = self.buf.as_mut_ptr();
        streambuf_base_construct(sb);
        *(sb as *mut *const u8) = (&raw const FILE_STREAMBUF_VTABLE).cast::<u8>().add(16);
        *fld::<*mut u8>(sb, L::FileStreambuf_m_file) = file;
        struct Undo(*mut u8);
        impl Drop for Undo {
            fn drop(&mut self) {
                unsafe {
                    *(self.0 as *mut *const u8) = (&raw const BASIC_STREAMBUF_VTABLE).cast::<u8>().add(16);
                    locale_d1(self.0.add(SB_LOCALE));
                }
            }
        }
        let undo = Undo(sb);
        let b = crate::cxx::operator_new_array(buffer_size);
        core::mem::forget(undo);
        *fld::<*mut u8>(sb, L::FileStreambuf_m_buffer) = b;
        *fld::<*mut u8>(sb, SB_PBASE) = b;
        *fld::<*mut u8>(sb, SB_PPTR) = b;
        *fld::<*mut u8>(sb, SB_EPPTR) = b.add(buffer_size);
        self.live = true;
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr()
    }
}
impl Drop for StackFileStreambuf {
    fn drop(&mut self) {
        if !self.live {
            return;
        }
        unsafe {
            let sb = self.buf.as_mut_ptr();
            *(sb as *mut *const u8) = (&raw const FILE_STREAMBUF_VTABLE).cast::<u8>().add(16);
            // try { if (m_file.is_attached()) flush(); } catch (...) {}
            let file = *fld::<*mut u8>(sb, L::FileStreambuf_m_file);
            if *fld::<i32>(file, L::File_m_fd) != -1 {
                crate::cxx::try_catch_all(|| file_streambuf_flush(sb));
            }
            let b = *fld::<*mut u8>(sb, L::FileStreambuf_m_buffer);
            if !b.is_null() {
                operator_delete_array(b);
            }
            *(sb as *mut *const u8) = (&raw const BASIC_STREAMBUF_VTABLE).cast::<u8>().add(16);
            locale_d1(sb.add(SB_LOCALE));
        }
    }
}

/// `std::ostream` on the Rust stack, destroyed on scope exit.
#[repr(C, align(16))]
struct StackOstream {
    buf: [u8; 8 + L::StdBasicIos_SIZE],
    live: bool,
}
impl Drop for StackOstream {
    fn drop(&mut self) {
        if self.live {
            unsafe { ostream_destroy(self.buf.as_mut_ptr()) }
        }
    }
}

/// `void Group::write(util::File&, const char* encryption_key, uint_fast64_t
/// version_number, TableWriter&) const`
#[export_name = "_ZNK5realm5Group5writeERNS_4util4FileEPKcmRNS0_11TableWriterE"]
pub unsafe extern "C-unwind" fn write_file(this: *const u8, file: *mut u8, encryption_key: *const u8, version_number: u64, writer: *mut u8) {
    crate::file::set_encryption_key(file, encryption_key);
    const UPPER_BOUND: usize = 64 * 1024 * 1024;
    let min_space = core::cmp::min(get_used_space(this) >> 8, UPPER_BOUND);
    let mut buffer_size = crate::file::page_size();
    while buffer_size < min_space {
        buffer_size <<= 1;
    }
    let mut streambuf = StackFileStreambuf { buf: [0; L::FileStreambuf_SIZE], live: false };
    streambuf.construct(file, buffer_size);
    let sb = streambuf.ptr();

    let mut out = StackOstream { buf: [0; 8 + L::StdBasicIos_SIZE], live: false };
    let os = out.buf.as_mut_ptr();
    ostream_construct(os, sb);
    out.live = true;
    // out.exceptions(failbit | badbit)
    let ios = os.add(OSTREAM_IOS);
    *fld::<i32>(ios, L::IosBase_M_exception) = 5;
    ios_clear(ios, *fld::<i32>(ios, L::IosBase_M_streambuf_state));

    write_ostream_writer(this, os, (!encryption_key.is_null()) as u32, version_number, writer);
    // streambuf.pubsync(): File::Streambuf::sync() → flush()
    file_streambuf_flush(sb);
    out.destroy();
    streambuf.destroy();
}

/// `void Group::write(const std::string& path, const char* encryption_key,
/// uint64_t version_number, bool write_history) const`
#[export_name = "_ZNK5realm5Group5writeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPKcmb"]
pub unsafe extern "C-unwind" fn write_path(this: *const u8, path: *const u8, encryption_key: *const u8, version_number: u64, write_history: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let write_history: bool = write_history as u8 != 0;
    let mut file = crate::cxx::CxxObj::<{ L::UtilFile_SIZE / 8 }>::new();
    crate::file::file_c1(file.ptr());
    unsafe fn file_dtor(p: *mut u8) {
        crate::file::file_d1(p)
    }
    file.constructed(file_dtor);
    let p = crate::serializer::s_bytes(path);
    crate::file::open_internal(file.ptr(), p.len(), p.as_ptr(), 1, 2, 0, ptr::null_mut());
    let mut w = StackDefaultTableWriter::new(write_history);
    write_file(this, file.ptr(), encryption_key, version_number, (&raw mut w).cast());
    file.destroy();
}

/// `BinaryData Group::write_to_mem() const`
#[export_name = "_ZNK5realm5Group12write_to_memEv"]
pub unsafe extern "C-unwind" fn write_to_mem(this: *const u8) -> StringData {
    let max_size = crate::alloc_slab::get_total_size(alloc(this));
    let buffer = operator_new_array_nothrow(max_size, &raw const STD_NOTHROW);
    if buffer.is_null() {
        use crate::exceptions::Exception as C;
        unsafe extern "C" fn d1(p: *mut u8) {
            C::d1(p)
        }
        let pe = PendingException::new(L::Exception_SIZE);
        let msg: &[u8] = b"Could not allocate memory while dumping to memory";
        crate::exceptions::exception_c1(pe.ptr(), crate::error_codes::code::OutOfMemory, msg.len(), msg.as_ptr());
        pe.throw(C::TI.as_ptr().cast(), d1);
    }
    // std::unique_ptr<char[]>: freed if writing throws.
    struct Owned(*mut u8);
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe { operator_delete_array(self.0) }
        }
    }
    let owned = Owned(buffer);

    // MemoryOutputStream out; (in place: ostream vptr, streambuf, basic_ios)
    let mut mos = [0u64; L::MemoryOutputStream_SIZE / 8];
    let os = mos.as_mut_ptr().cast::<u8>();
    let sb = os.add(8);
    let ios = os.add(8 + L::MemoryOutputStreambuf_SIZE);
    ios_base_c2(ios);
    *fld::<u16>(ios, L::BasicIos_M_fill) = 0;
    *fld::<usize>(ios, IOS_TIE) = 0;
    let cv = (&raw const MOS_CTV).cast::<u8>();
    *(os as *mut *const u8) = cv.add(24);
    *(ios as *mut *const u8) = cv.add(64);
    memset(ios.add(IOS_STREAMBUF), 0, 32);
    basic_ios_init(ios, sb);
    struct MosGuard(*mut u8);
    impl Drop for MosGuard {
        fn drop(&mut self) {
            unsafe { mos_destroy(self.0) }
        }
    }
    let vt = (&raw const MOS_VTABLE).cast::<u8>();
    *(os as *mut *const u8) = vt.add(24);
    *(ios as *mut *const u8) = vt.add(64);
    streambuf_base_construct(sb);
    *(sb as *mut *const u8) = (&raw const MOSB_VTABLE).cast::<u8>().add(16);
    let guard = MosGuard(os);
    // out.set_buffer(buffer, buffer + max_size)
    *fld::<*mut u8>(sb, SB_PBASE) = buffer;
    *fld::<*mut u8>(sb, SB_PPTR) = buffer;
    *fld::<*mut u8>(sb, SB_EPPTR) = buffer.add(max_size);
    ios_clear(ios, 0);

    write_ostream(this, os, (false) as u32);
    let buffer_size = (*fld::<*mut u8>(sb, SB_PPTR)).offset_from(*fld::<*mut u8>(sb, SB_PBASE)) as usize;
    drop(guard);
    core::mem::forget(owned);
    StringData { data: buffer, size: buffer_size }
}

extern "C" {
    #[link_name = "_ZTVN5realm4util21MemoryOutputStreambufE"]
    static MOSB_VTABLE: [u8; 0];
}

// ---------------------------------------------------------------------------
// advance_transact: the inline `_impl::TransactLogParser::parse<TransactAdvancer>`
// ---------------------------------------------------------------------------

/// `Table::max_string_size` (`0xFFFFF8 - Array::header_size - 1`).
const TABLE_MAX_STRING_SIZE: usize = 0xFFFFF8 - 8 - 1;

/// The stack `_impl::TransactLogParser`. Its heap use mirrors the C++ one:
/// `util::Buffer<char>{1024}` (`new char[1024]`, freed by `delete[]`) and the
/// `std::string m_string_buffer`, which only allocates when a skipped
/// dictionary key spans two input blocks.
pub(crate) struct TlParser {
    input_buffer: *mut u8,
    input: *mut u8,
    begin: *const u8,
    end: *const u8,
    string_buffer: [u64; 4],
}

impl Drop for TlParser {
    fn drop(&mut self) {
        // ~std::string, then ~Buffer (reverse declaration order).
        unsafe {
            crate::unicode::std_string_dispose(self.string_buffer.as_mut_ptr().cast());
            if !self.input_buffer.is_null() {
                operator_delete_array(self.input_buffer);
            }
        }
    }
}

impl TlParser {
    pub(crate) unsafe fn error(&self) -> ! {
        crate::transact_log::parser_error((self as *const Self).cast())
    }

    /// `next_input_buffer()`: `m_input->next_block()` (vtable slot 0).
    pub(crate) unsafe fn next_input_buffer(&mut self) -> bool {
        let f: unsafe extern "C-unwind" fn(*mut u8) -> Span = core::mem::transmute(vfn(self.input, 0));
        let s = f(self.input);
        self.begin = s.data;
        self.end = s.data.add(s.size);
        self.begin != self.end
    }

    pub(crate) unsafe fn has_next(&mut self) -> bool {
        self.begin != self.end || self.next_input_buffer()
    }

    pub(crate) unsafe fn read_char(&mut self) -> Option<u8> {
        if self.begin == self.end && !self.next_input_buffer() {
            return None;
        }
        let c = *self.begin;
        self.begin = self.begin.add(1);
        Some(c)
    }

    /// `read_int<T>()` for a T of `bits` bits. The value comes back in T's
    /// representation (sign-extended for signed T).
    unsafe fn read_int(&mut self, bits: u32, signed: bool) -> u64 {
        let digits = if signed { bits - 1 } else { bits };
        let max_bytes = (digits + 7) / 7;
        let mask: u64 = if bits == 64 { !0 } else { (1u64 << bits) - 1 };
        let tmax: u64 = if signed { mask >> 1 } else { mask };
        let mut value: u64 = 0;
        let mut part: u64 = 0;
        let mut i = 0u32;
        while i <= max_bytes {
            let c = match self.read_char() {
                Some(c) => c,
                None => self.error(),
            };
            part = c as u64;
            if part & 0x80 == 0 {
                let p = part & 0x3F;
                if (tmax >> (i * 7)) < p {
                    self.error();
                }
                value |= p << (i * 7);
                break;
            }
            if i == max_bytes - 1 {
                self.error();
            }
            value |= ((part & 0x7F) << (i * 7)) & mask;
            i += 1;
        }
        if part & 0x40 != 0 {
            value = value.wrapping_neg() & mask;
            // int_subtract_with_overflow_detect(value, 1)
            let min = if signed { 1u64 << (bits - 1) } else { 0 };
            if value == min {
                self.error();
            }
            value = value.wrapping_sub(1) & mask;
        }
        if signed && bits < 64 && value & (1u64 << (bits - 1)) != 0 {
            value |= !mask;
        }
        value
    }

    pub(crate) unsafe fn read_i64(&mut self) -> u64 {
        self.read_int(64, true)
    }
    pub(crate) unsafe fn read_u64(&mut self) -> u64 {
        self.read_int(64, false)
    }
    pub(crate) unsafe fn read_u32(&mut self) -> u64 {
        self.read_int(32, false)
    }
    pub(crate) unsafe fn read_i32(&mut self) -> u64 {
        self.read_int(32, true)
    }

    /// `read_string(m_string_buffer)`: the key is skipped, only the heap use
    /// of `read_buffer` matters.
    pub(crate) unsafe fn skip_string(&mut self) {
        let size = self.read_u64() as usize;
        if size > TABLE_MAX_STRING_SIZE {
            self.error();
        }
        let avail = self.end.offset_from(self.begin) as usize;
        if avail >= size {
            self.begin = self.begin.add(size);
            return;
        }
        // buf.clear(); buf.resize(size);
        let s: *mut u8 = self.string_buffer.as_mut_ptr().cast();
        let local = s.add(L::StdString_local_buf);
        let mut p = *(s.add(L::StdString_ptr) as *const *mut u8);
        let cap = if p == local {
            L::StdString_local_capacity
        } else {
            *(s.add(L::StdString_heap_capacity) as *const usize)
        };
        *(s.add(L::StdString_len) as *mut usize) = 0;
        *p = 0;
        if size > cap {
            let new_cap = if size < 2 * cap { 2 * cap } else { size };
            let np = operator_new(new_cap + 1);
            crate::unicode::std_string_dispose(s);
            *(s.add(L::StdString_ptr) as *mut *mut u8) = np;
            *(s.add(L::StdString_heap_capacity) as *mut usize) = new_cap;
            p = np;
        }
        core::ptr::write_bytes(p, 0, size + 1);
        *(s.add(L::StdString_len) as *mut usize) = size;
        // read_bytes(buf.data(), size)
        let mut data = p;
        let mut size = size;
        loop {
            let avail = self.end.offset_from(self.begin) as usize;
            if size <= avail {
                break;
            }
            core::ptr::copy_nonoverlapping(self.begin, data, avail);
            if !self.next_input_buffer() {
                self.error();
            }
            data = data.add(avail);
            size -= avail;
        }
        core::ptr::copy_nonoverlapping(self.begin, data, size);
        self.begin = self.begin.add(size);
    }

    /// `StablePath path; path.push_back(StableIndex(col_key, 0));` then
    /// `nesting_level` `emplace_back`s: a `std::vector<StableIndex>` (8-byte
    /// elements) growing by doubling, freed by a sized delete.
    unsafe fn read_path(&mut self, nesting_level: usize) {
        struct Path {
            begin: *mut u64,
            len: usize,
            cap: usize,
        }
        impl Drop for Path {
            fn drop(&mut self) {
                if !self.begin.is_null() {
                    unsafe { operator_delete(self.begin.cast(), self.cap * 8) }
                }
            }
        }
        impl Path {
            unsafe fn push(&mut self, v: u64) {
                if self.len == self.cap {
                    let new_cap = if self.len == 0 { 1 } else { 2 * self.len };
                    let nb = operator_new(new_cap * 8) as *mut u64;
                    if self.len != 0 {
                        core::ptr::copy_nonoverlapping(self.begin, nb, self.len);
                    }
                    if !self.begin.is_null() {
                        operator_delete(self.begin.cast(), self.cap * 8);
                    }
                    self.begin = nb;
                    self.cap = new_cap;
                }
                *self.begin.add(self.len) = v;
                self.len += 1;
            }
        }
        let mut path = Path { begin: core::ptr::null_mut(), len: 0, cap: 0 };
        path.push(0);
        for _ in 0..nesting_level {
            let ndx = self.read_i64();
            path.push(ndx);
        }
        // handler.select_collection(...) returns true; ~StablePath
    }

    /// `parse_one(TransactAdvancer&)`. Returns true for a schema change.
    unsafe fn parse_one(&mut self) -> bool {
        let instr = match self.read_char() {
            Some(c) => c,
            None => self.error(),
        };
        match instr {
            // instr_Set
            13 => {
                self.read_i64();
                self.read_i64();
            }
            // instr_CreateObject, instr_RemoveObject
            11 | 12 => {
                self.read_i64();
            }
            // instr_SelectTable
            10 => {
                self.read_i32(); // levels (asserted 0 in debug builds only)
                self.read_u32();
            }
            // CollectionSet, SetInsert/CollectionInsert, SetErase/CollectionErase,
            // SetClear/DictionaryClear/CollectionClear
            32 | 40 | 31 | 41 | 35 | 42 | 44 | 36 => {
                self.read_u64();
            }
            // instr_CollectionMove
            33 => {
                self.read_u64();
                self.read_u64();
            }
            // DictionaryInsert/Set/Erase
            37 | 38 | 39 => {
                self.read_i32();
                self.skip_string();
                self.read_u64();
            }
            // SelectCollection / SelectCollectionByPath
            30 | 45 => {
                self.read_i64();
                self.read_i64();
                let nesting = if instr == 45 { self.read_u32() as usize } else { 0 };
                self.read_path(nesting);
            }
            // InsertColumn, EraseColumn, RenameColumn
            20 | 21 | 22 => {
                self.read_i64();
                return true;
            }
            // InsertGroupLevelTable, EraseGroupLevelTable, RenameGroupLevelTable
            1 | 2 | 3 => {
                self.read_u32();
                return true;
            }
            // instr_TypedLinkChange
            43 => {
                self.read_i64();
                self.read_u32();
            }
            _ => self.error(),
        }
        false
    }
}

#[repr(C)]
struct Span {
    data: *const u8,
    size: usize,
}

/// `void Group::advance_transact(ref_type new_top_ref, util::InputStream*, bool writable)`
#[export_name = "_ZN5realm5Group16advance_transactEmPNS_4util11InputStreamEb"]
pub unsafe extern "C-unwind" fn advance_transact(this: *mut u8, new_top_ref: usize, input: *mut u8, writable: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let writable: bool = writable as u8 != 0;
    let handler = fld::<*mut u8>(this, L::Group_m_schema_change_handler);
    let mut schema_changed = false;
    if !input.is_null() && !(*handler).is_null() {
        let buf = crate::cxx::operator_new_array(1024);
        core::ptr::write_bytes(buf, 0, 1024);
        let mut parser = TlParser {
            input_buffer: buf,
            input,
            begin: core::ptr::null(),
            end: core::ptr::null(),
            string_buffer: [0u64; 4],
        };
        {
            let s: *mut u8 = parser.string_buffer.as_mut_ptr().cast();
            let local = s.add(L::StdString_local_buf);
            *local = 0;
            *(s.add(L::StdString_ptr) as *mut *mut u8) = local;
            *(s.add(L::StdString_len) as *mut usize) = 0;
        }
        while parser.has_next() {
            if parser.parse_one() {
                schema_changed = true;
            }
        }
        parser.destroy();
    }
    top(this).detach(); // soft detach
    group_attach(this, new_top_ref, (writable) as u32, (false) as u32, usize::MAX, u64::MAX);
    refresh_dirty_accessors(this);
    if schema_changed {
        // send_schema_change_notification(): `if (m_schema_change_handler) m_schema_change_handler();`
        let h = *handler;
        if !h.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(h, 16));
            f(h);
        }
    }
}

// ---------------------------------------------------------------------------
// get_primary_key_columns_from_pk_table
// ---------------------------------------------------------------------------

extern "C-unwind" {
    #[link_name = "_ZNK5realm5Table5beginEv"]
    fn table_begin(ret: *mut u8, t: *const u8);
    #[link_name = "_ZNK5realm5Table3endEv"]
    fn table_end(ret: *mut u8, t: *const u8);
    #[link_name = "_ZNK5realm11ClusterTree8IteratorptEv"]
    fn ct_iterator_arrow(it: *const u8) -> *const u8;
    #[link_name = "_ZN5realm11ClusterTree8IteratorppEv"]
    fn ct_iterator_inc(it: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm7ClusterD1Ev"]
    fn cluster_d1(c: *mut u8);
    #[link_name = "_ZNK5realm3Obj3getINS_10StringDataEEET_NS_6ColKeyE"]
    fn obj_get_string(obj: *const u8, col: i64) -> StringData;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
}

/// `Table::get_column_key(StringData name)` (inline): spec name lookup, then
/// `spec_ndx2colkey`. `ColKey()` is `0x7fffffffffffffff`.
unsafe fn table_get_column_key(t: *const u8, name: StringData) -> i64 {
    let names = t.add(L::Table_m_spec + L::Spec_m_names);
    let spec_ndx = ass_find_first(names, name, 0, usize::MAX);
    if spec_ndx == usize::MAX {
        return i64::MAX;
    }
    let s2l = *(t.add(L::Table_m_spec_ndx2leaf_ndx) as *const *const u32);
    let leaf = *s2l.add(spec_ndx) as usize;
    let l2c = *(t.add(L::Table_m_leaf_ndx2colkey) as *const *const i64);
    *l2c.add(leaf)
}

/// A stack `ClusterTree::Iterator`; its destructor only runs `~Cluster` on
/// `m_leaf` (the other members are trivially destructible).
struct StackCtIterator {
    buf: [u64; L::ClusterTreeIterator_SIZE / 8],
    live: bool,
}
impl StackCtIterator {
    fn new() -> Self {
        StackCtIterator { buf: [0; L::ClusterTreeIterator_SIZE / 8], live: false }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    unsafe fn key(&mut self) -> i64 {
        *(self.ptr().add(L::ClusterTreeIterator_m_key) as *const i64)
    }
}
impl Drop for StackCtIterator {
    fn drop(&mut self) {
        if self.live {
            unsafe { cluster_d1(self.ptr().add(L::ClusterTreeIterator_m_leaf)) }
        }
    }
}

/// A local `std::string` (32 bytes) destroyed on scope exit.
struct LocalString([u64; 4]);
impl LocalString {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    unsafe fn data(&mut self) -> *mut u8 {
        *(self.ptr().add(L::StdString_ptr) as *const *mut u8)
    }
    unsafe fn len(&mut self) -> usize {
        *(self.ptr().add(L::StdString_len) as *const usize)
    }
}
impl Drop for LocalString {
    fn drop(&mut self) {
        unsafe { crate::unicode::std_string_dispose(self.ptr()) }
    }
}

/// `std::map<TableRef, ColKey>` node: header (32) + key (16) + value (8).
const PK_MAP_NODE_SIZE: usize = 0x38;

/// `_Rb_tree::_M_erase(root)` for the `std::map<TableRef, ColKey>`.
unsafe fn pk_map_erase(mut x: *mut u8) {
    while !x.is_null() {
        pk_map_erase(*(x.add(L::RbNode_right) as *const *mut u8));
        let y = *(x.add(L::RbNode_left) as *const *mut u8);
        operator_delete(x, PK_MAP_NODE_SIZE);
        x = y;
    }
}

/// `std::map<TableRef, ColKey> Group::get_primary_key_columns_from_pk_table(TableRef)`
#[export_name = "_ZN5realm5Group37get_primary_key_columns_from_pk_tableENS_8TableRefE"]
pub unsafe extern "C-unwind" fn get_primary_key_columns_from_pk_table(
    ret: *mut u8,
    this: *mut u8,
    pk_table_ptr: *mut u8,
    pk_table_version: u64,
) -> *mut u8 {
    let pk_table = TableRef { m_table: pk_table_ptr, m_instance_version: pk_table_version };
    // std::map<TableRef, ColKey> ret;
    let header = ret.add(L::RbTree_header);
    *(header.add(L::RbNode_color) as *mut i32) = L::RbNode_red;
    *(header.add(L::RbNode_parent) as *mut *mut u8) = core::ptr::null_mut();
    *(header.add(L::RbNode_left) as *mut *mut u8) = header;
    *(header.add(L::RbNode_right) as *mut *mut u8) = header;
    *(ret.add(L::RbTree_node_count) as *mut usize) = 0;
    struct MapGuard(*mut u8);
    impl Drop for MapGuard {
        fn drop(&mut self) {
            unsafe { pk_map_erase(*(self.0.add(L::RbTree_header + L::RbNode_parent) as *const *mut u8)) }
        }
    }
    let map_guard = MapGuard(ret);

    let t = table_ref_arrow(&pk_table);
    let col_table = table_get_column_key(t, StringData { data: b"pk_table".as_ptr(), size: 8 });
    let t = table_ref_arrow(&pk_table);
    let col_prop = table_get_column_key(t, StringData { data: b"pk_property".as_ptr(), size: 11 });
    let table = table_ref_deref(&pk_table);
    let mut it = StackCtIterator::new();
    table_begin(it.ptr(), table);
    it.live = true;
    let mut end = StackCtIterator::new();
    table_end(end.ptr(), table);
    end.live = true;
    let end_key = end.key();
    while it.key() != end_key {
        // auto pk_obj = *it;  (Obj is trivially copyable)
        let mut pk_obj = [0u64; L::Obj_SIZE / 8];
        core::ptr::copy_nonoverlapping(ct_iterator_arrow(it.ptr()), pk_obj.as_mut_ptr().cast::<u8>(), L::Obj_SIZE);
        let obj: *const u8 = pk_obj.as_ptr().cast();
        let object_type = obj_get_string(obj, col_table);
        // std::string(g_class_name_prefix) + std::string(object_type): the
        // rhs is built first; with the SSO "class_" as lhs, operator+ appends
        // to the lhs (the rhs's exact capacity never fits the sum).
        let mut rhs = LocalString([0; 4]);
        std_string_reset_local(rhs.ptr());
        if object_type.data.is_null() && object_type.size != 0 {
            throw_logic_error_null_string();
        }
        crate::unicode::std_string_from_bytes(rhs.ptr(), core::slice::from_raw_parts(non_null(object_type.data), object_type.size));
        let mut name = LocalString([0; 4]);
        std_string_reset_local(name.ptr());
        let total = 6 + object_type.size;
        let p = if total <= L::StdString_local_capacity {
            name.ptr().add(L::StdString_local_buf)
        } else {
            let cap = if total < 2 * L::StdString_local_capacity { 2 * L::StdString_local_capacity } else { total };
            let p = operator_new(cap + 1);
            *(name.ptr().add(L::StdString_heap_capacity) as *mut usize) = cap;
            p
        };
        core::ptr::copy_nonoverlapping(b"class_".as_ptr(), p, 6);
        core::ptr::copy_nonoverlapping(rhs.data(), p.add(6), object_type.size);
        *p.add(total) = 0;
        *(name.ptr().add(L::StdString_ptr) as *mut *mut u8) = p;
        *(name.ptr().add(L::StdString_len) as *mut usize) = total;
        rhs.destroy();

        // auto table = get_table(name);
        check_attached(this);
        let tp = do_get_table_by_name(this, name.data(), name.len());
        let table_ref = if tp.is_null() {
            TableRef { m_table: core::ptr::null_mut(), m_instance_version: 0 }
        } else {
            table_ref_of(tp)
        };
        let pk_col_name = obj_get_string(obj, col_prop);
        let pk_col = table_get_column_key(table_ref_arrow(&table_ref), pk_col_name);

        // ret.emplace(table, pk_col): lower_bound, then emplace_hint.
        let k_less = |n: *mut u8| -> bool {
            let nk = *(n.add(L::RbNode_value) as *const *mut u8);
            let nv = *(n.add(L::RbNode_value + 8) as *const u64);
            (table_ref.m_table as usize, table_ref.m_instance_version) < (nk as usize, nv)
        };
        let node_less = |n: *mut u8| -> bool {
            let nk = *(n.add(L::RbNode_value) as *const *mut u8);
            let nv = *(n.add(L::RbNode_value + 8) as *const u64);
            (nk as usize, nv) < (table_ref.m_table as usize, table_ref.m_instance_version)
        };
        let mut x = *(header.add(L::RbNode_parent) as *const *mut u8);
        let mut y = header;
        while !x.is_null() {
            if !node_less(x) {
                y = x;
                x = *(x.add(L::RbNode_left) as *const *mut u8);
            } else {
                x = *(x.add(L::RbNode_right) as *const *mut u8);
            }
        }
        if y == header || k_less(y) {
            let z = operator_new(PK_MAP_NODE_SIZE);
            *(z.add(L::RbNode_value) as *mut *mut u8) = table_ref.m_table;
            *(z.add(L::RbNode_value + 8) as *mut u64) = table_ref.m_instance_version;
            *(z.add(L::RbNode_value + 16) as *mut i64) = pk_col;
            // The unique slot of a new key (same as the hint position).
            let mut x = *(header.add(L::RbNode_parent) as *const *mut u8);
            let mut p = header;
            let mut left = true;
            while !x.is_null() {
                p = x;
                left = k_less(x);
                x = *(x.add(if left { L::RbNode_left } else { L::RbNode_right }) as *const *mut u8);
            }
            rb_insert_and_rebalance(p == header || left, z, p, header);
            *(ret.add(L::RbTree_node_count) as *mut usize) += 1;
        }
        name.destroy();
        ct_iterator_inc(it.ptr());
    }
    end.destroy();
    it.destroy();
    core::mem::forget(map_guard);
    ret
}

#[inline]
fn non_null(p: *const u8) -> *const u8 {
    if p.is_null() {
        core::ptr::NonNull::<u8>::dangling().as_ptr()
    } else {
        p
    }
}

/// `std::string(nullptr, n)` with `n != 0`: libstdc++ throws
/// `std::logic_error("basic_string: construction from null is not valid")`.
#[cold]
unsafe fn throw_logic_error_null_string() -> ! {
    extern "C-unwind" {
        #[link_name = "_ZSt19__throw_logic_errorPKc"]
        fn throw_logic_error(msg: *const u8) -> !;
    }
    throw_logic_error(b"basic_string: construction from null is not valid\0".as_ptr())
}

// Ending a C++ object's life early, in place. `drop(x)` would first MOVE the
// value into `drop`'s argument, breaking self-pointers (SSO strings,
// `ios_base::_M_word`, File paths...), so these run the destructor where the
// object lives and mark it dead for the scope-exit `Drop`.
impl StackSlabAlloc {
    fn destroy(&mut self) {
        unsafe { core::ptr::drop_in_place(self) };
        self.live = false;
    }
}
impl StackFileStreambuf {
    fn destroy(&mut self) {
        unsafe { core::ptr::drop_in_place(self) };
        self.live = false;
    }
}
impl StackOstream {
    fn destroy(&mut self) {
        unsafe { core::ptr::drop_in_place(self) };
        self.live = false;
    }
}
impl StackCtIterator {
    fn destroy(&mut self) {
        unsafe { core::ptr::drop_in_place(self) };
        self.live = false;
    }
}
/// Reset a disposed `std::string` to the empty SSO state (no allocation).
unsafe fn std_string_reset_local(s: *mut u8) {
    let local = s.add(L::StdString_local_buf);
    *local = 0;
    *(s.add(L::StdString_ptr) as *mut *mut u8) = local;
    *(s.add(L::StdString_len) as *mut usize) = 0;
}
impl LocalString {
    fn destroy(&mut self) {
        unsafe {
            core::ptr::drop_in_place(self);
            std_string_reset_local(self.ptr());
        }
    }
}
impl TlParser {
    /// `TransactLogParser()` then `parse(in, ...)`'s setup, in place: the
    /// 1024-byte input buffer (`new char[1024]`, value-initialized), an empty
    /// `m_string_buffer`, and `m_input = &in` with no block read yet. The
    /// parser must not move afterwards (the string's SSO pointer).
    pub(crate) unsafe fn init(p: *mut TlParser, input: *mut u8) {
        let buf = crate::cxx::operator_new_array(1024);
        core::ptr::write_bytes(buf, 0, 1024);
        p.write(TlParser { input_buffer: buf, input, begin: core::ptr::null(), end: core::ptr::null(), string_buffer: [0u64; 4] });
        std_string_reset_local((*p).string_buffer.as_mut_ptr().cast());
    }
    pub(crate) fn destroy(&mut self) {
        unsafe {
            core::ptr::drop_in_place(self);
            std_string_reset_local(self.string_buffer.as_mut_ptr().cast());
        }
        self.input_buffer = core::ptr::null_mut();
    }
}

/// `load_atomic(m_table_accessors[ndx], std::memory_order_acquire)`: the
/// lock-free readers of an accessor slot.
#[inline]
unsafe fn acc_load(g: *const u8, ndx: usize) -> *mut u8 {
    let slot = v_start::<*mut u8>(accessors(g)).add(ndx);
    (*(slot as *const core::sync::atomic::AtomicPtr<u8>)).load(core::sync::atomic::Ordering::Acquire)
}

/// `store_atomic(m_table_accessors[ndx], t, std::memory_order_release)`:
/// publishes an initialised accessor to the lock-free readers.
#[inline]
unsafe fn acc_store(g: *const u8, ndx: usize, t: *mut u8) {
    let slot = v_start::<*mut u8>(accessors(g)).add(ndx);
    (*(slot as *const core::sync::atomic::AtomicPtr<u8>)).store(t, core::sync::atomic::Ordering::Release)
}
