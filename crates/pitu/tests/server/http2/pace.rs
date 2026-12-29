//! A visitor who sends its uploads one after another on the same connection.

use super::{App, DATA, END, Instant, SECOND, Uploads, Use, fields, ok, serve, site, sleep};

fn reading() -> App {
    App::start(|wire, head| {
        if wire.body(head).is_ok() {
            ok(wire);
        }
        false
    })
}

#[test]
fn ninety_uploads_can_arrive_in_order() {
    let app = reading();
    let (proxy, client, _certificates) = serve("in-order", &site(app.port, ""));
    let uploads = Uploads::start(&proxy, &client, Use::All);
    let mut http2 = uploads.http2;
    http2.wire = http2.wire.patient(SECOND * 30);
    for stream in uploads.streams {
        // More than 20 seconds for all 90, at well above 45 KB per second.
        for _ in 0..2 {
            sleep(SECOND * 14 / 100);
            http2.upload(stream, &[b'a'; 16_384]);
        }
        http2.send(DATA, END, stream, "");
        assert_eq!(http2.answer(stream).status, Some(200), "stream {stream}");
    }
}

#[derive(Clone, Copy)]
enum Sends {
    Nothing,
    Trickle,
    NewUploads,
}

fn times_out(name: &str, sends: Sends) {
    let app = reading();
    let (proxy, client, _certificates) = serve(name, &site(app.port, ""));
    let start = Instant::now();
    let uploads = Uploads::start(&proxy, &client, Use::All);
    let mut http2 = uploads.http2;
    http2.wire = http2.wire.patient(SECOND * 35);
    let waiting = match sends {
        Sends::Nothing => &uploads.streams[..],
        Sends::Trickle => {
            for _ in 0..18 {
                sleep(SECOND);
                http2.send(DATA, 0, uploads.streams[0], "a");
            }
            &uploads.streams[1..]
        }
        Sends::NewUploads => {
            for _ in 0..18 {
                sleep(SECOND);
                let stream = http2.start(&fields("POST", "/"));
                http2.send(DATA, END, stream, "a");
                assert_eq!(http2.answer(stream).status, Some(200));
            }
            &uploads.streams[..]
        }
    };
    for &stream in waiting {
        assert_eq!(http2.answer(stream).status, Some(408), "stream {stream}");
    }
    assert!((SECOND * 19..SECOND * 35).contains(&start.elapsed()));
}

#[test]
fn ninety_silent_uploads_time_out() {
    times_out("all-silent", Sends::Nothing);
}

#[test]
fn a_trickle_on_one_does_not_save_the_others() {
    times_out("one-trickle", Sends::Trickle);
}

#[test]
fn new_uploads_do_not_save_the_old_ones() {
    times_out("new-uploads", Sends::NewUploads);
}
