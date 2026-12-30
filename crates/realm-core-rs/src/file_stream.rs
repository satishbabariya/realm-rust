//! `util::File::Streambuf`: a buffer for writes to a file.

#![forbid(unsafe_code)]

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

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        if bytes.len() > self.buffer.capacity() - self.buffer.len() {
            self.flush(); // Throws
            if bytes.len() >= self.buffer.capacity() {
                self.write_to_file(bytes); // Throws
                return;
            }
        }
        self.buffer.extend_from_slice(bytes);
    }

    /// Writes what is in the buffer to the file.
    pub(crate) fn flush(&mut self) {
        if !self.buffer.is_empty() {
            self.write_to_file(&self.buffer); // Throws
            self.buffer.clear();
        }
    }

    fn write_to_file(&self, bytes: &[u8]) {
        let pos = get_file_pos(self.file); // Throws
        self.file.write(pos, bytes); // Throws
        seek(self.file, pos + bytes.len() as i64); // Throws
    }
}
