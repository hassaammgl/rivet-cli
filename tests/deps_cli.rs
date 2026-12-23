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

fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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

fn file_url(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('\\', "/");
    if !text.starts_with('/') {
        text.insert(0, '/');
    }
    if !text.ends_with('/') {
        text.push('/');
    }
    format!("file://{text}")
}

fn dep_env(root: &Path, cache: &Path) -> Vec<(String, String)> {
    let remotes = file_url(&root.join("remotes"));
    vec![
        ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
        (
            "GIT_CONFIG_KEY_0".to_string(),
            format!("url.{remotes}.insteadOf"),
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

fn make_library_repo(
    root: &Path,
    name: &str,
    fields: &str,
    header: &str,
    source_path: &str,
    source: &str,
    tags: &[&str],
) -> (LocalRepo, String) {
    let manifest = format!(
        "return {{\n  name = \"{name}\",\n  version = \"0.1.0\",\n  type = \"lib\",\n{fields}}}\n"
    );
    let header_path = format!("include/{name}.h");
    LocalRepo::create(
        root,
        "acme",
        name,
        &[
            ("package.lua", manifest.as_str()),
            (&header_path, header),
            (source_path, source),
        ],
        tags,
    )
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
fn dependency_requiring_newer_standard_by_feature_fails_clearly() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("needs-newer-cpp");
    let cache = root.join("cache");
    LocalRepo::create(
        &root,
        "acme",
        "needsnewcpp",
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(needsnewcpp LANGUAGES CXX)\nadd_library(needsnewcpp STATIC dep.cpp)\ntarget_compile_features(needsnewcpp PUBLIC cxx_std_20)\n",
            ),
            ("dep.cpp", "int dep_value() { return 1; }\n"),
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
    needsnewcpp = { github = "acme/needsnewcpp", tag = "v1", target = "needsnewcpp" },
  },
}
"#,
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["build"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(
        combined.contains("dependency `needsnewcpp` needs cpp_std = c++20"),
        "output: {combined}"
    );
    assert!(
        combined.contains("project has cpp_std = c++17"),
        "output: {combined}"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn dependency_requiring_newer_standard_by_flag_fails_clearly() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("needs-newer-c");
    let cache = root.join("cache");
    LocalRepo::create(
        &root,
        "acme",
        "needsnewc",
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(needsnewc LANGUAGES C)\nadd_library(needsnewc STATIC dep.c)\ntarget_compile_options(needsnewc PRIVATE -std=c17)\n",
            ),
            ("dep.c", "int dep_value(void) { return 1; }\n"),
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
  deps = {
    needsnewc = { github = "acme/needsnewc", tag = "v1", target = "needsnewc" },
  },
}
"#,
        &[("src/main.c", "int main(void) { return 0; }\n")],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["build"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(
        combined.contains("dependency `needsnewc` needs c_std = c17"),
        "output: {combined}"
    );
    assert!(
        combined.contains("project has c_std = c11"),
        "output: {combined}"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn dependency_requirement_only_through_linked_target_is_detected() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("linked-requirement");
    let cache = root.join("cache");
    LocalRepo::create(
        &root,
        "acme",
        "linkedreq",
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(linkedreq LANGUAGES CXX)\nadd_library(base STATIC base.cpp)\ntarget_compile_features(base PUBLIC cxx_std_20)\nadd_library(wrapper STATIC wrapper.cpp)\ntarget_link_libraries(wrapper PRIVATE base)\n",
            ),
            ("base.cpp", "int base_value() { return 1; }\n"),
            (
                "wrapper.cpp",
                "int base_value();\nint wrapper_value() { return base_value(); }\n",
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
    wrapper = { github = "acme/linkedreq", tag = "v1", target = "wrapper" },
  },
}
"#,
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["build"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(
        combined.contains("dependency `wrapper` needs cpp_std = c++20"),
        "output: {combined}"
    );
    assert!(
        combined.contains("project has cpp_std = c++17"),
        "output: {combined}"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn dependency_with_same_or_older_requirement_compiles_with_project_standard() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("compatible-standard");
    let cache = root.join("cache");
    let (_, sha) = LocalRepo::create(
        &root,
        "acme",
        "compat",
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(compat LANGUAGES C CXX)\nset(CMAKE_C_STANDARD 17)\nset(CMAKE_C_STANDARD_REQUIRED ON)\nset(CMAKE_CXX_STANDARD 20)\nset(CMAKE_CXX_STANDARD_REQUIRED ON)\nadd_library(compat_c STATIC compat_c.c)\ntarget_include_directories(compat_c PUBLIC include)\ntarget_compile_features(compat_c PUBLIC c_std_11)\ntarget_compile_options(compat_c PRIVATE -std=c99)\nadd_library(compat_cpp STATIC compat_cpp.cpp)\ntarget_include_directories(compat_cpp PUBLIC include)\ntarget_compile_features(compat_cpp PUBLIC cxx_std_17)\ntarget_compile_options(compat_cpp PRIVATE -std=c++14)\nadd_library(compat INTERFACE)\ntarget_link_libraries(compat INTERFACE compat_c compat_cpp)\n",
            ),
            (
                "include/compat_c.h",
                "#ifdef __cplusplus\nextern \"C\" {\n#endif\nlong compat_c_version(void);\n#ifdef __cplusplus\n}\n#endif\n",
            ),
            (
                "compat_c.c",
                "#include \"compat_c.h\"\nlong compat_c_version(void) { return (long)__STDC_VERSION__; }\n",
            ),
            ("include/compat_cpp.h", "long compat_cpp_version();\n"),
            (
                "compat_cpp.cpp",
                "#include \"compat_cpp.h\"\nlong compat_cpp_version() {\n#ifdef _MSC_VER\n    return (long)_MSVC_LANG;\n#else\n    return (long)__cplusplus;\n#endif\n}\n",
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
    compat = { github = "acme/compat", tag = "v1", target = "compat" },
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
                "#include <iostream>\n#include \"compat_c.h\"\n#include \"compat_cpp.h\"\nextern \"C\" long app_c_version(void);\nint main() {\n#ifdef _MSC_VER\n    constexpr long cpp_version = _MSVC_LANG;\n#else\n    constexpr long cpp_version = __cplusplus;\n#endif\n    std::cout << app_c_version() << ' ' << cpp_version << ' ' << compat_c_version() << ' ' << compat_cpp_version() << '\\n';\n}\n",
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
    assert_eq!(last_line(&output), "201112 201703 201112 201703");
    assert_eq!(lock_commit(&app, "compat"), sha);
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
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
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
fn builds_library_package_and_run_refuses_it() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("lib-project");
    let cache = root.join("cache");
    let lib = root.join("mathlib");
    write_project(
        &lib,
        r#"return {
  name = "mathlib",
  version = "0.1.0",
  type = "lib",
  cpp_std = "c++17",
  deps = {},
}
"#,
        &[
            ("include/mathlib.h", "int math_answer();\n"),
            (
                "src/mathlib.cpp",
                "#include \"mathlib.h\"\nint math_answer() { return 42; }\n",
            ),
        ],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&lib, &["build"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    let built = stdout(&output);
    let built_line = built
        .lines()
        .find(|line| line.starts_with("Built "))
        .unwrap_or_else(|| panic!("missing Built line in stdout: {built}"));
    let archive = PathBuf::from(built_line.trim_start_matches("Built ").trim());
    assert!(
        archive.is_file(),
        "expected built library {}",
        archive.display()
    );
    assert!(
        archive
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains("mathlib")),
        "unexpected library path {}",
        archive.display()
    );
    let cmake = fs::read_to_string(lib.join(".pkg/CMakeLists.txt")).unwrap();
    assert!(cmake.contains("add_library(mathlib STATIC ${RIVET_SOURCES})"));
    assert!(cmake.contains("target_include_directories(mathlib PUBLIC"));
    assert!(!cmake.contains("add_executable"));

    let run = rivet(&lib, &["run"], &env);
    assert!(!run.status.success());
    assert!(stderr(&run).contains("library"), "stderr: {}", stderr(&run));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn builds_dependency_on_rivet_library_without_cmakelists() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("rivet-lib-dep");
    let cache = root.join("cache");
    let (_, sha) = LocalRepo::create(
        &root,
        "acme",
        "mathlib",
        &[
            (
                "package.lua",
                "return {\n  name = \"mathlib\",\n  version = \"0.1.0\",\n  type = \"lib\",\n  cpp_std = \"c++14\",\n  deps = {},\n}\n",
            ),
            (
                "include/mathlib.h",
                "int math_answer();\nlong math_cpp_version();\n",
            ),
            (
                "src/mathlib.cpp",
                "#include \"mathlib.h\"\nint math_answer() { return 42; }\nlong math_cpp_version() {\n#ifdef _MSC_VER\n    return (long)_MSVC_LANG;\n#else\n    return (long)__cplusplus;\n#endif\n}\n",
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
    mathlib = { github = "acme/mathlib", tag = "v1", target = "mathlib" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"mathlib.h\"\nint main() { std::cout << math_answer() << ' ' << math_cpp_version() << '\\n'; }\n",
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
    assert_eq!(last_line(&output), "42 201703");
    assert_eq!(lock_commit(&app, "mathlib"), sha);
    let cache_entry = cached_repo(&cache, "acme", "mathlib", &sha);
    assert!(cache_entry.join("package.lua").is_file());
    assert!(!cache_entry.join("CMakeLists.txt").exists());
    let wrapper = app
        .join(".pkg/rivet-deps")
        .join(format!("mathlib-{sha}"))
        .join("CMakeLists.txt");
    let wrapper_text = fs::read_to_string(&wrapper).unwrap();
    assert!(wrapper_text.contains("add_library(mathlib STATIC"));
    assert!(wrapper_text.contains("target_include_directories(mathlib PUBLIC"));
    assert_no_temp_dirs(&cache.join("github/acme/mathlib"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn rivet_library_dependency_with_newer_standard_fails_clearly() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("rivet-lib-newer");
    let cache = root.join("cache");
    LocalRepo::create(
        &root,
        "acme",
        "newermath",
        &[
            (
                "package.lua",
                "return {\n  name = \"newermath\",\n  version = \"0.1.0\",\n  type = \"lib\",\n  cpp_std = \"c++20\",\n  deps = {},\n}\n",
            ),
            ("include/newermath.h", "int value();\n"),
            (
                "src/newermath.cpp",
                "#include \"newermath.h\"\nint value() { return 1; }\n",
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
    newermath = { github = "acme/newermath", tag = "v1", target = "newermath" },
  },
}
"#,
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["build"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(
        combined.contains("dependency `newermath` needs cpp_std = c++20"),
        "output: {combined}"
    );
    assert!(
        combined.contains("project has cpp_std = c++17"),
        "output: {combined}"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn c_rivet_library_builds_inside_cpp_only_app() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("c-lib-in-cpp-app");
    let cache = root.join("cache");
    LocalRepo::create(
        &root,
        "acme",
        "cmathlib",
        &[
            (
                "package.lua",
                "return {\n  name = \"cmathlib\",\n  version = \"0.1.0\",\n  type = \"lib\",\n  c_std = \"c11\",\n  deps = {},\n}\n",
            ),
            (
                "include/cmathlib.h",
                "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint cmathlib_answer(void);\n#ifdef __cplusplus\n}\n#endif\n",
            ),
            (
                "src/cmathlib.c",
                "#include \"cmathlib.h\"\nint cmathlib_answer(void) { return 42; }\n",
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
    cmathlib = { github = "acme/cmathlib", tag = "v1", target = "cmathlib" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"cmathlib.h\"\nint main() { std::cout << cmathlib_answer() << '\\n'; }\n",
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
    assert_eq!(last_line(&output), "42");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn rivet_library_with_own_deps_builds_transitively() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("rivet-lib-own-deps");
    let cache = root.join("cache");
    make_value_repo(&root, "helper", 40);
    make_library_repo(
        &root,
        "withdeps",
        "  cpp_std = \"c++17\",\n  deps = {\n    helper = { github = \"acme/helper\", tag = \"v1\", target = \"helper\" },\n  },\n",
        "int withdeps_value();\n",
        "src/withdeps.cpp",
        "#include \"withdeps.h\"\n#include \"helper.h\"\nint withdeps_value() { return helper_value() + 2; }\n",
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
    withdeps = { github = "acme/withdeps", tag = "v1", target = "withdeps" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"withdeps.h\"\nint main() { std::cout << withdeps_value() << '\\n'; }\n",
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
    assert_eq!(last_line(&output), "42");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn root_library_with_own_deps_builds() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("root-lib-own-deps");
    let cache = root.join("cache");
    make_value_repo(&root, "helper", 1);
    let lib = root.join("lib");
    write_project(
        &lib,
        r#"return {
  name = "mylib",
  version = "0.1.0",
  type = "lib",
  cpp_std = "c++17",
  deps = {
    helper = { github = "acme/helper", tag = "v1", target = "helper" },
  },
}
"#,
        &[
            ("include/mylib.h", "int mylib_value();\n"),
            (
                "src/mylib.cpp",
                "#include \"mylib.h\"\n#include \"helper.h\"\nint mylib_value() { return helper_value() + 1; }\n",
            ),
        ],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&lib, &["build"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    let built = stdout(&output);
    let archive = built
        .lines()
        .find_map(|line| line.strip_prefix("Built "))
        .unwrap_or_else(|| panic!("missing Built line in stdout: {built}"));
    assert!(Path::new(archive.trim()).is_file());
    let lock = read_lock(&lib);
    assert_eq!(lock["packages"]["helper"]["github"], "acme/helper");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn standard_requirement_in_generator_expression_is_detected() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("genex-standard");
    let cache = root.join("cache");
    LocalRepo::create(
        &root,
        "acme",
        "genexdep",
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(genexdep LANGUAGES CXX)\nadd_library(genexdep STATIC dep.cpp)\ntarget_compile_features(genexdep PUBLIC \"$<$<CONFIG:Debug>:cxx_std_20>\")\n",
            ),
            ("dep.cpp", "int dep_value() { return 1; }\n"),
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
    genexdep = { github = "acme/genexdep", tag = "v1", target = "genexdep" },
  },
}
"#,
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["build"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(
        combined.contains("dependency `genexdep` needs cpp_std = c++20"),
        "output: {combined}"
    );
    assert!(
        combined.contains("project has cpp_std = c++17"),
        "output: {combined}"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn fetch_works_from_plain_cmake_project_without_src() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("fetch-plain-cmake");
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
    let app = root.join("plain");
    write_project(
        &app,
        r#"return {
  name = "plainapp",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    greeter = { github = "acme/greeter", tag = "v1", target = "greeter" },
  },
}
"#,
        &[
            (
                "CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.25)\nproject(plainapp LANGUAGES CXX)\nset(CMAKE_CXX_STANDARD 17)\nset(CMAKE_CXX_STANDARD_REQUIRED ON)\nset(CMAKE_CXX_EXTENSIONS OFF)\ninclude(\"${CMAKE_CURRENT_SOURCE_DIR}/.pkg/deps.cmake\")\nadd_executable(plainapp main.cpp)\ntarget_link_libraries(plainapp PRIVATE ${RIVET_DEP_TARGETS})\n",
            ),
            (
                "main.cpp",
                "#include <iostream>\n#include \"greeter.h\"\nint main() { std::cout << greeting() << '\\n'; }\n",
            ),
        ],
    );
    assert!(
        !app.join("src").exists(),
        "plain CMake project has no rivet src/"
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    assert_eq!(lock_commit(&app, "greeter"), sha);
    let deps_cmake = fs::read_to_string(app.join(".pkg/deps.cmake")).unwrap();
    assert!(deps_cmake.contains("add_subdirectory"), "{deps_cmake}");
    assert!(deps_cmake.contains("\"greeter\""), "{deps_cmake}");
    assert!(!app.join(".pkg/CMakeLists.txt").exists());

    let build = app.join("plain-build");
    let configure = Command::new("cmake")
        .current_dir(&app)
        .args([
            "-S",
            ".",
            "-B",
            "plain-build",
            "-G",
            "Ninja",
            "-DCMAKE_BUILD_TYPE=Debug",
        ])
        .output()
        .unwrap();
    assert!(
        configure.status.success(),
        "configure stderr: {}\nstdout: {}",
        stderr(&configure),
        stdout(&configure)
    );
    let compile = Command::new("cmake")
        .args(["--build"])
        .arg(&build)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "build stderr: {}\nstdout: {}",
        stderr(&compile),
        stdout(&compile)
    );
    let exe = build.join(format!("plainapp{}", std::env::consts::EXE_SUFFIX));
    let run = Command::new(&exe).output().unwrap();
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    assert_eq!(last_line(&run), "hello from dep");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn transitive_diamond_builds_locks_full_graph_and_works_offline() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("diamond");
    let cache = root.join("cache");
    let (_d, d_sha) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 7; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v1\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\n#include \"d.h\"\nint b_value() { return d_value() + 10; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "c",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v1\", target = \"d\" },\n  },\n",
        "int c_value();\n",
        "src/c.cpp",
        "#include \"c.h\"\n#include \"d.h\"\nint c_value() { return d_value() + 20; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    c = { github = "acme/c", tag = "v1", target = "c" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"b.h\"\n#include \"c.h\"\nint main() { std::cout << b_value() + c_value() << '\\n'; }\n",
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
    assert_eq!(last_line(&output), "44");

    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["b"]["deps"]["d"], "d");
    assert_eq!(lock["packages"]["c"]["deps"]["d"], "d");
    assert_eq!(lock["packages"]["d"]["commit"], d_sha);
    assert!(lock["packages"]["d"].get("deps").is_none());
    let deps_cmake = fs::read_to_string(app.join(".pkg/deps.cmake")).unwrap();
    assert!(
        deps_cmake.contains("rivet_check_dependency(\"d\""),
        "{deps_cmake}"
    );
    assert!(
        deps_cmake.contains("rivet_check_dependency(\"b\""),
        "{deps_cmake}"
    );

    // The full graph is in package.lock and the shared cache; fetch and build
    // must both work offline.
    fs::remove_dir_all(root.join("remotes")).unwrap();
    fs::remove_dir_all(root.join("git-work")).unwrap();
    fs::remove_dir_all(app.join("build")).unwrap();
    fs::remove_dir_all(app.join(".pkg")).unwrap();
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(
        fetch.status.success(),
        "offline fetch stderr: {}\nstdout: {}",
        stderr(&fetch),
        stdout(&fetch)
    );
    assert_eq!(lock_commit(&app, "d"), d_sha);
    let offline = rivet(&app, &["run"], &env);
    assert!(
        offline.status.success(),
        "offline run stderr: {}\nstdout: {}",
        stderr(&offline),
        stdout(&offline)
    );
    assert_eq!(last_line(&offline), "44");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn transitive_same_major_tags_choose_highest() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("same-major");
    let cache = root.join("cache");
    let (d, d1) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &["v1.0.0"],
    );
    let d2 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 2; }\n",
        )],
        "newer minor",
    );
    assert_ne!(d1, d2);
    d.tag("v1.2.0", &d2);
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v1.0.0\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\n#include \"d.h\"\nint b_value() { return d_value() + 10; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "c",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v1.2.0\", target = \"d\" },\n  },\n",
        "int c_value();\n",
        "src/c.cpp",
        "#include \"c.h\"\n#include \"d.h\"\nint c_value() { return d_value() + 20; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    c = { github = "acme/c", tag = "v1", target = "c" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"b.h\"\n#include \"c.h\"\nint main() { std::cout << b_value() + c_value() << '\\n'; }\n",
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
    assert_eq!(last_line(&output), "34");
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["d"]["tag"], "v1.2.0");
    assert_eq!(lock["packages"]["d"]["commit"], d2);

    fs::remove_dir_all(root.join("remotes")).unwrap();
    fs::remove_dir_all(root.join("git-work")).unwrap();
    fs::remove_dir_all(app.join(".pkg")).unwrap();
    let offline = rivet(&app, &["fetch"], &env);
    assert!(
        offline.status.success(),
        "offline fetch stderr: {}\nstdout: {}",
        stderr(&offline),
        stdout(&offline)
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn transitive_different_major_tags_fail_with_both_chains() {
    let root = temp_dir("major-conflict");
    let cache = root.join("cache");
    let (d, _) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &["v1.0.0"],
    );
    let d2 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 2; }\n",
        )],
        "major two",
    );
    d.tag("v2.0.0", &d2);
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v1.0.0\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "c",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v2.0.0\", target = \"d\" },\n  },\n",
        "int c_value();\n",
        "src/c.cpp",
        "#include \"c.h\"\nint c_value() { return 1; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    c = { github = "acme/c", tag = "v1", target = "c" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(combined.contains("app -> b -> d"), "output: {combined}");
    assert!(combined.contains("app -> c -> d"), "output: {combined}");
    assert!(combined.contains("v1.0.0"), "output: {combined}");
    assert!(combined.contains("v2.0.0"), "output: {combined}");
    assert!(combined.contains("acme/d"), "output: {combined}");
    assert!(!app.join(".pkg").exists());
    assert!(!app.join("package.lock").exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn transitive_non_semver_tag_conflict_fails_with_both_chains() {
    let root = temp_dir("non-semver-conflict");
    let cache = root.join("cache");
    let (d, _) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &["stable"],
    );
    let d2 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 2; }\n",
        )],
        "next branch",
    );
    d.tag("next", &d2);
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"stable\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "c",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"next\", target = \"d\" },\n  },\n",
        "int c_value();\n",
        "src/c.cpp",
        "#include \"c.h\"\nint c_value() { return 1; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    c = { github = "acme/c", tag = "v1", target = "c" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}\n", stdout(&output), stderr(&output)));
    assert!(combined.contains("app -> b -> d"), "output: {combined}");
    assert!(combined.contains("app -> c -> d"), "output: {combined}");
    assert!(combined.contains("stable"), "output: {combined}");
    assert!(combined.contains("next"), "output: {combined}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn transitive_commit_conflict_fails_with_both_chains() {
    let root = temp_dir("commit-conflict");
    let cache = root.join("cache");
    let (d, d1) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &[],
    );
    let d2 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 2; }\n",
        )],
        "second commit",
    );
    let b_fields = format!(
        "  cpp_std = \"c++17\",\n  deps = {{\n    d = {{ github = \"acme/d\", commit = \"{d1}\", target = \"d\" }},\n  }},\n"
    );
    let c_fields = format!(
        "  cpp_std = \"c++17\",\n  deps = {{\n    d = {{ github = \"acme/d\", commit = \"{d2}\", target = \"d\" }},\n  }},\n"
    );
    make_library_repo(
        &root,
        "b",
        &b_fields,
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "c",
        &c_fields,
        "int c_value();\n",
        "src/c.cpp",
        "#include \"c.h\"\nint c_value() { return 1; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    c = { github = "acme/c", tag = "v1", target = "c" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(combined.contains("app -> b -> d"), "output: {combined}");
    assert!(combined.contains("app -> c -> d"), "output: {combined}");
    assert!(combined.contains(&d1), "output: {combined}");
    assert!(combined.contains(&d2), "output: {combined}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn same_dependency_name_with_different_repos_fails_with_chains() {
    let root = temp_dir("name-repo-conflict");
    let cache = root.join("cache");
    make_library_repo(
        &root,
        "one",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int one_value();\n",
        "src/one.cpp",
        "#include \"one.h\"\nint one_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "two",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int two_value();\n",
        "src/two.cpp",
        "#include \"two.h\"\nint two_value() { return 2; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    x = { github = \"acme/one\", tag = \"v1\", target = \"one\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "c",
        "  cpp_std = \"c++17\",\n  deps = {\n    x = { github = \"acme/two\", tag = \"v1\", target = \"two\" },\n  },\n",
        "int c_value();\n",
        "src/c.cpp",
        "#include \"c.h\"\nint c_value() { return 1; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    c = { github = "acme/c", tag = "v1", target = "c" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(combined.contains("`x`"), "output: {combined}");
    assert!(combined.contains("acme/one"), "output: {combined}");
    assert!(combined.contains("acme/two"), "output: {combined}");
    assert!(combined.contains("app -> b -> x"), "output: {combined}");
    assert!(combined.contains("app -> c -> x"), "output: {combined}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn dependency_cycle_fails_with_chain() {
    let root = temp_dir("cycle");
    let cache = root.join("cache");
    make_library_repo(
        &root,
        "a",
        "  cpp_std = \"c++17\",\n  deps = {\n    b = { github = \"acme/b\", tag = \"v1\", target = \"b\" },\n  },\n",
        "int a_value();\n",
        "src/a.cpp",
        "#include \"a.h\"\nint a_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    a = { github = \"acme/a\", tag = \"v1\", target = \"a\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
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
    a = { github = "acme/a", tag = "v1", target = "a" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(combined.contains("cycle"), "output: {combined}");
    assert!(
        combined.contains("app -> a -> b -> a"),
        "output: {combined}"
    );
    assert!(!app.join(".pkg").exists());
    assert!(!app.join("package.lock").exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn root_dependency_overrides_conflicting_transitive_request() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("root-override");
    let cache = root.join("cache");
    let (d, _) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &["v1.0.0"],
    );
    let d2 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 2; }\n",
        )],
        "v2",
    );
    d.tag("v2.0.0", &d2);
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v1.0.0\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\n#include \"d.h\"\nint b_value() { return d_value() + 5; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    d = { github = "acme/d", tag = "v2.0.0", target = "d" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"b.h\"\nint main() { std::cout << b_value() << '\\n'; }\n",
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
    assert_eq!(lock_commit(&app, "d"), d2);
    assert_eq!(read_lock(&app)["packages"]["d"]["tag"], "v2.0.0");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn c_std_is_inferred_from_libraries_and_printed() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("infer-c-std");
    let cache = root.join("cache");
    make_library_repo(
        &root,
        "clib11",
        "  c_std = \"c11\",\n  deps = {},\n",
        "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint clib11_value(void);\n#ifdef __cplusplus\n}\n#endif\n",
        "src/clib11.c",
        "#include \"clib11.h\"\nint clib11_value(void) { return 11; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "clib17",
        "  c_std = \"c17\",\n  deps = {},\n",
        "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint clib17_value(void);\n#ifdef __cplusplus\n}\n#endif\n",
        "src/clib17.c",
        "#include \"clib17.h\"\nint clib17_value(void) { return 17; }\n",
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
    clib11 = { github = "acme/clib11", tag = "v1", target = "clib11" },
    clib17 = { github = "acme/clib17", tag = "v1", target = "clib17" },
  },
}
"#,
        &[(
            "src/main.cpp",
            "#include <iostream>\n#include \"clib11.h\"\n#include \"clib17.h\"\nint main() { std::cout << clib11_value() + clib17_value() << '\\n'; }\n",
        )],
    );
    let env = dep_env(&root, &cache);
    let build = rivet(&app, &["build"], &env);
    assert!(
        build.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&build),
        stdout(&build)
    );
    let build_stdout = normalized(&stdout(&build));
    assert!(
        build_stdout.contains("c_std = c17"),
        "stdout: {build_stdout}"
    );
    assert!(build_stdout.contains("inferred"), "stdout: {build_stdout}");
    let deps_cmake = fs::read_to_string(app.join(".pkg/deps.cmake")).unwrap();
    assert!(
        deps_cmake.contains("set(RIVET_PROJECT_C_STD \"c17\")"),
        "{deps_cmake}"
    );
    let mut saw_wrappers = 0;
    for entry in fs::read_dir(app.join(".pkg/rivet-deps")).unwrap() {
        let wrapper = entry.unwrap().path().join("CMakeLists.txt");
        let text = fs::read_to_string(&wrapper).unwrap();
        if text.contains("add_library(clib11 STATIC") {
            assert!(text.contains("C_STANDARD 17"), "{text}");
            saw_wrappers += 1;
        }
        if text.contains("add_library(clib17 STATIC") {
            assert!(text.contains("C_STANDARD 17"), "{text}");
            saw_wrappers += 1;
        }
    }
    assert_eq!(saw_wrappers, 2);
    let run = rivet(&app, &["run"], &env);
    assert!(
        run.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&run),
        stdout(&run)
    );
    assert_eq!(last_line(&run), "28");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn transitive_rivet_library_newer_standard_fails_clearly() {
    let root = temp_dir("transitive-lib-newer");
    let cache = root.join("cache");
    make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++20\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v1\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(
        combined.contains("dependency `d` needs cpp_std = c++20"),
        "output: {combined}"
    );
    assert!(
        combined.contains("project has cpp_std = c++17"),
        "output: {combined}"
    );
    assert!(!app.join(".pkg").exists());
    assert!(!app.join("package.lock").exists());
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

#[test]
fn pre_one_zero_different_minor_tags_conflict_with_both_chains() {
    let root = temp_dir("pre1-minor-conflict");
    let cache = root.join("cache");
    let (d, _) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &["v0.1.0"],
    );
    let d9 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 9; }\n",
        )],
        "minor 9",
    );
    d.tag("v0.9.0", &d9);
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v0.1.0\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "c",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v0.9.0\", target = \"d\" },\n  },\n",
        "int c_value();\n",
        "src/c.cpp",
        "#include \"c.h\"\nint c_value() { return 1; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    c = { github = "acme/c", tag = "v1", target = "c" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(!output.status.success());
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(combined.contains("app -> b -> d"), "output: {combined}");
    assert!(combined.contains("app -> c -> d"), "output: {combined}");
    assert!(combined.contains("v0.1.0"), "output: {combined}");
    assert!(combined.contains("v0.9.0"), "output: {combined}");
    assert!(combined.contains("acme/d"), "output: {combined}");
    assert!(combined.contains("conflict"), "output: {combined}");
    assert!(!app.join(".pkg").exists());
    assert!(!app.join("package.lock").exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn pre_one_zero_same_minor_patch_tags_choose_highest() {
    let root = temp_dir("pre1-same-minor");
    let cache = root.join("cache");
    let (d, _) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &["v0.1.0"],
    );
    let d13 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 13; }\n",
        )],
        "patch three",
    );
    d.tag("v0.1.3", &d13);
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v0.1.0\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "c",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v0.1.3\", target = \"d\" },\n  },\n",
        "int c_value();\n",
        "src/c.cpp",
        "#include \"c.h\"\nint c_value() { return 1; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    c = { github = "acme/c", tag = "v1", target = "c" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["d"]["tag"], "v0.1.3");
    assert_eq!(lock["packages"]["d"]["commit"], d13);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn pre_one_zero_root_override_warns_with_both_versions_and_chain() {
    let root = temp_dir("pre1-root-override-warning");
    let cache = root.join("cache");
    let (d, _) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &["v0.1.0"],
    );
    let d9 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 9; }\n",
        )],
        "minor 9",
    );
    d.tag("v0.9.0", &d9);
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v0.1.0\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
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
    b = { github = "acme/b", tag = "v1", target = "b" },
    d = { github = "acme/d", tag = "v0.9.0", target = "d" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    let combined = normalized(&format!("{}\n{}", stdout(&output), stderr(&output)));
    assert!(combined.contains("warning"), "output: {combined}");
    assert!(combined.contains("v0.9.0"), "output: {combined}");
    assert!(combined.contains("v0.1.0"), "output: {combined}");
    assert!(combined.contains("app -> b -> d"), "output: {combined}");
    assert!(combined.contains("acme/d"), "output: {combined}");
    assert_eq!(lock_commit(&app, "d"), d9);
    assert_eq!(read_lock(&app)["packages"]["d"]["tag"], "v0.9.0");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn root_package_name_does_not_count_in_cycle_detection() {
    let root = temp_dir("root-name-cycle");
    let cache = root.join("cache");
    make_library_repo(
        &root,
        "app",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int dep_app_value();\n",
        "src/app.cpp",
        "#include \"app.h\"\nint dep_app_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    app = { github = \"acme/app\", tag = \"v1\", target = \"app\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\nint b_value() { return 1; }\n",
        &["v1"],
    );
    let app = root.join("app-project");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    b = { github = "acme/b", tag = "v1", target = "b" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let output = rivet(&app, &["fetch"], &env);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["b"]["deps"]["app"], "app");
    assert_eq!(lock["packages"]["app"]["github"], "acme/app");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn add_preserves_comments_and_formatting_and_updates_lock() {
    let root = temp_dir("add-preserve");
    let cache = root.join("cache");
    let (_, alpha_sha) = make_library_repo(
        &root,
        "alpha",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int alpha_value();\n",
        "src/alpha.cpp",
        "#include \"alpha.h\"\nint alpha_value() { return 1; }\n",
        &["v1"],
    );
    let (_, beta_sha) = make_library_repo(
        &root,
        "beta",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int beta_value();\n",
        "src/beta.cpp",
        "#include \"beta.h\"\nint beta_value() { return 2; }\n",
        &["v1"],
    );
    let app = root.join("app");
    let original = r#"-- Top comment
return {
  name = "app", -- app comment
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    -- alpha stays
    alpha = { github = "acme/alpha", tag = "v1", target = "alpha" },
  },
}
"#;
    write_project(&app, original, &[]);
    let env = dep_env(&root, &cache);
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(
        fetch.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&fetch),
        stdout(&fetch)
    );
    assert_eq!(lock_commit(&app, "alpha"), alpha_sha);

    let added = rivet(
        &app,
        &["add", "acme/beta", "--tag", "v1", "--target", "beta"],
        &env,
    );
    assert!(
        added.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&added),
        stdout(&added)
    );
    let manifest = fs::read_to_string(app.join("package.lua")).unwrap();
    assert!(manifest.contains("-- Top comment"), "{manifest}");
    assert!(
        manifest.contains("name = \"app\", -- app comment"),
        "{manifest}"
    );
    assert!(manifest.contains("-- alpha stays"), "{manifest}");
    assert!(
        manifest.contains("alpha = { github = \"acme/alpha\", tag = \"v1\", target = \"alpha\" },"),
        "{manifest}"
    );
    assert!(
        manifest.contains("beta = { github = \"acme/beta\", tag = \"v1\", target = \"beta\" },"),
        "{manifest}"
    );
    assert_eq!(lock_commit(&app, "alpha"), alpha_sha);
    assert_eq!(lock_commit(&app, "beta"), beta_sha);
    let deps_cmake = fs::read_to_string(app.join(".pkg/deps.cmake")).unwrap();
    assert!(deps_cmake.contains("\"beta\""), "{deps_cmake}");

    // A failed add must leave package.lua and package.lock byte-identical.
    let manifest_before = fs::read(app.join("package.lua")).unwrap();
    let lock_before = fs::read(app.join("package.lock")).unwrap();
    let failed = rivet(
        &app,
        &["add", "acme/missing", "--tag", "v1", "--target", "missing"],
        &env,
    );
    assert!(!failed.status.success());
    assert_eq!(fs::read(app.join("package.lua")).unwrap(), manifest_before);
    assert_eq!(fs::read(app.join("package.lock")).unwrap(), lock_before);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn remove_preserves_comments_and_formatting_and_updates_lock() {
    let root = temp_dir("remove-preserve");
    let cache = root.join("cache");
    let (_, alpha_sha) = make_library_repo(
        &root,
        "alpha",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int alpha_value();\n",
        "src/alpha.cpp",
        "#include \"alpha.h\"\nint alpha_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "beta",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int beta_value();\n",
        "src/beta.cpp",
        "#include \"beta.h\"\nint beta_value() { return 2; }\n",
        &["v1"],
    );
    let app = root.join("app");
    write_project(
        &app,
        r#"-- Top comment
return {
  name = "app", -- app comment
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    -- alpha stays
    alpha = { github = "acme/alpha", tag = "v1", target = "alpha" },
    -- beta goes away
    beta = { github = "acme/beta", tag = "v1", target = "beta" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(
        fetch.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&fetch),
        stdout(&fetch)
    );

    let removed = rivet(&app, &["remove", "beta"], &env);
    assert!(
        removed.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&removed),
        stdout(&removed)
    );
    let manifest = fs::read_to_string(app.join("package.lua")).unwrap();
    assert!(manifest.contains("-- Top comment"), "{manifest}");
    assert!(
        manifest.contains("name = \"app\", -- app comment"),
        "{manifest}"
    );
    assert!(manifest.contains("-- alpha stays"), "{manifest}");
    assert!(
        manifest.contains("alpha = { github = \"acme/alpha\", tag = \"v1\", target = \"alpha\" },"),
        "{manifest}"
    );
    assert!(!manifest.contains("acme/beta"), "{manifest}");
    let lock = read_lock(&app);
    assert!(lock["packages"].get("beta").is_none());
    assert_eq!(lock["packages"]["alpha"]["commit"], alpha_sha);
    let deps_cmake = fs::read_to_string(app.join(".pkg/deps.cmake")).unwrap();
    assert!(!deps_cmake.contains("\"beta\""), "{deps_cmake}");

    let manifest_before = fs::read(app.join("package.lua")).unwrap();
    let lock_before = fs::read(app.join("package.lock")).unwrap();
    let failed = rivet(&app, &["remove", "missing"], &env);
    assert!(!failed.status.success());
    assert_eq!(fs::read(app.join("package.lua")).unwrap(), manifest_before);
    assert_eq!(fs::read(app.join("package.lock")).unwrap(), lock_before);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn add_and_remove_stop_with_manual_line_when_manifest_not_editable() {
    let root = temp_dir("add-remove-manual");
    let cache = root.join("cache");
    make_library_repo(
        &root,
        "alpha",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int alpha_value();\n",
        "src/alpha.cpp",
        "#include \"alpha.h\"\nint alpha_value() { return 1; }\n",
        &["v1"],
    );
    make_library_repo(
        &root,
        "beta",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int beta_value();\n",
        "src/beta.cpp",
        "#include \"beta.h\"\nint beta_value() { return 2; }\n",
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
    alpha = { github = "acme/alpha", tag = "v1", target = "alpha" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(fetch.status.success(), "stderr: {}", stderr(&fetch));

    let manifest_with_dynamic_deps = r#"local deps = {
  alpha = { github = "acme/alpha", tag = "v1", target = "alpha" },
}
return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = deps,
}
"#;
    fs::write(app.join("package.lua"), manifest_with_dynamic_deps).unwrap();
    let manifest_before = fs::read(app.join("package.lua")).unwrap();
    let lock_before = fs::read(app.join("package.lock")).unwrap();

    let add = rivet(
        &app,
        &["add", "acme/beta", "--tag", "v1", "--target", "beta"],
        &env,
    );
    assert!(!add.status.success());
    let add_text = normalized(&format!("{}\n{}", stdout(&add), stderr(&add)));
    assert!(add_text.contains("line 8"), "output: {add_text}");
    assert!(add_text.contains("deps = deps"), "output: {add_text}");
    assert!(add_text.contains("by hand"), "output: {add_text}");
    assert_eq!(fs::read(app.join("package.lua")).unwrap(), manifest_before);
    assert_eq!(fs::read(app.join("package.lock")).unwrap(), lock_before);

    let remove = rivet(&app, &["remove", "alpha"], &env);
    assert!(!remove.status.success());
    let remove_text = normalized(&format!("{}\n{}", stdout(&remove), stderr(&remove)));
    assert!(remove_text.contains("line 8"), "output: {remove_text}");
    assert!(remove_text.contains("deps = deps"), "output: {remove_text}");
    assert!(remove_text.contains("by hand"), "output: {remove_text}");
    assert_eq!(fs::read(app.join("package.lua")).unwrap(), manifest_before);
    assert_eq!(fs::read(app.join("package.lock")).unwrap(), lock_before);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn update_moves_only_to_compatible_newer_tags() {
    let root = temp_dir("update-compatible");
    let cache = root.join("cache");
    let (upd, _) = make_library_repo(
        &root,
        "upd",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int upd_value();\n",
        "src/upd.cpp",
        "#include \"upd.h\"\nint upd_value() { return 1; }\n",
        &["v1.0.0"],
    );
    let v12 = upd.commit(
        &[(
            "src/upd.cpp",
            "#include \"upd.h\"\nint upd_value() { return 2; }\n",
        )],
        "v1.2",
    );
    upd.tag("v1.2.0", &v12);
    let v20 = upd.commit(
        &[(
            "src/upd.cpp",
            "#include \"upd.h\"\nint upd_value() { return 3; }\n",
        )],
        "v2",
    );
    upd.tag("v2.0.0", &v20);
    let v15 = upd.commit(
        &[(
            "src/upd.cpp",
            "#include \"upd.h\"\nint upd_value() { return 5; }\n",
        )],
        "v1.5",
    );
    upd.tag("v1.5.0", &v15);
    let app = root.join("app");
    write_project(
        &app,
        r#"-- update comment
return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    -- pin comment
    upd = { github = "acme/upd", tag = "v1.0.0", target = "upd" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(fetch.status.success(), "stderr: {}", stderr(&fetch));

    let update = rivet(&app, &["update"], &env);
    assert!(
        update.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&update),
        stdout(&update)
    );
    let manifest = fs::read_to_string(app.join("package.lua")).unwrap();
    assert!(manifest.contains("-- update comment"), "{manifest}");
    assert!(manifest.contains("-- pin comment"), "{manifest}");
    assert!(manifest.contains("tag = \"v1.5.0\""), "{manifest}");
    assert!(!manifest.contains("tag = \"v2.0.0\""), "{manifest}");
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["upd"]["tag"], "v1.5.0");
    assert_eq!(lock["packages"]["upd"]["commit"], v15);

    // A second update has no compatible newer tag to move to.
    let manifest_after = fs::read(app.join("package.lua")).unwrap();
    let lock_after = fs::read(app.join("package.lock")).unwrap();
    let again = rivet(&app, &["update"], &env);
    assert!(
        again.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&again),
        stdout(&again)
    );
    assert_eq!(fs::read(app.join("package.lua")).unwrap(), manifest_after);
    assert_eq!(fs::read(app.join("package.lock")).unwrap(), lock_after);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn update_named_dependency_only() {
    let root = temp_dir("update-named");
    let cache = root.join("cache");
    let (alpha, _) = make_library_repo(
        &root,
        "alpha",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int alpha_value();\n",
        "src/alpha.cpp",
        "#include \"alpha.h\"\nint alpha_value() { return 1; }\n",
        &["v1.0.0"],
    );
    let a11 = alpha.commit(
        &[(
            "src/alpha.cpp",
            "#include \"alpha.h\"\nint alpha_value() { return 11; }\n",
        )],
        "alpha 1.1",
    );
    alpha.tag("v1.1.0", &a11);
    let (beta, _) = make_library_repo(
        &root,
        "beta",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int beta_value();\n",
        "src/beta.cpp",
        "#include \"beta.h\"\nint beta_value() { return 1; }\n",
        &["v1.0.0"],
    );
    let b11 = beta.commit(
        &[(
            "src/beta.cpp",
            "#include \"beta.h\"\nint beta_value() { return 11; }\n",
        )],
        "beta 1.1",
    );
    beta.tag("v1.1.0", &b11);
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    alpha = { github = "acme/alpha", tag = "v1.0.0", target = "alpha" },
    beta = { github = "acme/beta", tag = "v1.0.0", target = "beta" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(fetch.status.success(), "stderr: {}", stderr(&fetch));

    let update = rivet(&app, &["update", "alpha"], &env);
    assert!(
        update.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&update),
        stdout(&update)
    );
    let manifest = fs::read_to_string(app.join("package.lua")).unwrap();
    assert!(
        manifest
            .contains("alpha = { github = \"acme/alpha\", tag = \"v1.1.0\", target = \"alpha\" }"),
        "{manifest}"
    );
    assert!(
        manifest.contains("beta = { github = \"acme/beta\", tag = \"v1.0.0\", target = \"beta\" }"),
        "{manifest}"
    );
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["alpha"]["tag"], "v1.1.0");
    assert_eq!(lock["packages"]["alpha"]["commit"], a11);
    assert_eq!(lock["packages"]["beta"]["tag"], "v1.0.0");

    let update_beta = rivet(&app, &["update", "beta"], &env);
    assert!(
        update_beta.status.success(),
        "stderr: {}",
        stderr(&update_beta)
    );
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["beta"]["tag"], "v1.1.0");
    assert_eq!(lock["packages"]["beta"]["commit"], b11);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn update_respects_pre_one_zero_compatibility() {
    let root = temp_dir("update-pre1");
    let cache = root.join("cache");
    let (pre, _) = make_library_repo(
        &root,
        "pre",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int pre_value();\n",
        "src/pre.cpp",
        "#include \"pre.h\"\nint pre_value() { return 1; }\n",
        &["v0.1.0"],
    );
    let v014 = pre.commit(
        &[(
            "src/pre.cpp",
            "#include \"pre.h\"\nint pre_value() { return 14; }\n",
        )],
        "0.1.4",
    );
    pre.tag("v0.1.4", &v014);
    let v020 = pre.commit(
        &[(
            "src/pre.cpp",
            "#include \"pre.h\"\nint pre_value() { return 20; }\n",
        )],
        "0.2.0",
    );
    pre.tag("v0.2.0", &v020);
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    pre = { github = "acme/pre", tag = "v0.1.0", target = "pre" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(fetch.status.success(), "stderr: {}", stderr(&fetch));
    let update = rivet(&app, &["update"], &env);
    assert!(
        update.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&update),
        stdout(&update)
    );
    let manifest = fs::read_to_string(app.join("package.lua")).unwrap();
    assert!(manifest.contains("tag = \"v0.1.4\""), "{manifest}");
    assert!(!manifest.contains("v0.2.0"), "{manifest}");
    assert_eq!(lock_commit(&app, "pre"), v014);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn update_updates_transitive_compatible_tags_and_persists() {
    let root = temp_dir("update-transitive");
    let cache = root.join("cache");
    let (d, _) = make_library_repo(
        &root,
        "d",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int d_value();\n",
        "src/d.cpp",
        "#include \"d.h\"\nint d_value() { return 1; }\n",
        &["v1.0.0"],
    );
    let d11 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 11; }\n",
        )],
        "d 1.1",
    );
    d.tag("v1.1.0", &d11);
    let d20 = d.commit(
        &[(
            "src/d.cpp",
            "#include \"d.h\"\nint d_value() { return 20; }\n",
        )],
        "d 2.0",
    );
    d.tag("v2.0.0", &d20);
    make_library_repo(
        &root,
        "b",
        "  cpp_std = \"c++17\",\n  deps = {\n    d = { github = \"acme/d\", tag = \"v1.0.0\", target = \"d\" },\n  },\n",
        "int b_value();\n",
        "src/b.cpp",
        "#include \"b.h\"\n#include \"d.h\"\nint b_value() { return d_value() + 1; }\n",
        &["v1"],
    );
    let app = root.join("app");
    let original = r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    b = { github = "acme/b", tag = "v1", target = "b" },
  },
}
"#;
    write_project(&app, original, &[]);
    let env = dep_env(&root, &cache);
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(fetch.status.success(), "stderr: {}", stderr(&fetch));
    assert_eq!(read_lock(&app)["packages"]["d"]["tag"], "v1.0.0");

    let update = rivet(&app, &["update"], &env);
    assert!(
        update.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&update),
        stdout(&update)
    );
    assert_eq!(
        fs::read_to_string(app.join("package.lua")).unwrap(),
        original
    );
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["d"]["tag"], "v1.1.0");
    assert_eq!(lock["packages"]["d"]["commit"], d11);

    fs::remove_dir_all(root.join("remotes")).unwrap();
    fs::remove_dir_all(root.join("git-work")).unwrap();
    let offline = rivet(&app, &["fetch"], &env);
    assert!(
        offline.status.success(),
        "offline fetch stderr: {}\nstdout: {}",
        stderr(&offline),
        stdout(&offline)
    );
    let lock = read_lock(&app);
    assert_eq!(lock["packages"]["d"]["tag"], "v1.1.0");
    assert_eq!(lock["packages"]["d"]["commit"], d11);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn update_stops_with_manual_line_and_keeps_files_unchanged() {
    let root = temp_dir("update-manual");
    let cache = root.join("cache");
    let (upd, _) = make_library_repo(
        &root,
        "upd",
        "  cpp_std = \"c++17\",\n  deps = {},\n",
        "int upd_value();\n",
        "src/upd.cpp",
        "#include \"upd.h\"\nint upd_value() { return 1; }\n",
        &["v1.0.0"],
    );
    let v11 = upd.commit(
        &[(
            "src/upd.cpp",
            "#include \"upd.h\"\nint upd_value() { return 11; }\n",
        )],
        "1.1",
    );
    upd.tag("v1.1.0", &v11);
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    upd = { github = "acme/upd", tag = "v1.0.0", target = "upd" },
  },
}
"#,
        &[],
    );
    let env = dep_env(&root, &cache);
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(fetch.status.success(), "stderr: {}", stderr(&fetch));

    let dynamic = r#"local deps = {
  upd = { github = "acme/upd", tag = "v1.0.0", target = "upd" },
}
return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = deps,
}
"#;
    fs::write(app.join("package.lua"), dynamic).unwrap();
    let manifest_before = fs::read(app.join("package.lua")).unwrap();
    let lock_before = fs::read(app.join("package.lock")).unwrap();
    let update = rivet(&app, &["update"], &env);
    assert!(!update.status.success());
    let text = normalized(&format!("{}\n{}", stdout(&update), stderr(&update)));
    assert!(text.contains("line 8"), "output: {text}");
    assert!(text.contains("deps = deps"), "output: {text}");
    assert!(text.contains("by hand"), "output: {text}");
    assert_eq!(fs::read(app.join("package.lua")).unwrap(), manifest_before);
    assert_eq!(fs::read(app.join("package.lock")).unwrap(), lock_before);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn lockfile_is_identical_across_fresh_parallel_downloads() {
    let root = temp_dir("parallel-deterministic");
    for name in ["one", "two", "three", "four", "five", "six"] {
        make_library_repo(
            &root,
            name,
            "  cpp_std = \"c++17\",\n  deps = {},\n",
            &format!("int {name}_value();\n"),
            &format!("src/{name}.cpp"),
            &format!("#include \"{name}.h\"\nint {name}_value() {{ return 1; }}\n"),
            &["v1"],
        );
    }
    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    one = { github = "acme/one", tag = "v1", target = "one" },
    two = { github = "acme/two", tag = "v1", target = "two" },
    three = { github = "acme/three", tag = "v1", target = "three" },
    four = { github = "acme/four", tag = "v1", target = "four" },
    five = { github = "acme/five", tag = "v1", target = "five" },
    six = { github = "acme/six", tag = "v1", target = "six" },
  },
}
"#,
        &[],
    );
    let env1 = dep_env(&root, &root.join("cache1"));
    let first = rivet(&app, &["fetch"], &env1);
    assert!(
        first.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&first),
        stdout(&first)
    );
    let lock1 = fs::read_to_string(app.join("package.lock")).unwrap();
    assert_eq!(read_lock(&app)["packages"].as_object().unwrap().len(), 6);

    fs::remove_file(app.join("package.lock")).unwrap();
    fs::remove_dir_all(app.join(".pkg")).unwrap();
    let env2 = dep_env(&root, &root.join("cache2"));
    let second = rivet(&app, &["fetch"], &env2);
    assert!(
        second.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&second),
        stdout(&second)
    );
    let lock2 = fs::read_to_string(app.join("package.lock")).unwrap();
    assert_eq!(lock1, lock2);
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(unix)]
#[test]
fn parallel_downloads_are_bounded_and_concurrent() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_dir("parallel-bounded");
    for name in ["one", "two", "three", "four"] {
        make_library_repo(
            &root,
            name,
            "  cpp_std = \"c++17\",\n  deps = {},\n",
            &format!("int {name}_value();\n"),
            &format!("src/{name}.cpp"),
            &format!("#include \"{name}.h\"\nint {name}_value() {{ return 1; }}\n"),
            &["v1"],
        );
    }
    let real_git = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    assert!(real_git.status.success());
    let real_git = String::from_utf8_lossy(&real_git.stdout).trim().to_string();
    let wrapper_dir = root.join("bin");
    fs::create_dir_all(&wrapper_dir).unwrap();
    let wrapper = wrapper_dir.join("git");
    let script = format!(
        "#!/bin/sh\ncount=0\nfor arg in \"$@\"; do\n  if [ \"$arg\" = fetch ]; then count=1; fi\ndone\nif [ \"$count\" = 1 ]; then\n  mkdir -p \"$RIVET_TEST_ACTIVE\"\n  touch \"$RIVET_TEST_ACTIVE/$$\"\n  n=$(ls -1 \"$RIVET_TEST_ACTIVE\" | wc -l | tr -d ' ')\n  printf '%s\\n' \"$n\" >> \"$RIVET_TEST_LOG\"\n  sleep 0.4\n  rm -f \"$RIVET_TEST_ACTIVE/$$\"\nfi\nexec '{}' \"$@\"\n",
        real_git.replace('\'', "'\\''")
    );
    fs::write(&wrapper, script).unwrap();
    let mut perms = fs::metadata(&wrapper).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&wrapper, perms).unwrap();

    let app = root.join("app");
    write_project(
        &app,
        r#"return {
  name = "app",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    one = { github = "acme/one", tag = "v1", target = "one" },
    two = { github = "acme/two", tag = "v1", target = "two" },
    three = { github = "acme/three", tag = "v1", target = "three" },
    four = { github = "acme/four", tag = "v1", target = "four" },
  },
}
"#,
        &[],
    );
    let active = root.join("active");
    let log = root.join("fetch-counts.log");
    let mut env = dep_env(&root, &root.join("cache"));
    env.push((
        "PATH".to_string(),
        format!(
            "{}:{}",
            wrapper_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        ),
    ));
    env.push((
        "RIVET_TEST_ACTIVE".to_string(),
        active.display().to_string(),
    ));
    env.push(("RIVET_TEST_LOG".to_string(), log.display().to_string()));
    let fetch = rivet(&app, &["fetch"], &env);
    assert!(
        fetch.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&fetch),
        stdout(&fetch)
    );
    let counts = fs::read_to_string(&log).unwrap();
    let counts: Vec<usize> = counts
        .lines()
        .map(|line| line.trim().parse().unwrap())
        .collect();
    assert!(!counts.is_empty());
    let max = *counts.iter().max().unwrap();
    assert!(max >= 2, "downloads did not overlap: {counts:?}");
    assert!(max <= 4, "too many downloads at once: {counts:?}");
    fs::remove_dir_all(&root).unwrap();
}
