//! A change of maintenance mode on open connections.

use crate::command::{BINARY, Pitu};
use crate::fpm::Fpm;
use crate::frames::{Http2, fields};
use crate::php::Place;
use crate::secure::Certificates;
use crate::support::{
    App, PATIENCE, Proxy, Wire, file, free_port, get, header, site, status, write_config,
};

const CLOSED: &str = "[sites.maintenance]\nretry_after_seconds=77\n";

#[test]
fn maintenance_missing_page_at_start_affects_only_its_site() {
    let other = App::echo("other");
    let path = file("missing.toml");
    let config = format!(
        "{}{CLOSED}page='/var/lib/pitu/pages/missing-23.html'\n\
         [[sites]]\nhost='other.example.com'\nport={}\n",
        site(free_port(), ""),
        other.port
    );
    write_config(&path, &config);
    let location = format!("{}:8:6:", path.display());
    let mut command = std::process::Command::new(BINARY);
    command
        .arg("--serve")
        .arg(&path)
        .args(["--listen", "127.0.0.1:0"]);
    let pitu = Pitu::launch(&mut command, path);
    assert!(
        pitu.notes.iter().any(|line| line.contains(&location)
            && line.contains("example.com")
            && line.contains("page")),
        "{:?}",
        pitu.notes
    );

    let mut visitor = Wire::open(pitu.address);
    visitor.send(get("/"));
    let head = visitor.head().unwrap();
    assert_eq!(status(&head), 503);
    assert_eq!(header(&head, "retry-after"), Some("77"));
    assert_eq!(visitor.body(&head).unwrap(), b"503 Service Unavailable\n");
    assert_eq!(
        visitor.ask("GET / HTTP/1.1\r\nHost: other.example.com\r\n\r\n"),
        (200, "other".into())
    );
}

#[test]
fn maintenance_with_the_application_stopped_and_a_site_beside_it() {
    let other = App::echo("other");
    let config = format!(
        "{}{CLOSED}[[sites]]\nhost='other.example.com'\nport={}\n",
        site(free_port(), "restart_wait_seconds=0"),
        other.port
    );
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut visitor = proxy.connect();
    visitor.send(get("/"));
    let head = visitor.head().unwrap();
    assert_eq!(status(&head), 503);
    assert_eq!(header(&head, "retry-after"), Some("77"));
    assert_eq!(header(&head, "cache-control"), Some("no-store"));
    assert_eq!(visitor.body(&head).unwrap(), b"503 Service Unavailable\n");
    assert_eq!(
        visitor.ask("GET / HTTP/1.1\r\nHost: other.example.com\r\n\r\n"),
        (200, "other".into())
    );
    visitor.send("GET /chat HTTP/1.1\r\nHost: example.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
    assert_eq!(status(&visitor.head().unwrap()), 503);
    assert_eq!(other.heads().len(), 1);
}

#[test]
fn maintenance_skips_php_files_and_uploads() {
    let place = Place::new();
    place.write("public/app.css", "body {}");
    let fpm = Fpm::page(1, "app");
    let proxy = Proxy::serve(&(place.config(&fpm.socket) + CLOSED), PATIENCE);
    let post = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 2097152\r\nExpect: 100-continue\r\n\r\n";
    let conditional = "GET /app.css HTTP/1.1\r\nHost: example.com\r\nIf-None-Match: *\r\n\r\n";
    for request in [
        get("/app.css"),
        conditional.into(),
        get("/index.php"),
        post.into(),
    ] {
        let mut visitor = proxy.connect();
        visitor.send(request);
        assert_eq!(status(&visitor.head().unwrap()), 503);
    }
    assert_eq!(fpm.connections(), 0);
}

#[test]
fn maintenance_reload_keeps_an_upload_and_an_open_http1_connection() {
    let app = App::echo("app");
    let config = site(app.port, "");
    let proxy = Proxy::serve(&config, PATIENCE);
    let mut visitor = proxy.connect();
    visitor.send("POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 2\r\n\r\na");
    app.wait_for_request();
    let next = file("reload.toml");
    write_config(
        &next,
        &format!("{config}{CLOSED}[[sites.paths]]\nexact='/up'\npublic=true\n"),
    );
    proxy.live.reload(&next).unwrap();
    visitor.send("b");
    assert_eq!(visitor.response(), Some((200, "appab".into())));
    visitor.send("HEAD / HTTP/1.1\r\nHost: example.com\r\n\r\n");
    assert_eq!(status(&visitor.head().unwrap()), 503);
    assert_eq!(visitor.ask(get("/up")).0, 200);
    assert_eq!(visitor.ask(get("/up/")).0, 503);
    write_config(&next, &config);
    proxy.live.reload(&next).unwrap();
    assert_eq!(visitor.ask(get("/")), (200, "app".into()));
    assert_eq!(app.heads().len(), 3);
}

#[test]
fn maintenance_reload_on_http2_answers_before_data() {
    let app = App::echo("app");
    let certs = Certificates::new("maintenance");
    let client = certs.issue("example.com", &["example.com"]);
    let config = site(app.port, "");
    let proxy = Proxy::secured(&config, certs.path(), PATIENCE);
    let mut h2 = Http2::open(&client, &proxy);
    assert_eq!(h2.status(&fields("GET", "/")), Some(200));
    let next = file("reload.toml");
    write_config(&next, &format!("{config}{CLOSED}"));
    proxy.live.reload(&next).unwrap();
    let mut tls = client.connect(&proxy, "example.com").unwrap();
    tls.send(get("/"));
    let head = tls.head().unwrap();
    assert_eq!(status(&head), 503);
    assert_eq!(
        header(&head, "strict-transport-security"),
        Some("max-age=31536000")
    );
    let stream = h2.start(&fields("POST", "/"));
    assert_eq!(h2.first_status(stream), Some(503));
    assert_eq!(h2.answer(stream).body, b"503 Service Unavailable\n");
    write_config(&next, &config);
    proxy.live.reload(&next).unwrap();
    assert_eq!(h2.status(&fields("GET", "/")), Some(200));
    assert_eq!(app.heads().len(), 2);
}
