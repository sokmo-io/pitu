use super::Pitu;

#[test]
fn a_reload_logs_one_bounded_line_without_the_value() {
    let mut pitu = Pitu::start("keys.toml", 8001);
    let error = pitu.reload("[[sites]]\nhots = 'hidden'\n");
    assert!(
        error.ends_with("keys.toml:2:1: `hots` is no setting. Did you mean `host`?"),
        "{error}"
    );
    assert_eq!(pitu.timed_message(), "Keeping the previous configuration");

    let key = "a".repeat(4096);
    let error = pitu.reload(&format!("[[sites]]\n\"bad\\n\\u001b{key}\" = 'hidden'\n"));
    assert!(error.contains("keys.toml:2:1: unknown field `bad\\n\\u{1b}"));
    assert!(error.len() < 1024 && !error.contains(char::is_control));
    assert!(!error.contains("hidden"));
    assert_eq!(pitu.timed_message(), "Keeping the previous configuration");
}
