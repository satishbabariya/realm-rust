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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};
use core::mem::{offset_of, MaybeUninit};
use core::ptr;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::abi::vtable::address_point;
use crate::char_buffer::{span, span_mut, AppendBuffer, CharArray};
use crate::cxx::{operator_delete, operator_new, PendingException, StdStringObj};
use crate::error_category::{self, destroy, typeinfo, vtable, Category, Message, Slot};
use crate::serializer::s_prepend;
use crate::terminate::terminate;
pub use crate::types::ErrorCode;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

// --- zlib ------------------------------------------------------------------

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
    msg: *const c_char,
    state: *mut u8,
    zalloc: Option<AllocFn>,
    zfree: Option<FreeFn>,
    opaque: *mut u8,
    data_type: i32,
    adler: u64,
    reserved: u64,
}
const _: () = assert!(size_of::<ZStream>() == L::ZStream_SIZE);


impl ZStream {
    /// `z_stream strm = {}`
    const fn zeroed() -> Self {
        ZStream {
            next_in: ptr::null(),
            avail_in: 0,
            total_in: 0,
            next_out: ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: ptr::null(),
            state: ptr::null_mut(),
            zalloc: None,
            zfree: None,
            opaque: ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        }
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
const ZLIB_VERSION: &CStr = c"1.3";

// The state that zlib allocates points back to the `z_stream`, so a stream must not
// move between its init and its end.
extern "C" {
    fn deflateInit_(strm: *mut ZStream, level: i32, version: *const c_char, stream_size: i32) -> i32;
    fn deflate(strm: *mut ZStream, flush: i32) -> i32;
    fn deflateEnd(strm: *mut ZStream) -> i32;
    fn inflateInit_(strm: *mut ZStream, version: *const c_char, stream_size: i32) -> i32;
    fn inflate(strm: *mut ZStream, flush: i32) -> i32;
    fn inflateEnd(strm: *mut ZStream) -> i32;
}

// --- C++ runtime -------------------------------------------------------------

extern "C" {
    #[link_name = "_ZNSt3_V215system_categoryEv"]
    fn system_category() -> *const *const usize;

    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt12system_error"]
    static VTABLE_STD_SYSTEM_ERROR: [*const u8; 0];
    #[link_name = "_ZTISt12system_error"]
    static TYPEINFO_STD_SYSTEM_ERROR: u8;
    #[link_name = "_ZNSt12system_errorD1Ev"]
    fn std_system_error_d1(this: *mut u8);
}
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_ctor(this: *mut u8, what: *const u8);
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(msg: *const u8) -> !;
}

const COMPRESSION_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/compression.cpp\0");

/// `REALM_UNREACHABLE()` at `line`.
#[cold]
fn unreachable(line: i64) -> ! {
    // SAFETY: the strings end with a NUL, and the list of values is empty.
    unsafe { terminate(c"Unreachable code".as_ptr().cast(), COMPRESSION_CPP.as_ptr(), line, &mut [0; 2]) }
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
    const EMPTY: Span = Span { ptr: ptr::null(), len: 0 };

    fn of(bytes: &[u8]) -> Self {
        Span { ptr: bytes.as_ptr(), len: bytes.len() }
    }
}

/// `util::InputStream&`
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct InputStream(pub(crate) *mut u8);

impl InputStream {
    /// `next_block()`: virtual slot 0.
    ///
    /// # Safety
    /// The stream must be constructed. The result is readable until the next call.
    pub(crate) unsafe fn next_block<'a>(self) -> &'a [u8] {
        // SAFETY: the slot holds a function of this type.
        unsafe {
            let next_block = vtable_fn::<unsafe extern "C-unwind" fn(*mut u8) -> Span>(self.0, 0);
            let block = next_block(self.0); // Throws
            span(block.ptr, block.len)
        }
    }
}

/// What is left of the current block, and the stream that has the next ones.
struct Reader<'a> {
    /// `None` if there is only the one block.
    stream: Option<InputStream>,
    block: &'a [u8],
}

impl Reader<'_> {
    /// A reader at the first block of a stream.
    ///
    /// # Safety
    /// The stream must be constructed, and not used by others while the reader is.
    unsafe fn new(stream: InputStream) -> Self {
        // SAFETY: same contract.
        Reader { stream: Some(stream), block: unsafe { stream.next_block() } } // Throws
    }

    fn next_block(&mut self) {
        self.block = match self.stream {
            // SAFETY: `new` requires the stream to be constructed. The old block is not
            // used after this.
            Some(stream) => unsafe { stream.next_block() }, // Throws
            None => &[],
        };
    }

    /// `read_byte`: refill an empty block once; 0 at end of input.
    fn byte(&mut self) -> u8 {
        if self.block.is_empty() {
            self.next_block(); // Throws
        }
        match self.block.split_first() {
            Some((c, rest)) => {
                self.block = rest;
                *c
            }
            None => 0,
        }
    }

    /// `read_header`: algorithm in the high nibble, little-endian size width in
    /// the low nibble; a width above 8 gives no size (`-1` in C++, which 8 bytes can
    /// also spell).
    fn header(&mut self) -> Header {
        let first = self.byte(); // Throws
        let algorithm = first >> 4;
        let width = usize::from(first & 0b1111);
        let mut size = [0; 8];
        let Some(bytes) = size.get_mut(..width) else { return Header { algorithm, size: None } };
        bytes.fill_with(|| self.byte()); // Throws
        Header { algorithm, size: Some(usize::from_le_bytes(size)).filter(|size| *size != usize::MAX) }
    }
}

// --- error category -------------------------------------------------------------

const OUT_OF_MEMORY: i32 = 1;
const COMPRESS_BUFFER_TOO_SMALL: i32 = 2;
const COMPRESS_ERROR: i32 = 3;
const CORRUPT_INPUT: i32 = 5;
const INCORRECT_DECOMPRESSED_SIZE: i32 = 6;
const DECOMPRESS_ERROR: i32 = 7;
const DECOMPRESS_UNSUPPORTED: i32 = 8;

/// The error is one of the values of `compression::error`.
type Result<T = ()> = core::result::Result<T, i32>;

fn to_error_code(result: Result) -> ErrorCode {
    match result {
        // SAFETY: this returns a static object.
        Ok(()) => ErrorCode { value: 0, category: unsafe { system_category() }.cast() },
        Err(e) => make_error_code(e),
    }
}

static TYPEINFO: [Slot; 3] = typeinfo(c"*N12_GLOBAL__N_117ErrorCategoryImplE");
static CATEGORY_VTABLE: [Slot; 10] = vtable(&TYPEINFO, category_d1, category_d0, category_name, category_message);
static G_ERROR_CATEGORY: Category = Category::new(&CATEGORY_VTABLE);

extern "C" fn category_name(_this: *const u8) -> *const c_char {
    c"realm::util::compression::error".as_ptr()
}

/// D1 (= D2)
///
/// # Safety
/// As for [`destroy`].
unsafe extern "C" fn category_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { destroy(this, &CATEGORY_VTABLE) }
}

/// # Safety
/// As for [`error_category::delete`].
unsafe extern "C" fn category_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { error_category::delete(this, &CATEGORY_VTABLE) }
}

/// `std::string message(int) const` (sret): exact-capacity copies of the
/// literals; any other value is `REALM_UNREACHABLE()` (line 86).
///
/// # Safety
/// `ret` must be writable for a `std::string`.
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
    // SAFETY: same contract.
    unsafe { std_string_from_bytes(ret, text) }; // Throws
    ret
}

/// `const std::error_category& compression::error_category() noexcept`
#[export_name = "_ZN5realm4util11compression14error_categoryEv"]
pub extern "C" fn error_category() -> *const u8 {
    G_ERROR_CATEGORY.as_ptr()
}

/// `std::error_code compression::make_error_code(error) noexcept`
#[export_name = "_ZN5realm4util11compression15make_error_codeENS1_5errorE"]
pub extern "C" fn make_error_code(e: i32) -> ErrorCode {
    ErrorCode { value: e, category: G_ERROR_CATEGORY.as_ptr().cast() }
}

/// `throw std::system_error(ec)` (`what` = None) or
/// `throw std::system_error(ec, what)`. GCC 13 inlines
/// `runtime_error(ec.message())` resp.
/// `runtime_error(what + (": " + ec.message()))`: the message string, then
/// two `insert(0, ...)` into it (moves between the temporaries allocate
/// nothing), the `runtime_error` copy, the temporary's release.
#[cold]
fn throw_system_error(error: i32, what: Option<&CStr>) -> ! {
    let ec = make_error_code(error);
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class. The string is constructed before
    // it is read.
    unsafe {
        let pe = PendingException::new(L::StdSystemError_SIZE);
        let e = pe.ptr();
        let mut s = StdStringObj::new();
        let sp = s.ptr();
        let message = vtable_fn::<Message>(ec.category.cast(), L::ErrorCategory_vt_message);
        message(sp, ec.category.cast(), ec.value);
        s.constructed(std_string_dispose);
        if let Some(what) = what {
            s_prepend(sp, b": ");
            s_prepend(sp, what.to_bytes());
        }
        std_runtime_error_ctor(e, sp);
        s.destroy();
        e.cast::<*const u8>().write((&raw const VTABLE_STD_SYSTEM_ERROR).cast::<u8>().wrapping_add(16));
        e.add(L::StdSystemError_code).cast::<ErrorCode>().write(ec);
        pe.throw(&raw const TYPEINFO_STD_SYSTEM_ERROR, std_system_error_d1)
    }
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

/// `CompressMemoryArena`: a bump allocator over a buffer of `size` bytes.
#[repr(C)]
pub struct Arena {
    vptr: *const u8,
    size: usize,
    offset: usize,
    buffer: CharArray,
}

const _: () = assert!(size_of::<Arena>() == L::CompressMemoryArena_SIZE);
const _: () = assert!(offset_of!(Arena, size) == L::CompressMemoryArena_m_size);
const _: () = assert!(offset_of!(Arena, offset) == L::CompressMemoryArena_m_offset);
const _: () = assert!(offset_of!(Arena, buffer) == L::CompressMemoryArena_m_buffer);

impl Arena {
    fn new() -> Self {
        Arena { vptr: address_point(&VTABLE_ARENA), size: 0, offset: 0, buffer: CharArray::NULL }
    }

    /// `resize(n)`: `make_unique<char[]>(n)` (zeroed), the old buffer `delete[]`d
    /// after the new one is stored, then size / offset.
    fn resize(&mut self, n: usize) {
        self.buffer = CharArray::zeroed(n); // Throws
        self.size = n;
        self.offset = 0;
    }

    /// `init_arena`: 270 KiB on first use, else `reset()`.
    fn init(&mut self) {
        if self.size == 0 {
            self.resize(270 * 1024); // Throws
        } else {
            self.offset = 0;
        }
    }

    /// `grow_arena`: double, saturating at `SIZE_MAX` (asserts compiled out).
    fn grow(&mut self) {
        self.resize(self.size.saturating_mul(2)); // Throws
    }
}

/// `void* CompressMemoryArena::alloc(size_t) noexcept`: 16-byte aligned bump.
#[export_name = "_ZN5realm4util11compression19CompressMemoryArena5allocEm"]
pub extern "C" fn arena_alloc(this: &mut Arena, size: usize) -> *mut u8 {
    let start = this.offset.next_multiple_of(16);
    match start.checked_add(size) {
        Some(end) if end <= this.size => {
            this.offset = end;
            this.buffer.as_ptr().wrapping_add(start)
        }
        _ => ptr::null_mut(),
    }
}

/// `void CompressMemoryArena::free(void*) noexcept`: no-op.
#[export_name = "_ZN5realm4util11compression19CompressMemoryArena4freeEPv"]
pub extern "C" fn arena_free(_this: *mut Arena, _addr: *mut u8) {}

/// D1 (= D2): `delete[] m_buffer`.
///
/// # Safety
/// `this` must be constructed, and not used again.
#[export_name = "_ZN5realm4util11compression19CompressMemoryArenaD1Ev"]
pub unsafe extern "C" fn arena_d1(this: *mut Arena) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// # Safety
/// As for [`arena_d1`].
#[export_name = "_ZN5realm4util11compression19CompressMemoryArenaD2Ev"]
pub unsafe extern "C" fn arena_d2(this: *mut Arena) {
    // SAFETY: same contract.
    unsafe { arena_d1(this) }
}

/// D0: D1, then `operator delete(this, 32)`.
///
/// # Safety
/// As for [`arena_d1`], and `this` must come from `operator new`.
#[export_name = "_ZN5realm4util11compression19CompressMemoryArenaD0Ev"]
pub unsafe extern "C" fn arena_d0(this: *mut Arena) {
    // SAFETY: same contract.
    unsafe {
        arena_d1(this);
        operator_delete(this.cast(), size_of::<Arena>());
    }
}

/// zlib `zalloc`: `Alloc::alloc(cnt * size)` through the vtable.
///
/// # Safety
/// `opaque` must be a constructed `Alloc`.
unsafe extern "C" fn custom_alloc(opaque: *mut u8, cnt: u32, size: u32) -> *mut u8 {
    // SAFETY: the first slot holds a function of this type.
    unsafe {
        let alloc = vtable_fn::<unsafe extern "C" fn(*mut u8, usize) -> *mut u8>(opaque, 0);
        alloc(opaque, cnt as usize * size as usize)
    }
}

/// zlib `zfree`: `Alloc::free(addr)` through the vtable.
///
/// # Safety
/// `opaque` must be a constructed `Alloc`, and `addr` come from its `alloc`.
unsafe extern "C" fn custom_free(opaque: *mut u8, addr: *mut u8) {
    // SAFETY: the second slot holds a function of this type.
    unsafe { vtable_fn::<FreeFn>(opaque, 8)(opaque, addr) }
}

// --- SimpleInputStream ---------------------------------------------------------

/// `SimpleInputStream`: one block.
#[repr(C)]
pub struct SimpleInputStream {
    vptr: *const u8,
    data: Span,
}

const _: () = assert!(size_of::<SimpleInputStream>() == L::SimpleInputStream_SIZE);
const _: () = assert!(offset_of!(SimpleInputStream, data) == L::SimpleInputStream_m_data);

/// `Span<const char> SimpleInputStream::next_block()`: the data, then
/// `m_data = m_data.last(0)`.
#[export_name = "_ZN5realm4util17SimpleInputStream10next_blockEv"]
pub extern "C" fn simple_input_stream_next_block(this: &mut SimpleInputStream) -> Span {
    let data = this.data;
    this.data = Span { ptr: data.ptr.wrapping_add(data.len), len: 0 };
    data
}

#[export_name = "_ZN5realm4util17SimpleInputStreamD1Ev"]
pub extern "C" fn simple_input_stream_d1(_this: *mut SimpleInputStream) {}

#[export_name = "_ZN5realm4util17SimpleInputStreamD2Ev"]
pub extern "C" fn simple_input_stream_d2(_this: *mut SimpleInputStream) {}

/// # Safety
/// `this` must come from `operator new`, and is not used again.
#[export_name = "_ZN5realm4util17SimpleInputStreamD0Ev"]
pub unsafe extern "C" fn simple_input_stream_d0(this: *mut SimpleInputStream) {
    // SAFETY: same contract.
    unsafe { operator_delete(this.cast(), size_of::<SimpleInputStream>()) }
}

// --- header ---------------------------------------------------------------------

const ALG_NONE: u8 = 0;
const ALG_DEFLATE: u8 = 1;

struct Header {
    algorithm: u8,
    size: Option<usize>,
}

/// The size of the header for `size` bytes of data.
fn header_width(size: usize) -> usize {
    1 + (usize::BITS - size.leading_zeros()).div_ceil(8) as usize
}

/// `write_header`: writes `header_width(size)` bytes.
fn write_header(algorithm: u8, size: usize, target: &mut [u8]) {
    let width = header_width(size) - 1;
    target[0] = algorithm << 4 | width as u8;
    target[1..=width].copy_from_slice(&size.to_le_bytes()[..width]);
}

fn bounded_avail(s: usize) -> u32 {
    u32::try_from(s).unwrap_or(u32::MAX)
}

/// `inflate_zlib_header`: feed the `78 5e` header the nonportable format
/// drops (asserts compiled out).
///
/// # Safety
/// `strm` must be initialized by `inflateInit_`.
unsafe fn inflate_zlib_header(strm: *mut ZStream) {
    let mut out = 0u8;
    // SAFETY: zlib reads 2 bytes and writes at most 1.
    unsafe {
        (*strm).avail_in = 2;
        (*strm).next_in = b"\x78\x5e".as_ptr();
        (*strm).avail_out = 1;
        (*strm).next_out = &mut out;
        inflate(strm, Z_SYNC_FLUSH);
    }
}

// --- vector<char> --------------------------------------------------------------------

/// `std::vector<char>`
#[repr(C)]
pub struct CharVector {
    start: *mut u8,
    finish: *mut u8,
    end_of_storage: *mut u8,
}

const _: () = assert!(size_of::<CharVector>() == L::StdVectorChar_SIZE);
const _: () = assert!(offset_of!(CharVector, start) == L::StdVector_start);
const _: () = assert!(offset_of!(CharVector, finish) == L::StdVector_finish);
const _: () = assert!(offset_of!(CharVector, end_of_storage) == L::StdVector_end_of_storage);

impl CharVector {
    fn len(&self) -> usize {
        self.finish.addr() - self.start.addr()
    }

    fn capacity(&self) -> usize {
        self.end_of_storage.addr() - self.start.addr()
    }

    /// `resize(n)`. A larger size is `_M_default_append(n - size)`.
    fn resize(&mut self, n: usize) {
        let size = self.len();
        // SAFETY: the array has `capacity()` bytes, of which the first `size` are
        // initialized. The new array has `capacity` bytes, which is at least `n`.
        unsafe {
            if n > self.capacity() {
                let max = L::StdVectorChar_max_size;
                if n > max {
                    throw_length_error(c"vector::_M_default_append".as_ptr().cast());
                }
                let capacity = n.max(2 * size).min(max);
                let start = operator_new(capacity); // Throws
                if !self.start.is_null() {
                    start.copy_from_nonoverlapping(self.start, size);
                    operator_delete(self.start, self.capacity());
                }
                self.start = start;
                self.end_of_storage = start.add(capacity);
            }
            if n > size {
                self.start.add(size).write_bytes(0, n - size);
            }
        }
        self.finish = self.start.wrapping_add(n);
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

/// Compresses `input` to `out`, and stores the compressed size. As in C++, the size is
/// also there if only the cleanup of the stream fails.
///
/// # Safety
/// `allocator` must be null or a constructed `Alloc`.
unsafe fn compress_to(
    input: &[u8],
    out: &mut [MaybeUninit<u8>],
    size: &mut usize,
    level: i32,
    allocator: *mut u8,
) -> Result {
    let mut strm = ZStream::zeroed();
    if !allocator.is_null() {
        strm.opaque = allocator;
        strm.zalloc = Some(custom_alloc);
        strm.zfree = Some(custom_free);
    }
    let strm = &raw mut strm;
    // SAFETY: the stream stays in place until `deflateEnd`. `avail_in` and `avail_out`
    // never go past the end of `input` and `out`.
    unsafe {
        match deflateInit_(strm, level, ZLIB_VERSION.as_ptr(), size_of::<ZStream>() as i32) {
            Z_OK => {}
            Z_MEM_ERROR => return Err(OUT_OF_MEMORY),
            _ => return Err(COMPRESS_ERROR),
        }
        (*strm).next_in = input.as_ptr();
        (*strm).avail_in = 0;
        (*strm).next_out = out.as_mut_ptr().cast();
        (*strm).avail_out = 0;
        let mut next_in = 0;
        let mut next_out = 0;
        let mut rc = Z_OK;
        while rc == Z_OK || rc == Z_BUF_ERROR {
            let mut stream_updated = false;
            if (*strm).avail_in == 0 && next_in < input.len() {
                let in_size = bounded_avail(input.len() - next_in);
                next_in += in_size as usize;
                (*strm).avail_in = in_size;
                stream_updated = true;
            }
            if (*strm).avail_out == 0 && next_out < out.len() {
                let out_size = bounded_avail(out.len() - next_out);
                next_out += out_size as usize;
                (*strm).avail_out = out_size;
                stream_updated = true;
            }
            if rc == Z_BUF_ERROR && !stream_updated {
                deflateEnd(strm);
                return Err(COMPRESS_BUFFER_TOO_SMALL);
            }
            let flush = if next_in == input.len() { Z_FINISH } else { Z_NO_FLUSH };
            rc = deflate(strm, flush);
        }
        if rc != Z_STREAM_END {
            deflateEnd(strm);
            return Err(COMPRESS_ERROR);
        }
        *size = next_out - (*strm).avail_out as usize;
        if deflateEnd(strm) == Z_OK { Ok(()) } else { Err(COMPRESS_ERROR) }
    }
}

/// `std::error_code compression::compress(Span<const char>, Span<char>,
/// size_t&, int, Alloc*)`
///
/// # Safety
/// The spans must be valid and must not overlap. `custom_allocator` must be null or a
/// constructed `Alloc`.
#[export_name = "_ZN5realm4util11compression8compressENS0_4SpanIKcLm18446744073709551615EEENS2_IcLm18446744073709551615EEERmiPNS1_5AllocE"]
pub unsafe extern "C" fn compress(
    in_ptr: *const u8,
    in_len: usize,
    out_ptr: *mut u8,
    out_len: usize,
    compressed_size: &mut usize,
    level: i32,
    custom_allocator: *mut u8,
) -> ErrorCode {
    // SAFETY: same contract.
    to_error_code(unsafe {
        let (input, out) = (span(in_ptr, in_len), span_mut(out_ptr, out_len));
        compress_to(input, out, compressed_size, level, custom_allocator)
    })
}

/// `compress_lzfse_or_zlib` without libcompression: zlib into the buffer at
/// `header_width - 2`, then the nonportable header over zlib's two bytes. Returns the
/// size with the header.
///
/// # Safety
/// `arena` must be constructed.
unsafe fn compress_lzfse_or_zlib(input: &[u8], out: &mut [u8], level: i32, arena: *mut Arena) -> Result<usize> {
    let start = header_width(input.len()) - 2;
    let target = &mut out[start..];
    let mut size = 0;
    // SAFETY: `compress_to` writes only initialized bytes to `target`.
    unsafe {
        let target = span_mut(target.as_mut_ptr(), target.len());
        compress_to(input, target, &mut size, level, arena.cast())?;
    }
    write_header(ALG_DEFLATE, input.len(), out);
    Ok(start + size)
}

/// `std::error_code compression::allocate_and_compress(CompressMemoryArena&,
/// Span<const char>, std::vector<char>&)`
///
/// # Safety
/// `arena` must be constructed, and the span valid and not in `compressed_buf`.
#[export_name = "_ZN5realm4util11compression21allocate_and_compressERNS1_19CompressMemoryArenaENS0_4SpanIKcLm18446744073709551615EEERSt6vectorIcSaIcEE"]
pub unsafe extern "C-unwind" fn allocate_and_compress(
    arena: *mut Arena,
    in_ptr: *const u8,
    in_len: usize,
    compressed_buf: &mut CharVector,
) -> ErrorCode {
    if compressed_buf.len() < 256 {
        compressed_buf.resize(256); // Throws
    }
    let mut size = 0;
    loop {
        // SAFETY: same contract. The arena is only borrowed while zlib does not use it.
        let result = unsafe {
            (*arena).init(); // Throws
            let out = span_mut(compressed_buf.start, compressed_buf.len());
            compress_to(span(in_ptr, in_len), out, &mut size, 1, arena.cast())
        };
        match result {
            Ok(()) => {
                compressed_buf.resize(size);
                return to_error_code(Ok(()));
            }
            Err(COMPRESS_BUFFER_TOO_SMALL) => compressed_buf.resize(compressed_buf.len().saturating_mul(2)), // Throws
            // SAFETY: same contract.
            Err(OUT_OF_MEMORY) => unsafe { (*arena).grow() }, // Throws
            Err(e) => return make_error_code(e),
        }
    }
}

/// `void compression::allocate_and_compress_nonportable(CompressMemoryArena&,
/// Span<const char>, AppendBuffer<char>&)`
///
/// # Safety
/// `arena` must be constructed, and the span valid and not in `compressed`.
#[export_name = "_ZN5realm4util11compression33allocate_and_compress_nonportableERNS1_19CompressMemoryArenaENS0_4SpanIKcLm18446744073709551615EEERNS0_12AppendBufferIcEE"]
pub unsafe extern "C-unwind" fn allocate_and_compress_nonportable(
    arena: *mut Arena,
    in_ptr: *const u8,
    in_len: usize,
    compressed: &mut AppendBuffer,
) {
    // SAFETY: same contract.
    let input = unsafe { span(in_ptr, in_len) };
    if input.is_empty() {
        compressed.resize(0);
        return;
    }
    let header_size = header_width(input.len());
    compressed.resize(input.len() + header_size); // Throws
    if input.len() > 256 {
        loop {
            // SAFETY: same contract. The arena is only borrowed while zlib does not use it.
            let result = unsafe {
                (*arena).init(); // Throws
                compress_lzfse_or_zlib(input, compressed.as_mut_slice(), 1, arena)
            };
            match result {
                Ok(size) => return compressed.resize(size),
                Err(COMPRESS_BUFFER_TOO_SMALL) => break, // store the data as it is
                // SAFETY: same contract.
                Err(OUT_OF_MEMORY) => unsafe { (*arena).grow() }, // Throws
                Err(e) => throw_system_error(e, None),
            }
        }
    }
    let out = compressed.as_mut_slice();
    write_header(ALG_NONE, input.len(), out);
    out[header_size..].copy_from_slice(input);
}

/// `util::AppendBuffer<char> compression::allocate_and_compress_nonportable(Span<const char>)`
///
/// # Safety
/// The span must be valid, and `ret` writable.
#[export_name = "_ZN5realm4util11compression33allocate_and_compress_nonportableENS0_4SpanIKcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn allocate_and_compress_nonportable_ret(
    ret: *mut AppendBuffer,
    in_ptr: *const u8,
    in_len: usize,
) -> *mut AppendBuffer {
    let mut arena = Arena::new();
    let mut compressed = AppendBuffer::new();
    // SAFETY: same contract.
    unsafe {
        allocate_and_compress_nonportable(&mut arena, in_ptr, in_len, &mut compressed); // Throws
        ret.write(compressed);
    }
    ret
}

// --- decompress ---------------------------------------------------------------------

fn decompress_none(mut compressed: Reader<'_>, mut out: &mut [MaybeUninit<u8>]) -> Result {
    loop {
        let count = out.len().min(compressed.block.len());
        let (head, tail) = out.split_at_mut(count);
        head.write_copy_of_slice(&compressed.block[..count]);
        out = tail;
        compressed.next_block(); // Throws
        if compressed.block.is_empty() || out.is_empty() {
            break;
        }
    }
    if compressed.block.is_empty() && out.is_empty() { Ok(()) } else { Err(INCORRECT_DECOMPRESSED_SIZE) }
}

/// The `ScopeExit` of `decompress_zlib`: `inflateEnd` on every exit,
/// including unwinding out of `next_block()`.
struct InflateEnd(*mut ZStream);
impl Drop for InflateEnd {
    fn drop(&mut self) {
        // SAFETY: the stream was initialized, and is dropped after this guard.
        unsafe { inflateEnd(self.0) };
    }
}

fn decompress_zlib(mut compressed: Reader<'_>, mut out: &mut [MaybeUninit<u8>], has_header: bool) -> Result {
    let mut strm = ZStream::zeroed();
    let strm = &raw mut strm;
    // SAFETY: the stream stays in place until `_cleanup` ends it. For each call,
    // `next_in` and `next_out` have at least `avail_in` and `avail_out` bytes.
    unsafe {
        if inflateInit_(strm, ZLIB_VERSION.as_ptr(), size_of::<ZStream>() as i32) != Z_OK {
            return Err(DECOMPRESS_ERROR);
        }
        let _cleanup = InflateEnd(strm);
        if !has_header {
            inflate_zlib_header(strm);
        }
        loop {
            while !compressed.block.is_empty() {
                (*strm).avail_in = bounded_avail(compressed.block.len());
                (*strm).next_in = compressed.block.as_ptr();
                (*strm).next_out = out.as_mut_ptr().cast();
                (*strm).avail_out = bounded_avail(out.len());
                (*strm).total_in = 0;
                (*strm).total_out = 0;
                let rc = inflate(strm, Z_SYNC_FLUSH);
                compressed.block = &compressed.block[(*strm).total_in as usize..];
                out = &mut out[(*strm).total_out as usize..];
                match rc {
                    Z_OK => {}
                    Z_STREAM_END => {
                        if compressed.block.is_empty() {
                            compressed.next_block(); // Throws
                        }
                        return match (compressed.block, out) {
                            ([], []) => Ok(()),
                            ([], _) => Err(INCORRECT_DECOMPRESSED_SIZE),
                            _ => Err(CORRUPT_INPUT),
                        };
                    }
                    Z_NEED_DICT => return Err(DECOMPRESS_UNSUPPORTED),
                    Z_DATA_ERROR => return Err(CORRUPT_INPUT),
                    Z_BUF_ERROR if (*strm).avail_out != 0 => return Err(CORRUPT_INPUT),
                    Z_BUF_ERROR if out.is_empty() => return Err(INCORRECT_DECOMPRESSED_SIZE),
                    Z_BUF_ERROR => {}
                    _ => unreachable(474),
                }
            }
            compressed.next_block(); // Throws
            if compressed.block.is_empty() {
                break;
            }
        }
        if (*strm).avail_in != 0 && (*strm).avail_out == 0 {
            return Err(INCORRECT_DECOMPRESSED_SIZE);
        }
        Err(CORRUPT_INPUT)
    }
}

fn decompress(compressed: Reader<'_>, out: &mut [MaybeUninit<u8>], algorithm: u8, has_header: bool) -> Result {
    if out.is_empty() {
        return Ok(());
    }
    if compressed.block.is_empty() {
        return Err(INCORRECT_DECOMPRESSED_SIZE);
    }
    match algorithm {
        ALG_NONE => decompress_none(compressed, out),
        ALG_DEFLATE => decompress_zlib(compressed, out, has_header),
        _ => Err(DECOMPRESS_UNSUPPORTED),
    }
}

/// `std::error_code compression::decompress(InputStream&, Span<char>)`
///
/// # Safety
/// `is` must be constructed, and the span valid and not in a block of the stream.
#[export_name = "_ZN5realm4util11compression10decompressERNS0_11InputStreamENS0_4SpanIcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn decompress_stream(is: InputStream, out_ptr: *mut u8, out_len: usize) -> ErrorCode {
    // SAFETY: same contract.
    let (compressed, out) = unsafe { (Reader::new(is), span_mut(out_ptr, out_len)) }; // Throws
    to_error_code(decompress(compressed, out, ALG_DEFLATE, true)) // Throws
}

/// `std::error_code compression::decompress(Span<const char>, Span<char>)`
///
/// # Safety
/// The spans must be valid and must not overlap.
#[export_name = "_ZN5realm4util11compression10decompressENS0_4SpanIKcLm18446744073709551615EEENS2_IcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn decompress_span(
    in_ptr: *const u8,
    in_len: usize,
    out_ptr: *mut u8,
    out_len: usize,
) -> ErrorCode {
    // SAFETY: same contract.
    let (block, out) = unsafe { (span(in_ptr, in_len), span_mut(out_ptr, out_len)) };
    to_error_code(decompress(Reader { stream: None, block }, out, ALG_DEFLATE, true))
}

/// `std::error_code compression::decompress_nonportable(InputStream&, AppendBuffer<char>&)`
///
/// # Safety
/// `is` must be constructed, and its blocks not in `decompressed`.
#[export_name = "_ZN5realm4util11compression22decompress_nonportableERNS0_11InputStreamERNS0_12AppendBufferIcEE"]
pub unsafe extern "C-unwind" fn decompress_nonportable(is: InputStream, decompressed: &mut AppendBuffer) -> ErrorCode {
    // SAFETY: same contract.
    let mut compressed = unsafe { Reader::new(is) }; // Throws
    let Header { algorithm, size: Some(size) } = compressed.header() else {
        return make_error_code(OUT_OF_MEMORY);
    };
    decompressed.resize(size); // Throws
    let out = decompressed.as_mut_slice();
    // SAFETY: `decompress` writes only initialized bytes to `out`.
    let out = unsafe { span_mut(out.as_mut_ptr(), out.len()) };
    to_error_code(decompress(compressed, out, algorithm, false)) // Throws
}

/// `size_t compression::get_uncompressed_size_from_header(InputStream&)`
///
/// # Safety
/// `source` must be constructed.
#[export_name = "_ZN5realm4util11compression33get_uncompressed_size_from_headerERNS0_11InputStreamE"]
pub unsafe extern "C-unwind" fn get_uncompressed_size_from_header(source: InputStream) -> usize {
    // SAFETY: same contract.
    let mut reader = unsafe { Reader::new(source) }; // Throws
    reader.header().size.unwrap_or(usize::MAX) // Throws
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

/// `DecompressInputStreamNone`
#[repr(C)]
struct NoneStream {
    vptr: *const u8,
    source: InputStream,
    current: Span,
}

/// `DecompressInputStreamZlib`
#[repr(C)]
struct ZlibStream {
    vptr: *const u8,
    source: InputStream,
    current: Span,
    strm: ZStream,
    buffer: AppendBuffer,
}
const _: () = assert!(size_of::<NoneStream>() == 32);
const _: () = assert!(offset_of!(ZlibStream, buffer) == 0x90 && size_of::<ZlibStream>() == 0xa8);

/// # Safety
/// `this` and its source must be constructed.
unsafe extern "C-unwind" fn none_next_block(this: *mut NoneStream) -> Span {
    // SAFETY: same contract.
    unsafe {
        let block = (*this).current;
        if block.len != 0 {
            (*this).current = Span::of((*this).source.next_block()); // Throws
        }
        block
    }
}

extern "C" fn none_d1(_this: *mut NoneStream) {}

/// # Safety
/// `this` must come from `operator new`, and is not used again.
unsafe extern "C" fn none_d0(this: *mut NoneStream) {
    // SAFETY: same contract.
    unsafe { operator_delete(this.cast(), size_of::<NoneStream>()) }
}

/// # Safety
/// `this` and its source must be constructed.
unsafe extern "C-unwind" fn zlib_next_block(this: *mut ZlibStream) -> Span {
    // SAFETY: same contract. `next_in` has `avail_in` bytes of the current block, and
    // `next_out` has `avail_out` bytes of the buffer.
    unsafe {
        let strm = &raw mut (*this).strm;
        let buffer = &mut (*this).buffer;
        buffer.resize(buffer.capacity());
        let out = buffer.as_mut_slice();
        (*strm).avail_out = bounded_avail(out.len());
        (*strm).next_out = out.as_mut_ptr();
        loop {
            if (*strm).avail_in == 0 {
                let block = (*this).source.next_block(); // Throws
                (*this).current = Span::of(block);
                if !block.is_empty() {
                    (*strm).next_in = block.as_ptr();
                    (*strm).avail_in = bounded_avail(block.len());
                }
            }
            (*strm).total_out = 0;
            let flush = if (*strm).avail_in != 0 { Z_SYNC_FLUSH } else { Z_FINISH };
            let rc = inflate(strm, flush);
            if (*strm).total_out != 0 {
                let buffer = &mut (*this).buffer;
                buffer.resize((*strm).total_out as usize);
                return Span::of(buffer.as_slice());
            }
            if rc != Z_OK {
                return Span::EMPTY;
            }
        }
    }
}

/// D1 (= D2): `inflateEnd`, `~AppendBuffer`.
///
/// # Safety
/// `this` must be constructed, and is not used again.
unsafe extern "C" fn zlib_d1(this: *mut ZlibStream) {
    // SAFETY: same contract.
    unsafe {
        inflateEnd(&raw mut (*this).strm);
        this.drop_in_place();
    }
}

/// # Safety
/// As for [`zlib_d1`], and `this` must come from `operator new`.
unsafe extern "C" fn zlib_d0(this: *mut ZlibStream) {
    // SAFETY: same contract.
    unsafe {
        zlib_d1(this);
        operator_delete(this.cast(), size_of::<ZlibStream>());
    }
}

/// `make_unique<T>` while the C++ constructor's body runs: if that throws, the members
/// are destroyed and the memory is released.
struct MakeUnique<T>(*mut T);

impl<T> MakeUnique<T> {
    fn new(value: T) -> Self {
        // SAFETY: the memory has the size of `T`.
        unsafe {
            let p = operator_new(size_of::<T>()).cast::<T>(); // Throws
            p.write(value);
            MakeUnique(p)
        }
    }

    fn release(self) -> *mut u8 {
        let p = self.0;
        core::mem::forget(self);
        p.cast()
    }
}

impl<T> Drop for MakeUnique<T> {
    fn drop(&mut self) {
        // SAFETY: `new` made the object, and nothing else owns it.
        unsafe {
            self.0.drop_in_place();
            operator_delete(self.0.cast(), size_of::<T>());
        }
    }
}

/// # Safety
/// `source` must be constructed, and `first` be in its current block.
unsafe fn new_none_stream(source: InputStream, first: &[u8]) -> *mut u8 {
    let stream = MakeUnique::new(NoneStream { vptr: address_point(&VTABLE_NONE), source, current: Span::of(first) }); // Throws
    if first.is_empty() {
        // SAFETY: same contract.
        unsafe { (*stream.0).current = Span::of(source.next_block()) }; // Throws
    }
    stream.release()
}

/// # Safety
/// As for [`new_none_stream`].
unsafe fn new_zlib_stream(source: InputStream, first: &[u8], total_size: usize) -> *mut u8 {
    const MAX_OUT_BUFFER_SIZE: usize = 1024 * 1024;
    let stream = MakeUnique::new(ZlibStream {
        vptr: address_point(&VTABLE_ZLIB),
        source,
        current: Span::EMPTY,
        strm: ZStream::zeroed(),
        buffer: AppendBuffer::new(),
    }); // Throws
    let this = stream.0;
    // SAFETY: the stream does not move after this. `msg` is null or a static string.
    unsafe {
        let buffer = &mut (*this).buffer;
        buffer.reserve(total_size.min(MAX_OUT_BUFFER_SIZE)); // Throws
        let strm = &raw mut (*this).strm;
        if inflateInit_(strm, ZLIB_VERSION.as_ptr(), size_of::<ZStream>() as i32) != Z_OK {
            // C++ crashes if there is no message.
            let msg = (*strm).msg;
            let msg = if msg.is_null() { c"" } else { CStr::from_ptr(msg) };
            throw_system_error(DECOMPRESS_ERROR, Some(msg));
        }
        inflate_zlib_header(strm);
        (*strm).avail_in = bounded_avail(first.len());
        (*strm).next_in = first.as_ptr();
        (*this).current = Span::of(&first[(*strm).avail_in as usize..]);
    }
    stream.release()
}

/// `std::unique_ptr<InputStream> compression::decompress_nonportable_input_stream(InputStream&, size_t&)`
///
/// # Safety
/// `source` must be constructed, and outlive the result. `ret` must be writable.
#[export_name = "_ZN5realm4util11compression35decompress_nonportable_input_streamERNS0_11InputStreamERm"]
pub unsafe extern "C-unwind" fn decompress_nonportable_input_stream(
    ret: *mut *mut u8,
    source: InputStream,
    total_size: &mut usize,
) -> *mut *mut u8 {
    // SAFETY: same contract.
    unsafe {
        let mut reader = Reader::new(source); // Throws
        let header = reader.header(); // Throws
        if let Some(size) = header.size {
            *total_size = size;
        }
        ret.write(match header {
            Header { algorithm: ALG_NONE, size: Some(_) } => new_none_stream(source, reader.block), // Throws
            Header { algorithm: ALG_DEFLATE, size: Some(size) } => new_zlib_stream(source, reader.block, size), // Throws
            _ => ptr::null_mut(),
        });
    }
    ret
}
