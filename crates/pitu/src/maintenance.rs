//! The pages of a revision, read before it becomes visible.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use hyper::body::Bytes;
use pitu_config::{Config, ConfigError};
use rustix::fs::{Mode, OFlags, openat};

const PAGE: usize = 1024 * 1024;
const TOTAL: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct Pages {
    files: HashMap<PathBuf, Result<Bytes, String>>,
    pub(crate) problems: Vec<ConfigError>,
}

impl Pages {
    pub(crate) fn load(config: &Config) -> Self {
        let mut files = HashMap::new();
        let mut problems = Vec::new();
        let mut left = TOTAL;
        for site in &config.sites {
            let Some(mode) = &site.maintenance else {
                continue;
            };
            let Some(path) = &mode.page else { continue };
            // Sites sharing a path must see the same result, even if the file changes.
            let page = files
                .entry(path.clone())
                .or_insert_with(|| load_page(path, &mut left));
            if let Err(reason) = page {
                problems.push(mode.page_error(format!("Site {}: {reason}", site.id())));
            }
        }
        Self { files, problems }
    }

    /// Refuse every page that cannot be used, except one that its site was missing before.
    /// That site shows the short text already, and must not hold up a change of the others.
    pub(crate) fn require_new(
        self,
        config: &Config,
        last: &Config,
        old: &Self,
    ) -> Result<Self, ConfigError> {
        let missing = |config: &Config, pages: &Self| -> Vec<(String, PathBuf)> {
            let sites = config.sites.iter().filter_map(|site| {
                let page = site.maintenance.as_ref()?.page.as_ref()?;
                let failed = matches!(pages.files.get(page), Some(Err(_)));
                failed.then(|| (site.id().into_owned(), page.clone()))
            });
            sites.collect()
        };
        let known = missing(last, old);
        // Both lists are in the order of the sites.
        let mut problems = missing(config, &self).into_iter().zip(&self.problems);
        if let Some((_, problem)) = problems.find(|(site, _)| !known.contains(site)) {
            return Err(problem.clone());
        }
        Ok(self)
    }

    pub(crate) fn require_all(self) -> Result<Self, ConfigError> {
        if let Some(problem) = self.problems.first() {
            return Err(problem.clone());
        }
        Ok(self)
    }

    pub(crate) fn get(&self, path: &Path) -> Option<Bytes> {
        self.files.get(path)?.as_ref().ok().cloned()
    }
}

fn load_page(path: &Path, left: &mut usize) -> Result<Bytes, String> {
    let bytes = read(path).map_err(|error| {
        format!("Cannot read the maintenance page ({error}). Check the file and its permissions.")
    })?;
    *left = left.checked_sub(bytes.len()).ok_or_else(|| {
        "The maintenance pages together exceed 16 MiB. Use smaller pages.".to_owned()
    })?;
    Ok(bytes)
}

// The administrator can move Pitu's state to another disk. From pages on,
// each lookup starts at an open directory and refuses links, even across a rename.
fn read(path: &Path) -> io::Result<Bytes> {
    let folder = Path::new(pitu_config::Maintenance::FOLDER);
    if !path.starts_with(folder) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let base = folder.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let relative = path
        .strip_prefix(base)
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    #[cfg(test)]
    let base = test_root().join("pitu");
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY;
    let mut file = File::from(rustix::fs::open(
        base,
        flags | OFlags::DIRECTORY,
        Mode::empty(),
    )?);
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let mut flags = flags | OFlags::NOFOLLOW;
        if parts.peek().is_some() {
            flags |= OFlags::DIRECTORY;
        }
        file = openat(&file, name, flags, Mode::empty())?.into();
    }
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::Error::other("expected a regular file without links"));
    }
    let mut bytes = Vec::new();
    file.take((PAGE + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > PAGE {
        return Err(io::Error::other("the page exceeds 1 MiB"));
    }
    Ok(bytes.into())
}

#[cfg(test)]
fn test_root() -> PathBuf {
    std::env::temp_dir().join(format!(
        "pitu-maintenance-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ))
}

#[cfg(test)]
pub(crate) struct TestFolder(PathBuf);

#[cfg(test)]
impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
impl TestFolder {
    pub(crate) fn path(&self) -> PathBuf {
        self.0.join("pitu")
    }
}

#[cfg(test)]
pub(crate) fn test_folder() -> TestFolder {
    let root = test_root();
    std::fs::create_dir(&root).unwrap();
    let folder = TestFolder(root);
    std::fs::create_dir_all(folder.path().join("pages/shop")).unwrap();
    folder
}

#[cfg(test)]
mod tests {
    use super::test_folder;
    use crate::config::Config;
    use crate::live::Live;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    fn config(name: &str) -> Config {
        Config::parse(&format!(
            "[[sites]]\nhost='example.com'\nport=8001\n[sites.maintenance]\n\
             retry_after_seconds=9\npage='/var/lib/pitu/pages/{name}'"
        ))
        .unwrap()
    }

    #[test]
    fn maintenance_allows_a_link_to_pitu_but_not_to_pages() {
        let folder = test_folder();
        let root = folder.path();
        let disk = folder.0.join("disk");
        fs::rename(&root, &disk).unwrap();
        symlink(&disk, &root).unwrap();
        fs::write(root.join("pages/shop.html"), "back soon").unwrap();
        let path = Path::new("/var/lib/pitu/pages/shop.html");
        let current = Live::new(config("shop.html")).unwrap().current();
        assert_eq!(current.pages.get(path).unwrap(), "back soon");
        fs::rename(root.join("pages"), root.join("elsewhere")).unwrap();
        symlink("elsewhere", root.join("pages")).unwrap();
        let current = Live::new(config("shop.html")).unwrap().current();
        assert!(current.pages.get(path).is_none());
        assert_eq!(current.page_problems().len(), 1);
    }

    #[test]
    fn maintenance_refuses_links_special_files_missing_and_large_pages() {
        let folder = test_folder();
        let root = folder.path();
        let pages = root.join("pages");
        fs::write(root.join("outside"), "private").unwrap();
        symlink("../outside", pages.join("link")).unwrap();
        symlink("..", pages.join("up")).unwrap();
        fs::hard_link(root.join("outside"), pages.join("hard")).unwrap();
        fs::File::create(pages.join("large"))
            .unwrap()
            .set_len(1_048_577)
            .unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(pages.join("pipe"))
                .status()
                .unwrap()
                .success()
        );
        for name in [
            "link",
            "up/outside",
            "hard",
            "large",
            "shop",
            "missing",
            "pipe",
        ] {
            let live = Live::new(config(name)).unwrap();
            let current = live.current();
            let [error] = current.page_problems() else {
                panic!("{name}")
            };
            assert!(
                current
                    .pages
                    .get(&Path::new("/var/lib/pitu/pages").join(name))
                    .is_none()
            );
            assert_eq!(error.location().unwrap().line, 6, "{name}: {error}");
            assert!(error.message().contains("page"), "{name}: {error}");
        }
    }

    #[test]
    fn maintenance_shares_pages_and_bounds_the_whole_revision() {
        use std::fmt::Write as _;
        let folder = test_folder();
        let root = folder.path();
        let mut text = String::new();
        for index in 0..=16 {
            let number = index.min(15);
            fs::File::create(root.join(format!("pages/{number}")))
                .unwrap()
                .set_len(1_048_576)
                .unwrap();
            writeln!(text, "[[sites]]\nhost='{index}.example.com'\nport=8001\nmaintenance.page='/var/lib/pitu/pages/{number}'").unwrap();
        }
        let live = Live::new(Config::parse(&text).unwrap()).unwrap();
        assert_eq!(live.current().page_problems(), []);
        fs::write(root.join("pages/more"), "x").unwrap();
        text.push_str("[[sites]]\nhost='more.example.com'\nport=8001\nmaintenance.page='/var/lib/pitu/pages/more'");
        let config = Config::parse(&text).unwrap();
        let error = crate::config::check_pages(&config).unwrap_err();
        let current = Live::new(config).unwrap().current();
        assert_eq!(current.page_problems(), std::slice::from_ref(&error));
        assert!(
            current
                .pages
                .get(Path::new("/var/lib/pitu/pages/more"))
                .is_none()
        );
        assert_eq!(
            current
                .pages
                .get(Path::new("/var/lib/pitu/pages/15"))
                .unwrap()
                .len(),
            1_048_576
        );
        assert!(error.message().contains("16 MiB"), "{error}");
        assert_eq!(error.location().unwrap().line, 72);
    }

    #[test]
    fn maintenance_lets_other_sites_change_while_a_page_stays_missing() {
        let folder = test_folder();
        let file = folder.path().join("pitu.toml");
        let page = "[sites.maintenance]\npage='/var/lib/pitu/pages/missing'\n";
        let one = format!("[[sites]]\nhost='example.com'\nport=8001\n{page}");
        let two = "[[sites]]\nhost='other.example.com'\nport=8002\n";
        let live = Live::new(Config::parse(&format!("{one}{two}")).unwrap()).unwrap();
        fs::write(&file, format!("{one}{two}access.deny=['192.0.2.1']\n")).unwrap();
        live.reload(&file).unwrap();
        assert_eq!(live.current().page_problems().len(), 1);
        assert!(live.current().config().sites[1].access.is_some());

        // Another site that asks for the same page is a new mistake.
        fs::write(&file, format!("{one}{two}{page}")).unwrap();
        let error = live.reload(&file).unwrap_err().to_string();
        assert!(error.contains(":10:6: Site other.example.com:"), "{error}");

        // A page that was there once is no old problem either.
        fs::write(folder.path().join("pages/missing"), "back soon").unwrap();
        fs::write(&file, format!("{one}{two}")).unwrap();
        live.reload(&file).unwrap();
        fs::remove_file(folder.path().join("pages/missing")).unwrap();
        assert!(live.reload(&file).is_err());
    }

    #[test]
    fn maintenance_only_replaces_the_page_on_a_successful_reload() {
        let folder = test_folder();
        let root = folder.path();
        let page = root.join("pages/shop/open.html");
        fs::write(&page, vec![b'x'; 1_048_576]).unwrap();
        let live = Live::new(config("shop/open.html")).unwrap();
        fs::write(&page, "new").unwrap();
        let file = root.join("pitu.toml");
        fs::write(&file, "[[sites]]\nhost='example.com'\nport=8001\n[sites.maintenance]\npage='/var/lib/pitu/pages/shop/open.html'").unwrap();
        let old = live.current();
        live.reload(&file).unwrap();
        fs::remove_file(page).unwrap();
        let error = live.reload(&file).unwrap_err().to_string();
        assert!(
            error.contains(&format!("{}:5:6:", file.display())),
            "{error}"
        );
        let path = Path::new("/var/lib/pitu/pages/shop/open.html");
        assert_eq!(old.pages.get(path).unwrap().len(), 1_048_576);
        assert_eq!(live.current().pages.get(path).unwrap(), "new");
    }
}
