//! `realm/util/sha_crypto.cpp`: the hashes that the file format needs. C++ has them from OpenSSL.

#![forbid(unsafe_code)]

use hmac::{Hmac, KeyInit, Mac};
use sha1::{Digest, Sha1};
use sha2::Sha224;

/// `sha1(in_buffer, in_buffer_size, out_buffer)`
pub(crate) fn sha1(input: &[u8]) -> [u8; 20] {
    Sha1::digest(input).into()
}

/// `hmac_sha224(in, out, key)`
pub(crate) fn hmac_sha224(input: &[u8], key: &[u8; 32]) -> [u8; 28] {
    let mut mac = Hmac::<Sha224>::new_from_slice(key).expect("a key can have any size");
    mac.update(input);
    mac.finalize().into_bytes().into()
}
