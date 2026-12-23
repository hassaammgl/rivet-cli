use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::deps::{self, PreparedDep};
use crate::manifest::{self, Manifest, PackageType};

const MIN_CMAKE: (u32, u32, u32) = (3, 25, 0);

#[derive(Debug, Default, PartialEq, Eq)]
struct Languages {
    c: bool,
    cpp: bool,
}

pub struct BuildResult {
    pub path: PathBuf,
    pub package_type: PackageType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildProfile {
    Debug,
    Release,
}

impl BuildProfile {
    fn dir_name(self) -> &'static str {
        match self {
            BuildProfile::Debug => "debug",
            BuildProfile::Release => "release",
        }
    }

    fn cmake_build_type(self) -> &'static str {
        match self {
            BuildProfile::Debug => "Debug",
            BuildProfile::Release => "Release",
        }
    }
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

pub fn build(root: &Path, profile: BuildProfile) -> Result<BuildResult> {
    validate_project_path(root)?;
    let manifest = manifest::load(root)?;
    validate_library_package(root, &manifest)?;
    let langs = discover_languages(&root.join("src"))?;

    deps::validate_lock(root)?;
    check_cmake_version()?;
    let graph = deps::prepare(root, &manifest)?;
    let inferred_c_std = if manifest.c_std.is_none() && (langs.c || graph.graph_has_c) {
        graph.highest_library_c_std
    } else {
        None
    };
    let mut effective = manifest.clone();
    effective.c_std = manifest.c_std.or(inferred_c_std);
    if inferred_c_std.is_some() {
        println!(
            "Using c_std = {} (inferred from dependency libraries)",
            effective.c_std.expect("inferred c_std is set").label()
        );
    }
    validate_language_standards(&effective, &langs)?;
    let requested = standards_summary(&effective, &langs);
    let prepared = graph.deps;
    let cmake_file = generate_cmake(&effective, &langs, root.join("include").is_dir(), &prepared)?;

    let pkg_dir = root.join(".pkg");
    fs::create_dir_all(&pkg_dir)
        .with_context(|| format!("cannot create `{}`", pkg_dir.display()))?;
    let cmake_path = pkg_dir.join("CMakeLists.txt");
    fs::write(&cmake_path, cmake_file)
        .with_context(|| format!("cannot write `{}`", cmake_path.display()))?;
    write_dependency_files(root, &effective, &prepared)?;

    let build_dir = root.join("build").join(profile.dir_name());
    let configure = Command::new("cmake")
        .arg("-S")
        .arg(&pkg_dir)
        .arg("-B")
        .arg(&build_dir)
        .arg("-G")
        .arg("Ninja")
        .arg(format!("-DCMAKE_BUILD_TYPE={}", profile.cmake_build_type()))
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

    let path = match manifest.package_type {
        PackageType::Bin => {
            let exe = build_dir.join(format!("{}{}", manifest.name, std::env::consts::EXE_SUFFIX));
            if !exe.is_file() {
                bail!(
                    "build finished but executable `{}` was not found",
                    exe.display()
                );
            }
            exe
        }
        PackageType::Lib => find_static_library(&build_dir, &manifest.name)?,
    };
    Ok(BuildResult {
        path,
        package_type: manifest.package_type,
    })
}

pub fn fetch(root: &Path) -> Result<()> {
    validate_project_path(root)?;
    let manifest = manifest::load(root)?;
    validate_library_package(root, &manifest)?;
    deps::validate_lock(root)?;
    let graph = deps::prepare(root, &manifest)?;
    let root_has_c = root.join("src").is_dir() && deps::dir_has_c_source(&root.join("src"));
    let inferred_c_std = if manifest.c_std.is_none() && (root_has_c || graph.graph_has_c) {
        graph.highest_library_c_std
    } else {
        None
    };
    let mut effective = manifest.clone();
    effective.c_std = manifest.c_std.or(inferred_c_std);
    if inferred_c_std.is_some() {
        println!(
            "Using c_std = {} (inferred from dependency libraries)",
            effective.c_std.expect("inferred c_std is set").label()
        );
    }
    write_dependency_files(root, &effective, &graph.deps)
}

fn validate_library_package(root: &Path, manifest: &Manifest) -> Result<()> {
    if manifest.package_type == PackageType::Lib && !root.join("include").is_dir() {
        bail!(
            "library package `{}` must have a public `include` directory for its headers",
            manifest.name
        );
    }
    Ok(())
}

pub(crate) fn prepare_dependency_outputs(
    root: &Path,
    manifest: &Manifest,
    graph: &deps::PreparedGraph,
) -> Result<Vec<(PathBuf, String)>> {
    let root_has_c = root.join("src").is_dir() && deps::dir_has_c_source(&root.join("src"));
    let inferred_c_std = if manifest.c_std.is_none() && (root_has_c || graph.graph_has_c) {
        graph.highest_library_c_std
    } else {
        None
    };
    let mut effective = manifest.clone();
    effective.c_std = manifest.c_std.or(inferred_c_std);
    let mut outputs = Vec::new();
    outputs.push((
        root.join(".pkg").join("deps.cmake"),
        generate_deps_cmake(&effective, &graph.deps)?,
    ));
    for dep in &graph.deps {
        if let Some(library_name) = &dep.rivet_library {
            outputs.push((
                dep.cmake_dir.join("CMakeLists.txt"),
                generate_rivet_library_cmake(library_name, dep, &effective),
            ));
        }
    }
    Ok(outputs)
}

fn write_dependency_files(
    root: &Path,
    manifest: &Manifest,
    prepared: &[PreparedDep],
) -> Result<()> {
    let deps_file = generate_deps_cmake(manifest, prepared)?;
    let pkg_dir = root.join(".pkg");
    fs::create_dir_all(&pkg_dir)
        .with_context(|| format!("cannot create `{}`", pkg_dir.display()))?;
    let deps_path = pkg_dir.join("deps.cmake");
    fs::write(&deps_path, deps_file)
        .with_context(|| format!("cannot write `{}`", deps_path.display()))?;
    for dep in prepared {
        if let Some(library_name) = &dep.rivet_library {
            fs::create_dir_all(&dep.cmake_dir)
                .with_context(|| format!("cannot create `{}`", dep.cmake_dir.display()))?;
            let wrapper_path = dep.cmake_dir.join("CMakeLists.txt");
            let wrapper = generate_rivet_library_cmake(library_name, dep, manifest);
            fs::write(&wrapper_path, wrapper)
                .with_context(|| format!("cannot write `{}`", wrapper_path.display()))?;
        }
    }
    Ok(())
}

fn find_static_library(build_dir: &Path, name: &str) -> Result<PathBuf> {
    let candidates = [
        build_dir.join(format!("lib{name}.a")),
        build_dir.join(format!("{name}.lib")),
    ];
    for candidate in candidates {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    bail!(
        "build finished but static library for `{name}` was not found in `{}`",
        build_dir.display()
    )
}

fn generate_rivet_library_cmake(
    library_name: &str,
    dep: &PreparedDep,
    project: &Manifest,
) -> String {
    let src = dep.dir.join("src");
    let langs = discover_languages(&src).unwrap_or_default();
    let include = cmake_quoted(&dep.dir.join("include").to_string_lossy());
    let mut out = String::new();
    out.push_str("# Generated by rivet. Do not edit.\n");
    if langs.c {
        out.push_str("enable_language(C)\n");
    }
    if langs.cpp {
        out.push_str("enable_language(CXX)\n");
    }
    out.push_str("file(GLOB_RECURSE RIVET_LIBRARY_SOURCES CONFIGURE_DEPENDS\n");
    for ext in ["c", "cc", "cpp", "cxx"] {
        let pattern = src.join(format!("*.{ext}"));
        out.push_str(&format!(
            "    {}\n",
            cmake_quoted(&pattern.to_string_lossy())
        ));
    }
    out.push_str(")\n\n");
    out.push_str(&format!(
        "add_library({library_name} STATIC ${{RIVET_LIBRARY_SOURCES}})\n"
    ));
    out.push_str(&format!(
        "target_include_directories({library_name} PUBLIC {include})\n"
    ));
    if !dep.dependency_targets.is_empty() {
        out.push_str(&format!("target_link_libraries({library_name} PUBLIC"));
        for target in &dep.dependency_targets {
            out.push_str(&format!(" {}", cmake_quoted(target)));
        }
        out.push_str(")\n");
    }
    let mut props = Vec::new();
    if langs.c
        && let Some(std) = project.c_std.or(dep.rivet_c_std)
    {
        props.push(format!("C_STANDARD {}", std.cmake_number()));
        props.push("C_STANDARD_REQUIRED ON".to_string());
        props.push("C_EXTENSIONS OFF".to_string());
    }
    if langs.cpp
        && let Some(std) = project.cpp_std.or(dep.rivet_cpp_std)
    {
        props.push(format!("CXX_STANDARD {}", std.cmake_number()));
        props.push("CXX_STANDARD_REQUIRED ON".to_string());
        props.push("CXX_EXTENSIONS OFF".to_string());
    }
    if !props.is_empty() {
        out.push_str(&format!(
            "set_target_properties({library_name} PROPERTIES\n"
        ));
        for prop in props {
            out.push_str(&format!("    {prop}\n"));
        }
        out.push_str(")\n");
    }
    out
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
    match manifest.package_type {
        PackageType::Bin => out.push_str(&format!(
            "add_executable({} ${{RIVET_SOURCES}})\n",
            manifest.name
        )),
        PackageType::Lib => out.push_str(&format!(
            "add_library({} STATIC ${{RIVET_SOURCES}})\n",
            manifest.name
        )),
    }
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
        let visibility = if manifest.package_type == PackageType::Lib {
            "PUBLIC"
        } else {
            "PRIVATE"
        };
        out.push_str(&format!(
            "target_include_directories({} {visibility} \"${{CMAKE_CURRENT_SOURCE_DIR}}/../include\")\n",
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

fn generate_deps_cmake(manifest: &Manifest, deps: &[PreparedDep]) -> Result<String> {
    let mut out = String::new();
    out.push_str("# Generated by rivet. Do not edit.\n");
    out.push_str("set(RIVET_DEP_TARGETS)\n");
    if deps.is_empty() {
        return Ok(out);
    }

    let c_label = manifest.c_std.map(|s| s.label()).unwrap_or("");
    let c_num = manifest
        .c_std
        .map(|s| s.cmake_number().to_string())
        .unwrap_or_default();
    let cpp_label = manifest.cpp_std.map(|s| s.label()).unwrap_or("");
    let cpp_num = manifest
        .cpp_std
        .map(|s| s.cmake_number().to_string())
        .unwrap_or_default();
    out.push_str(&format!(
        "set(RIVET_PROJECT_C_STD {})\n",
        cmake_quoted(c_label)
    ));
    out.push_str(&format!(
        "set(RIVET_PROJECT_C_NUM {})\n",
        cmake_quoted(&c_num)
    ));
    out.push_str(&format!(
        "set(RIVET_PROJECT_CXX_STD {})\n",
        cmake_quoted(cpp_label)
    ));
    out.push_str(&format!(
        "set(RIVET_PROJECT_CXX_NUM {})\n",
        cmake_quoted(&cpp_num)
    ));
    out.push_str(
        r#"set(RIVET_C_STD_LABELS c90 c99 c11 c17 c23)
set(RIVET_CXX_STD_LABELS c++98 c++11 c++14 c++17 c++20 c++23 c++26)
list(FIND RIVET_C_STD_LABELS "${RIVET_PROJECT_C_STD}" RIVET_PROJECT_C_RANK)
list(FIND RIVET_CXX_STD_LABELS "${RIVET_PROJECT_CXX_STD}" RIVET_PROJECT_CXX_RANK)

function(rivet_parse_std_value value out)
  set(result "")
  if(value MATCHES "^gnu[+][+](.+)$")
    set(kind "cxx")
    set(v "${CMAKE_MATCH_1}")
  elseif(value MATCHES "^c[+][+](.+)$")
    set(kind "cxx")
    set(v "${CMAKE_MATCH_1}")
  elseif(value MATCHES "^gnu2x$")
    set(kind "c")
    set(v "c2x")
  elseif(value MATCHES "^gnu(c.+)$")
    set(kind "c")
    set(v "${CMAKE_MATCH_1}")
  elseif(value MATCHES "^gnu(89|90)$")
    set(kind "c")
    set(v "c90")
  elseif(value MATCHES "^iso9899:(.+)$")
    set(kind "c")
    set(v "iso:${CMAKE_MATCH_1}")
  else()
    set(kind "c")
    set(v "${value}")
  endif()
  if(kind STREQUAL "cxx")
    if(v STREQUAL "98" OR v STREQUAL "03")
      set(result "c++98")
    elseif(v STREQUAL "11" OR v STREQUAL "0x")
      set(result "c++11")
    elseif(v STREQUAL "14" OR v STREQUAL "1y")
      set(result "c++14")
    elseif(v STREQUAL "17" OR v STREQUAL "1z")
      set(result "c++17")
    elseif(v STREQUAL "20" OR v STREQUAL "2a")
      set(result "c++20")
    elseif(v STREQUAL "23" OR v STREQUAL "2b")
      set(result "c++23")
    elseif(v STREQUAL "26" OR v STREQUAL "2c" OR v STREQUAL "latest")
      set(result "c++26")
    endif()
  else()
    if(v STREQUAL "c90" OR v STREQUAL "c89" OR v STREQUAL "89" OR v STREQUAL "90" OR v STREQUAL "iso:1990" OR v STREQUAL "iso:199409")
      set(result "c90")
    elseif(v STREQUAL "c99" OR v STREQUAL "iso:1999")
      set(result "c99")
    elseif(v STREQUAL "c11" OR v STREQUAL "iso:2011")
      set(result "c11")
    elseif(v STREQUAL "c17" OR v STREQUAL "c18" OR v STREQUAL "iso:2017" OR v STREQUAL "iso:2018")
      set(result "c17")
    elseif(v STREQUAL "c23" OR v STREQUAL "c2x" OR v STREQUAL "iso:2024")
      set(result "c23")
    endif()
  endif()
  set(${out} "${result}" PARENT_SCOPE)
endfunction()

function(rivet_require_std parsed)
  if(parsed STREQUAL "")
    return()
  endif()
  if(parsed MATCHES "^c[+][+]")
    list(FIND RIVET_CXX_STD_LABELS "${parsed}" rank)
    if(rank GREATER RIVET_REQ_CXX_RANK)
      set(RIVET_REQ_CXX_RANK "${rank}" PARENT_SCOPE)
      set(RIVET_REQ_CXX_STD "${parsed}" PARENT_SCOPE)
    endif()
  elseif(parsed MATCHES "^c")
    list(FIND RIVET_C_STD_LABELS "${parsed}" rank)
    if(rank GREATER RIVET_REQ_C_RANK)
      set(RIVET_REQ_C_RANK "${rank}" PARENT_SCOPE)
      set(RIVET_REQ_C_STD "${parsed}" PARENT_SCOPE)
    endif()
  endif()
endfunction()

function(rivet_resolve_alias target out)
  get_target_property(aliased "${target}" ALIASED_TARGET)
  if(aliased)
    set(${out} "${aliased}" PARENT_SCOPE)
  else()
    set(${out} "${target}" PARENT_SCOPE)
  endif()
endfunction()

function(rivet_collect_tree dir out_targets out_options)
  get_directory_property(subs DIRECTORY "${dir}" SUBDIRECTORIES)
  get_directory_property(targets DIRECTORY "${dir}" BUILDSYSTEM_TARGETS)
  get_directory_property(dir_opts DIRECTORY "${dir}" COMPILE_OPTIONS)
  set(all_targets ${targets})
  set(all_options ${dir_opts})
  foreach(sub IN LISTS subs)
    rivet_collect_tree("${sub}" sub_targets sub_options)
    list(APPEND all_targets ${sub_targets})
    list(APPEND all_options ${sub_options})
  endforeach()
  set(${out_targets} "${all_targets}" PARENT_SCOPE)
  set(${out_options} "${all_options}" PARENT_SCOPE)
endfunction()

function(rivet_check_dependency name dir)
  rivet_collect_tree("${dir}" queue dir_options)
  set(seen)
  set(RIVET_REQ_C_STD "")
  set(RIVET_REQ_C_RANK -1)
  set(RIVET_REQ_CXX_STD "")
  set(RIVET_REQ_CXX_RANK -1)

  foreach(opt IN LISTS dir_options)
    string(REGEX MATCHALL "(-std=|/std:)[A-Za-z0-9+_.]+" matches "${opt}")
    foreach(match IN LISTS matches)
      if(match MATCHES "^-std=(.+)$")
        set(value "${CMAKE_MATCH_1}")
      elseif(match MATCHES "^/std:(.+)$")
        set(value "${CMAKE_MATCH_1}")
      else()
        continue()
      endif()
      rivet_parse_std_value("${value}" parsed)
      if(NOT parsed STREQUAL "")
        rivet_require_std("${parsed}")
      endif()
    endforeach()
  endforeach()

  while(queue)
    list(POP_FRONT queue current)
    rivet_resolve_alias("${current}" actual)
    if(actual IN_LIST seen)
      continue()
    endif()
    list(APPEND seen "${actual}")

    foreach(prop COMPILE_FEATURES INTERFACE_COMPILE_FEATURES)
      get_target_property(items "${actual}" ${prop})
      if(items)
        foreach(item IN LISTS items)
          string(REGEX MATCHALL "(cxx_std_[0-9]+|c_std_[0-9]+)" matches "${item}")
          foreach(feature IN LISTS matches)
            if(feature MATCHES "^cxx_std_(.+)$")
              set(parsed "c++${CMAKE_MATCH_1}")
            elseif(feature MATCHES "^c_std_(.+)$")
              set(parsed "c${CMAKE_MATCH_1}")
            else()
              continue()
            endif()
            rivet_require_std("${parsed}")
          endforeach()
        endforeach()
      endif()
    endforeach()

    foreach(prop COMPILE_OPTIONS INTERFACE_COMPILE_OPTIONS)
      get_target_property(items "${actual}" ${prop})
      if(items)
        foreach(opt IN LISTS items)
          string(REGEX MATCHALL "(-std=|/std:)[A-Za-z0-9+_.]+" matches "${opt}")
          foreach(match IN LISTS matches)
            if(match MATCHES "^-std=(.+)$")
              set(value "${CMAKE_MATCH_1}")
            elseif(match MATCHES "^/std:(.+)$")
              set(value "${CMAKE_MATCH_1}")
            else()
              continue()
            endif()
            rivet_parse_std_value("${value}" parsed)
            if(NOT parsed STREQUAL "")
              rivet_require_std("${parsed}")
            endif()
          endforeach()
        endforeach()
      endif()
    endforeach()

    foreach(prop LINK_LIBRARIES INTERFACE_LINK_LIBRARIES)
      get_target_property(links "${actual}" ${prop})
      if(links)
        foreach(link IN LISTS links)
          if(TARGET "${link}")
            list(APPEND queue "${link}")
          endif()
        endforeach()
      endif()
    endforeach()
  endwhile()

  if(RIVET_REQ_C_RANK GREATER RIVET_PROJECT_C_RANK)
    if(RIVET_PROJECT_C_STD STREQUAL "")
      message(FATAL_ERROR "dependency `${name}` needs c_std = ${RIVET_REQ_C_STD}, but package.lua does not set c_std")
    else()
      message(FATAL_ERROR "dependency `${name}` needs c_std = ${RIVET_REQ_C_STD}, but project has c_std = ${RIVET_PROJECT_C_STD}")
    endif()
  endif()
  if(RIVET_REQ_CXX_RANK GREATER RIVET_PROJECT_CXX_RANK)
    if(RIVET_PROJECT_CXX_STD STREQUAL "")
      message(FATAL_ERROR "dependency `${name}` needs cpp_std = ${RIVET_REQ_CXX_STD}, but package.lua does not set cpp_std")
    else()
      message(FATAL_ERROR "dependency `${name}` needs cpp_std = ${RIVET_REQ_CXX_STD}, but project has cpp_std = ${RIVET_PROJECT_CXX_STD}")
    endif()
  endif()
endfunction()

function(rivet_add_dependency dir binary_name)
  add_subdirectory("${dir}" "${CMAKE_BINARY_DIR}/rivet-deps/${binary_name}")
endfunction()

function(rivet_clean_dependency_tree dir)
  get_directory_property(subs DIRECTORY "${dir}" SUBDIRECTORIES)
  foreach(sub IN LISTS subs)
    rivet_clean_dependency_tree("${sub}")
  endforeach()
  get_directory_property(dir_opts DIRECTORY "${dir}" COMPILE_OPTIONS)
  if(dir_opts)
    set(kept)
    foreach(opt IN LISTS dir_opts)
      if(opt MATCHES "(-std=|/std:)" OR opt STREQUAL "-std" OR opt STREQUAL "/std")
      else()
        list(APPEND kept "${opt}")
      endif()
    endforeach()
    set_directory_properties(PROPERTIES COMPILE_OPTIONS "${kept}")
  endif()

  get_directory_property(targets DIRECTORY "${dir}" BUILDSYSTEM_TARGETS)
  foreach(target IN LISTS targets)
    rivet_resolve_alias("${target}" actual)
    get_target_property(type "${actual}" TYPE)
    set_property(TARGET "${actual}" PROPERTY COMPILE_FEATURES "")
    set_property(TARGET "${actual}" PROPERTY INTERFACE_COMPILE_FEATURES "")
    foreach(prop COMPILE_OPTIONS INTERFACE_COMPILE_OPTIONS)
      get_target_property(opts "${actual}" ${prop})
      if(opts)
        set(kept)
        foreach(opt IN LISTS opts)
          if(opt MATCHES "(-std=|/std:)" OR opt STREQUAL "-std" OR opt STREQUAL "/std")
          else()
            list(APPEND kept "${opt}")
          endif()
        endforeach()
        set_property(TARGET "${actual}" PROPERTY ${prop} "${kept}")
      endif()
    endforeach()
    if(type STREQUAL "STATIC_LIBRARY" OR type STREQUAL "SHARED_LIBRARY" OR type STREQUAL "MODULE_LIBRARY" OR type STREQUAL "OBJECT_LIBRARY" OR type STREQUAL "EXECUTABLE")
      if(NOT RIVET_PROJECT_C_STD STREQUAL "")
        set_property(TARGET "${actual}" PROPERTY C_STANDARD "${RIVET_PROJECT_C_NUM}")
        set_property(TARGET "${actual}" PROPERTY C_STANDARD_REQUIRED ON)
        set_property(TARGET "${actual}" PROPERTY C_EXTENSIONS OFF)
      endif()
      if(NOT RIVET_PROJECT_CXX_STD STREQUAL "")
        set_property(TARGET "${actual}" PROPERTY CXX_STANDARD "${RIVET_PROJECT_CXX_NUM}")
        set_property(TARGET "${actual}" PROPERTY CXX_STANDARD_REQUIRED ON)
        set_property(TARGET "${actual}" PROPERTY CXX_EXTENSIONS OFF)
      endif()
    endif()
  endforeach()
endfunction()
"#,
    );

    for dep in deps {
        let source = cmake_quoted(&dep.cmake_dir.to_string_lossy());
        let binary = format!("{}-{}", dep.name, dep.commit);
        out.push_str(&format!(
            "rivet_add_dependency({} {})\n",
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
        if dep.direct {
            out.push_str(&format!(
                "list(APPEND RIVET_DEP_TARGETS {})\n",
                cmake_quoted(&dep.target)
            ));
        }
    }
    for dep in deps {
        let source = cmake_quoted(&dep.cmake_dir.to_string_lossy());
        out.push_str(&format!(
            "rivet_check_dependency({} {})\n",
            cmake_quoted(&dep.name),
            source
        ));
    }
    for dep in deps {
        let source = cmake_quoted(&dep.cmake_dir.to_string_lossy());
        out.push_str(&format!("rivet_clean_dependency_tree({})\n", source));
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
            package_type: PackageType::Bin,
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
