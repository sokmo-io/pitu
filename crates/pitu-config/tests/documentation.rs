//! Configuration examples that readers can copy. RFCs describe future settings.

use pitu_config::Config;

#[path = "documentation/examples.rs"]
mod examples;

#[test]
fn documented_configurations() {
    let mut errors = Vec::new();
    examples::all(|place, input, invalid| check(place, input, invalid, &mut errors));
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

fn check(place: &str, input: &str, invalid: bool, errors: &mut Vec<String>) {
    match (Config::parse(input), invalid) {
        (Err(error), false) => errors.push(format!("{place}: {error}")),
        (Ok(_), true) => errors.push(format!("{place}: expected the example to fail")),
        _ => {}
    }
}

fn check_examples(name: &str, markdown: &str, errors: &mut Vec<String>) {
    examples::in_page(name, markdown, |place, input, invalid| {
        check(place, input, invalid, errors);
    });
}

#[test]
fn a_deliberate_error_must_still_be_an_error() {
    let mut errors = Vec::new();
    let markdown =
        "<!-- pitu: invalid -->\n```toml\n[[sites]]\nhost = 'example.com'\nport = 8001\n```";
    check_examples("guide.md", &markdown.replace("port", "ports"), &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    check_examples("guide.md", markdown, &mut errors);
    assert_eq!(errors, ["guide.md:2: expected the example to fail"]);
}

#[test]
fn a_longer_fence_is_read_too() {
    let mut errors = Vec::new();
    let markdown = "````toml\n[[sites]]\nhost = 'example.com'\nport = 65536\n````";
    check_examples("guide.md", markdown, &mut errors);
    assert_eq!(errors.len(), 1, "{errors:?}");
}
