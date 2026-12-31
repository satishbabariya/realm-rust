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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_int, CStr};
use core::ptr::null_mut;

use crate::throw::throw_runtime_error;

/// An OpenSSL `EVP_MD`.
#[repr(C)]
struct EvpMd([u8; 0]);

/// An OpenSSL `EVP_MD_CTX`.
#[repr(C)]
struct EvpMdCtx([u8; 0]);

extern "C" {
    fn EVP_sha1() -> *const EvpMd;
    fn EVP_sha224() -> *const EvpMd;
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
/// `md` must be from an `EVP_sha*` function whose digest has `N` bytes.
unsafe fn try_digest<const N: usize>(md: *const EvpMd, input: &[u8]) -> Result<[u8; N], &'static CStr> {
    let check = |rc: c_int, error| if rc == 0 { Err(error) } else { Ok(()) };
    let mut size = 0;
    let mut out = [0; N];
    // SAFETY: same contract.
    unsafe {
        let digest = Digest(EVP_MD_CTX_new());
        check(EVP_DigestInit_ex(digest.0, md, null_mut()), c"EVP_DigestInit() failed")?;
        check(EVP_DigestUpdate(digest.0, input.as_ptr(), input.len()), c"EVP_DigestUpdate() failed")?;
        check(EVP_DigestFinal_ex(digest.0, out.as_mut_ptr(), &mut size), c"EVP_DigestFinal_ex() failed")?;
    }
    Ok(out)
}

/// `sha1(in_buffer, in_buffer_size, out_buffer)`. The context is freed before the throw.
pub(crate) fn sha1(input: &[u8]) -> [u8; 20] {
    // SAFETY: a SHA-1 digest has 20 bytes.
    let digest = unsafe { try_digest(EVP_sha1(), input) };
    digest.unwrap_or_else(|error| throw_runtime_error(error.to_bytes())) // Throws
}

/// `hmac_sha224(in, out, key)`
pub(crate) fn hmac_sha224(input: &[u8], key: &[u8; 32]) -> [u8; 28] {
    let mut len = 0;
    let mut out = [0; 28];
    // SAFETY: a SHA-224 digest has 28 bytes.
    unsafe { HMAC(EVP_sha224(), key.as_ptr(), 32, input.as_ptr(), input.len(), out.as_mut_ptr(), &mut len) };
    out
}
