//! One step of a response, with the same input and output accounting for both formats.

use std::io;

use zlib_rs::{Deflate, DeflateConfig, DeflateFlush, Status};
use zstd_safe::{
    CCtx, CParameter, InBuffer, OutBuffer, ResetDirective, zstd_sys::ZSTD_EndDirective as End,
};

use crate::compression::Encoding;

pub(super) enum Encoder {
    Gzip(Deflate),
    Zstd(CCtx<'static>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Write,
    Flush,
    Finish,
}

pub(super) struct Progress {
    pub used: usize,
    pub made: usize,
    /// All output of the requested flush or finish has been delivered.
    pub complete: bool,
}

impl Encoder {
    pub(super) fn new(encoding: Encoding) -> Option<Self> {
        Self::with_gzip_level(encoding, 4)
    }

    pub(super) fn for_file(encoding: Encoding) -> Option<Self> {
        Self::with_gzip_level(encoding, 6)
    }

    fn with_gzip_level(encoding: Encoding, level: i32) -> Option<Self> {
        match encoding {
            // The safe constructor asserts success even on allocation failure.
            Encoding::Gzip => std::panic::catch_unwind(|| {
                Self::Gzip(Deflate::new_with_config(DeflateConfig {
                    level,
                    window_bits: 15 + 16, // gzip wrapper
                    ..DeflateConfig::default()
                }))
            })
            .ok(),
            Encoding::Zstd => {
                let mut context = CCtx::try_create()?;
                context
                    .set_parameter(CParameter::CompressionLevel(1))
                    .ok()?;
                context.set_parameter(CParameter::WindowLog(15)).ok()?;
                Some(Self::Zstd(context))
            }
        }
    }

    pub(super) fn encoding(&self) -> Encoding {
        match self {
            Self::Gzip(_) => Encoding::Gzip,
            Self::Zstd(_) => Encoding::Zstd,
        }
    }

    pub(super) fn start(&mut self) -> Option<()> {
        match self {
            Self::Gzip(encoder) => encoder.reset(),
            Self::Zstd(context) => {
                context.reset(ResetDirective::SessionOnly).ok()?;
                // zstd allocates its workspace on the first streaming call. Do that
                // while the server can still send the original answer.
                let mut output = OutBuffer::around(&mut [][..]);
                context
                    .compress_stream2(
                        &mut output,
                        &mut InBuffer::around(&[]),
                        End::ZSTD_e_continue,
                    )
                    .ok()?;
            }
        }
        Some(())
    }

    pub(super) fn step(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: Action,
    ) -> io::Result<Progress> {
        match self {
            Self::Gzip(encoder) => {
                let how = match action {
                    Action::Write => DeflateFlush::NoFlush,
                    Action::Flush => DeflateFlush::SyncFlush,
                    Action::Finish => DeflateFlush::Finish,
                };
                let (read, written) = (encoder.total_in(), encoder.total_out());
                let status = encoder
                    .compress(input, output, how)
                    .map_err(|_| io::Error::other("gzip failed"))?;
                let used = usize::try_from(encoder.total_in() - read).map_err(io::Error::other)?;
                let made =
                    usize::try_from(encoder.total_out() - written).map_err(io::Error::other)?;
                Ok(Progress {
                    used,
                    made,
                    complete: status == Status::StreamEnd
                        || (action == Action::Flush && made < output.len()),
                })
            }
            Self::Zstd(context) => {
                let how = match action {
                    Action::Write => End::ZSTD_e_continue,
                    Action::Flush => End::ZSTD_e_flush,
                    Action::Finish => End::ZSTD_e_end,
                };
                let mut input = InBuffer::around(input);
                let mut output = OutBuffer::around(output);
                let left = context
                    .compress_stream2(&mut output, &mut input, how)
                    .map_err(|_| io::Error::other("zstd failed"))?;
                Ok(Progress {
                    used: input.pos,
                    made: output.pos(),
                    complete: action != Action::Write && left == 0,
                })
            }
        }
    }
}

#[cfg(test)]
impl Encoder {
    /// Make the next input fail inside the library after the head has left.
    pub(super) fn break_stream(&mut self) {
        match self {
            // A finished gzip encoder refuses more input.
            Self::Gzip(_) => assert!(
                self.step(&[], &mut [0; 128], Action::Finish)
                    .unwrap()
                    .complete
            ),
            // A finished zstd encoder starts a new frame. Give it a size the source will exceed.
            Self::Zstd(context) => {
                context.reset(ResetDirective::SessionOnly).unwrap();
                context.set_pledged_src_size(Some(1)).unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zstd_reserves_about_305_kib_before_the_head_leaves() {
        let mut encoder = Encoder::new(Encoding::Zstd).unwrap();
        let size = |encoder: &Encoder| {
            let Encoder::Zstd(context) = encoder else {
                unreachable!()
            };
            context.sizeof()
        };
        encoder.start().unwrap();
        let reserved = size(&encoder);
        assert!(
            (295 * 1024..=315 * 1024).contains(&reserved),
            "{reserved} bytes"
        );
        let mut output = vec![0; super::super::OUTPUT];
        for _ in 0..8 {
            encoder
                .step(&[1; 16384], &mut output, Action::Write)
                .unwrap();
            assert_eq!(size(&encoder), reserved);
        }
        println!("One zstd compressor holds {reserved} bytes");
    }
}
