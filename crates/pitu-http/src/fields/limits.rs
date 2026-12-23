//! How much may come out of a few packed bytes.

/// What each field counts beside its name and value. HTTP/2 and HTTP/3 announce their
/// limits with it. See RFC 9113, section 6.5.2, and RFC 9114, section 4.2.2.
pub const OVERHEAD: usize = 32;

/// The most that one head may unpack to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most bytes in names and values, with [`OVERHEAD`] for each field.
    pub bytes: usize,
    /// The most fields. Each part of a cookie is one.
    pub fields: usize,
}

/// Which limit a head is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Excess {
    /// It has too many bytes.
    Bytes,
    /// It has too many fields.
    Fields,
}

/// What came out of a head so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Count {
    /// Bytes in names and values, with [`OVERHEAD`] for each field.
    pub bytes: usize,
    /// The number of fields.
    pub fields: usize,
}

impl Count {
    /// Count one more field.
    pub fn add(&mut self, name: &[u8], value: &[u8]) {
        let field = name.len() + value.len() + OVERHEAD;
        self.bytes = self.bytes.saturating_add(field);
        self.fields += 1;
    }

    /// The limit that this is over.
    pub fn over(&self, limits: &Limits) -> Option<Excess> {
        if self.bytes > limits.bytes {
            Some(Excess::Bytes)
        } else if self.fields > limits.fields {
            Some(Excess::Fields)
        } else {
            None
        }
    }
}
