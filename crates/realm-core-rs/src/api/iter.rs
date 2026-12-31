//! [`Iter`]

use core::marker::PhantomData;

use super::error::Result;

/// Something with elements that are found by their index.
pub trait Source<T> {
    fn count(&self) -> Result<usize>;
    fn at(&self, index: usize) -> Result<T>;
}

/// The elements of a list or of results. An error is the last one.
pub struct Iter<'r, S, T> {
    source: &'r S,
    /// `None` until the first element was asked for.
    len: Option<usize>,
    next: usize,
    item: PhantomData<fn() -> T>,
}

impl<'r, S: Source<T>, T> Iter<'r, S, T> {
    pub(super) fn new(source: &'r S) -> Self {
        Iter { source, len: None, next: 0, item: PhantomData }
    }

    fn advance(&mut self) -> Result<Option<T>> {
        let len = match self.len {
            Some(len) => len,
            None => *self.len.insert(self.source.count()?),
        };
        if self.next >= len {
            return Ok(None);
        }
        let element = self.source.at(self.next)?;
        self.next += 1;
        Ok(Some(element))
    }
}

impl<S: Source<T>, T> Iterator for Iter<'_, S, T> {
    type Item = Result<T>;

    fn next(&mut self) -> Option<Self::Item> {
        let element = self.advance();
        if element.is_err() {
            self.len = Some(0);
        }
        element.transpose()
    }
}
