use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rivet-cli-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn rivet_new_creates_cpp_project() {
    let root = temp_dir("new-cpp");
    let output = Command::new(env!("CARGO_BIN_EXE_rivet"))
        .current_dir(&root)
        .args(["new", "myapp"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let proj = root.join("myapp");
    assert!(proj.join("package.lua").is_file());
    assert!(proj.join("src/main.cpp").is_file());
    assert!(proj.join(".gitignore").is_file());
    let manifest = fs::read_to_string(proj.join("package.lua")).unwrap();
    assert!(manifest.contains("name = \"myapp\""));
    assert!(manifest.contains("cpp_std = \"c++20\""));
    assert!(!manifest.contains("\n  std = "));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn rivet_new_c_creates_c_project() {
    let root = temp_dir("new-c");
    let output = Command::new(env!("CARGO_BIN_EXE_rivet"))
        .current_dir(&root)
        .args(["new", "capp", "--c"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let proj = root.join("capp");
    assert!(proj.join("src/main.c").is_file());
    assert!(!proj.join("src/main.cpp").exists());
    let manifest = fs::read_to_string(proj.join("package.lua")).unwrap();
    assert!(manifest.contains("c_std = \"c17\""));
    assert!(!manifest.contains("cpp_std"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn rivet_new_rejects_path_traversal() {
    let root = temp_dir("traversal");
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rivet"))
        .current_dir(&work)
        .args(["new", "../escape"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!root.join("escape").exists());
    fs::remove_dir_all(&root).unwrap();
}
