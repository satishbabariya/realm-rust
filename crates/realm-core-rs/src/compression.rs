//! Port of `upstream/src/realm/util/compression.cpp` (Linux build: no
//! `REALM_USE_LIBCOMPRESSION`, so only the zlib and "none" algorithms).
//!
//! What lives here:
//! - the `realm::util::compression::error` category (anonymous
//!   `ErrorCategoryImpl`, constant-initialized `g_error_category`; its
//!   `.init_array` atexit registration is not mirrored, as in unit 64),
//! - `compress` / `decompress` (both overloads) / `compress_bound`,
//!   `allocate_and_compress`, `allocate_and_compress_nonportable` (both),
//!   `decompress_nonportable`, `decompress_nonportable_input_stream`,
//!   `get_uncompressed_size_from_header`,
//! - every comdat whose only definer is compression.o: the
//!   `CompressMemoryArena` vtable / typeinfo / members, the `Alloc` and
//!   `InputStream` typeinfo, and `SimpleInputStream::next_block` / D0-D2,
//! - the module-local `DecompressInputStreamNone` / `DecompressInputStreamZlib`
//!   classes (vtables, typeinfo with GCC's leading `*`, members).
//!
//! `REALM_ASSERT` is compiled out in this build; the two `REALM_UNREACHABLE`s
//! (lines 86 and 474) terminate. Errors are returned as `std::error_code`
//! (value in RAX, category in RDX); success is `std::error_code{}`, whose
//! category is `std::system_category()`.
//!
//! Heap fidelity: `CompressMemoryArena::resize` is `new char[n]()` then
//! `delete[]` of the old buffer; `AppendBuffer<char>::resize` grows by 1.5
//! (`Buffer<char>::reserve`); `std::vector<char>::resize` is libstdc++'s
//! `_M_default_append` (`len = size + max(size, n)`); `std::system_error` is
//! built as GCC 13's inline constructor builds it.

use crate::abi::layout as L;
use crate::cxx::{operator_new, operator_new_array, PendingException, StdStringObj};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::cell::UnsafeCell;

const _: () = assert!(
    L::CompressMemoryArena_SIZE == 32
        && L::CompressMemoryArena_m_size == 8
        && L::CompressMemoryArena_m_offset == 16
        && L::CompressMemoryArena_m_buffer == 24
        && L::SimpleInputStream_SIZE == 24
        && L::SimpleInputStream_m_data == 8
        && L::ZStream_SIZE == 112
        && L::ZStream_msg == 48
        && L::ZStream_opaque == 80
        && L::ZStream_adler == 96
        && L::AppendBufferChar_m_buffer == 0
        && L::AppendBufferChar_m_size == 16
        && L::UtilBufferChar_m_data == 0
        && L::UtilBufferChar_m_size == 8
        && L::StdVectorChar_SIZE == 24
        && L::StdVector_start == 0
        && L::StdVector_finish == 8
        && L::StdVector_end_of_storage == 16
        && L::StdSystemError_SIZE == 32
        && L::StdSystemError_code == 16
);

// --- externs ---------------------------------------------------------------

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

type AllocFn = unsafe extern "C" fn(*mut u8, u32, u32) -> *mut u8;
type FreeFn = unsafe extern "C" fn(*mut u8, *mut u8);

/// `z_stream` (zlib 1.3, LP64).
#[repr(C)]
struct ZStream {
    next_in: *const u8,
    avail_in: u32,
    total_in: u64,
    next_out: *mut u8,
    avail_out: u32,
    total_out: u64,
    msg: *const u8,
    state: *mut u8,
    zalloc: Option<AllocFn>,
    zfree: Option<FreeFn>,
    opaque: *mut u8,
    data_type: i32,
    adler: u64,
    reserved: u64,
}
const _: () = assert!(core::mem::size_of::<ZStream>() == L::ZStream_SIZE);

impl ZStream {
    fn zeroed() -> Self {
        // `z_stream strm = {}`
        unsafe { core::mem::zeroed() }
    }
}

const Z_NO_FLUSH: i32 = 0;
const Z_SYNC_FLUSH: i32 = 2;
const Z_FINISH: i32 = 4;
const Z_OK: i32 = 0;
const Z_STREAM_END: i32 = 1;
const Z_NEED_DICT: i32 = 2;
const Z_DATA_ERROR: i32 = -3;
const Z_MEM_ERROR: i32 = -4;
const Z_BUF_ERROR: i32 = -5;

/// `ZLIB_VERSION` of the zlib.h the oracle object was compiled against
/// (`.LC1` in compression.o).
const ZLIB_VERSION: &[u8] = b"1.3\0";

extern "C" {
    fn deflateInit_(strm: *mut ZStream, level: i32, version: *const u8, stream_size: i32) -> i32;
    fn deflate(strm: *mut ZStream, flush: i32) -> i32;
    fn deflateEnd(strm: *mut ZStream) -> i32;
    fn inflateInit_(strm: *mut ZStream, version: *const u8, stream_size: i32) -> i32;
    fn inflate(strm: *mut ZStream, flush: i32) -> i32;
    fn inflateEnd(strm: *mut ZStream) -> i32;
    fn strlen(s: *const u8) -> usize;

    #[link_name = "_ZNSt3_V215system_categoryEv"]
    fn system_category() -> *const *const usize;
    #[link_name = "_ZNSt3_V214error_categoryD2Ev"]
    fn error_category_d2(this: *mut u8);
    #[link_name = "_ZNKSt3_V214error_category10_M_messageB5cxx11Ei"]
    fn error_category_m_message();
    #[link_name = "_ZNKSt3_V214error_category23default_error_conditionEi"]
    fn error_category_default_error_condition();
    #[link_name = "_ZNKSt3_V214error_category10equivalentEiRKSt15error_condition"]
    fn error_category_equivalent_condition();
    #[link_name = "_ZNKSt3_V214error_category10equivalentERKSt10error_codei"]
    fn error_category_equivalent_code();
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);

    #[link_name = "_ZTINSt3_V214error_categoryE"]
    static TYPEINFO_ERROR_CATEGORY: u8;
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt12system_error"]
    static VTABLE_STD_SYSTEM_ERROR: [*const u8; 0];
    #[link_name = "_ZTISt12system_error"]
    static TYPEINFO_STD_SYSTEM_ERROR: u8;
}
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_ctor(this: *mut u8, what: *const u8);
    #[link_name = "_ZNSt12system_errorD1Ev"]
    fn std_system_error_d1(this: *mut u8);
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(msg: *const u8) -> !;
}

unsafe extern "C" fn d_std_system_error(p: *mut u8) {
    std_system_error_d1(p)
}

const COMPRESSION_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/compression.cpp\0");

/// `REALM_UNREACHABLE()` at `line`.
#[cold]
unsafe fn unreachable(line: i64) -> ! {
    let mut empty = [0usize; 2];
    util_terminate(b"Unreachable code\0".as_ptr(), COMPRESSION_CPP.as_ptr(), line, &mut empty)
}

// --- Span / InputStream ------------------------------------------------------

/// `Span<const char>` / `Span<char>`: returned in RAX:RDX.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Span {
    ptr: *const u8,
    len: usize,
}

impl Span {
    const fn new(ptr: *const u8, len: usize) -> Self {
        Span { ptr, len }
    }
    /// `sub_span(n)` (the bounds assert is compiled out).
    fn sub(self, n: usize) -> Self {
        Span { ptr: self.ptr.wrapping_add(n), len: self.len.wrapping_sub(n) }
    }
}

/// `is.next_block()`: virtual slot 0.
unsafe fn next_block(is: *mut u8) -> Span {
    let vt = *(is as *const *const usize);
    let f: unsafe extern "C-unwind" fn(*mut u8) -> Span = core::mem::transmute(*vt);
    f(is)
}

// --- error category -------------------------------------------------------------

/// `std::error_code`: value in RAX, category in RDX.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ErrorCode {
    value: i32,
    category: *const u8,
}

const OUT_OF_MEMORY: i32 = 1;
const COMPRESS_BUFFER_TOO_SMALL: i32 = 2;
const COMPRESS_ERROR: i32 = 3;
const CORRUPT_INPUT: i32 = 5;
const INCORRECT_DECOMPRESSED_SIZE: i32 = 6;
const DECOMPRESS_ERROR: i32 = 7;
const DECOMPRESS_UNSUPPORTED: i32 = 8;

fn category() -> *const u8 {
    G_ERROR_CATEGORY.0.get() as *const u8
}

/// `make_error_code(e)` (implicit conversion of the enum).
fn err(e: i32) -> ErrorCode {
    ErrorCode { value: e, category: category() }
}

/// `std::error_code{}`.
unsafe fn ok() -> ErrorCode {
    ErrorCode { value: 0, category: system_category().cast() }
}

/// `ec == error::X`.
fn is(ec: ErrorCode, e: i32) -> bool {
    ec.value == e && ec.category == category()
}

static TS_CATEGORY: [u8; 37] = *b"*N12_GLOBAL__N_117ErrorCategoryImplE\0";

static TI_CATEGORY: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_CATEGORY.as_ptr()),
    Slot(&raw const TYPEINFO_ERROR_CATEGORY),
];

/// offset-to-top, typeinfo, D1, D0, `name`, `_M_message` (inherited),
/// `message`, `default_error_condition`, both `equivalent`s (inherited).
static CATEGORY_VTABLE: [Slot; 10] = [
    Slot(core::ptr::null()),
    Slot(TI_CATEGORY.as_ptr().cast()),
    Slot(category_d1 as *const u8),
    Slot(category_d0 as *const u8),
    Slot(category_name as *const u8),
    Slot(error_category_m_message as *const u8),
    Slot(category_message as *const u8),
    Slot(error_category_default_error_condition as *const u8),
    Slot(error_category_equivalent_condition as *const u8),
    Slot(error_category_equivalent_code as *const u8),
];

struct Category(UnsafeCell<*const u8>);
unsafe impl Sync for Category {}

static G_ERROR_CATEGORY: Category =
    Category(UnsafeCell::new((&raw const CATEGORY_VTABLE).cast::<u8>().wrapping_add(16)));

unsafe extern "C" fn category_name(_this: *const u8) -> *const u8 {
    b"realm::util::compression::error\0".as_ptr()
}

/// D1 (= D2): reset the vptr, then `~error_category`.
unsafe extern "C" fn category_d1(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const CATEGORY_VTABLE).cast::<u8>().wrapping_add(16);
    error_category_d2(this);
}

/// D0: D1, then `operator delete(this, 8)`.
unsafe extern "C" fn category_d0(this: *mut u8) {
    category_d1(this);
    operator_delete(this, 8);
}

/// `std::string message(int) const` (sret): exact-capacity copies of the
/// literals; any other value is `REALM_UNREACHABLE()` (line 86).
unsafe extern "C-unwind" fn category_message(ret: *mut u8, _this: *const u8, value: i32) -> *mut u8 {
    let text: &[u8] = match value {
        1 => b"Out of memory",
        2 => b"Compression buffer too small",
        3 => b"Compression error",
        4 => b"Compression input too long",
        5 => b"Corrupt input data",
        6 => b"Decompressed data size not equal to expected size",
        7 => b"Decompression error",
        8 => b"Decompression failed due to unsupported input compression",
        _ => unreachable(86),
    };
    std_string_from_bytes(ret, text);
    ret
}

/// `const std::error_category& compression::error_category() noexcept`
#[export_name = "_ZN5realm4util11compression14error_categoryEv"]
pub unsafe extern "C" fn error_category() -> *const u8 {
    category()
}

/// `std::error_code compression::make_error_code(error) noexcept`
#[export_name = "_ZN5realm4util11compression15make_error_codeENS1_5errorE"]
pub unsafe extern "C" fn make_error_code(e: i32) -> ErrorCode {
    err(e)
}

/// `throw std::system_error(ec)` (`what` = None) or
/// `throw std::system_error(ec, what)`. GCC 13 inlines
/// `runtime_error(ec.message())` resp.
/// `runtime_error(what + (": " + ec.message()))`: the message string, then
/// two `insert(0, ...)` into it (moves between the temporaries allocate
/// nothing), the `runtime_error` copy, the temporary's release.
#[cold]
unsafe fn throw_system_error(ec: ErrorCode, what: Option<*const u8>) -> ! {
    let pe = PendingException::new(L::StdSystemError_SIZE);
    let e = pe.ptr();
    let mut s = StdStringObj::new();
    let sp = s.ptr();
    let vt = *(ec.category as *const *const u8);
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> *mut u8 =
        core::mem::transmute(*(vt.add(L::ErrorCategory_vt_message) as *const usize));
    f(sp, ec.category, ec.value);
    s.constructed(std_string_dispose);
    if let Some(w) = what {
        crate::serializer::s_prepend(sp, b": ");
        // `traits::length(what)`: a null `what` faults, as in the oracle.
        let n = strlen(w);
        crate::serializer::s_prepend(sp, core::slice::from_raw_parts(w, n));
    }
    std_runtime_error_ctor(e, sp);
    s.destroy();
    *(e as *mut *const u8) = (&raw const VTABLE_STD_SYSTEM_ERROR).cast::<u8>().wrapping_add(16);
    (e.add(L::StdSystemError_code) as *mut i32).write(ec.value);
    (e.add(L::StdSystemError_code + 8) as *mut *const u8).write(ec.category);
    pe.throw(&raw const TYPEINFO_STD_SYSTEM_ERROR, d_std_system_error)
}

// --- RTTI of the header classes ------------------------------------------------

#[export_name = "_ZTSN5realm4util11InputStreamE"]
pub static TS_INPUT_STREAM: [u8; 27] = *b"N5realm4util11InputStreamE\0";
#[export_name = "_ZTSN5realm4util11compression5AllocE"]
pub static TS_ALLOC: [u8; 33] = *b"N5realm4util11compression5AllocE\0";
#[export_name = "_ZTSN5realm4util11compression19CompressMemoryArenaE"]
pub static TS_ARENA: [u8; 48] = *b"N5realm4util11compression19CompressMemoryArenaE\0";

#[export_name = "_ZTIN5realm4util11InputStreamE"]
pub static TI_INPUT_STREAM: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_INPUT_STREAM.as_ptr()),
];
#[export_name = "_ZTIN5realm4util11compression5AllocE"]
pub static TI_ALLOC: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_ALLOC.as_ptr()),
];
#[export_name = "_ZTIN5realm4util11compression19CompressMemoryArenaE"]
pub static TI_ARENA: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_ARENA.as_ptr()),
    Slot(TI_ALLOC.as_ptr().cast()),
];

// --- CompressMemoryArena -------------------------------------------------------------

/// offset-to-top, typeinfo, `alloc`, `free`, D1, D0.
#[export_name = "_ZTVN5realm4util11compression19CompressMemoryArenaE"]
pub static VTABLE_ARENA: [Slot; 6] = [
    Slot(core::ptr::null()),
    Slot(TI_ARENA.as_ptr().cast()),
    Slot(arena_alloc as *const u8),
    Slot(arena_free as *const u8),
    Slot(arena_d1 as *const u8),
    Slot(arena_d0 as *const u8),
];

unsafe fn fld<T>(p: *mut u8, off: usize) -> *mut T {
    p.add(off) as *mut T
}

/// `void* CompressMemoryArena::alloc(size_t) noexcept`: 16-byte aligned bump.
#[export_name = "_ZN5realm4util11compression19CompressMemoryArena5allocEm"]
pub unsafe extern "C" fn arena_alloc(this: *mut u8, size: usize) -> *mut u8 {
    let m_size = *fld::<usize>(this, L::CompressMemoryArena_m_size);
    let mut offset = *fld::<usize>(this, L::CompressMemoryArena_m_offset);
    let misalignment = offset % 16;
    let padding = if misalignment == 0 { 0 } else { 16 - misalignment };
    if padding > m_size.wrapping_sub(offset) {
        return core::ptr::null_mut();
    }
    offset = offset.wrapping_add(padding);
    let addr = (*fld::<*mut u8>(this, L::CompressMemoryArena_m_buffer)).wrapping_add(offset);
    if size > m_size.wrapping_sub(offset) {
        return core::ptr::null_mut();
    }
    *fld::<usize>(this, L::CompressMemoryArena_m_offset) = offset.wrapping_add(size);
    addr
}

/// `void CompressMemoryArena::free(void*) noexcept`: no-op.
#[export_name = "_ZN5realm4util11compression19CompressMemoryArena4freeEPv"]
pub unsafe extern "C" fn arena_free(_this: *mut u8, _addr: *mut u8) {}

/// D1 (= D2): reset the vptr, `delete[] m_buffer`.
#[export_name = "_ZN5realm4util11compression19CompressMemoryArenaD1Ev"]
pub unsafe extern "C" fn arena_d1(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const VTABLE_ARENA).cast::<u8>().wrapping_add(16);
    let buf = *fld::<*mut u8>(this, L::CompressMemoryArena_m_buffer);
    if !buf.is_null() {
        operator_delete_array(buf);
    }
}

#[export_name = "_ZN5realm4util11compression19CompressMemoryArenaD2Ev"]
pub unsafe extern "C" fn arena_d2(this: *mut u8) {
    arena_d1(this)
}

/// D0: D1, then `operator delete(this, 32)`.
#[export_name = "_ZN5realm4util11compression19CompressMemoryArenaD0Ev"]
pub unsafe extern "C" fn arena_d0(this: *mut u8) {
    arena_d1(this);
    operator_delete(this, L::CompressMemoryArena_SIZE);
}

/// `CompressMemoryArena::resize(n)`: `make_unique<char[]>(n)` (zeroed), the
/// old buffer `delete[]`d after the new one is stored, then size / offset.
unsafe fn arena_resize(a: *mut u8, n: usize) {
    let p = operator_new_array(n);
    core::ptr::write_bytes(p, 0, n);
    let old = core::mem::replace(&mut *fld::<*mut u8>(a, L::CompressMemoryArena_m_buffer), p);
    if !old.is_null() {
        operator_delete_array(old);
    }
    *fld::<usize>(a, L::CompressMemoryArena_m_size) = n;
    *fld::<usize>(a, L::CompressMemoryArena_m_offset) = 0;
}

/// `init_arena`: 270 KiB on first use, else `reset()`.
unsafe fn init_arena(a: *mut u8) {
    if *fld::<usize>(a, L::CompressMemoryArena_m_size) == 0 {
        arena_resize(a, 270 * 1024);
    } else {
        *fld::<usize>(a, L::CompressMemoryArena_m_offset) = 0;
    }
}

/// `grow_arena`: double, saturating at `SIZE_MAX` (asserts compiled out).
unsafe fn grow_arena(a: *mut u8) {
    let n = *fld::<usize>(a, L::CompressMemoryArena_m_size);
    arena_resize(a, n.checked_mul(2).unwrap_or(usize::MAX));
}

/// zlib `zalloc`: `Alloc::alloc(cnt * size)` through the vtable.
unsafe extern "C" fn custom_alloc(opaque: *mut u8, cnt: u32, size: u32) -> *mut u8 {
    let vt = *(opaque as *const *const usize);
    let f: unsafe extern "C" fn(*mut u8, usize) -> *mut u8 = core::mem::transmute(*vt);
    f(opaque, cnt as usize * size as usize)
}

/// zlib `zfree`: `Alloc::free(addr)` through the vtable.
unsafe extern "C" fn custom_free(opaque: *mut u8, addr: *mut u8) {
    let vt = *(opaque as *const *const usize);
    let f: unsafe extern "C" fn(*mut u8, *mut u8) = core::mem::transmute(*vt.add(1));
    f(opaque, addr)
}

// --- SimpleInputStream ---------------------------------------------------------

/// `Span<const char> SimpleInputStream::next_block()`: the data, then
/// `m_data = m_data.last(0)`.
#[export_name = "_ZN5realm4util17SimpleInputStream10next_blockEv"]
pub unsafe extern "C" fn simple_input_stream_next_block(this: *mut u8) -> Span {
    let slot = fld::<Span>(this, L::SimpleInputStream_m_data);
    let ret = *slot;
    *slot = Span::new(ret.ptr.wrapping_add(ret.len), 0);
    ret
}

#[export_name = "_ZN5realm4util17SimpleInputStreamD1Ev"]
pub unsafe extern "C" fn simple_input_stream_d1(_this: *mut u8) {}

#[export_name = "_ZN5realm4util17SimpleInputStreamD2Ev"]
pub unsafe extern "C" fn simple_input_stream_d2(_this: *mut u8) {}

#[export_name = "_ZN5realm4util17SimpleInputStreamD0Ev"]
pub unsafe extern "C" fn simple_input_stream_d0(this: *mut u8) {
    operator_delete(this, L::SimpleInputStream_SIZE);
}

/// The `SimpleInputStream adapter(compressed_buf)` of `decompress(Span, Span)`:
/// the oracle inlines it (no vtable is emitted), so a private one-slot table
/// stands in for it.
#[repr(C)]
struct Adapter {
    vptr: *const usize,
    data: Span,
}
static ADAPTER_VTABLE: [Slot; 1] = [Slot(simple_input_stream_next_block as *const u8)];

// --- header ---------------------------------------------------------------------

const ALG_NONE: u8 = 0;
const ALG_DEFLATE: u8 = 1;

/// `read_byte`: refill an empty block once; 0 at end of input.
unsafe fn read_byte(is: *mut u8, buf: &mut Span) -> u8 {
    if buf.len == 0 {
        *buf = next_block(is);
    }
    if buf.len != 0 {
        let c = *buf.ptr;
        *buf = buf.sub(1);
        return c;
    }
    0
}

struct Header {
    algorithm: u8,
    size: usize,
}

/// `read_header`: algorithm in the high nibble, little-endian size width in
/// the low nibble; a width above 8 gives `size = -1`.
unsafe fn read_header(is: *mut u8, buf: &mut Span) -> Header {
    let first = read_byte(is, buf);
    let mut h = Header { algorithm: first >> 4, size: 0 };
    let width = (first & 0b1111) as usize;
    if width > 8 {
        h.size = usize::MAX;
    } else {
        for i in 0..width {
            h.size = h.size.wrapping_add((read_byte(is, buf) as usize) << (i * 8));
        }
    }
    h
}

fn header_width(mut size: usize) -> usize {
    let mut width = 0usize;
    while size != 0 {
        width += 1;
        size >>= 8;
    }
    width + 1
}

/// `write_header`: returns the header length.
unsafe fn write_header(algorithm: u8, size: usize, target: *mut u8) -> usize {
    let mut width = 0usize;
    *target = algorithm << 4;
    let mut sz = size;
    while sz != 0 {
        *target.add(width + 1) = (sz & 0xFF) as u8;
        *target = (*target).wrapping_add(1);
        sz >>= 8;
        width += 1;
    }
    width + 1
}

fn bounded_avail(s: usize) -> u32 {
    if s > u32::MAX as usize {
        u32::MAX
    } else {
        s as u32
    }
}

/// `inflate_zlib_header`: feed the `78 5e` header the nonportable format
/// drops (asserts compiled out).
unsafe fn inflate_zlib_header(strm: *mut ZStream) {
    let mut out = 0u8;
    (*strm).avail_in = 2;
    (*strm).next_in = b"\x78\x5e".as_ptr();
    (*strm).avail_out = 1;
    (*strm).next_out = &mut out;
    inflate(strm, Z_SYNC_FLUSH);
}

// --- AppendBuffer<char> / vector<char> -----------------------------------------------

/// `AppendBuffer<char>::resize(n)`: `Buffer::reserve(m_size, n)` (growth
/// 1.5, zeroed `new[]`, copy of the used bytes, `delete[]`), then `m_size`.
pub(crate) unsafe fn append_buffer_resize(ab: *mut u8, n: usize) {
    let data_slot = fld::<*mut u8>(ab, L::AppendBufferChar_m_buffer + L::UtilBufferChar_m_data);
    let cap_slot = fld::<usize>(ab, L::AppendBufferChar_m_buffer + L::UtilBufferChar_m_size);
    let size_slot = fld::<usize>(ab, L::AppendBufferChar_m_size);
    let used = *size_slot;
    let capacity = *cap_slot;
    if capacity < n {
        let mut new_capacity = capacity.checked_mul(3).unwrap_or(usize::MAX) / 2;
        if new_capacity < n {
            new_capacity = n;
        }
        let new_data = operator_new_array(new_capacity);
        core::ptr::write_bytes(new_data, 0, new_capacity);
        if used != 0 {
            core::ptr::copy(*data_slot, new_data, used);
        }
        let old = core::mem::replace(&mut *data_slot, new_data);
        if !old.is_null() {
            operator_delete_array(old);
        }
        *cap_slot = new_capacity;
    }
    *size_slot = n;
}

unsafe fn append_buffer_data(ab: *mut u8) -> *mut u8 {
    *fld::<*mut u8>(ab, L::AppendBufferChar_m_buffer + L::UtilBufferChar_m_data)
}
unsafe fn append_buffer_size(ab: *mut u8) -> usize {
    *fld::<usize>(ab, L::AppendBufferChar_m_size)
}

/// `std::vector<char>::resize(n)`.
unsafe fn vector_resize(v: *mut u8, n: usize) {
    let start = fld::<*mut u8>(v, L::StdVector_start);
    let finish = fld::<*mut u8>(v, L::StdVector_finish);
    let eos = fld::<*mut u8>(v, L::StdVector_end_of_storage);
    let size = (*finish as usize).wrapping_sub(*start as usize);
    if n > size {
        // `_M_default_append(n - size)`
        let k = n - size;
        let room = (*eos as usize).wrapping_sub(*finish as usize);
        if room >= k {
            core::ptr::write_bytes(*finish, 0, k);
            *finish = (*finish).add(k);
            return;
        }
        let max = L::StdVectorChar_max_size;
        if max - size < k {
            throw_length_error(b"vector::_M_default_append\0".as_ptr());
        }
        let mut len = size + if size > k { size } else { k };
        if len > max {
            len = max;
        }
        let new_start = operator_new(len);
        core::ptr::write_bytes(new_start.add(size), 0, k);
        if size != 0 {
            core::ptr::copy(*start, new_start, size);
        }
        let old = *start;
        if !old.is_null() {
            operator_delete(old, (*eos as usize).wrapping_sub(old as usize));
        }
        *start = new_start;
        *finish = new_start.add(size + k);
        *eos = new_start.add(len);
    } else if n < size {
        *finish = (*start).add(n);
    }
}

// --- compress ---------------------------------------------------------------------

/// `size_t compression::compress_bound(size_t) noexcept`
#[export_name = "_ZN5realm4util11compression14compress_boundEm"]
pub extern "C" fn compress_bound(size: usize) -> usize {
    let overhead = 6 + 5 * (size / 16383 + 1);
    if usize::MAX - overhead < size {
        return 0;
    }
    size + overhead
}

/// `std::error_code compression::compress(Span<const char>, Span<char>,
/// size_t&, int, Alloc*)`
#[export_name = "_ZN5realm4util11compression8compressENS0_4SpanIKcLm18446744073709551615EEENS2_IcLm18446744073709551615EEERmiPNS1_5AllocE"]
pub unsafe extern "C" fn compress(
    in_ptr: *const u8,
    in_len: usize,
    out_ptr: *mut u8,
    out_len: usize,
    compressed_size: *mut usize,
    level: i32,
    custom_allocator: *mut u8,
) -> ErrorCode {
    let mut strm = ZStream::zeroed();
    if !custom_allocator.is_null() {
        strm.opaque = custom_allocator;
        strm.zalloc = Some(custom_alloc);
        strm.zfree = Some(custom_free);
    }
    let mut rc = deflateInit_(&mut strm, level, ZLIB_VERSION.as_ptr(), L::ZStream_SIZE as i32);
    if rc == Z_MEM_ERROR {
        return err(OUT_OF_MEMORY);
    }
    if rc != Z_OK {
        return err(COMPRESS_ERROR);
    }
    strm.next_in = in_ptr;
    strm.avail_in = 0;
    strm.next_out = out_ptr;
    strm.avail_out = 0;
    let mut next_in_ndx = 0usize;
    let mut next_out_ndx = 0usize;
    while rc == Z_OK || rc == Z_BUF_ERROR {
        let mut stream_updated = false;
        if strm.avail_in == 0 && next_in_ndx < in_len {
            let in_size = bounded_avail(in_len - next_in_ndx);
            next_in_ndx += in_size as usize;
            strm.avail_in = in_size;
            stream_updated = true;
        }
        if strm.avail_out == 0 && next_out_ndx < out_len {
            let out_size = bounded_avail(out_len - next_out_ndx);
            next_out_ndx += out_size as usize;
            strm.avail_out = out_size;
            stream_updated = true;
        }
        if rc == Z_BUF_ERROR && !stream_updated {
            deflateEnd(&mut strm);
            return err(COMPRESS_BUFFER_TOO_SMALL);
        }
        let flush = if next_in_ndx == in_len { Z_FINISH } else { Z_NO_FLUSH };
        rc = deflate(&mut strm, flush);
    }
    if rc != Z_STREAM_END {
        deflateEnd(&mut strm);
        return err(COMPRESS_ERROR);
    }
    *compressed_size = next_out_ndx.wrapping_sub(strm.avail_out as usize);
    rc = deflateEnd(&mut strm);
    if rc != Z_OK {
        return err(COMPRESS_ERROR);
    }
    ok()
}

/// `compress_lzfse_or_zlib` without libcompression: zlib into the buffer at
/// `header_width - 2`, then the nonportable header over zlib's two bytes.
unsafe fn compress_lzfse_or_zlib(
    input: Span,
    out: Span,
    compressed_size: *mut usize,
    level: i32,
    alloc: *mut u8,
) -> ErrorCode {
    let len = header_width(input.len);
    let sub = out.sub(len - 2);
    let ec = compress(input.ptr, input.len, sub.ptr as *mut u8, sub.len, compressed_size, level, alloc);
    if ec.value == 0 {
        write_header(ALG_DEFLATE, input.len, out.ptr as *mut u8);
        *compressed_size = (*compressed_size).wrapping_sub(2);
    }
    ec
}

/// `std::error_code compression::allocate_and_compress(CompressMemoryArena&,
/// Span<const char>, std::vector<char>&)`
#[export_name = "_ZN5realm4util11compression21allocate_and_compressERNS1_19CompressMemoryArenaENS0_4SpanIKcLm18446744073709551615EEERSt6vectorIcSaIcEE"]
pub unsafe extern "C-unwind" fn allocate_and_compress(
    arena: *mut u8,
    in_ptr: *const u8,
    in_len: usize,
    compressed_buf: *mut u8,
) -> ErrorCode {
    let mut compressed_size = 0usize;
    let vsize = |v: *mut u8| -> usize {
        (*fld::<usize>(v, L::StdVector_finish)).wrapping_sub(*fld::<usize>(v, L::StdVector_start))
    };
    if vsize(compressed_buf) < 256 {
        vector_resize(compressed_buf, 256);
    }
    loop {
        init_arena(arena);
        let data = *fld::<*mut u8>(compressed_buf, L::StdVector_start);
        let ec = compress(in_ptr, in_len, data, vsize(compressed_buf), &mut compressed_size, 1, arena);
        if ec.value != 0 {
            if is(ec, COMPRESS_BUFFER_TOO_SMALL) {
                let n = vsize(compressed_buf).checked_mul(2).unwrap_or(usize::MAX);
                vector_resize(compressed_buf, n);
                continue;
            }
            if is(ec, OUT_OF_MEMORY) {
                grow_arena(arena);
                continue;
            }
            return ec;
        }
        break;
    }
    vector_resize(compressed_buf, compressed_size);
    ok()
}

/// `void compression::allocate_and_compress_nonportable(CompressMemoryArena&,
/// Span<const char>, AppendBuffer<char>&)`
#[export_name = "_ZN5realm4util11compression33allocate_and_compress_nonportableERNS1_19CompressMemoryArenaENS0_4SpanIKcLm18446744073709551615EEERNS0_12AppendBufferIcEE"]
pub unsafe extern "C-unwind" fn allocate_and_compress_nonportable(
    arena: *mut u8,
    in_ptr: *const u8,
    in_len: usize,
    compressed: *mut u8,
) {
    if in_len == 0 {
        append_buffer_resize(compressed, 0);
        return;
    }
    let header_size = header_width(in_len);
    append_buffer_resize(compressed, in_len + header_size);
    let mut compressed_size = 0usize;
    let input = Span::new(in_ptr, in_len);
    while in_len > 256 {
        init_arena(arena);
        let out = Span::new(append_buffer_data(compressed), append_buffer_size(compressed));
        let ec = compress_lzfse_or_zlib(input, out, &mut compressed_size, 1, arena);
        if is(ec, COMPRESS_BUFFER_TOO_SMALL) {
            compressed_size = 0;
            break;
        }
        if is(ec, OUT_OF_MEMORY) {
            grow_arena(arena);
            continue;
        }
        if ec.value != 0 {
            throw_system_error(ec, None);
        }
        compressed_size = compressed_size.wrapping_add(header_size);
        append_buffer_resize(compressed, compressed_size);
        return;
    }
    if compressed_size == 0 {
        let data = append_buffer_data(compressed);
        write_header(ALG_NONE, in_len, data);
        core::ptr::copy_nonoverlapping(in_ptr, data.add(header_size), in_len);
    }
}

/// Destroys a `CompressMemoryArena` and an `AppendBuffer<char>` on unwind
/// (the local arena and the NRVO result of the by-value overload).
struct NonportableGuard {
    arena: *mut u8,
    ret: *mut u8,
}
impl Drop for NonportableGuard {
    fn drop(&mut self) {
        unsafe {
            let data = append_buffer_data(self.ret);
            if !data.is_null() {
                operator_delete_array(data);
            }
            arena_d1(self.arena);
        }
    }
}

/// `util::AppendBuffer<char> compression::allocate_and_compress_nonportable(Span<const char>)`
#[export_name = "_ZN5realm4util11compression33allocate_and_compress_nonportableENS0_4SpanIKcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn allocate_and_compress_nonportable_ret(
    ret: *mut u8,
    in_ptr: *const u8,
    in_len: usize,
) -> *mut u8 {
    let mut arena = [0u64; L::CompressMemoryArena_SIZE / 8];
    let ap = arena.as_mut_ptr().cast::<u8>();
    *(ap as *mut *const u8) = (&raw const VTABLE_ARENA).cast::<u8>().wrapping_add(16);
    core::ptr::write_bytes(ret, 0, L::AppendBufferChar_SIZE);
    let guard = NonportableGuard { arena: ap, ret };
    allocate_and_compress_nonportable(ap, in_ptr, in_len, ret);
    core::mem::forget(guard);
    arena_d1(ap);
    ret
}

// --- decompress ---------------------------------------------------------------------

unsafe fn decompress_none(is: *mut u8, mut compressed: Span, mut decompressed: Span) -> ErrorCode {
    loop {
        let count = if decompressed.len < compressed.len { decompressed.len } else { compressed.len };
        if count != 0 {
            core::ptr::copy_nonoverlapping(compressed.ptr, decompressed.ptr as *mut u8, count);
        }
        decompressed = decompressed.sub(count);
        compressed = next_block(is);
        if !(compressed.len != 0 && decompressed.len != 0) {
            break;
        }
    }
    if compressed.len != 0 || decompressed.len != 0 {
        return err(INCORRECT_DECOMPRESSED_SIZE);
    }
    ok()
}

/// The `ScopeExit` of `decompress_zlib`: `inflateEnd` on every exit,
/// including unwinding out of `next_block()`.
struct InflateEnd(*mut ZStream);
impl Drop for InflateEnd {
    fn drop(&mut self) {
        unsafe {
            inflateEnd(self.0);
        }
    }
}

unsafe fn decompress_zlib(is: *mut u8, mut compressed: Span, mut decompressed: Span, has_header: bool) -> ErrorCode {
    let mut strm = ZStream::zeroed();
    let sp: *mut ZStream = &mut strm;
    if inflateInit_(sp, ZLIB_VERSION.as_ptr(), L::ZStream_SIZE as i32) != Z_OK {
        return err(DECOMPRESS_ERROR);
    }
    let _cleanup = InflateEnd(sp);
    if !has_header {
        inflate_zlib_header(sp);
    }
    loop {
        let mut in_offset = 0usize;
        while in_offset < compressed.len {
            (*sp).avail_in = bounded_avail(compressed.len - in_offset);
            (*sp).next_in = compressed.ptr.wrapping_add(in_offset);
            (*sp).next_out = decompressed.ptr as *mut u8;
            (*sp).avail_out = bounded_avail(decompressed.len);
            (*sp).total_in = 0;
            (*sp).total_out = 0;
            let rc = inflate(sp, Z_SYNC_FLUSH);
            in_offset = in_offset.wrapping_add((*sp).total_in as usize);
            decompressed = decompressed.sub((*sp).total_out as usize);
            match rc {
                Z_OK => continue,
                Z_STREAM_END => {
                    if (*sp).avail_in != 0 || in_offset < compressed.len || next_block(is).len != 0 {
                        return err(CORRUPT_INPUT);
                    }
                    if decompressed.len != 0 {
                        return err(INCORRECT_DECOMPRESSED_SIZE);
                    }
                    return ok();
                }
                Z_NEED_DICT => return err(DECOMPRESS_UNSUPPORTED),
                Z_DATA_ERROR => return err(CORRUPT_INPUT),
                Z_BUF_ERROR => {
                    if (*sp).avail_out == 0 {
                        if decompressed.len > 0 {
                            continue;
                        }
                        return err(INCORRECT_DECOMPRESSED_SIZE);
                    }
                    return err(CORRUPT_INPUT);
                }
                _ => unreachable(474),
            }
        }
        compressed = next_block(is);
        if compressed.len == 0 {
            break;
        }
    }
    if (*sp).avail_in != 0 && (*sp).avail_out == 0 {
        return err(INCORRECT_DECOMPRESSED_SIZE);
    }
    err(CORRUPT_INPUT)
}

unsafe fn decompress_impl(
    is: *mut u8,
    compressed: Span,
    decompressed: Span,
    algorithm: u8,
    has_header: bool,
) -> ErrorCode {
    if decompressed.len == 0 {
        return ok();
    }
    if compressed.len == 0 {
        return err(INCORRECT_DECOMPRESSED_SIZE);
    }
    match algorithm {
        ALG_NONE => decompress_none(is, compressed, decompressed),
        ALG_DEFLATE => decompress_zlib(is, compressed, decompressed, has_header),
        _ => err(DECOMPRESS_UNSUPPORTED),
    }
}

/// `std::error_code compression::decompress(InputStream&, Span<char>)`
#[export_name = "_ZN5realm4util11compression10decompressERNS0_11InputStreamENS0_4SpanIcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn decompress_stream(is: *mut u8, out_ptr: *mut u8, out_len: usize) -> ErrorCode {
    let first = next_block(is);
    decompress_impl(is, first, Span::new(out_ptr, out_len), ALG_DEFLATE, true)
}

/// `std::error_code compression::decompress(Span<const char>, Span<char>)`
#[export_name = "_ZN5realm4util11compression10decompressENS0_4SpanIKcLm18446744073709551615EEENS2_IcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn decompress_span(
    in_ptr: *const u8,
    in_len: usize,
    out_ptr: *mut u8,
    out_len: usize,
) -> ErrorCode {
    let mut adapter = Adapter { vptr: ADAPTER_VTABLE.as_ptr().cast(), data: Span::new(in_ptr, in_len) };
    let ap = (&raw mut adapter).cast::<u8>();
    let first = next_block(ap);
    decompress_impl(ap, first, Span::new(out_ptr, out_len), ALG_DEFLATE, true)
}

/// `std::error_code compression::decompress_nonportable(InputStream&, AppendBuffer<char>&)`
#[export_name = "_ZN5realm4util11compression22decompress_nonportableERNS0_11InputStreamERNS0_12AppendBufferIcEE"]
pub unsafe extern "C-unwind" fn decompress_nonportable(is: *mut u8, decompressed: *mut u8) -> ErrorCode {
    let mut compressed = next_block(is);
    let header = read_header(is, &mut compressed);
    if header.size == usize::MAX {
        return err(OUT_OF_MEMORY);
    }
    append_buffer_resize(decompressed, header.size);
    if header.size == 0 {
        return ok();
    }
    let out = Span::new(append_buffer_data(decompressed), append_buffer_size(decompressed));
    decompress_impl(is, compressed, out, header.algorithm, false)
}

/// `size_t compression::get_uncompressed_size_from_header(InputStream&)`
#[export_name = "_ZN5realm4util11compression33get_uncompressed_size_from_headerERNS0_11InputStreamE"]
pub unsafe extern "C-unwind" fn get_uncompressed_size_from_header(source: *mut u8) -> usize {
    let mut first = next_block(source);
    read_header(source, &mut first).size
}

// --- decompressing input streams --------------------------------------------------

static TS_NONE: [u8; 45] = *b"*N12_GLOBAL__N_125DecompressInputStreamNoneE\0";
static TS_ZLIB: [u8; 45] = *b"*N12_GLOBAL__N_125DecompressInputStreamZlibE\0";

static TI_NONE: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_NONE.as_ptr()),
    Slot(TI_INPUT_STREAM.as_ptr().cast()),
];
static TI_ZLIB: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_ZLIB.as_ptr()),
    Slot(TI_INPUT_STREAM.as_ptr().cast()),
];

/// offset-to-top, typeinfo, `next_block`, D1, D0.
static VTABLE_NONE: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(TI_NONE.as_ptr().cast()),
    Slot(none_next_block as *const u8),
    Slot(none_d1 as *const u8),
    Slot(none_d0 as *const u8),
];
static VTABLE_ZLIB: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(TI_ZLIB.as_ptr().cast()),
    Slot(zlib_next_block as *const u8),
    Slot(zlib_d1 as *const u8),
    Slot(zlib_d0 as *const u8),
];

// DecompressInputStreamNone: vptr, InputStream& source, Span current_block.
const NONE_SOURCE: usize = 8;
const NONE_CURRENT: usize = 16;
const NONE_SIZE: usize = 32;
// DecompressInputStreamZlib: vptr, m_source, m_current_block, z_stream m_strm,
// AppendBuffer<char> m_buffer (Buffer data, capacity; size).
const ZLIB_SOURCE: usize = 8;
const ZLIB_CURRENT: usize = 16;
const ZLIB_STRM: usize = 32;
const ZLIB_BUFFER: usize = ZLIB_STRM + L::ZStream_SIZE;
const ZLIB_SIZE: usize = ZLIB_BUFFER + L::AppendBufferChar_SIZE;
const _: () = assert!(ZLIB_BUFFER == 0x90 && ZLIB_SIZE == 0xa8);

unsafe extern "C-unwind" fn none_next_block(this: *mut u8) -> Span {
    let cur = fld::<Span>(this, NONE_CURRENT);
    let ret = *cur;
    if ret.len != 0 {
        *cur = next_block(*fld::<*mut u8>(this, NONE_SOURCE));
    }
    ret
}

unsafe extern "C" fn none_d1(_this: *mut u8) {}

unsafe extern "C" fn none_d0(this: *mut u8) {
    operator_delete(this, NONE_SIZE);
}

unsafe extern "C-unwind" fn zlib_next_block(this: *mut u8) -> Span {
    let strm = fld::<ZStream>(this, ZLIB_STRM);
    let buf = this.add(ZLIB_BUFFER);
    // m_buffer.resize(m_buffer.capacity())
    let cap = *fld::<usize>(buf, L::AppendBufferChar_m_buffer + L::UtilBufferChar_m_size);
    append_buffer_resize(buf, cap);
    (*strm).avail_out = bounded_avail(append_buffer_size(buf));
    (*strm).next_out = append_buffer_data(buf);
    loop {
        if (*strm).avail_in == 0 {
            let block = next_block(*fld::<*mut u8>(this, ZLIB_SOURCE));
            *fld::<Span>(this, ZLIB_CURRENT) = block;
            if block.len != 0 {
                (*strm).next_in = block.ptr;
                (*strm).avail_in = bounded_avail(block.len);
            }
        }
        (*strm).total_out = 0;
        let flush = if (*strm).avail_in != 0 { Z_SYNC_FLUSH } else { Z_FINISH };
        let rc = inflate(strm, flush);
        if (*strm).total_out != 0 {
            append_buffer_resize(buf, (*strm).total_out as usize);
            return Span::new(append_buffer_data(buf), append_buffer_size(buf));
        }
        if rc != Z_OK {
            return Span::new(core::ptr::null(), 0);
        }
    }
}

/// D1 (= D2): vptr, `inflateEnd`, `~AppendBuffer`.
unsafe extern "C" fn zlib_d1(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const VTABLE_ZLIB).cast::<u8>().wrapping_add(16);
    inflateEnd(fld::<ZStream>(this, ZLIB_STRM));
    let data = append_buffer_data(this.add(ZLIB_BUFFER));
    if !data.is_null() {
        operator_delete_array(data);
    }
}

unsafe extern "C" fn zlib_d0(this: *mut u8) {
    zlib_d1(this);
    operator_delete(this, ZLIB_SIZE);
}

/// `operator delete(p, size)` of a `make_unique` whose constructor threw.
struct NewGuard {
    p: *mut u8,
    size: usize,
}
impl Drop for NewGuard {
    fn drop(&mut self) {
        unsafe { operator_delete(self.p, self.size) }
    }
}

/// The constructed `m_buffer` of a `DecompressInputStreamZlib` whose
/// constructor body threw.
struct ZlibBufferGuard(*mut u8);
impl Drop for ZlibBufferGuard {
    fn drop(&mut self) {
        unsafe {
            let data = append_buffer_data(self.0);
            if !data.is_null() {
                operator_delete_array(data);
            }
        }
    }
}

/// `std::unique_ptr<InputStream> compression::decompress_nonportable_input_stream(InputStream&, size_t&)`
#[export_name = "_ZN5realm4util11compression35decompress_nonportable_input_streamERNS0_11InputStreamERm"]
pub unsafe extern "C-unwind" fn decompress_nonportable_input_stream(
    ret: *mut *mut u8,
    source: *mut u8,
    total_size: *mut usize,
) -> *mut *mut u8 {
    let mut first = next_block(source);
    let header = read_header(source, &mut first);
    if header.size == usize::MAX {
        *ret = core::ptr::null_mut();
        return ret;
    }
    *total_size = header.size;
    if header.algorithm == ALG_NONE {
        let p = operator_new(NONE_SIZE);
        let guard = NewGuard { p, size: NONE_SIZE };
        *(p as *mut *const u8) = (&raw const VTABLE_NONE).cast::<u8>().wrapping_add(16);
        *fld::<*mut u8>(p, NONE_SOURCE) = source;
        *fld::<Span>(p, NONE_CURRENT) = first;
        if first.len == 0 {
            *fld::<Span>(p, NONE_CURRENT) = next_block(source);
        }
        core::mem::forget(guard);
        *ret = p;
        return ret;
    }
    if header.algorithm == ALG_DEFLATE {
        let p = operator_new(ZLIB_SIZE);
        let guard = NewGuard { p, size: ZLIB_SIZE };
        *(p as *mut *const u8) = (&raw const VTABLE_ZLIB).cast::<u8>().wrapping_add(16);
        *fld::<*mut u8>(p, ZLIB_SOURCE) = source;
        *fld::<Span>(p, ZLIB_CURRENT) = Span::new(core::ptr::null(), 0);
        core::ptr::write_bytes(p.add(ZLIB_STRM), 0, L::ZStream_SIZE + L::AppendBufferChar_SIZE);
        let buf = p.add(ZLIB_BUFFER);
        let buffer_guard = ZlibBufferGuard(buf);
        const MAX_OUT_BUFFER_SIZE: usize = 1024 * 1024;
        let ts = *total_size;
        // m_buffer.reserve(min(total_size, 1 MiB)): reserve keeps m_size.
        let want = if ts < MAX_OUT_BUFFER_SIZE { ts } else { MAX_OUT_BUFFER_SIZE };
        let used = append_buffer_size(buf);
        append_buffer_resize(buf, want);
        *fld::<usize>(buf, L::AppendBufferChar_m_size) = used;
        let strm = fld::<ZStream>(p, ZLIB_STRM);
        let rc = inflateInit_(strm, ZLIB_VERSION.as_ptr(), L::ZStream_SIZE as i32);
        if rc != Z_OK {
            throw_system_error(err(DECOMPRESS_ERROR), Some((*strm).msg));
        }
        inflate_zlib_header(strm);
        (*strm).avail_in = bounded_avail(first.len);
        (*strm).next_in = first.ptr;
        *fld::<Span>(p, ZLIB_CURRENT) = first.sub((*strm).avail_in as usize);
        core::mem::forget(buffer_guard);
        core::mem::forget(guard);
        *ret = p;
        return ret;
    }
    *ret = core::ptr::null_mut();
    ret
}
