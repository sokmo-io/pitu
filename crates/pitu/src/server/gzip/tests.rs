use std::collections::VecDeque;

use http::{Request, header};
use http_body_util::BodyExt;
use zlib_rs::{Inflate, InflateFlush};

use super::*;

enum Step {
    Data(Bytes),
    Wait,
    Until(Pin<Box<tokio::time::Sleep>>),
    Cut,
}
struct Pieces(VecDeque<Step>);

impl Body for Pieces {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Part<Self>> {
        match self.0.pop_front() {
            Some(Step::Data(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Some(Step::Wait) => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Some(Step::Until(mut time)) => {
                if time.as_mut().poll(cx).is_pending() {
                    self.0.push_front(Step::Until(time));
                    return Poll::Pending;
                }
                self.poll_frame(cx)
            }
            Some(Step::Cut) => Poll::Ready(Some(Err("cut".into()))),
            None => Poll::Ready(None),
        }
    }
    fn is_end_stream(&self) -> bool {
        self.0.is_empty()
    }
}

fn decode(bytes: &[u8], len: usize, complete: bool) -> Vec<u8> {
    let mut decoder = Inflate::new(true, 31);
    let mut output = vec![0; len + 1];
    let end = decoder
        .decompress(bytes, &mut output, InflateFlush::NoFlush)
        .unwrap();
    assert_eq!(end == Status::StreamEnd, complete);
    assert_eq!(decoder.total_in(), bytes.len() as u64);
    output.truncate(usize::try_from(decoder.total_out()).unwrap());
    output
}

fn begin(pool: &Arc<Pool>, pieces: VecDeque<Step>, flush: bool) -> Gzip<Pieces> {
    Gzip::start(
        Pieces(pieces),
        pool.take(0).unwrap(),
        buffer(OUTPUT).unwrap(),
        flush,
        None,
    )
    .0
}

fn generated(len: usize) -> Bytes {
    let mut state = 12345_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        })
        .collect::<Vec<_>>()
        .into()
}

#[tokio::test(start_paused = true)]
async fn a_small_part_does_not_hold_the_whole_buffer() {
    let pool = Arc::new(Pool::default());
    let mut input = Vec::new();
    let mut pieces = VecDeque::new();
    for row in 0..50 {
        let time = tokio::time::sleep(2 * INTERVAL * row);
        let row = format!("<p>row {row}</p>");
        input.extend_from_slice(row.as_bytes());
        pieces.extend([Step::Until(Box::pin(time)), Step::Data(row.into())]);
    }
    let mut body = begin(&pool, pieces, true);
    let mut parts = Vec::new();
    while let Some(frame) = body.frame().await {
        parts.push(frame.unwrap().into_data().unwrap());
    }
    assert!(parts.len() >= 50, "{}", parts.len());
    assert_eq!(decode(&parts.concat(), input.len(), true), input);
    for part in parts {
        let (length, held) = (part.len(), part.try_into_mut().unwrap().capacity());
        assert!(held < length + 64, "{length} bytes hold {held}");
    }
}

#[tokio::test(start_paused = true)]
async fn every_split_and_pause_round_trips_with_a_slow_reader() {
    let pool = Arc::new(Pool::default());
    for input in [
        Bytes::from(vec![b'a'; 512]),
        generated(513),
        generated(3 * TURN + 7),
    ] {
        let length = input.len();
        let splits: Vec<_> = if length <= 513 {
            (0..=length).collect()
        } else {
            vec![
                0,
                1,
                OUTPUT - 1,
                TURN - 1,
                TURN,
                TURN + 1,
                length - 1,
                length,
            ]
        };
        for split in splits {
            for pauses in 0..8 {
                let mut pieces = VecDeque::new();
                for (i, part) in [input.slice(..split), input.slice(split..)]
                    .into_iter()
                    .enumerate()
                {
                    if pauses & (1 << i) != 0 {
                        pieces.push_back(Step::Wait);
                    }
                    pieces.push_back(Step::Data(part));
                }
                if pauses & 4 != 0 {
                    pieces.push_back(Step::Wait);
                }
                let mut body = begin(&pool, pieces, true);
                let mut bytes = Vec::new();
                let room = if length <= 513 { 13 } else { 1021 };
                body.limit_parts(room);
                assert!(!body.is_end_stream());
                while let Some(frame) = body.frame().await {
                    assert_eq!(body.size_hint().exact(), None);
                    let part = frame.unwrap().into_data().unwrap();
                    assert!(!part.is_empty() && part.len() <= room);
                    bytes.extend_from_slice(&part);
                    if body.is_end_stream() {
                        break;
                    }
                }
                assert!(body.is_end_stream());
                assert_eq!(decode(&bytes, length, true), input);
            }
        }
    }
}

#[tokio::test]
async fn whole_php_returns_the_encoder_but_keeps_its_charge_until_the_last_byte() {
    let pool = Arc::new(Pool::default());
    let _busy: Vec<_> = (0..63).map(|_| pool.take(0).unwrap()).collect();
    let count = Arc::new(Gauge::default());
    for original in [Bytes::from(vec![1; TURN]), generated(TURN)] {
        let data = php::counted(original.clone(), count.hold(TURN));
        let source = Answer::Text(Full::from(data));
        let (mut body, changed) = Gzip::start(
            source,
            pool.take(0).unwrap(),
            buffer(OUTPUT).unwrap(),
            true,
            Some(&count),
        );
        assert_eq!(changed, original[0] == 1);
        assert!(pool.take(0).is_some());
        assert_eq!(count.count(), TURN);
        let size = body.size_hint().exact().unwrap();
        let part = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(size, part.len() as u64);
        assert!(body.is_end_stream());
        drop(body);
        assert_eq!(count.count(), TURN);
        if changed {
            assert_eq!(decode(&part, TURN, true), original);
        } else {
            assert_eq!(part, original);
        }
        drop(part);
        assert_eq!(count.count(), 0);
    }
}

fn poll(body: &mut Gzip<Pieces>) -> Poll<Part<Gzip<Pieces>>> {
    Pin::new(body).poll_frame(&mut Context::from_waker(Waker::noop()))
}

#[tokio::test(start_paused = true)]
async fn only_a_waiting_application_flushes_and_only_every_hundred_milliseconds() {
    let pool = Arc::new(Pool::default());
    let data = || Step::Data(Bytes::from_static(b"abc"));
    for app in [false, true] {
        let mut body = begin(
            &pool,
            [
                data(),
                Step::Wait,
                data(),
                Step::Wait,
                Step::Wait,
                Step::Wait,
                data(),
            ]
            .into(),
            app,
        );
        let Poll::Ready(Some(Ok(first))) = poll(&mut body) else {
            panic!()
        };
        let mut wire = first.into_data().unwrap().to_vec();
        assert_eq!(decode(&wire, 9, false), if app { &b"abc"[..] } else { &[] });
        assert!(poll(&mut body).is_pending());
        tokio::time::advance(Duration::from_millis(99)).await;
        assert!(poll(&mut body).is_pending());
        tokio::time::advance(Duration::from_millis(1)).await;
        match poll(&mut body) {
            Poll::Ready(Some(Ok(next))) if app => {
                wire.extend_from_slice(&next.into_data().unwrap());
                assert_eq!(decode(&wire, 9, false), b"abcabc");
            }
            Poll::Pending if !app => {}
            _ => panic!(),
        }
        wire.extend_from_slice(&body.collect().await.unwrap().to_bytes());
        assert_eq!(decode(&wire, 9, true), b"abcabcabc");
    }
}

#[tokio::test]
async fn a_cut_or_cancelled_answer_never_finishes_and_reuse_starts_a_new_member() {
    let pool = Arc::new(Pool::default());
    let _busy: Vec<_> = (0..63).map(|_| pool.take(0).unwrap()).collect();
    for cancel in [true, false] {
        let mut body = begin(
            &pool,
            [
                Step::Data(Bytes::from_static(b"part")),
                Step::Wait,
                Step::Cut,
            ]
            .into(),
            true,
        );
        assert!(pool.take(0).is_none());
        let bytes = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(decode(&bytes, 4, false), b"part");
        if !cancel {
            assert!(body.frame().await.unwrap().is_err());
        }
        assert!(!body.is_end_stream());
        drop(body);
        let next = begin(&pool, [Step::Data(Bytes::from(vec![5; 512]))].into(), true);
        let output = next.collect().await.unwrap().to_bytes();
        assert_eq!(decode(&output, 512, true), vec![5; 512]);
    }
}

#[tokio::test]
async fn no_free_compressor_changes_only_the_three_representation_headers() {
    let (gateway, ..) = super::super::gateway::tests::gateway_at("", 8001);
    let parts = Request::get("/")
        .header(header::ACCEPT_ENCODING, "gzip")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    let offer = Offer::application(&parts, true);
    let serve = || {
        let mut answer = Response::builder()
            .header(header::CONTENT_LENGTH, 512)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_TYPE, "text/plain")
            .header(header::ETAG, "\"tag\"")
            .body(Answer::Text(Full::from(vec![0; 512])))
            .unwrap();
        gateway.compress(&mut answer, offer.as_ref());
        answer
    };
    let gzip = serve();
    let _busy: Vec<_> = (0..64)
        .map(|_| gateway.compressors.take(0).unwrap())
        .collect();
    let plain = serve();
    assert_eq!(gzip.headers()[header::CONTENT_ENCODING], "gzip");
    assert!(!plain.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(plain.headers()[header::CONTENT_LENGTH], "512");
    assert_eq!(plain.headers()[header::ACCEPT_RANGES], "bytes");
    for name in [header::VARY, header::ETAG] {
        assert_eq!(gzip.headers()[&name], plain.headers()[&name]);
    }
    assert_eq!(plain.headers()[header::ETAG], "W/\"tag\"");
    let bytes = gzip.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        decode(&bytes, 512, true),
        plain.into_body().collect().await.unwrap().to_bytes()
    );
}

#[tokio::test]
async fn an_encoder_error_after_a_flush_cannot_write_a_trailer() {
    let pool = Arc::new(Pool::default());
    let part = || Step::Data(Bytes::from_static(b"page"));
    let mut body = begin(&pool, [part(), Step::Wait, part()].into(), true);
    let bytes = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(decode(&bytes, 4, false), b"page");
    // A finished encoder refuses further input. Discard the trailer here.
    let encoder = body.stream.as_mut().unwrap().loan.encoder();
    assert_eq!(
        encoder.compress(&[], &mut [0; 128], Flush::Finish),
        Ok(Status::StreamEnd)
    );
    assert!(body.frame().await.unwrap().is_err());
    assert!(!body.is_end_stream());
}

#[tokio::test]
async fn a_poll_never_consumes_more_than_one_turn_of_input() {
    let pool = Arc::new(Pool::default());
    let part = || Step::Data(Bytes::from(vec![0; TURN / 4]));
    let mut body = begin(&pool, (0..12).map(|_| part()).collect(), true);
    for left in [8, 4, 0] {
        let _ = poll(&mut body);
        assert_eq!(body.source.0.len(), left);
        assert!(!body.is_end_stream());
    }
    assert!(body.frame().await.unwrap().is_ok());
    assert!(body.is_end_stream());
}
