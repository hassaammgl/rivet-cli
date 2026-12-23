use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};

use crate::build;
use crate::deps::{self, LockEntry};
use crate::edit;
use crate::manifest::{self, Dependency};

static TEMP_ID: AtomicU64 = AtomicU64::new(0);

pub struct AddSpec {
    pub github: String,
    pub tag: Option<String>,
    pub commit: Option<String>,
    pub target: String,
}

fn next_temp_id() -> u64 {
    TEMP_ID.fetch_add(1, Ordering::Relaxed)
}

fn read_manifest_source(root: &Path) -> Result<String> {
    let path = root.join("package.lua");
    fs::read_to_string(&path).with_context(|| format!("cannot read `{}`", path.display()))
}

fn write_transaction(
    root: &Path,
    new_source: Option<&str>,
    new_lock: &BTreeMap<String, LockEntry>,
    outputs: &[(std::path::PathBuf, String)],
) -> Result<()> {
    let manifest_path = root.join("package.lua");
    let lock_path = root.join("package.lock");

    let old_manifest = match new_source {
        Some(_) => Some(
            fs::read(&manifest_path)
                .with_context(|| format!("cannot read `{}`", manifest_path.display()))?,
        ),
        None => None,
    };

    // Generate the lock contents before touching any project files.
    let lock_text = deps::lock_contents(new_lock)?;
    let manifest_tmp = match new_source {
        Some(source) => {
            let tmp = root.join(format!(
                ".package.lua.tmp-{}-{}",
                std::process::id(),
                next_temp_id()
            ));
            fs::write(&tmp, source).with_context(|| format!("cannot write `{}`", tmp.display()))?;
            Some(tmp)
        }
        None => None,
    };
    let lock_tmp = root.join(format!(
        ".package.lock.tmp-{}-{}",
        std::process::id(),
        next_temp_id()
    ));
    if let Err(err) = fs::write(&lock_tmp, lock_text) {
        if let Some(tmp) = &manifest_tmp {
            let _ = fs::remove_file(tmp);
        }
        return Err(err).with_context(|| format!("cannot write `{}`", lock_tmp.display()));
    }

    // Update generated dependency files first. They are derived files and do not
    // affect the atomicity guarantee for package.lua and package.lock.
    for (path, text) in outputs {
        let result = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .with_context(|| {
                format!(
                    "cannot create `{}`",
                    path.parent().unwrap_or(path.as_path()).display()
                )
            })
            .and_then(|()| {
                fs::write(path, text).with_context(|| format!("cannot write `{}`", path.display()))
            });
        if let Err(err) = result {
            if let Some(tmp) = &manifest_tmp {
                let _ = fs::remove_file(tmp);
            }
            let _ = fs::remove_file(&lock_tmp);
            return Err(err);
        }
    }

    if let Some(tmp) = &manifest_tmp
        && let Err(err) = fs::rename(tmp, &manifest_path)
    {
        let _ = fs::remove_file(tmp);
        let _ = fs::remove_file(&lock_tmp);
        return Err(err).with_context(|| format!("cannot replace `{}`", manifest_path.display()));
    }

    if let Err(err) = fs::rename(&lock_tmp, &lock_path) {
        let _ = fs::remove_file(&lock_tmp);
        if let Some(old) = &old_manifest {
            // Best-effort rollback so package.lua and package.lock stay consistent.
            let restore = root.join(format!(
                ".package.lua.restore-{}-{}",
                std::process::id(),
                next_temp_id()
            ));
            if fs::write(&restore, old).is_ok() && fs::rename(&restore, &manifest_path).is_err() {
                let _ = fs::remove_file(&restore);
            }
        }
        return Err(err).with_context(|| format!("cannot replace `{}`", lock_path.display()));
    }
    Ok(())
}

fn finish_change(
    root: &Path,
    new_source: Option<&str>,
    new_manifest: &manifest::Manifest,
    locked: &BTreeMap<String, LockEntry>,
    forced_tags: &BTreeMap<String, String>,
) -> Result<bool> {
    let (graph, new_lock) = deps::resolve_graph(root, new_manifest, locked, forced_tags)?;
    if new_source.is_none() && new_lock == *locked {
        return Ok(false);
    }
    let outputs = build::prepare_dependency_outputs(root, new_manifest, &graph)?;
    write_transaction(root, new_source, &new_lock, &outputs)?;
    Ok(true)
}

pub fn add(root: &Path, spec: AddSpec) -> Result<String> {
    manifest::validate_github(&spec.github)?;
    let (_, repo) = spec
        .github
        .split_once('/')
        .expect("validated github has owner/repo");
    manifest::validate_name(repo).with_context(|| {
        format!(
            "cannot derive a valid dependency name from repository `{}`",
            spec.github
        )
    })?;
    manifest::validate_target(&spec.target)?;
    let (tag, commit) = match (spec.tag, spec.commit) {
        (Some(tag), None) => {
            manifest::validate_tag(&tag)?;
            (Some(tag), None)
        }
        (None, Some(commit)) => {
            let commit = manifest::validate_commit(&commit)?;
            (None, Some(commit))
        }
        (Some(_), Some(_)) => bail!("pass only one of `--tag` or `--commit`"),
        (None, None) => bail!("add requires `--tag <tag>` or `--commit <sha>`"),
    };
    let dep = Dependency {
        name: repo.to_string(),
        github: spec.github.clone(),
        tag,
        commit,
        target: spec.target.clone(),
    };

    let source = read_manifest_source(root)?;
    let manifest = manifest::parse_source(&source)?;
    if manifest
        .deps
        .iter()
        .any(|existing| existing.name == dep.name)
    {
        bail!(
            "dependency `{}` is already declared in package.lua",
            dep.name
        );
    }
    let new_source = edit::add_dependency(&source, &dep)?;
    let new_manifest = manifest::parse_source(&new_source)
        .context("edited package.lua is not a valid manifest")?;
    deps::validate_lock(root)?;
    let locked = deps::load_lock_map(root)?;
    finish_change(
        root,
        Some(&new_source),
        &new_manifest,
        &locked,
        &BTreeMap::new(),
    )?;
    Ok(dep.name)
}

pub fn remove(root: &Path, name: &str) -> Result<()> {
    manifest::validate_name(name)?;
    let source = read_manifest_source(root)?;
    let manifest = manifest::parse_source(&source)?;
    if !manifest.deps.iter().any(|dep| dep.name == name) {
        bail!("dependency `{name}` is not declared in package.lua");
    }
    let new_source = edit::remove_dependency(&source, name)?;
    let new_manifest = manifest::parse_source(&new_source)
        .context("edited package.lua is not a valid manifest")?;
    deps::validate_lock(root)?;
    let locked = deps::load_lock_map(root)?;
    finish_change(
        root,
        Some(&new_source),
        &new_manifest,
        &locked,
        &BTreeMap::new(),
    )?;
    Ok(())
}

pub fn update(root: &Path, name: Option<String>) -> Result<bool> {
    if let Some(name) = &name {
        manifest::validate_name(name)?;
    }
    let source = read_manifest_source(root)?;
    let manifest = manifest::parse_source(&source)?;
    deps::validate_lock(root)?;
    let locked = deps::load_lock_map(root)?;

    // Resolve the current graph in memory to discover transitive package tags
    // without changing package.lua or package.lock.
    if let Some(name) = &name
        && !manifest.deps.iter().any(|dep| dep.name == *name)
        && !locked.contains_key(name)
    {
        bail!("dependency `{name}` is not declared in package.lua or package.lock");
    }

    let (_, current_lock) = deps::resolve_graph_quiet(root, &manifest, &locked, &BTreeMap::new())?;

    let mut new_source = source.clone();
    let mut manifest_changed = false;
    let mut forced_tags = BTreeMap::new();

    for dep in &manifest.deps {
        if let Some(filter) = &name
            && filter != &dep.name
        {
            continue;
        }
        let Some(current_tag) = &dep.tag else {
            continue;
        };
        if let Some(new_tag) = deps::latest_compatible_tag(&dep.github, current_tag)? {
            new_source = edit::set_dependency_tag(&new_source, &dep.name, &new_tag)?;
            forced_tags.insert(dep.github.clone(), new_tag);
            manifest_changed = true;
        }
    }

    for (pkg_name, entry) in &current_lock {
        if manifest.deps.iter().any(|dep| dep.name == *pkg_name) {
            continue;
        }
        if let Some(filter) = &name
            && filter != pkg_name
        {
            continue;
        }
        let Some(current_tag) = &entry.tag else {
            continue;
        };
        if let Some(new_tag) = deps::latest_compatible_tag(&entry.github, current_tag)? {
            forced_tags.insert(entry.github.clone(), new_tag);
        }
    }

    if !manifest_changed && forced_tags.is_empty() {
        return Ok(false);
    }

    let new_manifest = if manifest_changed {
        manifest::parse_source(&new_source).context("edited package.lua is not a valid manifest")?
    } else {
        manifest
    };
    let source_to_write = manifest_changed.then_some(new_source.as_str());
    finish_change(root, source_to_write, &new_manifest, &locked, &forced_tags)
}
