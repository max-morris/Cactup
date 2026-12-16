//! A bundle: what `cactup import` or `cactup install` downloads, in one file
//! made where there is internet access (`cactup bundle`) and used where there
//! is none (spec §8.13). It is a gzipped tar archive, `<name>.sim.gz` or
//! `<name>.th.gz`:
//!
//! - `bundle.toml`, first: the [`Contents`], which names every other member;
//! - the `.sim` file of an import, or the thornlist of an install;
//! - `inputs/<n>/<file>`: each input downloaded by URL, as the server sends
//!   it (an archive is unpacked by the import, which bakes its place into the
//!   tree's fixups);
//! - `downloads/<n>/<file>`: each file downloaded by the thornlist;
//! - `repos/<n>/<n>.pack`: a git pack holding one commit and its files, for
//!   each repository of the thornlist and for the one that the simulation's
//!   `repo-file` inputs are in.
//!
//! A bundle only stands in for the network. Whatever is checked of a download
//! is checked of the bundle's copy, by the same code: a recorded SHA-256, and
//! for a commit its id, since a pack is indexed on arrival
//! (`fetch::git::take_packs`). What a bundle does not hold is downloaded.

use crate::format::{self, Format, Toml};
use crate::inputs::RepoSource;
use crate::Res;
use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The extension of a simulation's bundle.
pub const EXTENSION: &str = ".sim.gz";
/// The extension of an installation's.
pub const INSTALL_EXTENSION: &str = ".th.gz";
const CONTENTS: &str = "bundle.toml";

/// `bundle.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Contents {
    /// The cactup that made it. Only ever read by people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_by: Option<String>,
    /// The bytes that the other members unpack to; set by [`write`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// The `.sim` file's member name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simfile: Option<String>,
    /// What Cactarium said of the simulation's release, for the import to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<Release>,
    /// What an install's bundle installs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<Install>,
    /// The repository of the simulation's `repo-file` inputs, and the commit
    /// to read them at; its packs are in `repo`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sim_repo: Option<SimRepo>,
    #[serde(default, rename = "repo", skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<Repo>,
    #[serde(default, rename = "tip", skip_serializing_if = "Vec::is_empty")]
    pub tips: Vec<Tip>,
    #[serde(default, rename = "download", skip_serializing_if = "Vec::is_empty")]
    pub downloads: Vec<Download>,
    #[serde(default, rename = "input", skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<Download>,
}

/// What was given to `cactup bundle install`: a release, a stack, or (neither
/// of them set) a thornlist file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Install {
    /// The thornlist's member name.
    pub thornlist: String,
    /// The release, as `install` takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// The release as people read it (`master` with its commit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The stack's exact release (`owner/stack@1.2.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
    /// Where to report problems with the stack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<String>,
}

/// What a branch followed by a thornlist was at; the commit is in `repo`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Tip {
    pub url: String,
    pub branch: String,
    /// Whether it is the branch that the remote gives when asked for none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
    pub commit: String,
}

/// A published release with something to warn about.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Release {
    pub slug: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreviewed: bool,
    /// Why it was yanked, when it was; the reason may be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yanked: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SimRepo {
    pub url: String,
    pub commit: String,
}

/// One commit of a repository: found by its id alone, whatever its URL.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Repo {
    pub url: String,
    pub commit: String,
    pub packs: Vec<String>,
}

/// The file that `url` serves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Download {
    pub url: String,
    pub file: String,
}

/// `bundle.toml`'s format. Carried between machines, so read by whatever
/// cactup is there: the version key is `format`, as in a `.sim`.
pub static BUNDLE: Format<Toml> = Format {
    name: "bundle",
    key: "format",
    current: 1,
    upgrades: &[],
    downgrades: &[],
    down_floor: 1,
    frozen_read: false,
    legacy: None,
    replace_whole: &[],
};

/// Whether `file` is gzipped, as a bundle is and a `.sim` (TOML) never is. A
/// pipe is not one: what is read from it here would be gone.
pub fn is_bundle(file: &Path) -> bool {
    let mut magic = [0; 2];
    file.is_file() && std::fs::File::open(file).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == [0x1f, 0x8b]
}

/// Fails when `file`, given where a `.sim` or a thornlist is read, is a bundle.
pub fn refuse(file: &Path) -> Res<()> {
    if is_bundle(file) {
        let hint = match file.to_string_lossy().ends_with(INSTALL_EXTENSION) {
            true => "Install it with `cactup install`.",
            false => "Import it with `cactup import`.",
        };
        bail!("'{}' is a bundle\n{hint}", file.display());
    }
    Ok(())
}

/// An open bundle: unpacked in a temporary directory, removed with it.
#[derive(Debug)]
pub struct Bundle {
    dir: tempfile::TempDir,
    contents: Contents,
    packs: BTreeMap<String, Vec<PathBuf>>,
    tips: Vec<(Tip, gix::ObjectId)>,
    downloads: BTreeMap<String, PathBuf>,
    inputs: BTreeMap<String, PathBuf>,
}

/// The most read of a bundle for its `bundle.toml`.
const MAX_CONTENTS: u64 = 16 << 20;

/// `file`'s `bundle.toml`, its first member; `None` when it has none.
fn read_contents(file: &Path) -> Res<Option<Contents>> {
    let gzipped = std::fs::File::open(file).with_context(|| format!("Failed to open '{}'", file.display()))?;
    let data = flate2::read::GzDecoder::new(std::io::BufReader::new(gzipped)).take(MAX_CONTENTS);
    let mut tar = tar::Archive::new(data);
    // What does not begin as a tar archive is a gzipped something else.
    let Some(Ok(mut first)) = tar.entries().ok().and_then(|mut entries| entries.next()) else { return Ok(None) };
    if !first.path().is_ok_and(|name| name == Path::new(CONTENTS)) {
        return Ok(None);
    }
    let mut text = String::new();
    first.read_to_string(&mut text).with_context(|| format!("'{}' is damaged", file.display()))?;
    format::parse(&text, file, &BUNDLE).map(Some)
}

impl Bundle {
    /// Unpack the bundle `file` in a temporary directory in `parent` (the
    /// inputs directory: a bundle is as big as its inputs).
    pub fn open(file: &Path, parent: &Path, policy: &crate::inputs::SizePolicy) -> Res<Bundle> {
        let Some(contents) = read_contents(file)? else {
            bail!("'{}' is not a bundle made by `cactup bundle`", file.display());
        };
        // They become part of paths and of messages.
        for commit in contents.repos.iter().map(|r| &r.commit).chain(contents.sim_repo.iter().map(|r| &r.commit)) {
            gix::ObjectId::from_hex(commit.as_bytes())
                .with_context(|| format!("'{}' is damaged: \"{}\" is not a commit id", file.display(), commit.escape_debug()))?;
        }
        std::fs::create_dir_all(parent).with_context(|| format!("Failed to create '{}'", parent.display()))?;
        // The prefix that `cache inputs` lists as left by an interruption.
        let dir = tempfile::Builder::new()
            .prefix(".tmp-bundle-")
            .tempdir_in(parent)
            .with_context(|| format!("Failed to create a directory in '{}'", parent.display()))?;
        // `size` leaves out bundle.toml itself.
        let size = contents.size.map(|s| s.saturating_add(MAX_CONTENTS));
        crate::inputs::unpack_bundle(file, dir.path(), size, policy)?;
        // A member named by `bundle.toml`: a file inside the directory,
        // reached through no link.
        let member = |name: &str| -> Res<PathBuf> {
            let (path, meta) = crate::inputs::within(dir.path(), Path::new(name))
                .with_context(|| format!("'{}' is damaged", file.display()))?;
            if !meta.is_file() {
                bail!("'{}' is damaged: {name} is not a file", file.display());
            }
            Ok(path)
        };
        let files = |list: &[Download]| -> Res<BTreeMap<String, PathBuf>> {
            list.iter().map(|d| Ok((d.url.clone(), member(&d.file)?))).collect()
        };
        let (downloads, inputs) = (files(&contents.downloads)?, files(&contents.inputs)?);
        let mut packs = BTreeMap::new();
        for repo in &contents.repos {
            packs.insert(repo.commit.clone(), repo.packs.iter().map(|p| member(p)).collect::<Res<Vec<_>>>()?);
        }
        let mut tips = Vec::new();
        for tip in &contents.tips {
            let commit = gix::ObjectId::from_hex(tip.commit.as_bytes())
                .with_context(|| format!("'{}' is damaged: \"{}\" is not a commit id", file.display(), tip.commit))?;
            tips.push((tip.clone(), commit));
        }
        Ok(Bundle { dir, contents, packs, tips, downloads, inputs })
    }

    /// A copy of the bundle's `.sim` file that stays; see [`Bundle::keep`].
    pub fn keep_simfile(&self, root: &Path) -> Res<PathBuf> {
        match &self.contents.simfile {
            Some(name) => self.keep(root, name),
            None => bail!("The bundle holds an installation, not a simulation\nInstall it with `cactup install`."),
        }
    }

    /// What the bundle installs, and its thornlist's text.
    pub fn install(&self) -> Res<(&Install, String)> {
        match &self.contents.install {
            Some(install) => {
                let (path, _) = crate::inputs::within(self.dir.path(), Path::new(&install.thornlist))
                    .context("The bundle has no usable thornlist")?;
                Ok((install, std::fs::read_to_string(path).context("Failed to read the bundle's thornlist")?))
            }
            None => bail!("The bundle holds a simulation, not an installation\nImport it with `cactup import`."),
        }
    }

    /// A copy of member `name`, a text file, that stays, under `root`
    /// (`~/.cactup/simfiles`), for the installation made from it to name. It
    /// is kept by its content, apart from what Cactarium serves: a bundle
    /// may come from anyone, whatever its `.sim` says that it is.
    pub fn keep(&self, root: &Path, name: &str) -> Res<PathBuf> {
        let (path, _) = crate::inputs::within(self.dir.path(), Path::new(name))
            .with_context(|| format!("The bundle has no usable {name}"))?;
        let sha = crate::update::sha256_hex(&path)?;
        let text = std::fs::read_to_string(&path).with_context(|| format!("Failed to read the bundle's {name}"))?;
        // An owner's name cannot start with a dot.
        let kept = root.join(".bundles").join(&sha[..16]).join(path.file_name().expect("a member has a name"));
        if !std::fs::read_to_string(&kept).is_ok_and(|there| there == text) {
            format::write_atomic(&kept, &text)?;
        }
        Ok(kept)
    }

    /// Say what there is to warn about the simulation's release, as importing
    /// it by name does.
    pub fn warn(&self) {
        let Some(release) = &self.contents.release else { return };
        if let Some(why) = &release.yanked {
            crate::cactarium::warn_yanked(&release.slug, why);
        }
        if release.unreviewed {
            crate::cactarium::warn_unreviewed(&release.slug);
        }
    }

    /// The packs that hold `commit` (a full id); none when it is not here.
    pub fn packs(&self, commit: &str) -> &[PathBuf] {
        self.packs.get(commit).map_or(&[], Vec::as_slice)
    }

    /// What `branch` of the repository at `url` (`None`: its default branch)
    /// was at.
    pub fn tip(&self, url: &str, branch: Option<&str>) -> Option<crate::fetch::git::Tip<'_>> {
        let (tip, commit) = self.tips.iter().find(|(t, _)| t.url == url && branch.map_or(t.default, |b| t.branch == b))?;
        let packs = self.packs(&tip.commit);
        (!packs.is_empty()).then_some(crate::fetch::git::Tip { branch: &tip.branch, commit: *commit, packs })
    }

    /// The copy of what the thornlist downloads from `url`.
    pub fn download(&self, url: &str) -> Option<&Path> {
        self.downloads.get(url).map(PathBuf::as_path)
    }

    /// The copy of what an input downloads from `url`.
    pub fn input(&self, url: &str) -> Option<&Path> {
        self.inputs.get(url).map(PathBuf::as_path)
    }

    /// Where the simulation's `repo-file` inputs come from, when their
    /// repository is here.
    pub fn repo_source(&self) -> Option<RepoSource> {
        let repo = self.contents.sim_repo.as_ref().filter(|r| !self.packs(&r.commit).is_empty())?;
        Some(RepoSource { url: repo.url.clone(), commit: repo.commit.clone() })
    }
}

/// Write the bundle `file`: `contents`, then each member of it from its path
/// on disk. Written beside its place and moved there whole; one already
/// there is replaced only with `overwrite`. Returns its size.
pub fn write(file: &Path, contents: &Contents, members: &[(String, PathBuf)], overwrite: bool) -> Res<u64> {
    let failed = || format!("Failed to write '{}'", file.display());
    let dir = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut sizes = Vec::with_capacity(members.len());
    for (_, path) in members {
        sizes.push(std::fs::metadata(path).with_context(|| format!("Failed to read '{}'", path.display()))?.len());
    }
    // The mode of any new file (0666 less the umask), not a temp file's 0600:
    // it is made to be passed on.
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::Builder::new()
        .prefix(".tmp-bundle-")
        .permissions(std::fs::Permissions::from_mode(0o666))
        .tempfile_in(dir)
        .with_context(failed)?;

    let (progress, renderer) =
        crate::manifest::setup_prodash_with(Some(crate::manifest::progress_level_filter(1)), true);
    let name = file.file_name().unwrap_or(file.as_os_str()).to_string_lossy().into_owned();
    let layout = crate::progress::Layout::for_names([name.as_str()]);
    let mut line = crate::progress::Line::counting(progress.add_child(name.clone()), &name, layout);
    line.phase("writing");
    prodash::Progress::init(
        &mut line,
        Some(sizes.iter().sum::<u64>() as usize),
        Some(prodash::unit::dynamic_and_mode(
            prodash::unit::Bytes,
            prodash::unit::display::Mode::with_throughput().and_percentage(),
        )),
    );
    let written = (|| -> Res<()> {
        // Fast: packs, tarballs and data files barely compress.
        let gzip = flate2::write::GzEncoder::new(std::io::BufWriter::new(temp.as_file()), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gzip);
        let mtime = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let header = |size: u64| {
            let mut header = tar::Header::new_gnu();
            header.set_size(size);
            header.set_mode(0o644);
            header.set_mtime(mtime);
            header
        };
        let contents = Contents { size: Some(sizes.iter().sum()), ..contents.clone() };
        let text = format::render(&contents, &BUNDLE)?;
        tar.append_data(&mut header(text.len() as u64), CONTENTS, text.as_bytes()).with_context(failed)?;
        for ((name, path), size) in members.iter().zip(&sizes) {
            let source = std::fs::File::open(path).with_context(|| format!("Failed to open '{}'", path.display()))?;
            let source = Polled { inner: source.take(*size), progress: &mut line };
            tar.append_data(&mut header(*size), name, source).with_context(failed)?;
        }
        let mut out = tar.into_inner().and_then(flate2::write::GzEncoder::finish).with_context(failed)?;
        std::io::Write::flush(&mut out).with_context(failed)?;
        temp.as_file().sync_all().with_context(failed)
    })();
    drop(line);
    renderer.shutdown_and_wait();
    if gix::interrupt::is_triggered() {
        bail!("Interrupted");
    }
    written?;
    let size = temp.as_file().metadata().with_context(failed)?.len();
    match overwrite {
        true => temp.persist(file).map(drop),
        false => temp.persist_noclobber(file).map(drop),
    }
    .with_context(failed)?;
    Ok(size)
}

/// A reader that counts on `progress` and stops on Ctrl-C.
struct Polled<'a, R, P> {
    inner: R,
    progress: &'a mut P,
}

impl<R: Read, P: prodash::Count> Read for Polled<'_, R, P> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if gix::interrupt::is_triggered() {
            // Not `Interrupted`, which `io::copy` takes as "try again".
            return Err(std::io::Error::other("Interrupted"));
        }
        let n = self.inner.read(buf)?;
        self.progress.inc_by(n);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field set (no `..`): the shape pinned by `current.toml`.
    fn exhaustive_sample() -> Contents {
        let download = |url: &str, file: &str| Download { url: url.into(), file: file.into() };
        Contents {
            made_by: Some("0.1.0".into()),
            size: Some(123_456),
            simfile: Some("bbh-1.2.0.sim".into()),
            release: Some(Release { slug: "someone/bbh@1.2.0".into(), unreviewed: true, yanked: Some("wrong masses".into()) }),
            sim_repo: Some(SimRepo { url: "https://example.org/sims.git".into(), commit: "a".repeat(40) }),
            repos: vec![Repo {
                url: "https://example.org/sims.git".into(),
                commit: "a".repeat(40),
                packs: vec!["repos/0/0.pack".into()],
            }],
            install: Some(Install {
                thornlist: "bbh.th".into(),
                release: Some("master".into()),
                description: Some("master (commit aaaaaaa)".into()),
                stack: Some("et/bbh@1.2.0".into()),
                contact: Some("https://example.org/issues".into()),
            }),
            tips: vec![Tip {
                url: "https://example.org/sims.git".into(),
                branch: "main".into(),
                default: true,
                commit: "a".repeat(40),
            }],
            downloads: vec![download("https://example.org/dist/zlib.tar.gz", "downloads/0/zlib.tar.gz")],
            inputs: vec![download("https://example.org/id.tar.gz", "inputs/0/id.tar.gz")],
        }
    }

    #[test]
    fn the_format_is_pinned() {
        use crate::format::testing::*;
        let (dir, sample) = (fixture_dir("bundle"), exhaustive_sample());
        descriptor_is_consistent(&BUNDLE);
        shape_is_pinned(&BUNDLE, &dir, &sample);
        every_fixture_loads::<Contents, _>(&BUNDLE, &dir);
        newer_is_refused::<Contents, _>(&BUNDLE, CONTENTS, "repo = 7\n", &sample);
    }

    /// Write a bundle of `contents` and `members` (name, content) and open it.
    fn round_trip(tmp: &Path, contents: &Contents, members: &[(&str, &str)]) -> Res<Bundle> {
        let mut on_disk = Vec::new();
        for (i, (name, text)) in members.iter().enumerate() {
            let path = tmp.join(format!("member-{i}"));
            std::fs::write(&path, text).unwrap();
            on_disk.push((name.to_string(), path));
        }
        let file = tmp.join("t.sim.gz");
        write(&file, contents, &on_disk, true)?;
        assert!(is_bundle(&file));
        open(&file, &tmp.join("inputs"))
    }

    /// [`Bundle::open`], asking nothing.
    fn open(file: &Path, parent: &Path) -> Res<Bundle> {
        Bundle::open(file, parent, &crate::inputs::SizePolicy::new(false, false))
    }

    /// `n` bytes that do not compress.
    fn noise(n: u32) -> Vec<u8> {
        (0..n / 4).flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()).collect()
    }

    /// Data that compresses to nearly nothing is unpacked like any other: at
    /// the start of a member, where a whole buffer comes at once, and after
    /// data that does not.
    #[test]
    fn members_that_compress_well_unpack() {
        let tmp = tempfile::tempdir().unwrap();
        let grid = "0.000000000000e+00 ".repeat(400_000);
        let mixed = [noise(3_000_000), vec![0; 5_000_000]].concat();
        let contents = Contents {
            inputs: vec![
                Download { url: "https://example.org/grid".into(), file: "inputs/0/grid".into() },
                Download { url: "https://example.org/mixed".into(), file: "inputs/1/mixed".into() },
            ],
            ..Default::default()
        };
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::write(&a, &grid).unwrap();
        std::fs::write(&b, &mixed).unwrap();
        let file = tmp.path().join("t.sim.gz");
        write(&file, &contents, &[("inputs/0/grid".into(), a), ("inputs/1/mixed".into(), b)], false).unwrap();
        let bundle = open(&file, &tmp.path().join("inputs")).unwrap();
        assert!(std::fs::read(bundle.input("https://example.org/grid").unwrap()).unwrap() == grid.as_bytes());
        assert!(std::fs::read(bundle.input("https://example.org/mixed").unwrap()).unwrap() == mixed);
    }

    /// More than an archive may unpack to is taken when the bundle says so and
    /// the user agrees, and never more than it says.
    #[test]
    fn a_bundle_unpacks_to_what_it_says() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("t.sim.gz");
        let data = tmp.path().join("data");
        std::fs::write(&data, vec![0; 1 << 20]).unwrap();
        write(&file, &Contents::default(), &[("x".into(), data)], false).unwrap();
        let (no, yes) = (crate::inputs::SizePolicy::new(false, false), crate::inputs::SizePolicy::new(false, true));
        let unpack = |size: u64, policy: &crate::inputs::SizePolicy| {
            let dest = tempfile::tempdir().unwrap();
            crate::inputs::unpack_bundle(&file, dest.path(), Some(size), policy).map_err(|e| format!("{e:#}"))
        };
        assert_eq!(unpack(2 << 20, &no), Ok(()));
        let err = unpack(5 << 30, &no).unwrap_err();
        assert!(err.contains("unpacks to 5.0 GiB; pass -y"), "{err}");
        assert_eq!(unpack(5 << 30, &yes), Ok(()));
        assert_eq!(read_contents(&file).unwrap().unwrap().size, Some(1 << 20));
    }

    /// A bit that flipped in transit is noticed, also in a file that has no
    /// hash of its own.
    #[test]
    fn a_damaged_bundle_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("t.sim.gz");
        let data = tmp.path().join("data");
        std::fs::write(&data, noise(400_000)).unwrap();
        write(&file, &Contents::default(), &[("x".into(), data)], false).unwrap();
        let mut bytes = std::fs::read(&file).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        std::fs::write(&file, &bytes).unwrap();
        let err = open(&file, &tmp.path().join("inputs")).unwrap_err();
        assert!(format!("{err:#}").contains("Failed to unpack t.sim.gz"), "{err:#}");
    }

    /// Anything after a commit id would end up in a path.
    #[test]
    fn a_commit_is_an_id() {
        let tmp = tempfile::tempdir().unwrap();
        let contents = Contents {
            sim_repo: Some(SimRepo { url: "https://example.org/x".into(), commit: "../../..".into() }),
            ..Default::default()
        };
        let err = round_trip(tmp.path(), &contents, &[]).unwrap_err();
        assert!(format!("{err:#}").contains("\"../../..\" is not a commit id"), "{err:#}");
    }

    /// Looking at a pipe would take from it what its reader is to read.
    #[test]
    fn a_pipe_is_left_alone() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let (mut from, mut to) = std::io::pipe().unwrap();
        to.write_all(b"\x1f\x8bthe rest").unwrap();
        drop(to);
        assert!(!is_bundle(Path::new(&format!("/proc/self/fd/{}", from.as_raw_fd()))));
        let mut read = Vec::new();
        from.read_to_end(&mut read).unwrap();
        assert_eq!(read, b"\x1f\x8bthe rest");
    }

    #[test]
    fn a_bundle_holds_what_it_was_made_of() {
        let tmp = tempfile::tempdir().unwrap();
        let contents = exhaustive_sample();
        let members = [
            ("bbh-1.2.0.sim", "the sim"),
            ("bbh.th", "the thornlist"),
            ("repos/0/0.pack", "a pack"),
            ("downloads/0/zlib.tar.gz", "zlib"),
            ("inputs/0/id.tar.gz", "data"),
        ];
        let bundle = round_trip(tmp.path(), &contents, &members).unwrap();
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        assert_eq!(read(bundle.input("https://example.org/id.tar.gz").unwrap()), "data");
        assert_eq!(read(bundle.download("https://example.org/dist/zlib.tar.gz").unwrap()), "zlib");
        assert!(bundle.input("https://example.org/dist/zlib.tar.gz").is_none());
        assert_eq!(bundle.packs(&"a".repeat(40)).len(), 1);
        assert!(bundle.packs(&"b".repeat(40)).is_empty());
        assert_eq!(bundle.repo_source().unwrap().commit, "a".repeat(40));
        let tip = |branch| bundle.tip("https://example.org/sims.git", branch).map(|t| t.branch);
        assert_eq!((tip(None), tip(Some("main")), tip(Some("other"))), (Some("main"), Some("main"), None));
        assert!(bundle.tip("https://example.org/other.git", None).is_none());
        // The .sim outlives the bundle, at the same place each time.
        let root = tmp.path().join("simfiles");
        let kept = bundle.keep_simfile(&root).unwrap();
        assert_eq!(kept.file_name().unwrap(), "bbh-1.2.0.sim");
        assert_eq!(bundle.keep_simfile(&root).unwrap(), kept);
        drop(bundle);
        assert_eq!(read(&kept), "the sim");
        // Nothing is left of where it was unpacked.
        assert_eq!(std::fs::read_dir(tmp.path().join("inputs")).unwrap().count(), 0);
    }

    /// What `bundle.toml` names must be in the bundle, and nowhere else.
    #[test]
    fn a_bundle_names_only_its_own_members() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("outside"), "secret").unwrap();
        for name in ["../../outside", "/etc/hostname", "inputs/0/missing", "inputs"] {
            let contents = Contents {
                inputs: vec![Download { url: "https://example.org/x".into(), file: name.into() }],
                ..Default::default()
            };
            let err = round_trip(tmp.path(), &contents, &[("inputs/0/there", "x")]).unwrap_err();
            assert!(format!("{err:#}").contains("is damaged"), "{name}: {err:#}");
        }
    }

    #[test]
    fn what_is_no_bundle_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let gz = tmp.path().join("other.sim.gz");
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            std::fs::File::create(&gz).unwrap(),
            flate2::Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(1);
        header.set_mode(0o644);
        tar.append_data(&mut header, "x", &b"y"[..]).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        let err = open(&gz, &tmp.path().join("inputs")).unwrap_err();
        assert!(format!("{err:#}").contains("is not a bundle made by"), "{err:#}");
        // A `.sim` run through gzip.
        let mut plain = flate2::write::GzEncoder::new(std::fs::File::create(&gz).unwrap(), flate2::Compression::fast());
        std::io::Write::write_all(&mut plain, &b"format = 1\n".repeat(100)).unwrap();
        plain.finish().unwrap();
        let err = open(&gz, &tmp.path().join("inputs")).unwrap_err();
        assert!(format!("{err:#}").contains("is not a bundle made by"), "{err:#}");
        // One cut short in transit.
        let contents = exhaustive_sample();
        let file = tmp.path().join("cut.sim.gz");
        let big = tmp.path().join("big");
        std::fs::write(&big, noise(800_000)).unwrap();
        write(&file, &contents, &[("inputs/0/id.tar.gz".into(), big)], false).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
        let err = open(&file, &tmp.path().join("inputs")).unwrap_err();
        assert!(format!("{err:#}").contains("Failed to unpack cut.sim.gz"), "{err:#}");
        assert!(!is_bundle(&tmp.path().join("missing")));
    }

    /// An existing file is replaced only on request, and one just written can
    /// be read by whoever it is passed on to.
    #[test]
    fn writing_never_replaces_unasked() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("t.sim.gz");
        std::fs::write(&file, "mine").unwrap();
        assert!(write(&file, &Contents::default(), &[], false).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
        write(&file, &Contents::default(), &[], true).unwrap();
        assert!(is_bundle(&file));
    }
}
