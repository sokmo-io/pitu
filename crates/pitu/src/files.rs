//! Files that Pitu sends itself, from the public folder of a site.
//!
//! [`path`] decides whether a request can be for a file, [`answer`] what to say about one,
//! and [`kind`] what a name means. They know no disk. [`folder`] opens the files, and never
//! one outside its folder. Whatever is not a file belongs to the application.

pub mod answer;
pub mod folder;
pub mod kind;
pub mod path;

use http::request::Parts;
use http::{HeaderMap, Method};

use path::Wanted;

/// The file that a request can be for. An application gets all others, and those for a file
/// that does not exist.
///
/// One with a body, or for a WebSocket, is `more` than a question for a file. The headers do not
/// say so any more when an application can get them.
pub fn wanted(request: &Parts, more: bool, has_storage: bool) -> Option<Wanted> {
    let is_plain = matches!(request.method, Method::GET | Method::HEAD) && !more;
    is_plain
        .then(|| path::find(request.uri.path(), has_storage))
        .flatten()
}

/// What a request says about the file that it wants. This goes to the disk with it, while the
/// request itself stays, because the application may get it.
#[derive(Debug, Clone)]
pub struct Question {
    is_head: bool,
    headers: HeaderMap,
}

impl Question {
    /// Only an unconditional GET can use the whole original without deciding a range or condition.
    pub(crate) fn whole_build(&self, wanted: &Wanted, prefixes: &[String]) -> bool {
        !self.is_head
            && self.headers.is_empty()
            && !wanted.in_storage
            && kind::is_hashed(&wanted.path, prefixes)
    }

    /// Take what matters out of a request.
    pub fn new(method: &Method, headers: &HeaderMap) -> Self {
        let mut own = HeaderMap::new();
        for name in answer::ASKED {
            for value in headers.get_all(&name) {
                own.append(&name, value.clone());
            }
        }
        Self {
            is_head: method == Method::HEAD,
            headers: own,
        }
    }
}
