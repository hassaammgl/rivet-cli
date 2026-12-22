use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rivet-cli-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn rivet(cwd: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rivet"))
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap()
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

#[test]
fn build_and_run_cpp_project() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("build-cpp");
    assert!(rivet(&root, &["new", "myapp"]).status.success());
    let proj = root.join("myapp");

    let output = rivet(&proj, &["build"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let exe = proj
        .join("build")
        .join(format!("myapp{}", std::env::consts::EXE_SUFFIX));
    assert!(exe.is_file(), "missing {}", exe.display());
    assert!(proj.join(".pkg/CMakeLists.txt").is_file());

    let output = rivet(&proj, &["run"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("Hello from myapp!"),
        "stdout: {}",
        stdout(&output)
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn build_and_run_c_project() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("build-c");
    assert!(rivet(&root, &["new", "capp", "--c"]).status.success());
    let proj = root.join("capp");

    let output = rivet(&proj, &["run"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("Hello from capp!"),
        "stdout: {}",
        stdout(&output)
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn build_finds_manifest_in_parent() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("build-parent");
    assert!(rivet(&root, &["new", "myapp"]).status.success());
    let proj = root.join("myapp");
    let nested = proj.join("src");
    let output = rivet(&nested, &["build"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(proj.join("build").is_dir());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn build_and_run_in_path_with_spaces_and_dollar() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("special-path");
    assert!(rivet(&root, &["new", "myapp"]).status.success());
    let origin = root.join("myapp");
    let proj = root.join("my app $x");
    fs::rename(&origin, &proj).unwrap();

    let output = rivet(&proj, &["run"]);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    assert!(
        stdout(&output).contains("Hello from myapp!"),
        "stdout: {}",
        stdout(&output)
    );
    assert!(
        !stderr(&output).contains("CMake Warning"),
        "stderr: {}",
        stderr(&output)
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn rejects_path_with_spaces_quotes_semicolon_and_dollar_clearly() {
    let root = temp_dir("special-path-reject");
    assert!(rivet(&root, &["new", "myapp"]).status.success());
    let origin = root.join("myapp");
    let dir_name = if cfg!(windows) {
        "my app; $x"
    } else {
        r#"my "app"; $x"#
    };
    let proj = root.join(dir_name);
    fs::rename(&origin, &proj).unwrap();

    let output = rivet(&proj, &["build"]);
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("CMake cannot handle"), "stderr: {err}");
    assert!(
        !proj.join(".pkg").exists(),
        "should reject before writing CMake"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn build_reports_missing_cpp_std() {
    let root = temp_dir("missing-std");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("package.lua"),
        "return {\n  name = \"myapp\",\n  version = \"0.1.0\",\n  deps = {},\n}\n",
    )
    .unwrap();
    fs::write(root.join("src/main.cpp"), "int main() { return 0; }\n").unwrap();

    let output = rivet(&root, &["build"]);
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("cpp_std"), "stderr: {err}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn build_reports_invalid_manifest() {
    let root = temp_dir("bad-manifest");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("package.lua"),
        "return {\n  name = \"myapp\",\n  version = \"0.1.0\",\n  std = \"c++20\",\n}\n",
    )
    .unwrap();
    fs::write(root.join("src/main.cpp"), "int main() { return 0; }\n").unwrap();

    let output = rivet(&root, &["build"]);
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(
        err.contains("replaced by `c_std` and `cpp_std`"),
        "stderr: {err}"
    );
    fs::remove_dir_all(&root).unwrap();
}
