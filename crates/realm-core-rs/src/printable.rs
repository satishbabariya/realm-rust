//! `util::Printable`, an argument of `util::format`. The functions that print it are in
//! `to_string.rs`.

use core::marker::PhantomData;

use crate::types::StringData;

/// `util::Printable`: one argument of `util::format`. It borrows what it prints.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Printable<'a> {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
    value: PhantomData<&'a ()>,
}

/// What a `Printable` prints. The pointers are those that it was made with.
pub(crate) enum PrintableView {
    Bool(bool),
    Int(i64),
    Uint(u64),
    Double(f64),
    /// A `std::string_view`.
    Str(StringData),
    /// The data and the address of the function.
    Callback(*const u8, usize),
}

impl<'a> Printable<'a> {
    // `Printable::Type`; the layout check compares these with C++ (see db.rs).
    pub(crate) const BOOL: i32 = 0;
    pub(crate) const INT: i32 = 1;
    pub(crate) const UINT: i32 = 2;
    pub(crate) const DOUBLE: i32 = 3;
    pub(crate) const STRING: i32 = 4;
    pub(crate) const CALLBACK: i32 = 5;

    /// Storage for a C++ constructor to fill in.
    pub const EMPTY: Self = Self::new(0, 0, 0);

    pub(crate) fn view(&self) -> Option<PrintableView> {
        Some(match self.kind {
            Self::BOOL => PrintableView::Bool(self.a != 0),
            Self::INT => PrintableView::Int(self.a as i64),
            Self::UINT => PrintableView::Uint(self.a),
            Self::DOUBLE => PrintableView::Double(f64::from_bits(self.a)),
            Self::STRING => PrintableView::Str(StringData { data: self.b as *const u8, size: self.a as usize }),
            Self::CALLBACK => PrintableView::Callback(self.a as *const u8, self.b as usize),
            _ => return None,
        })
    }

    const fn new(kind: i32, a: u64, b: u64) -> Self {
        Printable { kind, _pad: 0, a, b, value: PhantomData }
    }

    pub const fn uint(v: u64) -> Self {
        Self::new(Self::UINT, v, 0)
    }

    pub const fn int(v: i64) -> Self {
        Self::new(Self::INT, v as u64, 0)
    }

    pub const fn double(v: f64) -> Self {
        Self::new(Self::DOUBLE, v.to_bits(), 0)
    }

    pub fn bytes(text: &'a [u8]) -> Self {
        Self::new(Self::STRING, text.len() as u64, text.as_ptr() as u64)
    }

    /// `Printable(std::string_view)`. Null prints nothing.
    ///
    /// # Safety
    /// The string must be readable, and not modified, during `'a`.
    pub(crate) unsafe fn text(text: StringData) -> Self {
        Self::new(Self::STRING, text.size as u64, text.data as u64)
    }

    /// `print(stream, value)` prints the value.
    ///
    /// # Safety
    /// During `'a`, a call of `print` with a constructed `std::ostream` and `value` must be sound.
    pub(crate) unsafe fn callback(value: *const u8, print: unsafe extern "C-unwind" fn(*mut u8, *const u8)) -> Self {
        Self::new(Self::CALLBACK, value as u64, print as usize as u64)
    }
}

#[cfg(not(test))]
impl<'a> Printable<'a> {
    /// `print(stream, value)` prints the value. `print` is a function, or a closure that captures nothing.
    pub(crate) fn with<T, F>(value: &'a T, _print: F) -> Self
    where
        F: Fn(&mut crate::to_string::OStream, &T) + Copy,
    {
        /// # Safety
        /// `out` must be a constructed `std::ostream`, `value` a `T`, and there must be a value of `F`.
        unsafe extern "C-unwind" fn call<T, F>(out: *mut u8, value: *const u8)
        where
            F: Fn(&mut crate::to_string::OStream, &T) + Copy,
        {
            const { assert!(size_of::<F>() == 0) };
            // SAFETY: same contract. A value without a size can be read from any aligned address.
            unsafe {
                let print = core::ptr::NonNull::<F>::dangling().as_ref();
                print(crate::to_string::OStream::from_raw(out.cast()), &*value.cast()); // Throws
            }
        }
        // SAFETY: the value is borrowed during `'a`, and the caller has an `F`, which is never dropped.
        unsafe { Self::callback(core::ptr::from_ref(value).cast(), call::<T, F>) }
    }
}
