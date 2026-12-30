//! Port of `upstream/src/realm/util/uri.cpp`: `Uri(std::string_view)` (C1 =
//! C2), `try_parse`, `parse`, the five checked setters, `canonicalize`,
//! `get_auth(userinfo, host, port)`, `uri_percent_encode` and
//! `uri_percent_decode`.
//!
//! Layout: `Uri` is five `std::string`s (scheme @0, auth @32, path @64,
//! query @96, frag @128; 160 bytes). `StatusWith<Uri>` is the `Status`
//! (one `bind_ptr<ErrorInfo>`) @0 and `std::optional<Uri>` @8 (payload @8,
//! engaged flag @168; 176 bytes).
//!
//! Heap fidelity. The constructor's `assign(first, last)` calls are
//! `_M_replace` on an empty string: up to 15 bytes stay local, longer ones go
//! through `_M_create(n, 15)`, which rounds a request below 30 up to 30. The
//! setters' `m_x = val` is the library's `_M_assign`. `substr` temporaries are
//! exact-capacity copies, assigned by move. Uri's copy constructor (in
//! `parse`) copies each string exactly. The two string streams are built with
//! libstdc++'s constructor; on the normal path their buffer is freed the way
//! GCC's inlined destructor does it (sized delete) before the library
//! destructor runs. A failing `uri_percent_decode` mirrors the cold path:
//! `__cxa_allocate_exception`, `operator+` (reserve, append, append), the
//! out-of-line `ExceptionWithBacktrace<runtime_error>(std::string&&)`, the
//! temporary's disposal, then the throw.
//!
//! The REALM_ASSERT in `get_auth` is compiled out in this build; `parse`'s
//! `REALM_ASSERT_RELEASE(m_value)` (status_with.hpp:100) is kept.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, MaybeUninit};

use crate::abi::layout as L;
use crate::libstdcxx::StdString;
use crate::status::Status;

/// A C++ `Uri`. Each part has its delimiters, so that the whole is the parts in order.
#[repr(C)]
pub struct Uri {
    scheme: StdString,
    auth: StdString,
    path: StdString,
    query: StdString,
    frag: StdString,
}

/// A C++ `StatusWith<Uri>`: `value` is constructed if `engaged` is true.
#[repr(C)]
pub struct StatusWithUri {
    status: Status,
    value: MaybeUninit<Uri>,
    engaged: bool,
}

const _: () = {
    assert!(size_of::<Uri>() == L::Uri_SIZE);
    assert!(offset_of!(Uri, scheme) == L::Uri_m_scheme);
    assert!(offset_of!(Uri, auth) == L::Uri_m_auth);
    assert!(offset_of!(Uri, path) == L::Uri_m_path);
    assert!(offset_of!(Uri, query) == L::Uri_m_query);
    assert!(offset_of!(Uri, frag) == L::Uri_m_frag);
    assert!(size_of::<StatusWithUri>() == L::StatusWithUri_SIZE);
    assert!(offset_of!(StatusWithUri, status) == L::StatusWithUri_m_status);
    assert!(offset_of!(StatusWithUri, value) == L::StatusWithUri_m_value + L::OptionalUri_payload);
    assert!(offset_of!(StatusWithUri, engaged) == L::StatusWithUri_m_value + L::OptionalUri_engaged);
    assert!(L::StringView_len_then_ptr);
};

// SAFETY: `isalnum` has this signature, and any byte is a valid argument.
unsafe extern "C" {
    pub(crate) safe fn isalnum(c: i32) -> i32;
}

/// A `Uri` that is under construction, or local. The parts before `len` are destroyed with it.
struct UriGuard {
    uri: *mut Uri,
    len: usize,
}

impl Drop for UriGuard {
    fn drop(&mut self) {
        for i in (0..self.len).rev() {
            // SAFETY: the guard owns these parts.
            unsafe { StdString::destroy(self.uri.cast::<StdString>().add(i)) }
        }
    }
}

impl Uri {
    /// `~Uri()`.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    unsafe fn destroy(this: *mut Uri) {
        drop(UriGuard { uri: this, len: 5 });
    }
}

impl Drop for StatusWithUri {
    /// `~StatusWith<Uri>()`: the value, then the status.
    fn drop(&mut self) {
        if self.engaged {
            // SAFETY: the value is constructed.
            unsafe { Uri::destroy(self.value.as_mut_ptr()) }
        }
    }
}
