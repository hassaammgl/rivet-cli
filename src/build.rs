use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::deps::{self, PreparedDep};
use crate::manifest::{self, Manifest};

const MIN_CMAKE: (u32, u32, u32) = (3, 25, 0);

#[derive(Debug, Default, PartialEq, Eq)]
struct Languages {
    c: bool,
    cpp: bool,
}

pub fn find_root() -> Result<PathBuf> {
    let start = std::env::current_dir().context("cannot determine current directory")?;
    for dir in start.ancestors() {
        if dir.join("package.lua").is_file() {
            return Ok(dir.to_path_buf());
        }
    }
    bail!(
        "could not find `package.lua` in `{}` or any parent directory",
        start.display()
    )
}

pub fn build(root: &Path) -> Result<PathBuf> {
    validate_project_path(root)?;
    let manifest = manifest::load(root)?;
    let langs = discover_languages(&root.join("src"))?;
    validate_language_standards(&manifest, &langs)?;
    let requested = standards_summary(&manifest, &langs);

    deps::validate_lock(root)?;
    check_cmake_version()?;
    let prepared = deps::prepare(root, &manifest)?;
    let cmake_file = generate_cmake(&manifest, &langs, root.join("include").is_dir(), &prepared)?;
    let deps_file = generate_deps_cmake(&prepared)?;

    let pkg_dir = root.join(".pkg");
    fs::create_dir_all(&pkg_dir)
        .with_context(|| format!("cannot create `{}`", pkg_dir.display()))?;
    let cmake_path = pkg_dir.join("CMakeLists.txt");
    fs::write(&cmake_path, cmake_file)
        .with_context(|| format!("cannot write `{}`", cmake_path.display()))?;
    let deps_path = pkg_dir.join("deps.cmake");
    fs::write(&deps_path, deps_file)
        .with_context(|| format!("cannot write `{}`", deps_path.display()))?;

    let build_dir = root.join("build");
    let configure = Command::new("cmake")
        .arg("-S")
        .arg(&pkg_dir)
        .arg("-B")
        .arg(&build_dir)
        .arg("-G")
        .arg("Ninja")
        .status()
        .context("failed to run `cmake` (CMake 3.25 or newer is required)")?;
    if !configure.success() {
        bail!(
            "CMake configure failed (requested {requested}; rivet never falls back to an older standard)"
        );
    }
    let compile = Command::new("cmake")
        .arg("--build")
        .arg(&build_dir)
        .status()
        .context("failed to run `cmake --build`")?;
    if !compile.success() {
        bail!(
            "CMake build failed (requested {requested}; rivet never falls back to an older standard)"
        );
    }

    let exe = build_dir.join(format!("{}{}", manifest.name, std::env::consts::EXE_SUFFIX));
    if !exe.is_file() {
        bail!(
            "build finished but executable `{}` was not found",
            exe.display()
        );
    }
    Ok(exe)
}

fn validate_project_path(root: &Path) -> Result<()> {
    let path = root.to_string_lossy();
    if path.contains('"') || path.contains(';') {
        bail!(
            "project path `{}` contains `\"` or `;`, which CMake cannot handle; move the project to a path without quotes or semicolons",
            root.display()
        );
    }
    Ok(())
}

fn discover_languages(src: &Path) -> Result<Languages> {
    if !src.is_dir() {
        bail!("no `src` directory found at `{}`", src.display());
    }
    let mut langs = Languages::default();
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .with_context(|| format!("cannot read directory `{}`", dir.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("cannot read `{}`", dir.display()))?;
            let file_type = entry.file_type()?;
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() {
                match path.extension().and_then(|ext| ext.to_str()) {
                    Some("c") => langs.c = true,
                    Some("cc" | "cpp" | "cxx") => langs.cpp = true,
                    _ => {}
                }
            }
        }
    }
    if !langs.c && !langs.cpp {
        bail!("no C or C++ source files found in `{}`", src.display());
    }
    Ok(langs)
}

fn validate_language_standards(manifest: &Manifest, langs: &Languages) -> Result<()> {
    if langs.c && manifest.c_std.is_none() {
        bail!(
            "package `{}` has C sources but `c_std` is not set in package.lua",
            manifest.name
        );
    }
    if langs.cpp && manifest.cpp_std.is_none() {
        bail!(
            "package `{}` has C++ sources but `cpp_std` is not set in package.lua",
            manifest.name
        );
    }
    Ok(())
}

fn generate_cmake(
    manifest: &Manifest,
    langs: &Languages,
    has_include: bool,
    deps: &[PreparedDep],
) -> Result<String> {
    validate_language_standards(manifest, langs)?;

    let languages = match (langs.c, langs.cpp) {
        (true, true) => "C CXX",
        (true, false) => "C",
        (false, true) => "CXX",
        (false, false) => unreachable!("discover_languages rejects empty projects"),
    };
    let mut out = String::new();
    out.push_str("# Generated by rivet. Do not edit.\n");
    out.push_str("cmake_minimum_required(VERSION 3.25)\n\n");
    out.push_str(&format!(
        "project({} VERSION {} LANGUAGES {})\n\n",
        manifest.name, manifest.version, languages
    ));
    out.push_str("set(CMAKE_C_STANDARD_REQUIRED ON)\n");
    out.push_str("set(CMAKE_CXX_STANDARD_REQUIRED ON)\n\n");
    if let Some(std) = manifest.c_std.filter(|_| langs.c) {
        out.push_str(&format!(
            "set(CMAKE_C_STANDARD {})\nset(CMAKE_C_EXTENSIONS OFF)\n\n",
            std.cmake_number()
        ));
    }
    if let Some(std) = manifest.cpp_std.filter(|_| langs.cpp) {
        out.push_str(&format!(
            "set(CMAKE_CXX_STANDARD {})\nset(CMAKE_CXX_EXTENSIONS OFF)\n\n",
            std.cmake_number()
        ));
    }

    out.push_str("include(\"${CMAKE_CURRENT_LIST_DIR}/deps.cmake\")\n\n");
    out.push_str("# Dependency CMake must not change the project's standards.\n");
    out.push_str("set(CMAKE_C_STANDARD_REQUIRED ON)\n");
    out.push_str("set(CMAKE_CXX_STANDARD_REQUIRED ON)\n");
    if let Some(std) = manifest.c_std.filter(|_| langs.c) {
        out.push_str(&format!(
            "set(CMAKE_C_STANDARD {})\nset(CMAKE_C_EXTENSIONS OFF)\n",
            std.cmake_number()
        ));
    }
    if let Some(std) = manifest.cpp_std.filter(|_| langs.cpp) {
        out.push_str(&format!(
            "set(CMAKE_CXX_STANDARD {})\nset(CMAKE_CXX_EXTENSIONS OFF)\n",
            std.cmake_number()
        ));
    }
    out.push('\n');

    out.push_str("file(GLOB_RECURSE RIVET_SOURCES CONFIGURE_DEPENDS\n");
    if langs.c {
        out.push_str("    \"${CMAKE_CURRENT_SOURCE_DIR}/../src/*.c\"\n");
    }
    if langs.cpp {
        for ext in ["cc", "cpp", "cxx"] {
            out.push_str(&format!(
                "    \"${{CMAKE_CURRENT_SOURCE_DIR}}/../src/*.{ext}\"\n"
            ));
        }
    }
    out.push_str(")\n\n");
    out.push_str(&format!(
        "add_executable({} ${{RIVET_SOURCES}})\n",
        manifest.name
    ));
    let mut props = Vec::new();
    if let Some(std) = manifest.c_std.filter(|_| langs.c) {
        props.push(format!("C_STANDARD {}", std.cmake_number()));
        props.push("C_STANDARD_REQUIRED ON".to_string());
        props.push("C_EXTENSIONS OFF".to_string());
    }
    if let Some(std) = manifest.cpp_std.filter(|_| langs.cpp) {
        props.push(format!("CXX_STANDARD {}", std.cmake_number()));
        props.push("CXX_STANDARD_REQUIRED ON".to_string());
        props.push("CXX_EXTENSIONS OFF".to_string());
    }
    if !props.is_empty() {
        out.push_str(&format!(
            "set_target_properties({} PROPERTIES\n",
            manifest.name
        ));
        for prop in props {
            out.push_str(&format!("    {prop}\n"));
        }
        out.push_str(")\n");
    }
    if has_include {
        out.push_str(&format!(
            "target_include_directories({} PRIVATE \"${{CMAKE_CURRENT_SOURCE_DIR}}/../include\")\n",
            manifest.name
        ));
    }
    if !deps.is_empty() {
        out.push_str(&format!(
            "target_link_libraries({} PRIVATE ${{RIVET_DEP_TARGETS}})\n",
            manifest.name
        ));
    }
    Ok(out)
}

fn generate_deps_cmake(deps: &[PreparedDep]) -> Result<String> {
    let mut out = String::new();
    out.push_str("# Generated by rivet. Do not edit.\n");
    out.push_str("set(RIVET_DEP_TARGETS)\n");
    if deps.is_empty() {
        return Ok(out);
    }
    out.push_str(
        r#"
function(rivet_clean_dependency_tree dir)
  get_directory_property(_rivet_subdirs DIRECTORY "${dir}" SUBDIRECTORIES)
  foreach(_rivet_sub IN LISTS _rivet_subdirs)
    rivet_clean_dependency_tree("${_rivet_sub}")
  endforeach()
  get_directory_property(_rivet_targets DIRECTORY "${dir}" BUILDSYSTEM_TARGETS)
  foreach(_rivet_t IN LISTS _rivet_targets)
    set_property(TARGET "${_rivet_t}" PROPERTY INTERFACE_COMPILE_FEATURES "")
    get_target_property(_rivet_opts "${_rivet_t}" INTERFACE_COMPILE_OPTIONS)
    if(_rivet_opts)
      set(_rivet_kept)
      foreach(_rivet_opt IN LISTS _rivet_opts)
        if(_rivet_opt MATCHES "(-std=|/std:)" OR _rivet_opt STREQUAL "-std" OR _rivet_opt STREQUAL "/std")
          # Do not let dependencies force a compiler standard on the project.
        else()
          list(APPEND _rivet_kept "${_rivet_opt}")
        endif()
      endforeach()
      set_property(TARGET "${_rivet_t}" PROPERTY INTERFACE_COMPILE_OPTIONS "${_rivet_kept}")
    endif()
  endforeach()
endfunction()

function(rivet_add_dependency name dir binary_name)
  add_subdirectory("${dir}" "${CMAKE_BINARY_DIR}/rivet-deps/${binary_name}")
  rivet_clean_dependency_tree("${dir}")
endfunction()
"#,
    );
    for dep in deps {
        let source = cmake_quoted(&dep.dir.to_string_lossy());
        let binary = format!("{}-{}", dep.name, dep.commit);
        out.push_str(&format!(
            "rivet_add_dependency({} {} {})\n",
            cmake_quoted(&dep.name),
            source,
            cmake_quoted(&binary)
        ));
        out.push_str(&format!("if(NOT TARGET {})\n", cmake_quoted(&dep.target)));
        out.push_str(&format!(
            "  message(FATAL_ERROR {})\n",
            cmake_quoted(&format!(
                "dependency `{}` does not define target `{}`",
                dep.name, dep.target
            ))
        ));
        out.push_str("endif()\n");
        out.push_str(&format!(
            "list(APPEND RIVET_DEP_TARGETS {})\n",
            cmake_quoted(&dep.target)
        ));
    }
    Ok(out)
}

fn cmake_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push('/'),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn standards_summary(manifest: &Manifest, langs: &Languages) -> String {
    let mut parts = Vec::new();
    if langs.c
        && let Some(std) = manifest.c_std
    {
        parts.push(format!("c_std = {}", std.label()));
    }
    if langs.cpp
        && let Some(std) = manifest.cpp_std
    {
        parts.push(format!("cpp_std = {}", std.label()));
    }
    parts.join(", ")
}

fn check_cmake_version() -> Result<()> {
    let output = Command::new("cmake")
        .arg("--version")
        .output()
        .context("failed to run `cmake` (CMake 3.25 or newer is required)")?;
    if !output.status.success() {
        bail!("`cmake --version` failed");
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let version =
        parse_cmake_version(&text).context("could not determine installed CMake version")?;
    if version < MIN_CMAKE {
        bail!(
            "CMake 3.25 or newer is required (found {}.{}.{})",
            version.0,
            version.1,
            version.2
        );
    }
    Ok(())
}

fn parse_cmake_version(text: &str) -> Option<(u32, u32, u32)> {
    let line = text.lines().next()?;
    let rest = line.strip_prefix("cmake version ")?;
    let mut parts = rest.split('.');
    let mut number = || -> Option<u32> {
        let segment = parts.next()?;
        let digits: String = segment.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        digits.parse().ok()
    };
    let major = number()?;
    let minor = number()?;
    let patch = number()?;
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{CStd, CppStd};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rivet-build-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest(name: &str, c_std: Option<CStd>, cpp_std: Option<CppStd>) -> Manifest {
        Manifest {
            name: name.to_string(),
            version: "0.1.0".to_string(),
            c_std,
            cpp_std,
            deps: Vec::new(),
        }
    }

    #[test]
    fn finds_languages_in_src() {
        let root = temp_dir("langs");
        let src = root.join("src");
        fs::create_dir_all(src.join("nested")).unwrap();
        fs::write(src.join("main.c"), "").unwrap();
        assert_eq!(
            discover_languages(&src).unwrap(),
            Languages {
                c: true,
                cpp: false
            }
        );
        fs::write(src.join("nested/util.cpp"), "").unwrap();
        assert_eq!(
            discover_languages(&src).unwrap(),
            Languages { c: true, cpp: true }
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rejects_empty_src() {
        let root = temp_dir("empty");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        let err = discover_languages(&src).unwrap_err();
        assert!(err.to_string().contains("no C or C++ source files"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn generates_cpp_cmake() {
        let m = manifest("myapp", None, Some(CppStd::Cpp20));
        let cmake = generate_cmake(
            &m,
            &Languages {
                c: false,
                cpp: true,
            },
            false,
            &[],
        )
        .unwrap();
        assert!(cmake.contains("cmake_minimum_required(VERSION 3.25)"));
        assert!(cmake.contains("project(myapp VERSION 0.1.0 LANGUAGES CXX)"));
        assert!(cmake.contains("set(CMAKE_CXX_STANDARD 20)"));
        assert!(cmake.contains("src/*.cpp"));
        assert!(!cmake.contains("set(CMAKE_C_STANDARD "));
        assert!(!cmake.contains("../include"));
    }

    #[test]
    fn generates_c_cmake() {
        let m = manifest("capp", Some(CStd::C17), None);
        let cmake = generate_cmake(
            &m,
            &Languages {
                c: true,
                cpp: false,
            },
            true,
            &[],
        )
        .unwrap();
        assert!(cmake.contains("project(capp VERSION 0.1.0 LANGUAGES C)"));
        assert!(cmake.contains("set(CMAKE_C_STANDARD 17)"));
        assert!(cmake.contains("src/*.c"));
        assert!(cmake.contains("target_include_directories(capp PRIVATE"));
        assert!(!cmake.contains("set(CMAKE_CXX_STANDARD "));
    }

    #[test]
    fn generates_mixed_cmake() {
        let m = manifest("mixed", Some(CStd::C11), Some(CppStd::Cpp23));
        let cmake = generate_cmake(&m, &Languages { c: true, cpp: true }, false, &[]).unwrap();
        assert!(cmake.contains("project(mixed VERSION 0.1.0 LANGUAGES C CXX)"));
        assert!(cmake.contains("set(CMAKE_C_STANDARD 11)"));
        assert!(cmake.contains("set(CMAKE_CXX_STANDARD 23)"));
        assert!(cmake.contains("src/*.c"));
        assert!(cmake.contains("src/*.cpp"));
    }

    #[test]
    fn generates_required_standards_on() {
        let cases = [
            (
                manifest("capp", Some(CStd::C17), None),
                Languages {
                    c: true,
                    cpp: false,
                },
            ),
            (
                manifest("app", None, Some(CppStd::Cpp20)),
                Languages {
                    c: false,
                    cpp: true,
                },
            ),
            (
                manifest("mixed", Some(CStd::C11), Some(CppStd::Cpp23)),
                Languages { c: true, cpp: true },
            ),
        ];
        for (m, langs) in cases {
            let cmake = generate_cmake(&m, &langs, false, &[]).unwrap();
            assert!(cmake.contains("set(CMAKE_C_STANDARD_REQUIRED ON)"));
            assert!(cmake.contains("set(CMAKE_CXX_STANDARD_REQUIRED ON)"));
        }
    }

    #[test]
    fn rejects_missing_language_standard() {
        let m = manifest("myapp", None, None);
        let err = generate_cmake(
            &m,
            &Languages {
                c: false,
                cpp: true,
            },
            false,
            &[],
        )
        .unwrap_err();
        assert!(err.to_string().contains("cpp_std"));
        let err = generate_cmake(
            &m,
            &Languages {
                c: true,
                cpp: false,
            },
            false,
            &[],
        )
        .unwrap_err();
        assert!(err.to_string().contains("c_std"));
    }

    #[test]
    fn validates_project_path() {
        assert!(validate_project_path(Path::new("/tmp/my app/$x")).is_ok());
        let err = validate_project_path(Path::new("/tmp/my \"app\"")).unwrap_err();
        assert!(err.to_string().contains("CMake cannot handle"));
        let err = validate_project_path(Path::new("/tmp/my;app")).unwrap_err();
        assert!(err.to_string().contains("CMake cannot handle"));
    }

    #[test]
    fn parses_cmake_versions() {
        assert_eq!(
            parse_cmake_version("cmake version 3.25.0\n\nCMake suite..."),
            Some((3, 25, 0))
        );
        assert_eq!(
            parse_cmake_version("cmake version 4.5.2-git\n"),
            Some((4, 5, 2))
        );
        assert_eq!(parse_cmake_version("unexpected"), None);
    }
}
