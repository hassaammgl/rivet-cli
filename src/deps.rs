use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::manifest::{self, CStd, CppStd, Dependency, Manifest, PackageType};

const LOCK_VERSION: u32 = 1;

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct LockFile {
    version: u32,
    packages: BTreeMap<String, LockEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct LockEntry {
    github: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
    commit: String,
}

impl LockEntry {
    fn matches(&self, dep: &Dependency) -> bool {
        if self.github != dep.github {
            return false;
        }
        match (&dep.tag, &dep.commit) {
            (Some(tag), None) => self.tag.as_deref() == Some(tag.as_str()),
            (None, Some(commit)) => self.tag.is_none() && self.commit == *commit,
            _ => false,
        }
    }
}

#[derive(Debug)]
pub struct PreparedDep {
    pub name: String,
    pub target: String,
    pub commit: String,
    pub dir: PathBuf,
    pub cmake_dir: PathBuf,
    pub rivet_library: Option<String>,
    pub rivet_c_std: Option<CStd>,
    pub rivet_cpp_std: Option<CppStd>,
}

pub fn validate_lock(root: &Path) -> Result<()> {
    load_lock(root).map(|_| ())
}

pub fn prepare(root: &Path, manifest: &Manifest) -> Result<Vec<PreparedDep>> {
    let locked = load_lock(root)?;
    let original = locked.clone();
    let cache = cache_dir()?;
    let cache = if cache.is_absolute() {
        cache
    } else {
        std::env::current_dir()
            .context("cannot determine current directory for the cache path")?
            .join(cache)
    };
    validate_cache_path(&cache)?;

    let mut new_lock = BTreeMap::new();
    let mut prepared = Vec::with_capacity(manifest.deps.len());
    for dep in &manifest.deps {
        let entry = match locked.get(&dep.name).filter(|entry| entry.matches(dep)) {
            Some(entry) => entry.clone(),
            None => {
                let commit = match (&dep.tag, &dep.commit) {
                    (Some(tag), None) => resolve_tag(dep, tag)
                        .with_context(|| format!("cannot resolve dependency `{}`", dep.name))?,
                    (None, Some(commit)) => commit.clone(),
                    _ => unreachable!("manifest validation requires tag xor commit"),
                };
                LockEntry {
                    github: dep.github.clone(),
                    tag: dep.tag.clone(),
                    commit,
                }
            }
        };
        let dir = ensure_cached(&cache, dep, &entry.commit).with_context(|| {
            format!(
                "cannot prepare dependency `{}` ({}) at commit {}",
                dep.name, dep.github, entry.commit
            )
        })?;
        let (cmake_dir, rivet_library, rivet_c_std, rivet_cpp_std) = if dir
            .join("CMakeLists.txt")
            .is_file()
        {
            (dir.clone(), None, None, None)
        } else if dir.join("package.lua").is_file() {
            let library = manifest::load(&dir).with_context(|| {
                format!(
                    "invalid rivet library dependency `{}` ({})",
                    dep.name, dep.github
                )
            })?;
            prepare_rivet_library(&dep.name, manifest, &library, &dir)?;
            let wrapper = root
                .join(".pkg")
                .join("rivet-deps")
                .join(format!("{}-{}", dep.name, entry.commit));
            (wrapper, Some(library.name), library.c_std, library.cpp_std)
        } else {
            bail!(
                "dependency `{}` ({}) has no CMakeLists.txt at its root and no package.lua; rivet dependencies must be CMake projects or rivet libraries",
                dep.name,
                dep.github
            );
        };
        new_lock.insert(dep.name.clone(), entry.clone());
        prepared.push(PreparedDep {
            name: dep.name.clone(),
            target: dep.target.clone(),
            commit: entry.commit,
            dir,
            cmake_dir,
            rivet_library,
            rivet_c_std,
            rivet_cpp_std,
        });
    }

    // Also drop entries that are no longer direct dependencies of package.lua.
    if new_lock != original {
        write_lock(root, &new_lock)?;
    }
    Ok(prepared)
}

fn prepare_rivet_library(
    dep_name: &str,
    project: &Manifest,
    library: &Manifest,
    dir: &Path,
) -> Result<()> {
    if library.package_type != PackageType::Lib {
        bail!(
            "dependency `{dep_name}` has a package.lua but is a {} package, not a library; set type = \"lib\" in its package.lua",
            library.package_type.label()
        );
    }
    if !library.deps.is_empty() {
        bail!(
            "rivet library dependency `{dep_name}` has its own dependencies; library dependencies are not supported yet"
        );
    }
    if !dir.join("include").is_dir() {
        bail!(
            "rivet library dependency `{dep_name}` ({}) has no include directory; public headers must be in include/",
            library.name
        );
    }
    if let Some(needed) = library.c_std
        && let Some(have) = project.c_std
        && needed.cmake_number() > have.cmake_number()
    {
        bail!(
            "dependency `{dep_name}` needs c_std = {}, but project has c_std = {}",
            needed.label(),
            have.label()
        );
    }
    if let Some(needed) = library.cpp_std
        && let Some(have) = project.cpp_std
        && needed.cmake_number() > have.cmake_number()
    {
        bail!(
            "dependency `{dep_name}` needs cpp_std = {}, but project has cpp_std = {}",
            needed.label(),
            have.label()
        );
    }
    Ok(())
}

fn load_lock(root: &Path) -> Result<BTreeMap<String, LockEntry>> {
    let path = root.join("package.lock");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(err).with_context(|| format!("cannot read `{}`", path.display())),
    };
    let mut lock: LockFile =
        serde_json::from_str(&text).with_context(|| format!("invalid `{}`", path.display()))?;
    if lock.version != LOCK_VERSION {
        bail!(
            "unsupported package.lock version {} (expected {})",
            lock.version,
            LOCK_VERSION
        );
    }
    for (name, entry) in &mut lock.packages {
        manifest::validate_name(name)
            .with_context(|| format!("invalid dependency name `{name}` in package.lock"))?;
        manifest::validate_github(&entry.github)
            .with_context(|| format!("invalid github for `{name}` in package.lock"))?;
        if let Some(tag) = &entry.tag {
            manifest::validate_tag(tag)
                .with_context(|| format!("invalid tag for `{name}` in package.lock"))?;
        }
        entry.commit = manifest::validate_commit(&entry.commit)
            .with_context(|| format!("invalid commit for `{name}` in package.lock"))?;
    }
    Ok(lock.packages)
}

fn write_lock(root: &Path, packages: &BTreeMap<String, LockEntry>) -> Result<()> {
    let lock = LockFile {
        version: LOCK_VERSION,
        packages: packages.clone(),
    };
    let mut text =
        serde_json::to_string_pretty(&lock).context("failed to serialize package.lock")?;
    text.push('\n');
    let path = root.join("package.lock");
    let tmp = root.join(format!(
        ".package.lock.tmp-{}-{}",
        std::process::id(),
        next_temp_id()
    ));
    fs::write(&tmp, text).with_context(|| format!("cannot write `{}`", tmp.display()))?;
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("cannot replace `{}`", path.display()));
    }
    Ok(())
}

fn cache_dir() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("RIVET_CACHE_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    #[cfg(windows)]
    {
        if let Some(dir) = env::var_os("LOCALAPPDATA").filter(|dir| !dir.is_empty()) {
            return Ok(PathBuf::from(dir).join("rivet").join("cache"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(dir) = env::var_os("HOME").filter(|dir| !dir.is_empty()) {
            return Ok(PathBuf::from(dir).join("Library/Caches/rivet"));
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Some(dir) = env::var_os("XDG_CACHE_HOME").filter(|dir| !dir.is_empty()) {
            return Ok(PathBuf::from(dir).join("rivet"));
        }
        if let Some(dir) = env::var_os("HOME").filter(|dir| !dir.is_empty()) {
            return Ok(PathBuf::from(dir).join(".cache").join("rivet"));
        }
    }
    bail!("cannot determine the shared cache directory; set RIVET_CACHE_DIR")
}

fn validate_cache_path(path: &Path) -> Result<()> {
    let text = path.to_string_lossy();
    if text.is_empty() {
        bail!("cache directory path cannot be empty");
    }
    if text.contains('"')
        || text.contains(';')
        || text.contains('\n')
        || text.contains('\r')
        || text.contains("${")
    {
        bail!(
            "cache path `{}` contains characters CMake cannot handle; set RIVET_CACHE_DIR to a simpler path",
            path.display()
        );
    }
    Ok(())
}

fn ensure_cached(cache: &Path, dep: &Dependency, commit: &str) -> Result<PathBuf> {
    let (owner, repo) = dep
        .github
        .split_once('/')
        .expect("validated github has owner/repo");
    let parent = cache.join("github").join(owner).join(repo);
    let final_dir = parent.join(commit);
    if final_dir.is_dir() {
        return Ok(final_dir);
    }
    fs::create_dir_all(&parent)
        .with_context(|| format!("cannot create cache directory `{}`", parent.display()))?;

    let temp_dir = create_temp_dir(&parent)?;
    let guard = TempDirGuard::new(temp_dir.clone());
    fetch_commit(&temp_dir, &dep.github_url(), commit)?;
    let mut last_err = None;
    for attempt in 0..50 {
        match fs::rename(&temp_dir, &final_dir) {
            Ok(()) => {
                guard.defuse();
                return Ok(final_dir);
            }
            Err(err) => {
                if final_dir.is_dir() {
                    return Ok(final_dir);
                }
                last_err = Some(err);
                if attempt + 1 < 50 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        }
    }
    Err(last_err.expect("rename was attempted")).with_context(|| {
        format!(
            "cannot move downloaded dependency into cache at `{}`",
            final_dir.display()
        )
    })
}

fn create_temp_dir(parent: &Path) -> Result<PathBuf> {
    for _ in 0..1000 {
        let path = parent.join(format!(
            ".rivet-tmp-{}-{}",
            std::process::id(),
            next_temp_id()
        ));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "cannot create temporary download directory `{}`",
                        path.display()
                    )
                });
            }
        }
    }
    bail!(
        "could not create a unique temporary download directory in `{}`",
        parent.display()
    )
}

static TEMP_ID: AtomicU64 = AtomicU64::new(0);

fn next_temp_id() -> u64 {
    TEMP_ID.fetch_add(1, Ordering::Relaxed)
}

struct TempDirGuard {
    path: PathBuf,
    active: bool,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn defuse(mut self) {
        self.active = false;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn resolve_tag(dep: &Dependency, tag: &str) -> Result<String> {
    let url = dep.github_url();
    let tag_ref = format!("refs/tags/{tag}");
    let peeled_ref = format!("refs/tags/{tag}^{{}}");
    let output = Command::new("git")
        .args(["ls-remote", "--tags", &url, &tag_ref, &peeled_ref])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("failed to run `git ls-remote` (git must be installed)")?;
    if !output.status.success() {
        bail!(
            "git ls-remote failed for `{}`: {}",
            dep.github,
            git_error_text(&output)
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut direct = None;
    let mut peeled = None;
    for line in text.lines() {
        let Some((sha, name)) = line.split_once('\t') else {
            continue;
        };
        let Ok(sha) = manifest::validate_commit(sha.trim()) else {
            continue;
        };
        if name == peeled_ref {
            peeled = Some(sha);
        } else if name == tag_ref {
            direct = Some(sha);
        }
    }
    peeled.or(direct).ok_or_else(|| {
        anyhow!(
            "dependency `{}` ({}) has no tag `{tag}`",
            dep.name,
            dep.github
        )
    })
}

fn fetch_commit(dir: &Path, url: &str, commit: &str) -> Result<()> {
    run_git(dir, &["init", "--quiet"])?;
    let shallow = Command::new("git")
        .current_dir(dir)
        .args(["fetch", "--quiet", "--depth", "1", "--no-tags", url, commit])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("failed to run `git fetch` (git must be installed)")?;
    if shallow.status.success() {
        checkout_and_verify(dir, "FETCH_HEAD", commit)?;
        return Ok(());
    }

    let full = Command::new("git")
        .current_dir(dir)
        .args([
            "fetch",
            "--quiet",
            "--no-tags",
            url,
            "+refs/heads/*:refs/remotes/origin/*",
            "+refs/tags/*:refs/tags/*",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("failed to run `git fetch` (git must be installed)")?;
    if !full.status.success() {
        bail!(
            "git fetch failed for `{url}`: {} (direct commit fetch: {})",
            git_error_text(&full),
            git_error_text(&shallow)
        );
    }
    checkout_and_verify(dir, commit, commit)
}

fn checkout_and_verify(dir: &Path, checkout_ref: &str, expected: &str) -> Result<()> {
    run_git(
        dir,
        &[
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "--quiet",
            "--detach",
            checkout_ref,
        ],
    )?;
    let head = git_stdout(dir, &["rev-parse", "HEAD"])?;
    if head.trim() != expected {
        bail!(
            "git checked out `{}` instead of locked commit `{expected}`",
            head.trim()
        );
    }
    Ok(())
}

fn run_git(dir: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("failed to run `git` (git must be installed)")?;
    if !output.status.success() {
        bail!("git {} failed: {}", args.join(" "), git_error_text(&output));
    }
    Ok(())
}

fn git_stdout(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("failed to run `git` (git must be installed)")?;
    if !output.status.success() {
        bail!("git {} failed: {}", args.join(" "), git_error_text(&output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn git_error_text(output: &std::process::Output) -> String {
    let err = String::from_utf8_lossy(&output.stderr);
    let text = err.trim();
    if text.is_empty() {
        format!("exit status {}", output.status)
    } else {
        text.lines().take(8).collect::<Vec<_>>().join("\n")
    }
}
