//! Rust panics abort the process; an [`Error`](crate::error::Error) unwinds.
//!
//! The crate is built with `panic = "unwind"`, so that an error can unwind to the function that catches it. A panic (an
//! overflow check, an index out of bounds) must not take the same road, because a format bug would turn into an error
//! that the user can ignore. The hook installed here runs before a panic starts to unwind, prints the message and
//! aborts. `Error::throw` uses `resume_unwind`, which does not call the hook.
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
