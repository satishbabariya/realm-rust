//! Port of `realm/impl/output_stream.cpp` and of `_impl::ArrayWriterBase`: where nodes are written to.
//!
//! Compaction and copies of a file go through [`OutputStream`]. This is format-critical: a checksum replaces
//! the first word of the header of a node, and the refs are the offsets in the file.

#![forbid(unsafe_code)]

use core::cell::{Cell, RefCell};

use crate::error::Error;
use crate::file_stream::FileStream;

/// What is in place of the checksum of a node: "AAAA".
pub(crate) const DUMMY_CHECKSUM: [u8; 4] = *b"AAAA";

/// `_impl::ArrayWriterBase`
pub(crate) trait ArrayWriter {
    /// `write_array(data, size, checksum)`: writes a node, with [`DUMMY_CHECKSUM`] in place of its first four
    /// bytes. Returns the ref that it has there.
    fn write_array(&self, node: &[u8]) -> Result<usize, Error>;
}

/// `_impl::OutputStream`: writes the nodes of a new file, one after the other.
pub(crate) struct OutputStream<'a> {
    stream: RefCell<FileStream<'a>>,
    next_ref: Cell<usize>,
}

impl<'a> OutputStream<'a> {
    pub(crate) fn new(stream: FileStream<'a>) -> Self {
        OutputStream { stream: RefCell::new(stream), next_ref: Cell::new(0) }
    }

    /// `write(data, size)`
    pub(crate) fn write(&self, bytes: &[u8]) -> Result<(), Error> {
        self.stream.borrow_mut().write(bytes)?;
        self.advance(bytes.len());
        Ok(())
    }

    /// Writes what is still in the buffer.
    pub(crate) fn flush(&self) -> Result<(), Error> {
        self.stream.borrow_mut().flush()
    }

    /// `get_ref_of_next_array()`
    pub(crate) fn next_ref(&self) -> usize {
        self.next_ref.get()
    }

    /// Returns the old position.
    fn advance(&self, size: usize) -> usize {
        self.next_ref.replace(self.next_ref.get() + size)
    }
}

impl ArrayWriter for OutputStream<'_> {
    fn write_array(&self, node: &[u8]) -> Result<usize, Error> {
        let mut stream = self.stream.borrow_mut();
        stream.write(&DUMMY_CHECKSUM)?;
        stream.write(&node[DUMMY_CHECKSUM.len()..])?;
        Ok(self.advance(node.len()))
    }
}
