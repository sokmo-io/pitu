//! From the path of a request to the names of a file.
//!
//! A path that can be read in two ways is not repaired. It is no file, and the application
//! gets the request as it came.

use super::kind;

/// The longest name that a file system of Linux allows.
const LONGEST_NAME: usize = 255;
/// So many names a path can have. A public folder has no use for more, and each costs a
/// look at the disk.
const MOST_NAMES: usize = 32;
/// The first name of what lies in the storage folder of a site.
const STORAGE: &[u8] = b"storage";
/// The only name with a dot in front that a visitor may ask for. See RFC 8615.
const WELL_KNOWN: &[u8] = b".well-known";
/// Below these, a file needs no ending. Uploads do not always have one, and neither do some
/// files that other companies look for.
const WITHOUT_ENDING: [&[u8]; 2] = [STORAGE, WELL_KNOWN];

/// A file that a request can be for. Whether it exists is not known yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// It lies in the storage folder, and not in the public one.
    pub in_storage: bool,
    /// The decoded names with `/` in between, without one in front.
    path: Vec<u8>,
    is_hashed: bool,
}

impl Wanted {
    /// The folders on the way, and then the file. There is at least one name. None is empty,
    /// `.` or `..`, and none has a `/` or a zero byte in it.
    pub fn names(&self) -> impl Iterator<Item = &[u8]> {
        self.path.split(|&byte| byte == b'/')
    }

    /// The name of the file itself.
    pub fn name(&self) -> &[u8] {
        self.names().last().unwrap_or_default()
    }

    /// Its name changes with its content, so a browser never has to ask for it again.
    pub fn is_hashed(&self) -> bool {
        self.is_hashed
    }
}

/// The file that the path of a request can mean. `has_storage` says whether the site has a
/// folder of its own for `/storage`.
pub fn find(path: &str, has_storage: bool) -> Option<Wanted> {
    let names = path.strip_prefix('/')?;
    let (first, last) = (names.split('/').next()?, names.rsplit('/').next()?);
    // Most requests for an application end here, before anything is allocated.
    let can_be_special = first.contains('%') || WITHOUT_ENDING.contains(&first.as_bytes());
    if !can_be_special && !last.contains(['.', '%']) {
        return None;
    }

    let mut decoded = Vec::with_capacity(names.len());
    for (index, name) in names.split('/').enumerate() {
        if index >= MOST_NAMES {
            return None;
        }
        if index > 0 {
            decoded.push(b'/');
        }
        let start = decoded.len();
        decode(name, &mut decoded)?;
        let name = &decoded[start..];
        let is_well_known = index == 0 && name == WELL_KNOWN;
        if !(1..=LONGEST_NAME).contains(&name.len())
            || (name[0] == b'.' && !is_well_known)
            || kind::is_php(name)
        {
            return None;
        }
    }
    let mut names = decoded.split(|&byte| byte == b'/');
    let (first, last) = (names.next()?, names.next_back());
    let is_below = last.is_some() && WITHOUT_ENDING.contains(&first);
    if !is_below && kind::ending(last.unwrap_or(first)).is_none() {
        return None;
    }

    // Whatever the public folder has there, only the configuration says where uploads are.
    if let Some(rest) = decoded.strip_prefix(STORAGE) {
        if let Some(rest) = rest.strip_prefix(b"/") {
            return has_storage.then(|| Wanted {
                in_storage: true,
                path: rest.to_vec(),
                is_hashed: false,
            });
        }
        if rest.is_empty() {
            return None;
        }
    }
    Some(Wanted {
        in_storage: false,
        is_hashed: kind::is_hashed(&decoded),
        path: decoded,
    })
}

/// Decode one name, once. Nothing comes back for a broken escape, or for a sign that another
/// program could take for the end of the name.
fn decode(name: &str, into: &mut Vec<u8>) -> Option<()> {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let mut bytes = name.bytes();
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let (high, low) = (digit(bytes.next()?)?, digit(bytes.next()?)?);
            u8::try_from(high * 16 + low).ok()?
        } else {
            byte
        };
        if byte.is_ascii_control() || matches!(byte, b'/' | b'\\') {
            return None;
        }
        into.push(byte);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(path: &str, has_storage: bool) -> Option<(bool, String)> {
        let wanted = find(path, has_storage)?;
        let names: Vec<_> = wanted.names().map(String::from_utf8_lossy).collect();
        Some((wanted.in_storage, names.join("|")))
    }

    #[test]
    fn a_plain_path_names_a_file_of_the_public_folder() {
        for (path, names) in [
            ("/app.css", "app.css"),
            (
                "/build/assets/app-BkX3f9aZ.js",
                "build|assets|app-BkX3f9aZ.js",
            ),
            ("/a%20b.txt", "a b.txt"),
            ("/caf%C3%A9.png", "caf\u{e9}.png"),
            // Decoded once. This is a file with a strange name, and not a hidden one.
            ("/%252e%252e.txt", "%2e%2e.txt"),
            ("/a.b/c.d", "a.b|c.d"),
            ("/app%2Ecss", "app.css"),
            ("/+a+.txt", "+a+.txt"),
            ("/.well-known/security.txt", ".well-known|security.txt"),
            (
                "/.well-known/apple-app-site-association",
                ".well-known|apple-app-site-association",
            ),
        ] {
            let expected = Some((false, names.to_owned()));
            assert_eq!(text(path, false), expected, "{path}");
        }
    }

    #[test]
    fn the_storage_folder_has_the_names_below_it() {
        for (path, expected) in [
            ("/storage/a.png", Some((true, "a.png"))),
            ("/storage/a/b", Some((true, "a|b"))),
            ("/%73torage/a.png", Some((true, "a.png"))),
            ("/%73torage/photo", Some((true, "photo"))),
            ("/%2ewell-known/a", Some((false, ".well-known|a"))),
            ("/storage/storage/a.png", Some((true, "storage|a.png"))),
            // Others, which only look like it.
            ("/Storage/a.png", Some((false, "Storage|a.png"))),
            ("/storages/a.png", Some((false, "storages|a.png"))),
            ("/a/storage/b.png", Some((false, "a|storage|b.png"))),
            ("/storage/", None),
            ("/storage", None),
            ("/storage/.env", None),
            ("/storage/../.env", None),
            ("/storage/.well-known/a.txt", None),
        ] {
            let expected = expected.map(|(storage, names)| (storage, names.to_owned()));
            assert_eq!(text(path, true), expected, "{path}");
            // Without that folder, the application has them.
            let expected = expected.filter(|(in_storage, _)| !in_storage);
            assert_eq!(text(path, false), expected, "{path}");
        }
    }

    #[test]
    fn everything_else_belongs_to_the_application() {
        let long = format!("/{}.css", "a".repeat(252));
        let deep = format!("{}/a.css", "/a".repeat(32));
        for path in [
            // No ending, so it is a page.
            "",
            "*",
            "/",
            "/login",
            "/api/orders/5",
            "/v1.2/orders",
            "/name.",
            "/%6cogin",
            "/%6cogin/photo",
            "/%73torages/photo",
            "/%73torage",
            // A folder.
            "/build/",
            "/a.css/",
            "//a.css",
            "/build//a.css",
            // Out of the folder, in every spelling.
            "/../a.css",
            "/build/../../a.css",
            "/./a.css",
            "/%2e%2e/a.css",
            "/%2E%2e/a.css",
            "/.%2e/a.css",
            "/..%2fa.css",
            "/build%2fa.css",
            "/build%2Fa.css",
            "/..%5ca.css",
            "/..\\a.css",
            // Hidden.
            "/.env",
            "/.env.production",
            "/%2eenv",
            "/%2Eenv.txt",
            "/.git/config.txt",
            "/build/.vite/manifest.json",
            "/a/.well-known/b.txt",
            "/.well-known/.hidden.txt",
            "/.well-known2/b.txt",
            "/...a.css",
            // Code.
            "/index.php",
            "/INDEX.PhP",
            "/index%2ephp",
            "/index.php/a.css",
            "/index.php.bak",
            "/index.php~.txt",
            "/a.php5",
            "/a.phtml",
            "/a.PHAR",
            "/a.pht",
            "/storage/shell.php",
            // Broken, or read in two ways.
            "/a.css%",
            "/a.css%2",
            "/a.css%zz",
            "/a%+1.css",
            "/a.css%00",
            "/a%00.css",
            "/a%0a.css",
            "/a%7f.css",
            &long,
            &deep,
        ] {
            assert_eq!(text(path, false), None, "{path}");
        }
        assert!(text(&format!("/{}.css", "a".repeat(251)), false).is_some());
        assert!(text(&format!("{}/a.css", "/a".repeat(31)), false).is_some());
    }

    #[test]
    fn only_a_build_file_with_a_hash_keeps_its_content() {
        let is_hashed = |path| find(path, true).unwrap().is_hashed();
        assert!(is_hashed("/build/assets/app-BkX3f9aZ.js"));
        assert!(!is_hashed("/build/manifest.json"));
        assert!(!is_hashed("/storage/build/assets/app-BkX3f9aZ.js"));
    }
}
