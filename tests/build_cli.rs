use std::fs;
use std::path::{Path, PathBuf};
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

fn rivet(cwd: &Path, args: &[&str]) -> Output {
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

fn manifest_with(std_line: &str) -> String {
    format!(
        "return {{\n  name = \"app\",\n  version = \"0.1.0\",\n  {std_line},\n  deps = {{}},\n}}\n"
    )
}

const C_STD_SOURCE: &str = r#"#include <stdio.h>

int main(void) {
#if defined(__STDC_VERSION__)
    printf("%ld\n", (long)__STDC_VERSION__);
#else
    puts("0");
#endif
    return 0;
}
"#;

const CPP_STD_SOURCE: &str = r#"#include <iostream>

int main() {
#ifdef _MSC_VER
    std::cout << _MSVC_LANG << '\n';
#else
    std::cout << __cplusplus << '\n';
#endif
    return 0;
}
"#;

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
fn build_and_run_mixed_c_cpp_project() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("mixed");
    write_project(
        &root,
        "return {\n  name = \"mixed\",\n  version = \"0.1.0\",\n  c_std = \"c11\",\n  cpp_std = \"c++20\",\n  deps = {},\n}\n",
        &[
            (
                "include/c_math.h",
                "#ifndef C_MATH_H\n#define C_MATH_H\n#ifdef __cplusplus\nextern \"C\" {\n#endif\n\nint add(int a, int b);\n\n#ifdef __cplusplus\n}\n#endif\n#endif\n",
            ),
            (
                "src/c_math.c",
                "#include \"c_math.h\"\n\nint add(int a, int b) {\n    return a + b;\n}\n",
            ),
            (
                "src/main.cpp",
                "#include <iostream>\n#include \"c_math.h\"\n\nint main() {\n    std::cout << add(20, 22) << '\\n';\n    return 0;\n}\n",
            ),
        ],
    );

    let output = rivet(&root, &["run"]);
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );
    assert_eq!(last_line(&output), "42", "stdout: {}", stdout(&output));

    let cmake = fs::read_to_string(root.join(".pkg/CMakeLists.txt")).unwrap();
    assert!(cmake.contains("LANGUAGES C CXX"));
    assert!(cmake.contains("set(CMAKE_C_STANDARD 11)"));
    assert!(cmake.contains("set(CMAKE_CXX_STANDARD 20)"));
    assert!(cmake.contains("set(CMAKE_C_STANDARD_REQUIRED ON)"));
    assert!(cmake.contains("set(CMAKE_CXX_STANDARD_REQUIRED ON)"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn changing_standard_takes_effect_without_deleting_build() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }

    let cpp_root = temp_dir("change-std-cpp");
    write_project(
        &cpp_root,
        &manifest_with("cpp_std = \"c++17\""),
        &[("src/main.cpp", CPP_STD_SOURCE)],
    );
    let first = rivet(&cpp_root, &["run"]);
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    assert_eq!(last_line(&first), "201703", "stdout: {}", stdout(&first));
    assert!(cpp_root.join("build").is_dir());
    fs::write(
        cpp_root.join("package.lua"),
        manifest_with("cpp_std = \"c++20\""),
    )
    .unwrap();
    let second = rivet(&cpp_root, &["run"]);
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    assert_eq!(last_line(&second), "202002", "stdout: {}", stdout(&second));
    assert!(cpp_root.join("build").is_dir());
    fs::remove_dir_all(&cpp_root).unwrap();

    let c_root = temp_dir("change-std-c");
    write_project(
        &c_root,
        &manifest_with("c_std = \"c11\""),
        &[("src/main.c", C_STD_SOURCE)],
    );
    let first = rivet(&c_root, &["run"]);
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    assert_eq!(last_line(&first), "201112", "stdout: {}", stdout(&first));
    fs::write(c_root.join("package.lua"), manifest_with("c_std = \"c17\"")).unwrap();
    let second = rivet(&c_root, &["run"]);
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    assert_eq!(last_line(&second), "201710", "stdout: {}", stdout(&second));
    assert!(c_root.join("build").is_dir());
    fs::remove_dir_all(&c_root).unwrap();
}

#[test]
fn build_and_run_every_supported_standard() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let c_standards = [
        ("c90", 0u64),
        ("c99", 199901),
        ("c11", 201112),
        ("c17", 201710),
        ("c23", 202311),
    ];
    let cpp_standards = [
        ("c++98", 199711u64),
        ("c++11", 201103),
        ("c++14", 201402),
        ("c++17", 201703),
        ("c++20", 202002),
        ("c++23", 202302),
        ("c++26", 202400),
    ];
    let mut passed = 0;
    let mut unsupported = 0;

    for (std, min_macro) in c_standards {
        let root = temp_dir(&format!("std-{std}"));
        write_project(
            &root,
            &manifest_with(&format!("c_std = \"{std}\"")),
            &[("src/main.c", C_STD_SOURCE)],
        );
        let output = rivet(&root, &["run"]);
        if output.status.success() {
            let value = last_line(&output).parse::<u64>().unwrap_or(0);
            assert!(
                value >= min_macro,
                "{std}: macro {value} is below {min_macro} (standard fell back?)"
            );
            eprintln!("{std}: PASS (__STDC_VERSION__ = {value})");
            passed += 1;
        } else {
            let err = stderr(&output);
            assert!(
                err.contains("never falls back to an older standard"),
                "{std} failed without a clear error: {err}"
            );
            eprintln!("{std}: UNSUPPORTED ({})", err.lines().last().unwrap_or(""));
            unsupported += 1;
        }
        fs::remove_dir_all(&root).unwrap();
    }

    for (std, min_macro) in cpp_standards {
        let root = temp_dir(&format!("std-{}", std.replace("++", "pp")));
        write_project(
            &root,
            &manifest_with(&format!("cpp_std = \"{std}\"")),
            &[("src/main.cpp", CPP_STD_SOURCE)],
        );
        let output = rivet(&root, &["run"]);
        if output.status.success() {
            let value = last_line(&output).parse::<u64>().unwrap_or(0);
            assert!(
                value >= min_macro,
                "{std}: macro {value} is below {min_macro} (standard fell back?)"
            );
            eprintln!("{std}: PASS (__cplusplus = {value})");
            passed += 1;
        } else {
            let err = stderr(&output);
            assert!(
                err.contains("never falls back to an older standard"),
                "{std} failed without a clear error: {err}"
            );
            eprintln!("{std}: UNSUPPORTED ({})", err.lines().last().unwrap_or(""));
            unsupported += 1;
        }
        fs::remove_dir_all(&root).unwrap();
    }

    eprintln!("standards summary: {passed} passed, {unsupported} unsupported");
    assert_eq!(passed + unsupported, 12);
}

#[cfg(unix)]
#[test]
fn old_cmake_is_rejected_clearly() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_dir("old-cmake");
    write_project(
        &root,
        &manifest_with("cpp_std = \"c++26\""),
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let bin = root.join("fake-bin");
    fs::create_dir_all(&bin).unwrap();
    let cmake = bin.join("cmake");
    fs::write(
        &cmake,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo \"cmake version 3.24.0\"\n  exit 0\nfi\necho \"unexpected cmake call\" >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&cmake, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let output = Command::new(env!("CARGO_BIN_EXE_rivet"))
        .current_dir(&root)
        .arg("build")
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(
        err.contains("CMake 3.25 or newer is required (found 3.24.0)"),
        "stderr: {err}"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(unix)]
#[test]
fn unsupported_standard_fails_clearly_without_fallback() {
    use std::os::unix::fs::PermissionsExt;

    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("no-fallback");
    write_project(
        &root,
        &manifest_with("cpp_std = \"c++26\""),
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let wrapper = root.join("fake-cxx.sh");
    let real_cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"-std=c++26\" ]; then\n    echo \"fake compiler: C++26 is not supported\" >&2\n    exit 1\n  fi\ndone\nexec \"{real_cxx}\" \"$@\"\n"
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_rivet"))
        .current_dir(&root)
        .arg("build")
        .env("CXX", &wrapper)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(
        err.contains("never falls back to an older standard"),
        "stderr: {err}"
    );
    assert!(err.contains("cpp_std = c++26"), "stderr: {err}");
    let combined = format!("{}\n{}", stdout(&output), err);
    assert!(
        combined.contains("-std=c++26") || combined.contains("C++26"),
        "output: {combined}"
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
