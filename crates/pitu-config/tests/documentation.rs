//! Configuration examples that readers can copy. RFCs describe future settings.

use pitu_config::Config;
use std::fs;
use std::path::Path;

#[test]
fn documented_configurations() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut pages = vec![root.join("README.md")];
    for directory in ["docs", "docs/guides"] {
        for entry in fs::read_dir(root.join(directory)).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "md") {
                pages.push(path);
            }
        }
    }
    pages.sort();
    let mut errors = Vec::new();
    for page in pages {
        let markdown = fs::read_to_string(&page).unwrap();
        let name = page.strip_prefix(&root).unwrap().display();
        check_examples(&name.to_string(), &markdown, &mut errors);
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

fn check_examples(name: &str, markdown: &str, errors: &mut Vec<String>) {
    const SITE: &str = "[[sites]]\nhost = 'example.com'\nport = 8001\n";
    let mut previous = String::new();
    let mut marker = "";
    let mut lines = markdown.lines().enumerate();
    while let Some((index, line)) = lines.next() {
        let Some(fence) = line
            .trim()
            .strip_suffix("toml")
            .map(str::trim)
            .filter(|fence| fence.starts_with("```") || fence.starts_with("~~~"))
        else {
            marker = line.trim();
            continue;
        };
        let place = format!("{name}:{}", index + 1);
        let mut block = String::new();
        loop {
            let (_, line) = lines
                .next()
                .unwrap_or_else(|| panic!("{place}: unclosed block"));
            if line.trim().starts_with(fence) {
                break;
            }
            block.push_str(line);
            block.push('\n');
        }
        let input = match marker {
            "<!-- pitu: with-site -->" => format!("{SITE}{block}"),
            "<!-- pitu: with-previous -->" => format!("{previous}{block}"),
            _ => block.clone(),
        };
        match (Config::parse(&input), marker == "<!-- pitu: invalid -->") {
            (Err(error), false) => errors.push(format!("{place}: {error}")),
            (Ok(_), true) => errors.push(format!("{place}: expected the example to fail")),
            _ => {}
        }
        previous = block;
        marker = "";
    }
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
