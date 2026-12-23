//! Writes field sections. See RFC 9204, section 4.5.

use http::StatusCode;

use super::static_table;
use crate::fields::{integer, text};

/// A field section that is being written. It is complete after every header.
#[derive(Debug)]
pub struct Section<'a> {
    output: &'a mut Vec<u8>,
}

impl<'a> Section<'a> {
    /// Start a section at the end of `output`.
    pub fn new(output: &'a mut Vec<u8>) -> Self {
        // It needs no entry of the dynamic table.
        output.extend_from_slice(&[0, 0]);
        Self { output }
    }

    /// Write the status, which comes before every header.
    pub fn status(&mut self, status: StatusCode) {
        self.field(b":status", status.as_str().as_bytes(), false);
    }

    /// Write a header. The name has to be in lower case. Nobody on the way may put a
    /// secret into a table.
    pub fn field(&mut self, name: &[u8], value: &[u8], is_secret: bool) {
        let index = match static_table::find(name, value) {
            Some((index, true)) if !is_secret => {
                return integer::write(self.output, 0xc0, 6, index);
            }
            index => index,
        };
        if let Some((index, _)) = index {
            let secret = if is_secret { 0x20 } else { 0 };
            integer::write(self.output, 0x50 | secret, 4, index);
        } else {
            let secret = if is_secret { 0x10 } else { 0 };
            text::write(self.output, 0x20 | secret, 3, name);
        }
        text::write(self.output, 0, 7, value);
    }
}
