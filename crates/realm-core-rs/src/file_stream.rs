//! `util::File::Streambuf`: a buffer for writes to a file.

#![forbid(unsafe_code)]

use crate::error::Error;
use crate::file::{get_file_pos, seek, File};

pub(crate) struct FileStream<'a> {
    file: &'a File,
    buffer: Vec<u8>,
}

impl<'a> FileStream<'a> {
    /// `Streambuf(file, buffer_size)`. It writes at the position that the file has.
    pub(crate) fn new(file: &'a File, buffer_size: usize) -> Self {
        FileStream { file, buffer: Vec::with_capacity(buffer_size) }
    }

    /// Each write to the file but the last one is whole buffers. So each page of an encrypted file is written once.
    pub(crate) fn write(&mut self, mut bytes: &[u8]) -> Result<(), Error> {
        let size = self.buffer.capacity();
        loop {
            if self.buffer.is_empty() && bytes.len() >= size {
                let (whole, rest) = bytes.split_at(bytes.len() - bytes.len() % size);
                self.write_to_file(whole)?;
                bytes = rest;
            }
            let (now, later) = bytes.split_at(bytes.len().min(size - self.buffer.len()));
            self.buffer.extend_from_slice(now);
            if later.is_empty() {
                return Ok(());
            }
            self.flush()?;
            bytes = later;
        }
    }

    /// Writes what is in the buffer to the file.
    pub(crate) fn flush(&mut self) -> Result<(), Error> {
        if !self.buffer.is_empty() {
            self.write_to_file(&self.buffer)?;
            self.buffer.clear();
        }
        Ok(())
    }

    fn write_to_file(&self, bytes: &[u8]) -> Result<(), Error> {
        let pos = get_file_pos(self.file)?;
        self.file.write(pos, bytes)?;
        seek(self.file, pos + bytes.len() as i64)
    }
}
