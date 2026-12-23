use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Table, Value, VmState};

const MEMORY_LIMIT: usize = 4 * 1024 * 1024;
const INSTRUCTION_LIMIT: u64 = 1_000_000;
const INSTRUCTION_STEP: u32 = 1000;
const MAX_NAME_LEN: usize = 64;
const RESERVED_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];
const CMAKE_RESERVED_NAMES: &[&str] = &[
    "all",
    "all_build",
    "clean",
    "depend",
    "help",
    "install",
    "pre_install",
    "preinstall",
    "test",
    "package",
    "package_source",
    "edit_cache",
    "rebuild_cache",
    "list_install_components",
    "cmake_force",
    "cmakefiles",
    "cmake_check_build_system",
    "zero_check",
    "run_tests",
];
const FORBIDDEN_GLOBALS: &[&str] = &[
    "os",
    "io",
    "require",
    "load",
    "loadfile",
    "dofile",
    "pcall",
    "xpcall",
    "package",
    "debug",
    "collectgarbage",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CStd {
    C90,
    C99,
    C11,
    C17,
    C23,
}

impl CStd {
    pub fn cmake_number(self) -> u8 {
        match self {
            CStd::C90 => 90,
            CStd::C99 => 99,
            CStd::C11 => 11,
            CStd::C17 => 17,
            CStd::C23 => 23,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CStd::C90 => "c90",
            CStd::C99 => "c99",
            CStd::C11 => "c11",
            CStd::C17 => "c17",
            CStd::C23 => "c23",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "c90" => Some(CStd::C90),
            "c99" => Some(CStd::C99),
            "c11" => Some(CStd::C11),
            "c17" => Some(CStd::C17),
            "c23" => Some(CStd::C23),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CppStd {
    Cpp98,
    Cpp11,
    Cpp14,
    Cpp17,
    Cpp20,
    Cpp23,
    Cpp26,
}

impl CppStd {
    pub fn cmake_number(self) -> u8 {
        match self {
            CppStd::Cpp98 => 98,
            CppStd::Cpp11 => 11,
            CppStd::Cpp14 => 14,
            CppStd::Cpp17 => 17,
            CppStd::Cpp20 => 20,
            CppStd::Cpp23 => 23,
            CppStd::Cpp26 => 26,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CppStd::Cpp98 => "c++98",
            CppStd::Cpp11 => "c++11",
            CppStd::Cpp14 => "c++14",
            CppStd::Cpp17 => "c++17",
            CppStd::Cpp20 => "c++20",
            CppStd::Cpp23 => "c++23",
            CppStd::Cpp26 => "c++26",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "c++98" => Some(CppStd::Cpp98),
            "c++11" => Some(CppStd::Cpp11),
            "c++14" => Some(CppStd::Cpp14),
            "c++17" => Some(CppStd::Cpp17),
            "c++20" => Some(CppStd::Cpp20),
            "c++23" => Some(CppStd::Cpp23),
            "c++26" => Some(CppStd::Cpp26),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    pub name: String,
    pub github: String,
    pub tag: Option<String>,
    pub commit: Option<String>,
    pub target: String,
}

impl Dependency {
    pub fn github_url(&self) -> String {
        format!("https://github.com/{}.git", self.github)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PackageType {
    #[default]
    Bin,
    Lib,
}

impl PackageType {
    pub fn label(self) -> &'static str {
        match self {
            PackageType::Bin => "bin",
            PackageType::Lib => "lib",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub package_type: PackageType,
    pub c_std: Option<CStd>,
    pub cpp_std: Option<CppStd>,
    pub deps: Vec<Dependency>,
}

pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("package name cannot be empty");
    }
    if name.len() > MAX_NAME_LEN {
        bail!("package name is too long (maximum {MAX_NAME_LEN} characters)");
    }
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        bail!("package name `{name}` must start with an ASCII letter");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("package name `{name}` may only contain ASCII letters, digits, `-` and `_`");
    }
    let lower = name.to_ascii_lowercase();
    if RESERVED_NAMES.contains(&lower.as_str()) {
        bail!("package name `{name}` is reserved on Windows");
    }
    if CMAKE_RESERVED_NAMES.contains(&lower.as_str()) {
        bail!("package name `{name}` is reserved by CMake");
    }
    Ok(())
}

pub fn validate_version(version: &str) -> Result<()> {
    let parts: Vec<&str> = version.split('.').collect();
    let valid_part = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if parts.len() != 3 || !parts.iter().all(|part| valid_part(part)) {
        bail!("version `{version}` must be MAJOR.MINOR.PATCH with numeric parts");
    }
    Ok(())
}

pub fn validate_github(value: &str) -> Result<()> {
    if value.starts_with('-') {
        bail!("dependency github `{value}` must not start with `-`");
    }
    let mut parts = value.split('/');
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("");
    if parts.next().is_some() || owner.is_empty() || repo.is_empty() {
        bail!("dependency github `{value}` must be in `owner/repo` form");
    }
    if owner.len() > 39
        || owner.starts_with('-')
        || owner.ends_with('-')
        || !owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        bail!("dependency github owner `{owner}` is not a valid GitHub owner name");
    }
    if repo.len() > 100
        || repo.starts_with('-')
        || repo == "."
        || repo == ".."
        || !repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        bail!("dependency github repository `{repo}` is not a valid GitHub repository name");
    }
    Ok(())
}

pub fn validate_tag(value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("dependency tag cannot be empty");
    }
    if value.starts_with('-') {
        bail!("dependency tag `{value}` must not start with `-`");
    }
    if value.len() > 256 {
        bail!("dependency tag is too long (maximum 256 characters)");
    }
    if value == "@"
        || value.starts_with('/')
        || value.ends_with('/')
        || value.ends_with('.')
        || value.contains("//")
        || value.contains("..")
        || value.contains("@{")
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '+' | '@' | '-'))
    {
        bail!("dependency tag `{value}` is not a valid git tag name");
    }
    for part in value.split('/') {
        if part.starts_with('.') || part.ends_with(".lock") {
            bail!("dependency tag `{value}` is not a valid git tag name");
        }
    }
    Ok(())
}

pub fn validate_commit(value: &str) -> Result<String> {
    if value.starts_with('-') {
        bail!("dependency commit `{value}` must not start with `-`");
    }
    if value.len() != 40 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("dependency commit `{value}` must be a full 40-character hexadecimal commit SHA");
    }
    Ok(value.to_ascii_lowercase())
}

pub fn validate_target(value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("dependency target cannot be empty");
    }
    if value.starts_with('-') {
        bail!("dependency target `{value}` must not start with `-`");
    }
    if value.len() > 128 {
        bail!("dependency target is too long (maximum 128 characters)");
    }
    if CMAKE_RESERVED_NAMES.contains(&value.to_ascii_lowercase().as_str()) {
        bail!("dependency target `{value}` is reserved by CMake");
    }
    for part in value.split("::") {
        if part.is_empty()
            || !part
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            || !part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-'))
        {
            bail!("dependency target `{value}` is not a valid CMake target name");
        }
    }
    Ok(())
}

pub fn load(root: &Path) -> Result<Manifest> {
    let path = root.join("package.lua");
    let source =
        fs::read_to_string(&path).with_context(|| format!("cannot read `{}`", path.display()))?;
    parse_manifest(&source).with_context(|| format!("invalid `{}`", path.display()))
}

fn parse_manifest(source: &str) -> Result<Manifest> {
    let lua = Lua::new_with(StdLib::NONE, LuaOptions::default())
        .map_err(lua_error)
        .context("failed to create Lua sandbox")?;
    for name in FORBIDDEN_GLOBALS {
        lua.globals().set(*name, Value::Nil).map_err(lua_error)?;
    }
    lua.set_memory_limit(MEMORY_LIMIT)
        .map_err(lua_error)
        .context("failed to set Lua memory limit")?;
    let executed = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&executed);
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(INSTRUCTION_STEP),
        move |_lua, _debug| {
            let total = counter.fetch_add(u64::from(INSTRUCTION_STEP), Ordering::Relaxed)
                + u64::from(INSTRUCTION_STEP);
            if total > INSTRUCTION_LIMIT {
                Err(mlua::Error::RuntimeError(
                    "package.lua exceeded the instruction limit".to_string(),
                ))
            } else {
                Ok(VmState::Continue)
            }
        },
    )
    .map_err(lua_error)?;

    let value: Value = match lua.load(source).set_name("package.lua").eval() {
        Ok(value) => value,
        Err(mlua::Error::MemoryError(_)) => {
            bail!(
                "package.lua exceeded the memory limit of {} MiB",
                MEMORY_LIMIT / (1024 * 1024)
            );
        }
        Err(err) => return Err(lua_error(err)),
    };
    let table = match value {
        Value::Table(table) => table,
        other => bail!("package.lua must return a table, got {}", other.type_name()),
    };

    for pair in table.pairs::<Value, Value>() {
        let (key, _) = pair.map_err(lua_error)?;
        let Value::String(key) = key else {
            bail!("keys in package.lua must be strings");
        };
        let key = key.to_string_lossy();
        match key.as_str() {
            "name" | "version" | "type" | "c_std" | "cpp_std" | "deps" => {}
            "std" => bail!("field `std` was replaced by `c_std` and `cpp_std`"),
            _ => bail!("unknown field `{key}` in package.lua"),
        }
    }

    let name = string_field(&table, "name")?.context("missing required field `name`")?;
    validate_name(&name)?;
    let version = string_field(&table, "version")?.context("missing required field `version`")?;
    validate_version(&version)?;
    let package_type = match string_field(&table, "type")? {
        None => PackageType::Bin,
        Some(value) => match value.as_str() {
            "bin" => PackageType::Bin,
            "lib" => PackageType::Lib,
            _ => bail!("unsupported type `{value}` (expected `bin` or `lib`)"),
        },
    };

    let c_std = match string_field(&table, "c_std")? {
        None => None,
        Some(value) => Some(CStd::parse(&value).ok_or_else(|| {
            anyhow!("unsupported c_std `{value}` (expected c90, c99, c11, c17 or c23)")
        })?),
    };
    let cpp_std = match string_field(&table, "cpp_std")? {
        None => None,
        Some(value) => Some(CppStd::parse(&value).ok_or_else(|| {
            anyhow!(
                "unsupported cpp_std `{value}` (expected c++98, c++11, c++14, c++17, c++20, c++23 or c++26)"
            )
        })?),
    };

    let mut deps_out = Vec::new();
    match table.get::<Value>("deps").map_err(lua_error)? {
        Value::Nil => {}
        Value::Table(deps) => {
            for pair in deps.pairs::<Value, Value>() {
                let (key, value) = pair.map_err(lua_error)?;
                let Value::String(key) = key else {
                    bail!("dependency names must be strings");
                };
                let name = key.to_str().map_err(lua_error)?.to_string();
                validate_name(&name)
                    .with_context(|| format!("invalid dependency name `{name}`"))?;
                let Value::Table(dep) = value else {
                    bail!(
                        "dependency `{name}` must be a table, got {}",
                        value.type_name()
                    );
                };
                for field in dep.pairs::<Value, Value>() {
                    let (field, _) = field.map_err(lua_error)?;
                    let Value::String(field) = field else {
                        bail!("fields of dependency `{name}` must be strings");
                    };
                    let field = field.to_string_lossy();
                    match field.as_str() {
                        "github" | "tag" | "commit" | "target" => {}
                        _ => bail!("unknown field `{field}` in dependency `{name}`"),
                    }
                }
                let github = string_field(&dep, "github")
                    .with_context(|| format!("invalid dependency `{name}`"))?
                    .with_context(|| format!("dependency `{name}` is missing field `github`"))?;
                validate_github(&github).with_context(|| format!("invalid dependency `{name}`"))?;
                let target = string_field(&dep, "target")
                    .with_context(|| format!("invalid dependency `{name}`"))?
                    .with_context(|| format!("dependency `{name}` is missing field `target`"))?;
                validate_target(&target).with_context(|| format!("invalid dependency `{name}`"))?;
                let tag = string_field(&dep, "tag")
                    .with_context(|| format!("invalid dependency `{name}`"))?;
                let commit = string_field(&dep, "commit")
                    .with_context(|| format!("invalid dependency `{name}`"))?;
                let (tag, commit) = match (tag, commit) {
                    (Some(tag), None) => {
                        validate_tag(&tag)
                            .with_context(|| format!("invalid dependency `{name}`"))?;
                        (Some(tag), None)
                    }
                    (None, Some(commit)) => {
                        let commit = validate_commit(&commit)
                            .with_context(|| format!("invalid dependency `{name}`"))?;
                        (None, Some(commit))
                    }
                    (Some(_), Some(_)) => {
                        bail!("dependency `{name}` must set exactly one of `tag` or `commit`")
                    }
                    (None, None) => {
                        bail!("dependency `{name}` must set either `tag` or `commit`")
                    }
                };
                deps_out.push(Dependency {
                    name,
                    github,
                    tag,
                    commit,
                    target,
                });
            }
        }
        other => bail!("`deps` must be a table, got {}", other.type_name()),
    }
    deps_out.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(Manifest {
        name,
        version,
        package_type,
        c_std,
        cpp_std,
        deps: deps_out,
    })
}

fn lua_error(err: mlua::Error) -> anyhow::Error {
    anyhow!("{err}")
}

fn string_field(table: &Table, key: &str) -> Result<Option<String>> {
    match table.get::<Value>(key).map_err(lua_error)? {
        Value::Nil => Ok(None),
        Value::String(value) => match value.to_str().map_err(lua_error) {
            Ok(value) => Ok(Some(value.to_string())),
            Err(_) => bail!("`{key}` must be valid UTF-8"),
        },
        other => bail!("`{key}` must be a string, got {}", other.type_name()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"name = "myapp", version = "0.1.0", deps = {}"#;

    fn manifest(body: &str) -> String {
        format!("return {{ {body} }}")
    }

    #[test]
    fn accepts_valid_names() {
        for name in ["myapp", "my-app", "my_app", "a1", "Fmt"] {
            assert!(validate_name(name).is_ok(), "{name} should be valid");
        }
    }

    #[test]
    fn rejects_invalid_names() {
        let long = "a".repeat(MAX_NAME_LEN + 1);
        for name in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "a b",
            "-foo",
            "1app",
            "foo.lua",
            "café",
            "con",
            "NUL",
            long.as_str(),
        ] {
            assert!(validate_name(name).is_err(), "{name:?} should be rejected");
        }
    }

    #[test]
    fn rejects_cmake_reserved_names() {
        for name in [
            "all",
            "clean",
            "help",
            "install",
            "test",
            "package",
            "package_source",
            "preinstall",
            "pre_install",
            "all_build",
            "cmake_check_build_system",
            "edit_cache",
            "rebuild_cache",
            "list_install_components",
            "ALL",
            "Test",
        ] {
            let err = validate_name(name).unwrap_err();
            assert!(
                err.to_string().contains("reserved"),
                "{name}: unexpected error: {err}"
            );
        }
    }

    #[test]
    fn rejects_invalid_versions() {
        for version in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1..2", "v1.2.3"] {
            assert!(
                validate_version(version).is_err(),
                "{version:?} should be rejected"
            );
        }
        assert!(validate_version("0.1.0").is_ok());
    }

    #[test]
    fn parses_cpp_project() {
        let parsed = parse_manifest(&manifest(&format!(r#"{BASE}, cpp_std = "c++20""#))).unwrap();
        assert_eq!(parsed.name, "myapp");
        assert_eq!(parsed.version, "0.1.0");
        assert_eq!(parsed.c_std, None);
        assert_eq!(parsed.cpp_std, Some(CppStd::Cpp20));
    }

    #[test]
    fn parses_package_type() {
        let bin = parse_manifest(&manifest(&format!(r#"{BASE}, type = "bin""#))).unwrap();
        assert_eq!(bin.package_type, PackageType::Bin);
        let default = parse_manifest(&manifest(BASE)).unwrap();
        assert_eq!(default.package_type, PackageType::Bin);
        let lib = parse_manifest(&manifest(&format!(r#"{BASE}, type = "lib""#))).unwrap();
        assert_eq!(lib.package_type, PackageType::Lib);
        let err = parse_manifest(&manifest(&format!(r#"{BASE}, type = "dll""#))).unwrap_err();
        assert!(err.to_string().contains("unsupported type `dll`"));
        let err = parse_manifest(&manifest(&format!(r#"{BASE}, type = 1"#))).unwrap_err();
        assert!(err.to_string().contains("`type` must be a string"));
    }

    #[test]
    fn parses_c_and_mixed_projects() {
        for (value, expected) in [
            ("c90", CStd::C90),
            ("c99", CStd::C99),
            ("c11", CStd::C11),
            ("c17", CStd::C17),
            ("c23", CStd::C23),
        ] {
            let parsed =
                parse_manifest(&manifest(&format!(r#"{BASE}, c_std = "{value}""#))).unwrap();
            assert_eq!(parsed.c_std, Some(expected));
        }
        for (value, expected) in [
            ("c++98", CppStd::Cpp98),
            ("c++11", CppStd::Cpp11),
            ("c++14", CppStd::Cpp14),
            ("c++23", CppStd::Cpp23),
            ("c++26", CppStd::Cpp26),
        ] {
            let parsed =
                parse_manifest(&manifest(&format!(r#"{BASE}, cpp_std = "{value}""#))).unwrap();
            assert_eq!(parsed.cpp_std, Some(expected));
        }
        let mixed = parse_manifest(&manifest(&format!(
            r#"{BASE}, c_std = "c11", cpp_std = "c++23""#
        )))
        .unwrap();
        assert_eq!(mixed.c_std, Some(CStd::C11));
        assert_eq!(mixed.cpp_std, Some(CppStd::Cpp23));
    }

    #[test]
    fn rejects_old_std_field_and_unknown_fields() {
        let err = parse_manifest(&manifest(&format!(r#"{BASE}, std = "c++20""#))).unwrap_err();
        assert!(
            err.to_string()
                .contains("replaced by `c_std` and `cpp_std`")
        );
        let err = parse_manifest(&manifest(&format!(r#"{BASE}, extra = 1"#))).unwrap_err();
        assert!(err.to_string().contains("unknown field `extra`"));
    }

    #[test]
    fn rejects_bad_manifest_values() {
        let err = parse_manifest("return 42").unwrap_err();
        assert!(err.to_string().contains("must return a table"));

        let err = parse_manifest(&manifest(r#"name = "myapp""#)).unwrap_err();
        assert!(err.to_string().contains("missing required field `version`"));

        let err = parse_manifest(&manifest(r#"name = "../bad", version = "0.1.0""#)).unwrap_err();
        assert!(err.to_string().contains("package name"));

        let err = parse_manifest(&manifest(&format!(r#"{BASE}, c_std = "c++20""#))).unwrap_err();
        assert!(err.to_string().contains("unsupported c_std"));

        let err = parse_manifest(&manifest(&format!(r#"{BASE}, cpp_std = "c11""#))).unwrap_err();
        assert!(err.to_string().contains("unsupported cpp_std"));

        let err = parse_manifest(&manifest(
            r#"name = "myapp", version = "0.1.0", deps = { foo = {} }"#,
        ))
        .unwrap_err();
        assert!(err.to_string().contains("missing field `github`"));

        let err = parse_manifest(&manifest(r#"name = "myapp", version = "0.1.0", deps = 5"#))
            .unwrap_err();
        assert!(err.to_string().contains("`deps` must be a table"));
    }

    fn with_deps(dep_body: &str) -> String {
        format!(
            r#"return {{ name = "myapp", version = "0.1.0", cpp_std = "c++20", deps = {{ {dep_body} }} }}"#
        )
    }

    #[test]
    fn parses_dependencies() {
        let src = r#"return {
  name = "myapp",
  version = "0.1.0",
  cpp_std = "c++20",
  deps = {
    fmt = { github = "fmtlib/fmt", tag = "release/11.0.2", target = "fmt" },
    exact = { github = "owner/repo", commit = "ABCDEF0123456789ABCDEF0123456789ABCDEF01", target = "ns::exact" },
  },
}"#;
        let parsed = parse_manifest(src).unwrap();
        assert_eq!(parsed.deps.len(), 2);
        assert_eq!(parsed.deps[0].name, "exact");
        assert_eq!(parsed.deps[0].github, "owner/repo");
        assert_eq!(parsed.deps[0].tag, None);
        assert_eq!(
            parsed.deps[0].commit.as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef01")
        );
        assert_eq!(parsed.deps[0].target, "ns::exact");
        assert_eq!(parsed.deps[1].name, "fmt");
        assert_eq!(parsed.deps[1].tag.as_deref(), Some("release/11.0.2"));
        assert_eq!(parsed.deps[1].target, "fmt");
    }

    #[test]
    fn rejects_invalid_dependency_names_and_shapes() {
        let cases = [
            (
                r#"["-dep"] = { github = "owner/repo", tag = "v1", target = "dep" }"#,
                "dependency",
            ),
            (
                r#"["../dep"] = { github = "owner/repo", tag = "v1", target = "dep" }"#,
                "dependency",
            ),
            (
                r#"[1] = { github = "owner/repo", tag = "v1", target = "dep" }"#,
                "names must be strings",
            ),
            (r#"bad = "x""#, "must be a table"),
            (
                r#"bad = { github = "owner/repo", tag = "v1", target = "dep", extra = 1 }"#,
                "unknown field `extra`",
            ),
            (
                r#"bad = { tag = "v1", target = "dep" }"#,
                "missing field `github`",
            ),
            (
                r#"bad = { github = "owner/repo", tag = "v1" }"#,
                "missing field `target`",
            ),
            (
                r#"bad = { github = "owner/repo", tag = "v1", commit = "0123456789abcdef0123456789abcdef01234567", target = "dep" }"#,
                "exactly one",
            ),
            (
                r#"bad = { github = "owner/repo", target = "dep" }"#,
                "either `tag` or `commit`",
            ),
        ];
        for (body, expected) in cases {
            let err = parse_manifest(&with_deps(body)).unwrap_err();
            let text = format!("{err:#}");
            assert!(text.contains(expected), "{body}: unexpected error: {text}");
        }
    }

    #[test]
    fn rejects_invalid_dependency_github_values() {
        let bad = [
            "-owner/repo",
            "owner/-repo",
            "owner",
            "owner/repo/extra",
            "owner//repo",
            "/repo",
            "owner/",
            "owner/re po",
            "owner/..",
            "https://github.com/owner/repo",
            "owner/repo?x=1",
            "owner/repo;id",
            "owner/re\npo",
        ];
        for github in bad {
            let github_lua = github.replace('\n', "\\n").replace('"', "\\\"");
            let body =
                format!(r#"bad = {{ github = "{github_lua}", tag = "v1", target = "dep" }}"#);
            let err = parse_manifest(&with_deps(&body)).unwrap_err();
            let text = format!("{err:#}");
            assert!(
                text.contains("github"),
                "{github:?}: unexpected error: {text}"
            );
        }
    }

    #[test]
    fn rejects_invalid_dependency_tags_and_commits() {
        let bad_tags = [
            "-v1",
            "",
            "v1..2",
            "v1 with space",
            "v1;id",
            "v1\n",
            "^v1",
            "v1~2",
            "v1:2",
            "v1?",
            "v1*",
            "v1[0]",
            "v1\\2",
            ".hidden",
            "release/.hidden",
            "release/v1.lock",
            "v1.lock",
            "a//b",
            "a/",
            "/a",
            "v1.",
            "v1@{0}",
            "v1$HOME",
            "v1'quote",
        ];
        for tag in bad_tags {
            let tag_lua = tag
                .replace('\\', "\\\\")
                .replace('\n', "\\n")
                .replace('"', "\\\"");
            let body =
                format!(r#"bad = {{ github = "owner/repo", tag = "{tag_lua}", target = "dep" }}"#);
            let err = parse_manifest(&with_deps(&body)).unwrap_err();
            let text = format!("{err:#}");
            assert!(text.contains("tag"), "{tag:?}: unexpected error: {text}");
        }

        let bad_commits = [
            "-0123456789abcdef0123456789abcdef01234567",
            "0123456789abcdef0123456789abcdef0123456",
            "0123456789abcdef0123456789abcdef012345678",
            "0123456789abcdef0123456789abcdef0123456g",
            "HEAD",
            "",
        ];
        for commit in bad_commits {
            let body = format!(
                r#"bad = {{ github = "owner/repo", commit = "{commit}", target = "dep" }}"#
            );
            let err = parse_manifest(&with_deps(&body)).unwrap_err();
            let text = format!("{err:#}");
            assert!(
                text.contains("commit"),
                "{commit:?}: unexpected error: {text}"
            );
        }
    }

    #[test]
    fn rejects_invalid_dependency_targets() {
        for target in [
            "-fmt",
            "",
            "fmt;id",
            "fmt x",
            "fmt)",
            "${CMAKE_CXX_STANDARD}",
            "ns::",
            "::fmt",
            "fmt::x::",
            "fmt::x y",
            "fmt$x",
            "fmt/x",
            "all",
            "install",
            "test",
            "ALL_BUILD",
        ] {
            let body =
                format!(r#"bad = {{ github = "owner/repo", tag = "v1", target = "{target}" }}"#);
            let err = parse_manifest(&with_deps(&body)).unwrap_err();
            let text = format!("{err:#}");
            assert!(
                text.contains("target"),
                "{target:?}: unexpected error: {text}"
            );
        }
    }

    #[test]
    fn sandbox_blocks_dangerous_globals() {
        let attempts = [
            r#"name = os.getenv("HOME")"#,
            r#"name = io.open("x")"#,
            r#"name = require("x")"#,
            r#"name = load("return 1")"#,
            r#"name = loadfile("x")"#,
            r#"name = dofile("x")"#,
        ];
        for attempt in attempts {
            let src = manifest(&format!(
                r#"{attempt}, version = "0.1.0", cpp_std = "c++20", deps = {{}}"#
            ));
            assert!(
                parse_manifest(&src).is_err(),
                "{attempt} should not work in the sandbox"
            );
        }
    }

    #[test]
    fn sandbox_limits_instructions() {
        let src =
            r#"while true do end return { name = "myapp", version = "0.1.0", cpp_std = "c++20" }"#;
        let err = parse_manifest(src).unwrap_err();
        assert!(
            err.to_string().contains("instruction limit"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn sandbox_blocks_pcall_instruction_limit_bypass() {
        let src = r#"while true do pcall(function() while true do end end) end return { name = "myapp", version = "0.1.0", cpp_std = "c++20", deps = {} }"#;
        let start = std::time::Instant::now();
        let err = parse_manifest(src).unwrap_err();
        assert!(err.to_string().contains("pcall"), "unexpected error: {err}");
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn sandbox_blocks_xpcall_instruction_limit_bypass() {
        let src = r#"while true do xpcall(function() while true do end end, function(e) return e end) end return { name = "myapp", version = "0.1.0", cpp_std = "c++20", deps = {} }"#;
        let start = std::time::Instant::now();
        let err = parse_manifest(src).unwrap_err();
        assert!(
            err.to_string().contains("xpcall"),
            "unexpected error: {err}"
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn sandbox_limits_memory() {
        let src = r#"
            local s = "1234567890"
            for _ = 1, 30 do s = s .. s end
            return { name = "myapp", version = "0.1.0", cpp_std = "c++20" }
        "#;
        let err = parse_manifest(src).unwrap_err();
        assert!(
            err.to_string().contains("memory limit"),
            "unexpected error: {err}"
        );
    }
}
