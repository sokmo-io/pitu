use bytes::Bytes;
use http::{Request, Response};
use http_body_util::{BodyExt, Full};

use crate::common::{BODY, Case, LARGE, SMALL, response};

// After 256 KiB of answers HTTP/2 switches to larger batches. Warm those too.
pub const WARM: u32 = 4;

impl Case {
    pub fn small_answer() -> Self {
        Self::new(0, SMALL)
    }

    pub fn large_answer() -> Self {
        Self::new(0, LARGE)
    }

    pub fn large_upload() -> Self {
        Self::new(LARGE, SMALL)
    }

    pub async fn serve<B>(&self, request: Request<B>) -> Response<Full<Bytes>>
    where
        B: BodyExt<Data = Bytes> + Unpin,
        B::Error: std::fmt::Debug,
    {
        self.check_request(&request);
        let mut body = request.into_body();
        let mut left = &BODY[..self.upload];
        while let Some(frame) = body.frame().await {
            let data = frame.unwrap().into_data().unwrap();
            left = left.strip_prefix(&data[..]).unwrap();
        }
        assert_eq!(left, b"");
        response(self.answer)
    }

    pub fn send_http2(&self, id: u32, mut send: impl FnMut(&[u8])) {
        // The same split header frame as in memory.rs.
        for byte in self.headers(id).chunks(1) {
            send(byte);
        }
        for data in self.data(id) {
            send(&data);
        }
    }
}
