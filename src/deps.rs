use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::manifest::{self, CStd, CppStd, Dependency, Manifest, PackageType};

const LOCK_VERSION: u32 = 1;
const MAX_RESOLUTION_PASSES: usize = 64;
const MAX_GRAPH_REQUESTS: usize = 100_000;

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
    /// Edges from this package to its resolved dependencies: name -> target.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    deps: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct PreparedDep {
    pub name: String,
    pub target: String,
    pub commit: String,
    pub dir: PathBuf,
    pub cmake_dir: PathBuf,
    pub rivet_library: Option<String>,
    pub rivet_c_std: Option<CStd>,
    pub rivet_cpp_std: Option<CppStd>,
    pub dependency_targets: Vec<String>,
    pub direct: bool,
}

#[derive(Debug)]
pub struct PreparedGraph {
    pub deps: Vec<PreparedDep>,
    pub highest_library_c_std: Option<CStd>,
    pub graph_has_c: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum VersionChoice {
    Commit(String),
    Tag(String),
}

impl VersionChoice {
    fn from_dep(dep: &Dependency) -> Self {
        match (&dep.tag, &dep.commit) {
            (Some(tag), None) => VersionChoice::Tag(tag.clone()),
            (None, Some(commit)) => VersionChoice::Commit(commit.clone()),
            _ => unreachable!("manifest validation requires tag xor commit"),
        }
    }

    fn describe(&self) -> String {
        match self {
            VersionChoice::Commit(commit) => format!("commit `{commit}`"),
            VersionChoice::Tag(tag) => format!("tag `{tag}`"),
        }
    }
}

#[derive(Clone, Debug)]
struct Request {
    name: String,
    github: String,
    target: String,
    choice: VersionChoice,
    chain: Vec<String>,
    from_root: bool,
}

impl Request {
    fn from_dep(dep: &Dependency, chain: Vec<String>, from_root: bool) -> Self {
        Self {
            name: dep.name.clone(),
            github: dep.github.clone(),
            target: dep.target.clone(),
            choice: VersionChoice::from_dep(dep),
            chain,
            from_root,
        }
    }

    fn chain_text(&self) -> String {
        self.chain.join(" -> ")
    }
}

#[derive(Clone)]
struct CheckoutMeta {
    commit: String,
    dir: PathBuf,
    is_rivet_library: bool,
    package: Option<Manifest>,
}

#[derive(Default)]
struct ResolveState {
    commits: BTreeMap<(String, VersionChoice), String>,
    checkouts: BTreeMap<(String, String), CheckoutMeta>,
}

struct ResolvedNode {
    name: String,
    github: String,
    target: String,
    choice: VersionChoice,
    commit: String,
    dir: PathBuf,
    is_rivet_library: bool,
    package: Option<Manifest>,
    edges: BTreeMap<String, String>,
}

struct PassResult {
    requests_by_repo: BTreeMap<String, Vec<Request>>,
    nodes: BTreeMap<String, ResolvedNode>,
}

struct NameInfo {
    github: String,
    target: String,
    chain: Vec<String>,
}

pub fn validate_lock(root: &Path) -> Result<()> {
    load_lock(root).map(|_| ())
}

pub fn prepare(root: &Path, manifest: &Manifest) -> Result<PreparedGraph> {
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

    let mut state = ResolveState::default();
    let mut selections: BTreeMap<String, VersionChoice> = BTreeMap::new();
    let mut final_pass = None;
    for _ in 0..MAX_RESOLUTION_PASSES {
        let pass = run_pass(manifest, &locked, &cache, &selections, &mut state)?;
        let mut next = BTreeMap::new();
        for (github, requests) in &pass.requests_by_repo {
            next.insert(github.clone(), choose_repo_version(github, requests)?);
        }
        if next == selections {
            final_pass = Some(pass);
            break;
        }
        selections = next;
    }
    let pass = final_pass.ok_or_else(|| {
        anyhow!("dependency resolution did not converge after {MAX_RESOLUTION_PASSES} passes")
    })?;

    validate_resolved_nodes(manifest, &pass.nodes)?;
    let prepared = build_prepared(root, manifest, &pass.nodes)?;

    let mut new_lock = BTreeMap::new();
    for (name, node) in &pass.nodes {
        let tag = match &node.choice {
            VersionChoice::Tag(tag) => Some(tag.clone()),
            VersionChoice::Commit(_) => None,
        };
        new_lock.insert(
            name.clone(),
            LockEntry {
                github: node.github.clone(),
                tag,
                commit: node.commit.clone(),
                deps: node.edges.clone(),
            },
        );
    }
    if new_lock != original {
        write_lock(root, &new_lock)?;
    }

    let mut highest_c_std = None;
    let mut graph_has_c = false;
    for node in pass.nodes.values() {
        if let Some(package) = &node.package
            && let Some(std) = package.c_std
            && highest_c_std
                .map(|current: CStd| std.cmake_number() > current.cmake_number())
                .unwrap_or(true)
        {
            highest_c_std = Some(std);
        }
        let c_source_root = if node.is_rivet_library {
            node.dir.join("src")
        } else {
            node.dir.clone()
        };
        if dir_has_c_source(&c_source_root) {
            graph_has_c = true;
        }
    }
    Ok(PreparedGraph {
        deps: prepared,
        highest_library_c_std: highest_c_std,
        graph_has_c,
    })
}

fn run_pass(
    manifest: &Manifest,
    locked: &BTreeMap<String, LockEntry>,
    cache: &Path,
    selections: &BTreeMap<String, VersionChoice>,
    state: &mut ResolveState,
) -> Result<PassResult> {
    let mut queue = VecDeque::new();
    for dep in &manifest.deps {
        queue.push_back(Request::from_dep(
            dep,
            vec![manifest.name.clone(), dep.name.clone()],
            true,
        ));
    }

    let mut pass_selections = selections.clone();
    let mut requests_by_repo: BTreeMap<String, Vec<Request>> = BTreeMap::new();
    let mut names: BTreeMap<String, NameInfo> = BTreeMap::new();
    let mut repos: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    let mut nodes: BTreeMap<String, ResolvedNode> = BTreeMap::new();
    let mut request_count = 0usize;

    while let Some(request) = queue.pop_front() {
        request_count += 1;
        if request_count > MAX_GRAPH_REQUESTS {
            bail!(
                "dependency graph is too large to resolve (more than {MAX_GRAPH_REQUESTS} dependency requests)"
            );
        }

        if let Some(existing) = names.get(&request.name) {
            if existing.github != request.github {
                bail!(
                    "dependency name `{}` refers to two different repositories: `{}` (via {}) and `{}` (via {})",
                    request.name,
                    existing.github,
                    existing.chain.join(" -> "),
                    request.github,
                    request.chain_text()
                );
            }
            if existing.target != request.target {
                bail!(
                    "dependency `{}` requests two different targets: `{}` (via {}) and `{}` (via {})",
                    request.name,
                    existing.target,
                    existing.chain.join(" -> "),
                    request.target,
                    request.chain_text()
                );
            }
        } else {
            names.insert(
                request.name.clone(),
                NameInfo {
                    github: request.github.clone(),
                    target: request.target.clone(),
                    chain: request.chain.clone(),
                },
            );
        }

        if let Some((existing_name, chain)) = repos.get(&request.github) {
            if existing_name != &request.name {
                bail!(
                    "repository `{}` is requested under two different dependency names: `{}` (via {}) and `{}` (via {})",
                    request.github,
                    existing_name,
                    chain.join(" -> "),
                    request.name,
                    request.chain_text()
                );
            }
        } else {
            repos.insert(
                request.github.clone(),
                (request.name.clone(), request.chain.clone()),
            );
        }

        requests_by_repo
            .entry(request.github.clone())
            .or_default()
            .push(request.clone());

        let choice = if let Some(choice) = pass_selections.get(&request.github) {
            choice.clone()
        } else {
            let choice = initial_choice(&request, locked);
            pass_selections.insert(request.github.clone(), choice.clone());
            choice
        };
        let checkout = resolve_checkout(
            state,
            cache,
            locked,
            &request.name,
            &request.github,
            &choice,
        )?;

        if let Some(existing) = nodes.get(&request.name) {
            if existing.github != request.github || existing.choice != choice {
                bail!(
                    "dependency `{}` changed while resolving the graph (via {})",
                    request.name,
                    request.chain_text()
                );
            }
        } else {
            let edges = checkout
                .package
                .as_ref()
                .map(|package| {
                    package
                        .deps
                        .iter()
                        .map(|dep| (dep.name.clone(), dep.target.clone()))
                        .collect()
                })
                .unwrap_or_default();
            nodes.insert(
                request.name.clone(),
                ResolvedNode {
                    name: request.name.clone(),
                    github: request.github.clone(),
                    target: request.target.clone(),
                    choice: choice.clone(),
                    commit: checkout.commit.clone(),
                    dir: checkout.dir.clone(),
                    is_rivet_library: checkout.is_rivet_library,
                    package: checkout.package.clone(),
                    edges,
                },
            );
        }

        if let Some(package) = &checkout.package {
            for child in &package.deps {
                if request.chain.iter().any(|name| name == &child.name) {
                    let mut chain = request.chain.clone();
                    chain.push(child.name.clone());
                    bail!("dependency cycle detected: {}", chain.join(" -> "));
                }
                let mut chain = request.chain.clone();
                chain.push(child.name.clone());
                queue.push_back(Request::from_dep(child, chain, false));
            }
        }
    }

    Ok(PassResult {
        requests_by_repo,
        nodes,
    })
}

fn initial_choice(request: &Request, locked: &BTreeMap<String, LockEntry>) -> VersionChoice {
    if let VersionChoice::Tag(requested_tag) = &request.choice
        && let Some(entry) = locked.get(&request.name)
        && entry.github == request.github
        && let Some(locked_tag) = &entry.tag
        && let (Some(requested), Some(locked_version)) =
            (semver_key(requested_tag), semver_key(locked_tag))
        && locked_version.0 == requested.0
        && locked_version >= requested
    {
        return VersionChoice::Tag(locked_tag.clone());
    }
    request.choice.clone()
}

fn resolve_checkout(
    state: &mut ResolveState,
    cache: &Path,
    locked: &BTreeMap<String, LockEntry>,
    name: &str,
    github: &str,
    choice: &VersionChoice,
) -> Result<CheckoutMeta> {
    let commit_key = (github.to_string(), choice.clone());
    let commit = if let Some(commit) = state.commits.get(&commit_key) {
        commit.clone()
    } else {
        let commit = match locked_commit(locked, name, github, choice) {
            Some(commit) => commit,
            None => match choice {
                VersionChoice::Commit(commit) => manifest::validate_commit(commit)?,
                VersionChoice::Tag(tag) => resolve_tag(name, github, tag)
                    .with_context(|| format!("cannot resolve dependency `{name}`"))?,
            },
        };
        state.commits.insert(commit_key, commit.clone());
        commit
    };

    let checkout_key = (github.to_string(), commit.clone());
    if let Some(meta) = state.checkouts.get(&checkout_key) {
        return Ok(meta.clone());
    }
    let dir = ensure_cached(cache, github, &commit).with_context(|| {
        format!("cannot prepare dependency `{name}` ({github}) at commit {commit}")
    })?;
    let has_cmake = dir.join("CMakeLists.txt").is_file();
    let has_manifest = dir.join("package.lua").is_file();
    let package = if has_cmake {
        None
    } else if has_manifest {
        Some(
            manifest::load(&dir)
                .with_context(|| format!("invalid rivet library dependency `{name}` ({github})"))?,
        )
    } else {
        bail!(
            "dependency `{name}` ({github}) has no CMakeLists.txt at its root and no package.lua; rivet dependencies must be CMake projects or rivet libraries"
        );
    };
    let meta = CheckoutMeta {
        commit,
        dir,
        is_rivet_library: !has_cmake && has_manifest,
        package,
    };
    state.checkouts.insert(checkout_key, meta.clone());
    Ok(meta)
}

fn locked_commit(
    locked: &BTreeMap<String, LockEntry>,
    name: &str,
    github: &str,
    choice: &VersionChoice,
) -> Option<String> {
    let entry = locked.get(name)?;
    if entry.github != github {
        return None;
    }
    match choice {
        VersionChoice::Commit(commit) if entry.commit == *commit => Some(entry.commit.clone()),
        VersionChoice::Tag(tag) if entry.tag.as_deref() == Some(tag.as_str()) => {
            Some(entry.commit.clone())
        }
        _ => None,
    }
}

fn choose_repo_version(github: &str, requests: &[Request]) -> Result<VersionChoice> {
    let root_requests: Vec<&Request> = requests.iter().filter(|r| r.from_root).collect();
    let root_choice = if root_requests.is_empty() {
        None
    } else {
        Some(choose_requests(github, &root_requests)?)
    };
    let all_requests: Vec<&Request> = requests.iter().collect();
    match choose_requests(github, &all_requests) {
        Ok(choice) => Ok(choice),
        Err(err) => {
            if let Some(root_choice) = root_choice {
                Ok(root_choice)
            } else {
                Err(err)
            }
        }
    }
}

fn choose_requests(github: &str, requests: &[&Request]) -> Result<VersionChoice> {
    let mut distinct: Vec<&Request> = Vec::new();
    for request in requests {
        if !distinct.iter().any(|seen| seen.choice == request.choice) {
            distinct.push(request);
        }
    }
    if distinct.len() == 1 {
        return Ok(distinct[0].choice.clone());
    }

    if distinct
        .iter()
        .any(|request| matches!(request.choice, VersionChoice::Commit(_)))
    {
        let commits: Vec<&Request> = distinct
            .iter()
            .copied()
            .filter(|request| matches!(request.choice, VersionChoice::Commit(_)))
            .collect();
        let tags: Vec<&Request> = distinct
            .iter()
            .copied()
            .filter(|request| matches!(request.choice, VersionChoice::Tag(_)))
            .collect();
        if !tags.is_empty() {
            return Err(conflict_error(
                github,
                "mixed tag and commit requests cannot be combined",
                commits[0],
                tags[0],
            ));
        }
        return Err(conflict_error(
            github,
            "different commits were requested",
            commits[0],
            commits[1],
        ));
    }

    let parsed: Vec<Option<(u64, u64, u64)>> = distinct
        .iter()
        .map(|request| match &request.choice {
            VersionChoice::Tag(tag) => semver_key(tag),
            VersionChoice::Commit(_) => None,
        })
        .collect();
    if parsed.iter().all(|key| key.is_some()) {
        let major = parsed[0].expect("checked").0;
        if let Some(idx) = parsed
            .iter()
            .position(|key| key.expect("checked").0 != major)
        {
            return Err(conflict_error(
                github,
                "different major versions were requested",
                distinct[0],
                distinct[idx],
            ));
        }
        let best = (0..distinct.len())
            .max_by(|&left, &right| {
                let left_key = (
                    parsed[left].expect("checked"),
                    match &distinct[left].choice {
                        VersionChoice::Tag(tag) => tag.as_str(),
                        VersionChoice::Commit(_) => "",
                    },
                );
                let right_key = (
                    parsed[right].expect("checked"),
                    match &distinct[right].choice {
                        VersionChoice::Tag(tag) => tag.as_str(),
                        VersionChoice::Commit(_) => "",
                    },
                );
                left_key.cmp(&right_key)
            })
            .expect("at least one request");
        return Ok(distinct[best].choice.clone());
    }

    let non_semver = parsed
        .iter()
        .position(|key| key.is_none())
        .expect("at least one non-semver tag");
    let other = if non_semver == 0 { 1 } else { 0 };
    Err(conflict_error(
        github,
        "non-semver tags were requested; only one tag or same-major semver tags can be combined",
        distinct[non_semver],
        distinct[other],
    ))
}

fn conflict_error(github: &str, reason: &str, left: &Request, right: &Request) -> anyhow::Error {
    anyhow!(
        "dependency conflict for repository `{github}` (package `{}`): {reason}: {} via {} vs {} via {}",
        left.name,
        left.choice.describe(),
        left.chain_text(),
        right.choice.describe(),
        right.chain_text()
    )
}

fn semver_key(tag: &str) -> Option<(u64, u64, u64)> {
    let text = tag
        .strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(tag);
    let parts: Vec<&str> = text.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    if parts
        .iter()
        .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let mut numbers = [0u64; 3];
    for (index, part) in parts.iter().enumerate() {
        numbers[index] = part.parse().ok()?;
    }
    Some((numbers[0], numbers[1], numbers[2]))
}

fn validate_resolved_nodes(
    project: &Manifest,
    nodes: &BTreeMap<String, ResolvedNode>,
) -> Result<()> {
    for node in nodes.values() {
        let Some(library) = &node.package else {
            continue;
        };
        validate_rivet_library(&node.name, project, library, &node.dir)?;
    }
    Ok(())
}

fn validate_rivet_library(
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

fn build_prepared(
    root: &Path,
    manifest: &Manifest,
    nodes: &BTreeMap<String, ResolvedNode>,
) -> Result<Vec<PreparedDep>> {
    let mut prepared = Vec::with_capacity(nodes.len());
    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for dep in &manifest.deps {
        visit_node(
            &dep.name,
            root,
            manifest,
            nodes,
            &mut visiting,
            &mut visited,
            &mut prepared,
        )?;
    }
    Ok(prepared)
}

fn visit_node(
    name: &str,
    root: &Path,
    manifest: &Manifest,
    nodes: &BTreeMap<String, ResolvedNode>,
    visiting: &mut BTreeSet<String>,
    visited: &mut BTreeSet<String>,
    prepared: &mut Vec<PreparedDep>,
) -> Result<()> {
    if visited.contains(name) {
        return Ok(());
    }
    if !visiting.insert(name.to_string()) {
        bail!("dependency cycle detected involving `{name}`");
    }
    let node = nodes
        .get(name)
        .ok_or_else(|| anyhow!("dependency `{name}` was not resolved"))?;
    for child in node.edges.keys() {
        visit_node(child, root, manifest, nodes, visiting, visited, prepared)?;
    }
    visiting.remove(name);
    visited.insert(name.to_string());
    let cmake_dir = if node.is_rivet_library {
        root.join(".pkg")
            .join("rivet-deps")
            .join(format!("{}-{}", node.name, node.commit))
    } else {
        node.dir.clone()
    };
    let rivet_library = node
        .is_rivet_library
        .then(|| node.package.as_ref().map(|package| package.name.clone()))
        .flatten();
    let rivet_c_std = node.package.as_ref().and_then(|package| package.c_std);
    let rivet_cpp_std = node.package.as_ref().and_then(|package| package.cpp_std);
    prepared.push(PreparedDep {
        name: node.name.clone(),
        target: node.target.clone(),
        commit: node.commit.clone(),
        dir: node.dir.clone(),
        cmake_dir,
        rivet_library,
        rivet_c_std,
        rivet_cpp_std,
        dependency_targets: node.edges.values().cloned().collect(),
        direct: manifest.deps.iter().any(|dep| dep.name == node.name),
    });
    Ok(())
}

pub(crate) fn dir_has_c_source(dir: &Path) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                if entry.file_name() != ".git" {
                    stack.push(path);
                }
            } else if file_type.is_file()
                && path.extension().and_then(|ext| ext.to_str()) == Some("c")
            {
                return true;
            }
        }
    }
    false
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
        for (child, target) in &entry.deps {
            manifest::validate_name(child).with_context(|| {
                format!("invalid dependency name `{child}` for `{name}` in package.lock")
            })?;
            manifest::validate_target(target).with_context(|| {
                format!("invalid target for dependency `{child}` of `{name}` in package.lock")
            })?;
        }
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

fn ensure_cached(cache: &Path, github: &str, commit: &str) -> Result<PathBuf> {
    let (owner, repo) = github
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
    fetch_commit(&temp_dir, &github_url(github), commit)?;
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

fn github_url(github: &str) -> String {
    format!("https://github.com/{github}.git")
}

fn resolve_tag(name: &str, github: &str, tag: &str) -> Result<String> {
    let url = github_url(github);
    let tag_ref = format!("refs/tags/{tag}");
    let peeled_ref = format!("refs/tags/{tag}^{{}}");
    let output = Command::new("git")
        .args(["ls-remote", "--tags", &url, &tag_ref, &peeled_ref])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("failed to run `git ls-remote` (git must be installed)")?;
    if !output.status.success() {
        bail!(
            "git ls-remote failed for `{github}`: {}",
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
    peeled
        .or(direct)
        .ok_or_else(|| anyhow!("dependency `{name}` ({github}) has no tag `{tag}`"))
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
