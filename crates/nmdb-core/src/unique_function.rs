//! `util::UniqueFunction<void()>`: owns a function without arguments.

#![forbid(unsafe_code)]

use core::cell::Cell;

/// `util::UniqueFunction<void()>`.
#[derive(Default)]
pub(crate) struct UniqueFunction(Option<Box<dyn Fn()>>);

impl UniqueFunction {
    pub(crate) fn new(function: impl Fn() + 'static) -> Self {
        UniqueFunction(Some(Box::new(function)))
    }

    /// A function that can be called once only: other calls do nothing.
    pub(crate) fn once(function: impl FnOnce() + 'static) -> Self {
        let function = Cell::new(Some(function));
        Self::new(move || {
            if let Some(function) = function.take() {
                function() // Throws
            }
        })
    }

    pub(crate) const fn empty() -> Self {
        UniqueFunction(None)
    }

    /// Moves the function out. This is then empty.
    pub(crate) fn take(&mut self) -> Self {
        UniqueFunction(self.0.take())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Calls the function, which must not be empty.
    pub(crate) fn call(&self) {
        self.0.as_ref().expect("the function is not empty")() // Throws
    }
}
