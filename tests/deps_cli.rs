use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rivet-deps-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn have_build_tools() -> bool {
    let cmake = Command::new("cmake").arg("--version").output();
    let ninja = Command::new("ninja").arg("--version").output();
    matches!(cmake, Ok(o) if o.status.success()) && matches!(ninja, Ok(o) if o.status.success())
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn last_line(output: &Output) -> String {
    stdout(output)
        .lines()
        .last()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn write_project(dir: &Path, manifest: &str, files: &[(&str, &str)]) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("package.lua"), manifest).unwrap();
    for (path, contents) in files {
        let path = dir.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Rivet Tests")
        .env("GIT_AUTHOR_EMAIL", "rivet@example.com")
        .env("GIT_COMMITTER_NAME", "Rivet Tests")
        .env("GIT_COMMITTER_EMAIL", "rivet@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed in {}:\nstdout: {}\nstderr: {}",
        cwd.display(),
        stdout(&output),
        stderr(&output)
    );
    stdout(&output).trim().to_string()
}

struct LocalRepo {
    work: PathBuf,
    bare: PathBuf,
}

impl LocalRepo {
    fn create(
        root: &Path,
        owner: &str,
        repo: &str,
        files: &[(&str, &str)],
        tags: &[&str],
    ) -> (Self, String) {
        let work = root.join("git-work").join(format!("{owner}-{repo}"));
        fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q"]);
        git(&work, &["config", "user.name", "Rivet Tests"]);
        git(&work, &["config", "user.email", "rivet@example.com"]);
        write_files(&work, files);
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-qm", "initial"]);
        let sha = git(&work, &["rev-parse", "HEAD"]);
        for tag in tags {
            git(&work, &["tag", tag]);
        }
        let bare = root.join("remotes").join(owner).join(format!("{repo}.git"));
        fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(
            root,
            &[
                "init",
                "-q",
                "--bare",
                bare.to_str().expect("temporary path must be UTF-8"),
            ],
        );
        git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        git(
            &bare,
            &["config", "uploadpack.allowReachableSHA1InWant", "true"],
        );
        git(
            &work,
            &[
                "push",
                "-q",
                bare.to_str().expect("temporary path must be UTF-8"),
                "HEAD:refs/heads/main",
            ],
        );
        for tag in tags {
            git(
                &work,
                &[
                    "push",
                    "-q",
                    bare.to_str().expect("temporary path must be UTF-8"),
                    &format!("refs/tags/{tag}"),
                ],
            );
        }
        (Self { work, bare }, sha)
    }

    fn commit(&self, files: &[(&str, &str)], message: &str) -> String {
        write_files(&self.work, files);
        git(&self.work, &["add", "-A"]);
        git(&self.work, &["commit", "-qm", message]);
        let sha = git(&self.work, &["rev-parse", "HEAD"]);
        git(
            &self.work,
            &[
                "push",
                "-q",
                self.bare.to_str().expect("temporary path must be UTF-8"),
                "HEAD:refs/heads/main",
            ],
        );
        sha
    }

    fn tag(&self, tag: &str, target: &str) {
        git(&self.work, &["tag", "-f", tag, target]);
        git(
            &self.work,
            &[
                "push",
                "-q",
                "--force",
                self.bare.to_str().expect("temporary path must be UTF-8"),
                &format!("refs/tags/{tag}"),
            ],
        );
    }
}

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, contents) in files {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }
}

fn dep_env(root: &Path, cache: &Path) -> Vec<(String, String)> {
    let remotes = root.join("remotes");
    vec![
        ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
        (
            "GIT_CONFIG_KEY_0".to_string(),
            format!("url.file://{}/.insteadOf", remotes.display()),
        ),
        (
            "GIT_CONFIG_VALUE_0".to_string(),
            "https://github.com/".to_string(),
        ),
        ("RIVET_CACHE_DIR".to_string(), cache.display().to_string()),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
    ]
}

fn rivet_command(cwd: &Path, args: &[&str], envs: &[(String, String)]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rivet"));
    command.current_dir(cwd).args(args);
    for (key, value) in envs {
        command.env(key, value);
    }
    command
}

fn rivet(cwd: &Path, args: &[&str], envs: &[(String, String)]) -> Output {
    rivet_command(cwd, args, envs).output().unwrap()
}

fn read_lock(root: &Path) -> serde_json::Value {
    let text = fs::read_to_string(root.join("package.lock")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn lock_commit(root: &Path, name: &str) -> String {
    read_lock(root)["packages"][name]["commit"]
        .as_str()
        .unwrap()
        .to_string()
}

fn cached_repo(cache: &Path, owner: &str, repo: &str, sha: &str) -> PathBuf {
    cache.join("github").join(owner).join(repo).join(sha)
}

fn assert_no_temp_dirs(dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    for entry in fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(
            !name.to_string_lossy().starts_with(".rivet-tmp-"),
            "temporary download directory was left behind: {}",
            name.to_string_lossy()
        );
    }
}

#[test]
fn builds_and_links_github_dependency() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("basic");
    let cache = root.join("cache");
    let cmakelists = "cmake_minimum_required(VERSION 3.25)\nproject(greeter LANGUAGES CXX)\nadd_library(greeter STATIC greeter.cpp)\ntarget_include_directories(greeter PUBLIC include)\n";
    let (_, sha) = LocalRepo::create(
        &root,
        "acme",
        "greeter",
        &[
            ("CMakeLists.txt", cmakelists),
            ("include/greeter.h", "const char* greeting();\n"),
            (
                "greeter.cpp",
                "#include \"greeter.h\"\nconst char* greeting() { return \"hello from dep\"; }\n",
            ),
        ],
        &["v1"],
    );
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    greeter = { github = "acme/greeter", tag = "v1", target = "greeter" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"greeter.h\"\nint main() { std::cout << greeting() << '\\n'; }\n",
        )],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["run"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    assert_eq!(last_line(&output), "hello from dep");

    let lock = read_lock(&app);
    assert_eq!(lock["version"], 1);
    assert_eq!(lock["packages"]["greeter"]["github"], "acme/greeter");
    assert_eq!(lock["packages"]["greeter"]["tag"], "v1");
    assert_eq!(lock["packages"]["greeter"]["commit"], sha);
    assert_eq!(sha.len(), 40);

    let cache_entry = cached_repo(&cache, "acme", "greeter", &sha);
    assert!(cache_entry.join("CMakeLists.txt").is_file());
    assert_no_temp_dirs(&cache.join("github/acme/greeter"));

    let deps_cmake = fs::read_to_string(app.join(".pkg/deps.cmake")).unwrap();
    assert!(deps_cmake.contains("add_subdirectory"));
    assert!(deps_cmake.contains("rivet_clean_dependency_tree"));
    assert!(deps_cmake.contains("\"greeter\""));
    let cmake = fs::read_to_string(app.join(".pkg/CMakeLists.txt")).unwrap();
    assert!(cmake.contains("include(\"${CMAKE_CURRENT_LIST_DIR}/deps.cmake\")"));
    assert!(cmake.contains("target_link_libraries(app PRIVATE ${RIVET_DEP_TARGETS})"));

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn builds_dependency_pinned_by_commit() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("commit");
    let cache = root.join("cache");
    let (_, sha) = LocalRepo::create(
        &root,
        "acme",
        "pinned",
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(pinned LANGUAGES CXX)\nadd_library(pinned STATIC pinned.cpp)\ntarget_include_directories(pinned PUBLIC include)\n",
            ),
            ("include/pinned.h", "int pinned_value();\n"),
            (
                "pinned.cpp",
                "#include \"pinned.h\"\nint pinned_value() { return 7; }\n",
            ),
        ],
        &[],
    );
    let app = root.join("app");
    write_project(
        &app,
        &format!(
            r#"return {{
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {{
    pinned = {{ github = "acme/pinned", commit = "{}", target = "pinned" }},
  }},
}}
"#,
            sha.to_uppercase()
        ),
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"pinned.h\"\nint main() { std::cout << pinned_value() << '\\n'; }\n",
        )],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["run"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    assert_eq!(last_line(&output), "7");
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["pinned"]["github"], "acme/pinned");
    assert_eq!(lock["packages"]["pinned"]["commit"], sha);
    assert!(lock["packages"]["pinned"].get("tag").is_none());
    fs::remove_dir_all(&root).unwrap();
}

fn make_value_repo(root: &Path, name: &str, initial: u32) -> (LocalRepo, String) {
    let cmake = format!(
        "cmake_minimum_required(VERSION 3.25)\nproject({name} LANGUAGES CXX)\nadd_library({name} STATIC {name}.cpp)\ntarget_include_directories({name} PUBLIC include)\n"
    );
    let header = format!("int {name}_value();\n");
    let source = format!("#include \"{name}.h\"\nint {name}_value() {{ return {initial}; }}\n");
    LocalRepo::create(
        root,
        "acme",
        name,
        &[
            ("CMakeLists.txt", cmake.as_str()),
            (&format!("include/{name}.h"), header.as_str()),
            (&format!("{name}.cpp"), source.as_str()),
        ],
        &["v1"],
    )
}

#[test]
fn lock_pins_tag_and_updates_only_changed_entry() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("lock-update");
    let cache = root.join("cache");
    let (alpha, alpha1) = make_value_repo(&root, "alpha", 1);
    let (beta, beta1) = make_value_repo(&root, "beta", 1);
    let app = root.join("app");
    let manifest = |beta_tag: &str| {
        format!(
            r#"return {{
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {{
    alpha = {{ github = "acme/alpha", tag = "v1", target = "alpha" }},
    beta = {{ github = "acme/beta", tag = "{beta_tag}", target = "beta" }},
  }},
}}
"#
        )
    };
    write_project(
        &app,
        &manifest("v1"),
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"alpha.h\"\n#include \"beta.h\"\nint main() { std::cout << alpha_value() << beta_value() << '\\n'; }\n",
        )],
    );
    let env = dep_env(&root, &cache);

    let first = rivet(&app, &["run"], &env);
    assert!(
        first.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&first),
        stdout(&first)
    );
    assert_eq!(last_line(&first), "11");
    assert_eq!(lock_commit(&app, "alpha"), alpha1);
    assert_eq!(lock_commit(&app, "beta"), beta1);

    // Move alpha's tag, but do not change package.lua: the locked commit must win.
    let alpha2 = alpha.commit(
        &[(
            "alpha.cpp",
            "#include \"alpha.h\"\nint alpha_value() { return 2; }\n",
        )],
        "alpha two",
    );
    assert_ne!(alpha1, alpha2);
    alpha.tag("v1", &alpha2);
    let second = rivet(&app, &["run"], &env);
    assert!(
        second.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&second),
        stdout(&second)
    );
    assert_eq!(last_line(&second), "11");
    assert_eq!(lock_commit(&app, "alpha"), alpha1);
    assert_eq!(lock_commit(&app, "beta"), beta1);

    // Change only beta in package.lua. Alpha's entry must stay locked even though
    // alpha's v1 tag moved, while beta updates to its new tag.
    let beta2 = beta.commit(
        &[(
            "beta.cpp",
            "#include \"beta.h\"\nint beta_value() { return 2; }\n",
        )],
        "beta two",
    );
    beta.tag("v2", &beta2);
    fs::write(app.join("package.lua"), manifest("v2")).unwrap();
    let third = rivet(&app, &["run"], &env);
    assert!(
        third.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&third),
        stdout(&third)
    );
    assert_eq!(last_line(&third), "12");
    assert_eq!(lock_commit(&app, "alpha"), alpha1);
    assert_eq!(lock_commit(&app, "beta"), beta2);
    assert!(
        !cached_repo(&cache, "acme", "alpha", &alpha2).exists(),
        "unchanged locked alpha should not have fetched moved tag commit"
    );
    assert_no_temp_dirs(&cache.join("github/acme/alpha"));
    assert_no_temp_dirs(&cache.join("github/acme/beta"));

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn locked_and_cached_project_builds_offline() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("offline");
    let cache = root.join("cache");
    let (_repo, sha) = make_value_repo(&root, "offline", 9);
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    offline = { github = "acme/offline", tag = "v1", target = "offline" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"offline.h\"\nint main() { std::cout << offline_value() << '\\n'; }\n",
        )],
    );
    let env = dep_env(&root, &cache);
    let first = rivet(&app, &["run"], &env);
    assert!(
        first.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&first),
        stdout(&first)
    );
    assert_eq!(last_line(&first), "9");
    assert_eq!(lock_commit(&app, "offline"), sha);
    assert!(cached_repo(&cache, "acme", "offline", &sha).is_dir());

    // Remove all git remotes and throw away build outputs. The lock + shared cache
    // must be enough to build without network access.
    fs::remove_dir_all(root.join("remotes")).unwrap();
    fs::remove_dir_all(root.join("git-work")).unwrap();
    fs::remove_dir_all(app.join("build")).unwrap();
    fs::remove_dir_all(app.join(".pkg")).unwrap();
    let offline = rivet(&app, &["run"], &env);
    assert!(
        offline.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&offline),
        stdout(&offline)
    );
    assert_eq!(last_line(&offline), "9");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn parallel_builds_share_cache_safely() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("parallel");
    let cache = root.join("cache");
    let (_repo, sha) = make_value_repo(&root, "shared", 3);
    let env = dep_env(&root, &cache);
    let mut projects = Vec::new();
    for name in ["one", "two"] {
        let app = root.join(name);
        write_project(
            &app,
            r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    shared = { github = "acme/shared", tag = "v1", target = "shared" },
  },
}
"#,
            &[(
                "src/main.cpp",
                "#include <iostream>\n#include \"shared.h\"\nint main() { std::cout << shared_value() << '\\n'; }\n",
            )],
        );
        let mut command = rivet_command(&app, &["run"], &env);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = command.spawn().unwrap();
        projects.push((app, child));
    }
    for (app, child) in projects {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "build in {} failed:\nstderr: {}\nstdout: {}",
            app.display(),
            stderr(&output),
            stdout(&output)
        );
        assert_eq!(last_line(&output), "3");
    }
    let entry = cached_repo(&cache, "acme", "shared", &sha);
    assert!(entry.join("CMakeLists.txt").is_file());
    assert_no_temp_dirs(&cache.join("github/acme/shared"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn dependency_cannot_change_project_standards() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("standards");
    let cache = root.join("cache");
    let (_, c_sha) = LocalRepo::create(
        &root,
        "acme",
        "over-c",
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(over_c LANGUAGES C)\nset(CMAKE_C_STANDARD 17)\nset(CMAKE_C_STANDARD_REQUIRED ON)\nset(CMAKE_C_STANDARD 23 PARENT_SCOPE)\nadd_library(over_c STATIC over_c.c)\ntarget_include_directories(over_c PUBLIC include)\ntarget_compile_features(over_c PUBLIC c_std_17)\ntarget_compile_options(over_c PUBLIC -std=c17)\n",
            ),
            (
                "include/over_c.h",
                "#ifdef __cplusplus\nextern \"C\" {\n#endif\nlong over_c_version(void);\n#ifdef __cplusplus\n}\n#endif\n",
            ),
            (
                "over_c.c",
                "#include \"over_c.h\"\nlong over_c_version(void) { return (long)__STDC_VERSION__; }\n",
            ),
        ],
        &["v1"],
    );
    let (_, cpp_sha) = LocalRepo::create(
        &root,
        "acme",
        "over-cpp",
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(over_cpp LANGUAGES CXX)\nset(CMAKE_CXX_STANDARD 20)\nset(CMAKE_CXX_STANDARD_REQUIRED ON)\nset(CMAKE_CXX_STANDARD 23 PARENT_SCOPE)\nadd_library(over_cpp STATIC over_cpp.cpp)\ntarget_include_directories(over_cpp PUBLIC include)\ntarget_compile_features(over_cpp PUBLIC cxx_std_20)\ntarget_compile_options(over_cpp PUBLIC -std=c++20)\n",
            ),
            ("include/over_cpp.h", "long over_cpp_version();\n"),
            (
                "over_cpp.cpp",
                "#include \"over_cpp.h\"\nlong over_cpp_version() { return (long)__cplusplus; }\n",
            ),
        ],
        &["v1"],
    );
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  c_std = "c11",
  cpp_std = "c++17",
  deps = {
    over_c = { github = "acme/over-c", tag = "v1", target = "over_c" },
    over_cpp = { github = "acme/over-cpp", tag = "v1", target = "over_cpp" },
  },
}
"#,
        &[
            (
                "src/main.c",
                "long app_c_version(void) { return (long)__STDC_VERSION__; }\n",
            ),
            (
                "src/main.cpp",
                "#include <iostream>\n#include \"over_c.h\"\n#include \"over_cpp.h\"\nextern \"C\" long app_c_version(void);\nint main() { std::cout << app_c_version() << ' ' << __cplusplus << ' ' << over_c_version() << ' ' << over_cpp_version() << '\\n'; }\n",
            ),
        ],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["run"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    assert_eq!(last_line(&output), "201112 201703 201710 202002");
    assert_eq!(lock_commit(&app, "over_c"), c_sha);
    assert_eq!(lock_commit(&app, "over_cpp"), cpp_sha);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn dependency_without_cmakelists_fails_clearly() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("no-cmake");
    let cache = root.join("cache");
    LocalRepo::create(
        &root,
        "acme",
        "nodep",
        &[("README.md", "not a CMake project\n")],
        &["v1"],
    );
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    nodep = { github = "acme/nodep", tag = "v1", target = "nodep" },
  },
}
"#,
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["build"], &env);
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("has no CMakeLists.txt"), "stderr: {err}");
    assert!(err.contains("acme/nodep"), "stderr: {err}");
    assert!(err.contains("nodep"), "stderr: {err}");
    assert!(!app.join("package.lock").exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn dependency_without_target_fails_clearly() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("no-target");
    let cache = root.join("cache");
    LocalRepo::create(
        &root,
        "acme",
        "wrongtarget",
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(wrongtarget LANGUAGES CXX)\nadd_library(actual STATIC lib.cpp)\n",
            ),
            ("lib.cpp", "int actual_value() { return 1; }\n"),
        ],
        &["v1"],
    );
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    wrong = { github = "acme/wrongtarget", tag = "v1", target = "wanted" },
  },
}
"#,
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["build"], &env);
    assert!(!output.status.success());
    let combined = format!("{}\n{}", stdout(&output), stderr(&output));
    assert!(
        combined.contains("does not define target `wanted`"),
        "output: {combined}"
    );
    assert!(combined.contains("wrong"), "output: {combined}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn invalid_dependency_is_rejected_before_commands_or_files() {
    let root = temp_dir("invalid");
    let app = root.join("app");
    let cache = root.join("cache");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    bad = { github = "acme/bad", tag = "-v1", target = "bad" },
  },
}
"#,
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["build"], &env);
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("tag"), "stderr: {err}");
    assert!(err.contains("must not start with `-`"), "stderr: {err}");
    assert!(!app.join(".pkg").exists());
    assert!(!app.join("package.lock").exists());
    assert!(!cache.exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "requires internet access to github.com"]
fn real_fmtlib_fmt_dependency() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("fmt");
    let cache = root.join("cache");
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "fmtapp",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    fmt = { github = "fmtlib/fmt", tag = "11.0.2", target = "fmt" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <fmt/core.h>\nint main() { fmt::print(\"fmt says {}\\n\", 40 + 2); }\n",
        )],
    );
    let env = vec![
        ("RIVET_CACHE_DIR".to_string(), cache.display().to_string()),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
    ];
    let output = rivet(&app, &["run"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    assert_eq!(last_line(&output), "fmt says 42");
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["fmt"]["github"], "fmtlib/fmt");
    assert_eq!(lock["packages"]["fmt"]["tag"], "11.0.2");
    let sha = lock["packages"]["fmt"]["commit"].as_str().unwrap();
    assert_eq!(sha.len(), 40);
    assert!(cached_repo(&cache, "fmtlib", "fmt", sha).is_dir());
    fs::remove_dir_all(&root).unwrap();
}
