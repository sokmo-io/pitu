use std::fs;
use std::path::Path;

pub fn all(mut visit: impl FnMut(&str, &str, bool)) {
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

    for page in pages {
        let markdown = fs::read_to_string(&page).unwrap();
        let name = page.strip_prefix(&root).unwrap().display();
        in_page(&name.to_string(), &markdown, &mut visit);
    }
}

pub fn in_page(name: &str, markdown: &str, mut visit: impl FnMut(&str, &str, bool)) {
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
        visit(&place, &input, marker == "<!-- pitu: invalid -->");
        previous = block;
        marker = "";
    }
}
