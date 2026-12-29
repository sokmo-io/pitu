//! Ask the same questions before and after a reload.

use std::fs;
use std::process::Command;

use serde_json::{Value, json};

use crate::support::{App, Proxy, file, header, status, write_config};

#[test]
fn questions_match_the_running_server_after_reload() {
    let app = App::echo("shop");
    let proxy = Proxy::start(app.port);
    let next = file("next.toml");
    let storage = file("images");
    let public = file("public");
    fs::create_dir_all(&storage).unwrap();
    fs::create_dir_all(&public).unwrap();
    fs::write(storage.join("photo.txt"), "shop").unwrap();
    write_config(
        &next,
        &format!(
            "[[sites]]\nid = 'shop'\nhost = 'shop.example.com'\nport = {}\n\
             aliases = ['store.example.com']\nredirect_from = ['www.example.com']\n\
             public = '{}'\nstorage = '{}'\n",
            app.port,
            public.display(),
            storage.display()
        ),
    );
    let questions = file("questions.toml");
    fs::write(
        &questions,
        "
        [[question]]
        url = 'http://store.example.com/checkout'
        site = 'shop'
        [[question]]
        url = 'http://shop.example.com/storage/photo.txt'
        site = 'shop'
        [[question]]
        url = 'http://www.example.com:8080/a%20b'
        redirect = 'http://shop.example.com:8080/a%20b'
        [[question]]
        url = 'http://old.example.com/'
        refused = true
    ",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pitu"))
        .arg("plan")
        .arg(&next)
        .arg("--questions")
        .arg(&questions)
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let answers = report["questions"].as_array().unwrap();
    assert_eq!(answers.len(), 4);

    proxy.live.reload(&next).unwrap();
    for row in answers {
        let url: http::Uri = row["url"].as_str().unwrap().parse().unwrap();
        let mut visitor = proxy.connect();
        visitor.send(format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\n\r\n",
            url.path_and_query().unwrap(),
            url.authority().unwrap()
        ));
        let head = visitor.head().unwrap();
        let observed = match status(&head) {
            200 => json!({"site": String::from_utf8(visitor.body(&head).unwrap()).unwrap()}),
            308 => json!({"redirect": header(&head, "location").unwrap()}),
            421 => json!("refused"),
            _ => panic!("{head}"),
        };
        assert_eq!(row["actual"], observed, "{url}");
    }
    assert_eq!(app.requests(), ["GET /checkout"]);
}
