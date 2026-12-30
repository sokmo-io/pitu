//! Work after PHP-FPM has reported the end of the request, as with Laravel's `defer()`.

use std::sync::Mutex;
use std::sync::mpsc::channel;

use crate::fpm::Fpm;
use crate::php::Place;
use crate::queue::{send, site};
use crate::support::{PATIENCE, Proxy, eventually, get};

#[test]
fn work_after_the_last_record_leaves_room_for_files_and_loses_no_visitor() {
    let place = Place::new();
    place.write("public/status.txt", "ready");
    let (go, wait) = channel::<()>();
    let wait = Mutex::new(wait);
    let fpm = Fpm::start(1, move |asked| {
        asked.body();
        // END_REQUEST lets Pitu close the connection before the process takes its next visitor.
        asked.answer(format!("\r\n{}", asked.names["REQUEST_URI"]));
        let _ = wait.lock().unwrap().recv();
    });
    let proxy = Proxy::serve(&site(&place, &fpm, 1), PATIENCE);
    let revision = proxy.live.current();
    let pool = revision.folders().of(&revision.config().sites[0]).unwrap();
    let turns = pool.turns().unwrap();
    let mut first = send(&proxy, "192.0.2.1", "/one");
    assert_eq!(first.response(), Some((200, "/one".into())));
    eventually("Pitu closed the connection and gave back the turn", || {
        proxy.load.upstreams.count() == 0 && turns.count() == (0, 0)
    });

    let mut second = send(&proxy, "192.0.2.2", "/two");
    eventually("one request at the socket", || {
        proxy.load.upstreams.count() == 1 && turns.count() == (1, 0)
    });
    let mut third = send(&proxy, "192.0.2.3", "/three");
    eventually("one more waits in Pitu", || turns.count() == (1, 1));
    assert_eq!(
        proxy.connect().ask(get("/status.txt")),
        (200, "ready".into())
    );
    assert_eq!(fpm.connections(), 1);
    assert_eq!(turns.count(), (1, 1));

    go.send(()).unwrap();
    assert_eq!(second.response(), Some((200, "/two".into())));
    eventually("the queue has emptied", || turns.count() == (1, 0));
    drop(go);
    assert_eq!(third.response(), Some((200, "/three".into())));
    drop((first, second, third));
    proxy.assert_settles(0);
}
