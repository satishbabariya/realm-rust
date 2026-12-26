//! Port of `upstream/src/realm/util/sha_crypto.cpp` (the OpenSSL branch,
//! which is the Linux build): `util::sha1`, `util::sha256`,
//! `util::hmac_sha224`, `util::hmac_sha256`.
//!
//! `sha1` / `sha256` run `message_digest`: `EVP_sha*()` is fetched first,
//! then `EVP_MD_CTX_new`, `EVP_DigestInit_ex(ctx, md, nullptr)`,
//! `EVP_DigestUpdate`, `EVP_DigestFinal_ex`, `EVP_MD_CTX_free`. A zero
//! return from any step frees the context and throws `util::runtime_error`
//! naming the step. The `REALM_ASSERT` on the output size is compiled out.
//! The HMACs are one `HMAC(EVP_sha2xx(), key, 32, in, in_len, out, &len)`.
//!
//! `Span<const uint8_t>` (dynamic extent) is passed as (data, size); the
//! fixed-extent spans are a bare pointer.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_int, CStr};
use core::ptr::null_mut;

use crate::util_exception::throw_util_runtime_error;

/// An OpenSSL `EVP_MD`.
#[repr(C)]
struct EvpMd([u8; 0]);

/// An OpenSSL `EVP_MD_CTX`.
#[repr(C)]
struct EvpMdCtx([u8; 0]);

extern "C" {
    fn EVP_sha1() -> *const EvpMd;
    fn EVP_sha224() -> *const EvpMd;
    fn EVP_sha256() -> *const EvpMd;
    fn EVP_MD_CTX_new() -> *mut EvpMdCtx;
    fn EVP_MD_CTX_free(ctx: *mut EvpMdCtx);
    fn EVP_DigestInit_ex(ctx: *mut EvpMdCtx, md: *const EvpMd, engine: *mut u8) -> c_int;
    fn EVP_DigestUpdate(ctx: *mut EvpMdCtx, d: *const u8, n: usize) -> c_int;
    fn EVP_DigestFinal_ex(ctx: *mut EvpMdCtx, out: *mut u8, n: &mut u32) -> c_int;
    fn HMAC(
        md: *const EvpMd,
        key: *const u8,
        key_len: c_int,
        d: *const u8,
        n: usize,
        out: *mut u8,
        out_len: &mut u32,
    ) -> *mut u8;
}

/// A digest computation, which it frees. OpenSSL's functions fail on a null one.
struct Digest(*mut EvpMdCtx);

impl Drop for Digest {
    fn drop(&mut self) {
        // SAFETY: it is null or from `EVP_MD_CTX_new`, and nothing uses it after this.
        unsafe { EVP_MD_CTX_free(self.0) }
    }
}

/// `message_digest`, up to its throw: an error is the name of the step that failed.
///
/// # Safety
/// `md` must be from an `EVP_sha*` function, `n` bytes readable at `input`, and the
/// size of the digest writable at `out`.
unsafe fn try_digest(md: *const EvpMd, input: *const u8, n: usize, out: *mut u8) -> Result<(), &'static CStr> {
    let check = |rc: c_int, error| if rc == 0 { Err(error) } else { Ok(()) };
    let mut size = 0;
    // SAFETY: same contract.
    unsafe {
        let digest = Digest(EVP_MD_CTX_new());
        check(EVP_DigestInit_ex(digest.0, md, null_mut()), c"EVP_DigestInit() failed")?;
        check(EVP_DigestUpdate(digest.0, input, n), c"EVP_DigestUpdate() failed")?;
        check(EVP_DigestFinal_ex(digest.0, out, &mut size), c"EVP_DigestFinal_ex() failed")
    }
}

/// `message_digest` (unnamed namespace). The context is freed before the throw.
///
/// # Safety
/// As for [`try_digest`].
unsafe fn message_digest(md: *const EvpMd, input: *const u8, n: usize, out: *mut u8) {
    // SAFETY: same contract.
    if let Err(error) = unsafe { try_digest(md, input, n, out) } {
        throw_util_runtime_error(error); // Throws
    }
}

/// `void sha1(const char* in_buffer, size_t in_buffer_size, unsigned char* out_buffer)`.
///
/// # Safety
/// `n` bytes must be readable at `input`, and 20 writable at `out`.
#[export_name = "_ZN5realm4util4sha1EPKcmPh"]
pub unsafe extern "C-unwind" fn sha1(input: *const u8, n: usize, out: *mut u8) {
    // SAFETY: same contract. A SHA-1 digest has 20 bytes.
    unsafe { message_digest(EVP_sha1(), input, n, out) } // Throws
}

/// `void sha256(const char* in_buffer, size_t in_buffer_size, unsigned char* out_buffer)`.
///
/// # Safety
/// `n` bytes must be readable at `input`, and 32 writable at `out`.
#[export_name = "_ZN5realm4util6sha256EPKcmPh"]
pub unsafe extern "C-unwind" fn sha256(input: *const u8, n: usize, out: *mut u8) {
    // SAFETY: same contract. A SHA-256 digest has 32 bytes.
    unsafe { message_digest(EVP_sha256(), input, n, out) } // Throws
}

/// `void hmac_sha224(Span<const uint8_t> in, Span<uint8_t, 28> out, Span<const uint8_t, 32> key)`.
///
/// # Safety
/// `n` bytes must be readable at `input` and 32 at `key`, and 28 writable at `out`.
#[export_name = "_ZN5realm4util11hmac_sha224ENS0_4SpanIKhLm18446744073709551615EEENS1_IhLm28EEENS1_IS2_Lm32EEE"]
pub unsafe extern "C" fn hmac_sha224(input: *const u8, n: usize, out: *mut u8, key: *const u8) {
    let mut len = 0;
    // SAFETY: same contract. A SHA-224 digest has 28 bytes.
    unsafe { HMAC(EVP_sha224(), key, 32, input, n, out, &mut len) };
}

/// `void hmac_sha256(Span<const uint8_t> in, Span<uint8_t, 32> out, Span<const uint8_t, 32> key)`.
///
/// # Safety
/// `n` bytes must be readable at `input`, 32 at `key`, and 32 writable at `out`.
#[export_name = "_ZN5realm4util11hmac_sha256ENS0_4SpanIKhLm18446744073709551615EEENS1_IhLm32EEENS1_IS2_Lm32EEE"]
pub unsafe extern "C" fn hmac_sha256(input: *const u8, n: usize, out: *mut u8, key: *const u8) {
    let mut len = 0;
    // SAFETY: same contract. A SHA-256 digest has 32 bytes.
    unsafe { HMAC(EVP_sha256(), key, 32, input, n, out, &mut len) };
}
