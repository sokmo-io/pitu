//! Decode a prefix or a complete response and check the frame boundary.
use super::Encoding;
use zlib_rs::{Inflate, InflateFlush, Status};
use zstd_safe::{DCtx, InBuffer, OutBuffer};

pub fn decode(encoding: Encoding, bytes: &[u8], len: usize, complete: bool) -> Vec<u8> {
    if bytes.is_empty() && !complete {
        return Vec::new();
    }
    let mut output = vec![0; len + 1];
    let size = match encoding {
        Encoding::Gzip => {
            let mut decoder = Inflate::new(true, 31);
            let end = decoder
                .decompress(bytes, &mut output, InflateFlush::NoFlush)
                .unwrap();
            assert_eq!(end == Status::StreamEnd, complete);
            assert_eq!(decoder.total_in(), bytes.len() as u64);
            usize::try_from(decoder.total_out()).unwrap()
        }
        Encoding::Zstd => {
            let mut decoder = DCtx::create();
            let mut input = InBuffer::around(bytes);
            let mut out = OutBuffer::around(&mut output[..]);
            let left = decoder.decompress_stream(&mut out, &mut input).unwrap();
            assert_eq!(left == 0, complete);
            assert_eq!(input.pos, bytes.len());
            out.pos()
        }
    };
    output.truncate(size);
    output
}
