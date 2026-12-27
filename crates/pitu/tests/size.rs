//! Refuses a file or a function that is too large. What was too large before
//! stands in `size/large-parts.txt`, and that list only gets shorter:
//! `PITU_SIZE=write cargo test -p pitu --test size`. A large part that moves to
//! another file as it is takes its line along by hand.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const FILE: usize = 1000;
const FUNCTION: usize = 100;
/// Tests may be long, and what Cargo builds is not ours.
const NOT_MEASURED: [&str; 2] = ["tests", "target"];

/// Lines of `path` or of `path > function`.
type Parts = BTreeMap<String, usize>;

#[test]
fn nothing_large_grows() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let list = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/size/large-parts.txt");
    let mut now = Parts::new();
    for folder in ["crates", "bench"] {
        for file in rust_files(&root.join(folder)) {
            let name = file.strip_prefix(&root).unwrap().to_str().unwrap();
            now.extend(large_parts(name, &fs::read_to_string(&file).unwrap()));
        }
    }
    assert!(!now.is_empty(), "nothing was measured");

    let listed = read_list(&fs::read_to_string(&list).unwrap());
    let grown = grown(&now, &listed);
    assert!(grown.is_empty(), "\n{}", grown.join("\n"));
    if std::env::var_os("PITU_SIZE").is_some_and(|wish| wish == "write") {
        let lines: Vec<String> = now
            .iter()
            .map(|(part, lines)| format!("{lines} {part}\n"))
            .collect();
        fs::write(&list, lines.concat()).unwrap();
        return;
    }
    let shorter = shorter(&now, &listed);
    assert!(
        shorter.is_empty(),
        "\n{}\nThey got shorter. Run: PITU_SIZE=write cargo test -p pitu --test size",
        shorter.join("\n")
    );
}

fn rust_files(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if !NOT_MEASURED.iter().any(|name| path.ends_with(name)) {
                found.extend(rust_files(&path));
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
    found
}

fn read_list(text: &str) -> Parts {
    text.lines()
        .map(|line| {
            let (lines, part) = line.split_once(' ').unwrap();
            (part.to_owned(), lines.parse().unwrap())
        })
        .collect()
}

/// What is over its limit in one file. The lines are rounded up, so that a
/// repair has a little room: a function to ten, a file to a hundred.
fn large_parts(file: &str, text: &str) -> Parts {
    let lines = without_tests(text);
    let mut parts = Parts::new();
    if lines.len() > FILE {
        parts.insert(file.to_owned(), lines.len().next_multiple_of(100));
    }
    for (name, length) in functions(&lines) {
        if length > FUNCTION {
            let length = length.next_multiple_of(10);
            // A method that two traits give one type counts as the longer one.
            let longest = parts.entry(format!("{file} > {name}")).or_default();
            *longest = length.max(*longest);
        }
    }
    parts
}

/// The lines of a file as rustfmt leaves them, without its module of tests.
fn without_tests(text: &str) -> Vec<&str> {
    let mut kept = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let tests = line == "#[cfg(test)]"
            && lines
                .peek()
                .is_some_and(|next| next.starts_with("mod ") && next.ends_with('{'));
        if tests {
            // An indented brace belongs to something inside.
            lines.by_ref().find(|line| *line == "}");
        } else {
            kept.push(line);
        }
    }
    kept
}

/// Each function with its lines. rustfmt ends it with a brace as far in as it
/// began.
fn functions(lines: &[&str]) -> Vec<(String, usize)> {
    let mut found = Vec::new();
    let mut owner = String::new();
    for (from, line) in lines.iter().enumerate() {
        if *line == "}" {
            owner.clear();
        } else if let Some(name) = owner_of(line) {
            owner = format!("{name}::");
        }
        let Some(name) = function_name(line) else {
            continue;
        };
        if line.ends_with('}') || line.ends_with(';') {
            continue;
        }
        let end = format!("{}}}", &line[..line.len() - line.trim_start().len()]);
        let length = lines[from..].iter().position(|line| *line == end);
        found.push((
            format!("{owner}{name}"),
            length.map_or(1, |length| length + 1),
        ));
    }
    found
}

/// The type that an `impl` at the start of a line is for.
fn owner_of(line: &str) -> Option<&str> {
    let line = line.strip_prefix("impl")?.strip_suffix('{')?;
    let named = line.rsplit(" for ").next()?.trim();
    let named = if named.starts_with('<') {
        named.split_once("> ")?.1
    } else {
        named
    };
    named.split(['<', ' ']).next()
}

fn function_name(line: &str) -> Option<&str> {
    let mut words = line.split_whitespace();
    loop {
        match words.next()? {
            "fn" => return words.next()?.split(['(', '<']).next(),
            "async" | "const" | "unsafe" => {}
            word if word.starts_with("pub") => {}
            _ => return None,
        }
    }
}

fn grown(now: &Parts, listed: &Parts) -> Vec<String> {
    now.iter()
        .filter_map(|(part, lines)| match listed.get(part) {
            None => Some(format!(
                "{part} has {lines} lines. Split it by what it is responsible for."
            )),
            Some(before) if lines > before => Some(format!(
                "{part} grew from {before} to {lines} lines. Take something out of it."
            )),
            Some(_) => None,
        })
        .collect()
}

fn shorter(now: &Parts, listed: &Parts) -> Vec<String> {
    listed
        .iter()
        .filter(|(part, before)| now.get(*part).is_none_or(|lines| lines < before))
        .map(|(part, _)| part.clone())
        .collect()
}

fn function(name: &str, lines: usize) -> String {
    format!("{name}() {{\n{}}}\n", "    step();\n".repeat(lines - 2))
}

#[test]
fn only_what_is_over_the_limit_is_large() {
    let text = function("fn small", 100) + &function("pub(crate) async fn large", 101);
    let parts = large_parts("a.rs", &text);
    assert_eq!(parts, Parts::from([("a.rs > large".to_owned(), 110)]));

    assert!(large_parts("a.rs", &"// line\n".repeat(1000)).is_empty());
    let parts = large_parts("a.rs", &"// line\n".repeat(1001));
    assert_eq!(parts, Parts::from([("a.rs".to_owned(), 1100)]));
}

#[test]
fn a_method_has_the_name_of_its_type() {
    for (start, name) in [
        ("impl Gateway {", "Gateway::run"),
        (
            "impl<B: Body<Data = Bytes> + Unpin> Body for Upload<B> {",
            "Upload::run",
        ),
        ("impl<B> Upload<B> {", "Upload::run"),
        ("impl Facts<'_> {", "Facts::run"),
    ] {
        let method =
            format!("{start}\n    fn run(\n        &self,\n    ) {{\n        step();\n    }}\n}}");
        let lines: Vec<&str> = method.lines().collect();
        assert_eq!(functions(&lines), [(name.to_owned(), 5)], "{start}");
    }
}

#[test]
fn the_tests_beside_the_code_are_not_measured() {
    let tests = format!(
        "#[cfg(test)]\nmod tests {{\n{}}}\n",
        "    // line\n".repeat(2000)
    );
    assert!(large_parts("a.rs", &format!("fn a() {{}}\n{tests}fn b() {{}}\n")).is_empty());
}

#[test]
fn a_listed_part_may_only_get_shorter() {
    let listed = read_list("300 a.rs > long\n200 a.rs > gone\n");
    let same = Parts::from([
        ("a.rs > long".to_owned(), 300),
        ("a.rs > gone".to_owned(), 200),
    ]);
    assert!(grown(&same, &listed).is_empty() && shorter(&same, &listed).is_empty());

    let more = Parts::from([
        ("a.rs > long".to_owned(), 310),
        ("a.rs > new".to_owned(), 110),
    ]);
    assert_eq!(grown(&more, &listed).len(), 2);

    let less = Parts::from([("a.rs > long".to_owned(), 290)]);
    assert_eq!(grown(&less, &listed).len(), 0);
    assert_eq!(shorter(&less, &listed), ["a.rs > gone", "a.rs > long"]);
}
