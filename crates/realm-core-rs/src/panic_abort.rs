//! Rust panics abort the process; C++ exceptions pass through.
//!
//! The crate is built with `panic = "unwind"` so that C++ exceptions can
//! unwind through Rust frames to their C++ handlers. A Rust panic (an
//! overflow check, an index out of bounds) must not take the same road: a
//! C++ `catch (...)` (for example `exception_to_status`) would swallow it and
//! a format bug would turn into a recoverable error. The hook installed here
//! runs before any unwinding starts, prints the panic message and aborts, so
//! panics behave exactly as they did under `panic = "abort"`.
//!
//! It is installed from `.init_array`, so it is in place before any C++
//! static initializer can call into the crate. A `Box` of a zero-sized
//! closure does not allocate, so the hook leaves the heap untouched.

extern "C" fn install() {
    // Non-capturing, so the Box is zero-sized and nothing is allocated.
    std::panic::set_hook(Box::new(|info| {
        eprintln!("{info}");
        std::process::abort();
    }));
}

#[used]
#[link_section = ".init_array"]
static INSTALL: extern "C" fn() = install;
