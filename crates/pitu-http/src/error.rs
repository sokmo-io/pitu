//! Everything that can end a request.

use std::error::Error as StdError;
use std::{fmt, io};

/// Why a request got no complete answer.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The request cannot be written without a second reading.
    Invalid(&'static str),
    /// The connection was closed, or spoke without a question, before anything of
    /// the request left. [`Exchange::into_request`](crate::Exchange::into_request)
    /// returns the request.
    Unsent,
    /// The body of the request failed.
    Upload(Box<dyn StdError + Send + Sync>),
    /// The body of the request was longer or shorter than announced.
    UploadLength,
    /// The application closed the connection without an answer.
    Closed,
    /// The application closed the connection in the middle of its answer.
    Cut,
    /// The answer breaks a rule.
    Refused(Refusal),
    /// The connection failed while it waited for the answer.
    Io(io::Error),
    /// The head was read already, was not read yet, or the exchange has failed.
    OutOfTurn,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "the request is invalid: {reason}"),
            Self::Unsent => f.write_str("the connection was not usable and nothing was sent"),
            Self::Upload(_) => f.write_str("the request body failed"),
            Self::UploadLength => {
                f.write_str("the request body does not have the length it announces")
            }
            Self::Closed => f.write_str("the application closed the connection without an answer"),
            Self::Cut => f.write_str("the application closed the connection during its answer"),
            Self::Refused(refusal) => write!(f, "the answer was refused: {refusal}"),
            Self::Io(_) => f.write_str("the connection to the application failed"),
            Self::OutOfTurn => f.write_str("this part of the exchange is not next"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Upload(error) => Some(&**error),
            Self::Refused(refusal) => Some(refusal),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<Refusal> for Error {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// Which rule a message breaks. The connection is of no use after that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// The first line of a request is not a method, a target and a version with one
    /// space between them.
    RequestLine,
    /// The method is longer than any that exists.
    Method,
    /// The target is not in the form that the method needs, has a character that no
    /// address may have, or a fragment.
    Target,
    /// The target is longer than allowed.
    TargetTooLong,
    /// A version of HTTP that is not 1.0 or 1.1.
    Version,
    /// The first line of HTTP/2. Its client could not read an answer.
    Preface,
    /// HTTP/1.1 without a Host header, or any request with more than one.
    Host,
    /// The first line is not one of HTTP/1.0 or HTTP/1.1.
    StatusLine,
    /// A line in the head does not end in a carriage return and a line feed.
    LineEnd,
    /// A header has no colon, a space before it, or a character that is not
    /// allowed. Also a header over more than one line.
    HeaderLine,
    /// The head is larger than allowed.
    HeadTooLarge,
    /// The head has more headers than allowed.
    TooManyHeaders,
    /// The fields that stand for the first line in HTTP/2 and HTTP/3 are not there once
    /// and before all others, or there is one that nobody knows.
    Pseudo,
    /// A header that belongs to one connection of HTTP/1.1, in HTTP/2 or HTTP/3.
    ConnectionHeader,
    /// The length is not a number, there are two different ones, or the body has
    /// another one.
    Length,
    /// A length together with a transfer coding.
    TwoFramings,
    /// A transfer coding that is not `chunked` alone. In an answer also one in
    /// HTTP/1.0.
    TransferCoding,
    /// A transfer coding that does not say where a request ends, because `chunked`
    /// is not the last one or there twice, or because HTTP/1.0 does not have it.
    OpenCoding,
    /// The size of a chunk is not a number, or too large to count.
    ChunkSize,
    /// The size of a chunk is too long to write, or the extensions are.
    ChunkLine,
    /// The data of a chunk is not followed by the end of a line.
    ChunkEnd,
    /// A line after the last chunk is not a header.
    Trailer,
    /// There are too many lines after the last chunk, or they are too long together.
    TrailersTooLarge,
    /// An interim answer announces a body.
    InterimBody,
    /// 101 without a question for it, before the end of the request, or for
    /// another protocol.
    Upgrade,
    /// A FastCGI record of a kind, for a request or of a length that is not expected, or one
    /// that refuses the request.
    Record,
    /// A FastCGI answer that ends in the middle of its head.
    HeadEnd,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::RequestLine => "the request line is malformed",
            Self::Method => "the method is too long",
            Self::Target => "the target is malformed",
            Self::TargetTooLong => "the target is too long",
            Self::Version => "the version of HTTP is not supported",
            Self::Preface => "HTTP/2 needs a connection with TLS",
            Self::Host => "the request must have one Host header",
            Self::StatusLine => "the status line is malformed",
            Self::LineEnd => "a line does not end in CR LF",
            Self::HeaderLine => "a header is malformed",
            Self::HeadTooLarge => "the head is too large",
            Self::TooManyHeaders => "there are too many headers",
            Self::Pseudo => "the method, scheme and path must be there once and first",
            Self::ConnectionHeader => "a header belongs to a connection of HTTP/1.1",
            Self::Length => "the length of the body is ambiguous",
            Self::TwoFramings => "the body has a length and a transfer coding",
            Self::TransferCoding => "the transfer coding is not supported",
            Self::OpenCoding => "the transfer coding does not end the body",
            Self::ChunkSize => "the size of a chunk is malformed",
            Self::ChunkLine => "the lines between the chunks are too long",
            Self::ChunkEnd => "a chunk is longer than its size",
            Self::Trailer => "a trailer is malformed",
            Self::TrailersTooLarge => "the trailers are too large",
            Self::InterimBody => "an interim answer has a body",
            Self::Upgrade => "nobody asked to switch to this protocol",
            Self::Record => "a FastCGI record is not allowed",
            Self::HeadEnd => "the head has no end",
        })
    }
}

impl StdError for Refusal {}
