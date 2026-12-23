//! Where one installation's fetched files go, and where the record of them
//! is: all that the fetch layer knows of an installation's layout.

use crate::cow::Cow;
use crate::Res;
use std::path::{Path, PathBuf};

/// The places a fetch reads and writes. Got from
/// [`Installation::site`](crate::installation::Installation::site): the
/// layout itself is known there. A `!TARGET` and a list's `!DEFINE ROOT` become
/// a directory only here ([`Site::target`], [`Site::tree`], [`Site::repos`])
/// and in the link pass, which resolves [`Site::base`] once for all targets.
/// Who has the Cactus root itself joins `repos/` or `arrangements/` to that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// What the targets of a thornlist are relative to: each starts with the
    /// list's `!DEFINE ROOT`.
    base: PathBuf,
    /// The Cactus root of the installation.
    root: PathBuf,
    /// The installation's own records (`.cactup/`).
    state: PathBuf,
}

impl Site {
    /// For `installation.rs` only.
    pub(crate) fn new(base: PathBuf, root: PathBuf, state: PathBuf) -> Site {
        Site { base, root, state }
    }

    /// The site of an installation at `home`, for tests that have no
    /// `Installation`. Reads nothing.
    #[cfg(test)]
    pub fn of_home(home: &Path) -> Site {
        crate::installation::Installation::at(home).site_for(crate::installation::DEFAULT_ROOT_DIR)
    }

    /// The directory that targets are relative to, for the link pass, which
    /// resolves it once for all of them.
    pub(super) fn base(&self) -> &Path {
        &self.base
    }

    /// The Cactus root of the installation, whatever a list calls it.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory named by a component's `!TARGET`.
    pub fn target(&self, target: &str) -> PathBuf {
        self.base.join(target)
    }

    /// The Cactus root of a list whose `!DEFINE ROOT` is `root`.
    pub fn tree(&self, root: &str) -> PathBuf {
        self.target(root)
    }

    /// The clones of a list whose `!DEFINE ROOT` is `root`.
    pub fn repos(&self, root: &str) -> PathBuf {
        self.tree(root).join("repos")
    }

    /// `path` as a thornlist would name it, the inverse of [`Site::target`];
    /// `None` when no target reaches it.
    pub fn relative<'p>(&self, path: &'p Path) -> Option<&'p Path> {
        path.strip_prefix(&self.base).ok()
    }

    /// The `!DEFINE ROOT` by which a list reaches the tree at `cactus_root`,
    /// or why none does, worded as `thornlist::parse_config_list` wants it.
    pub fn root_name<'p>(&self, cactus_root: &'p Path) -> Result<&'p str, String> {
        self.relative(cactus_root).and_then(Path::to_str).ok_or_else(|| {
            format!(
                "its Cactus root '{}' is not inside the installation '{}'",
                cactus_root.display(),
                self.base.display()
            )
        })
    }

    /// `fetch-state.toml` ([`super::FetchState`]).
    pub fn fetch_state_path(&self) -> PathBuf {
        super::fetch_state_in(&self.state)
    }

    /// The copy-on-write view of the installation, from its record.
    pub fn cow(&self) -> Res<Cow> {
        Ok(Cow::linked_to(crate::installation::meta_in(&self.state)?.linked_to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installation::Installation;

    #[test]
    fn a_target_and_its_name_are_inverse() {
        let site = Site::of_home(Path::new("/some/installation"));
        assert_eq!(site.tree("a/b"), Path::new("/some/installation/a/b"));
        assert_eq!(site.repos("Cactus"), Path::new("/some/installation/Cactus/repos"));
        let arrangements = site.target("Cactus/arrangements");
        assert_eq!(site.relative(&arrangements), Some(Path::new("Cactus/arrangements")));
        assert_eq!(site.relative(Path::new("/some/other/Cactus")), None);
    }

    /// A tree outside the installation has no name in a list, and says so.
    #[test]
    fn a_root_outside_has_no_name() {
        let site = Site::of_home(Path::new("/some/installation"));
        assert_eq!(site.root_name(Path::new("/some/installation/My/Tree")), Ok("My/Tree"));
        assert_eq!(
            site.root_name(Path::new("/some/other/Cactus")).unwrap_err(),
            "its Cactus root '/some/other/Cactus' is not inside the installation '/some/installation'"
        );
    }

    /// The fetch layer and the installation agree about every place known to
    /// both, and `site_for` needs no record to say the same.
    #[test]
    fn the_site_is_the_installations() {
        let tmp = tempfile::tempdir().unwrap();
        let inst = Installation::new("et", tmp.path());
        let before = inst.site_for("My/Tree");
        std::fs::create_dir_all(inst.cactup_dir()).unwrap();
        std::fs::write(inst.meta_path(), "schema = 3\nroot-dir = \"My/Tree\"\nlinked-to = \"/src/et\"\n").unwrap();
        let site = inst.site().unwrap();
        assert_eq!(site, before);
        assert_eq!(site.root(), inst.cactus_root().unwrap());
        assert_eq!(site.tree("My/Tree"), site.root());
        assert_eq!(site.fetch_state_path(), inst.fetch_state_path());
        assert_eq!(site.cow().unwrap().source(), Some(Path::new("/src/et")));
        assert_eq!(Cow::at(&inst).unwrap().source(), Some(Path::new("/src/et")));
    }

    /// The record of an installation that cannot be read is an error, never a
    /// guessed root; what does not need the root still works.
    #[test]
    fn an_unreadable_record_gives_no_site() {
        let tmp = tempfile::tempdir().unwrap();
        let inst = Installation::new("et", tmp.path());
        std::fs::create_dir_all(inst.cactup_dir()).unwrap();
        std::fs::write(inst.meta_path(), "schema = 5\n[claim-overrides\n").unwrap();
        assert!(inst.site().is_err());
        assert!(inst.fetch_state().unwrap().is_none());
    }
}
