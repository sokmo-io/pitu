//! What the head of an answer says about its body, in every version of HTTP.

use http::response::Parts;
use http::{HeaderValue, Method, StatusCode, header};

use super::Error;
use crate::lines::length;

/// The body that the visitor gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Extent {
    /// None, whatever the headers say.
    Nothing,
    Length(u64),
    /// Its end shows the length.
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Form {
    pub(crate) extent: Extent,
    /// The length to state. HEAD and 304 state the one that a GET would have. See
    /// RFC 9110, section 8.6.
    pub(crate) length: Option<u64>,
}

impl Form {
    /// `exact` is the length of the body if it is known.
    pub(crate) fn of(answer: &Parts, exact: Option<u64>, asked: &Method) -> Result<Self, Error> {
        let status = answer.status;
        if status.is_informational() {
            return Err(Error::Answer("an interim answer is not an answer"));
        }
        let lengths = answer.headers.get_all(header::CONTENT_LENGTH).iter();
        let announced = length(lengths.map(HeaderValue::as_bytes));
        let announced = announced.map_err(|_| Error::Answer("its length is ambiguous"))?;
        let announced = announced.map(|(length, _)| length);
        let nothing = |length| Self {
            extent: Extent::Nothing,
            length,
        };
        if status == StatusCode::NO_CONTENT || (*asked == Method::CONNECT && status.is_success()) {
            return Ok(nothing(None));
        }
        if *asked == Method::HEAD || status == StatusCode::NOT_MODIFIED {
            return Ok(nothing(announced.or(exact.filter(|&exact| exact > 0))));
        }
        if announced.is_some() && exact.is_some() && announced != exact {
            return Err(Error::Answer("its body has another length"));
        }
        let length = announced.or(exact);
        Ok(Self {
            extent: length.map_or(Extent::Unknown, Extent::Length),
            length,
        })
    }
}
