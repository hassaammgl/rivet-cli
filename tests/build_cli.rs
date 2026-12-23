use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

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

const C_STANDARDS: &[&str] = &["c90", "c99", "c11", "c17", "c23"];
const CPP_STANDARDS: &[&str] = &[
    "c++98", "c++11", "c++14", "c++17", "c++20", "c++23", "c++26",
];

fn std_floor(label: &str) -> u64 {
    match label {
        "c90" => 0,
        "c99" => 199901,
        "c11" => 201112,
        "c17" => 201710,
        // C23 was exposed with draft macro values before finalization.
        "c23" => 202000,
        "c++98" => 199711,
        "c++11" => 201103,
        "c++14" => 201402,
        "c++17" => 201703,
        "c++20" => 202002,
        // Accept draft values (e.g. 202100) and MSVC's /std:c++latest level.
        "c++23" | "c++26" => 202003,
        other => panic!("unknown standard {other}"),
    }
}

fn std_number(label: &str) -> u8 {
    match label {
        "c90" => 90,
        "c99" => 99,
        "c11" => 11,
        "c17" => 17,
        "c23" => 23,
        "c++98" => 98,
        "c++11" => 11,
        "c++14" => 14,
        "c++17" => 17,
        "c++20" => 20,
        "c++23" => 23,
        "c++26" => 26,
        other => panic!("unknown standard {other}"),
    }
}

#[derive(Clone)]
struct StdProbe {
    supported: bool,
    value: u64,
    stderr: String,
}

static PROBES: OnceLock<Mutex<HashMap<(&'static str, &'static str), StdProbe>>> = OnceLock::new();

fn probe_standard(kind: &'static str, label: &'static str) -> StdProbe {
    let cache = PROBES.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.get(&(kind, label)) {
            return cached.clone();
        }
    }
    let root = temp_dir(&format!("probe-{kind}-{}", label.replace('+', "pp")));
    if kind == "c" {
        write_project(
            &root,
            &manifest_with(&format!("c_std = \"{label}\"")),
            &[("src/main.c", C_STD_SOURCE)],
        );
    } else {
        write_project(
            &root,
            &manifest_with(&format!("cpp_std = \"{label}\"")),
            &[("src/main.cpp", CPP_STD_SOURCE)],
        );
    }
    let output = rivet(&root, &["run"]);
    let result = if output.status.success() {
        let raw = last_line(&output);
        let value = raw.parse::<u64>().unwrap_or_else(|_| {
            panic!("{kind} {label}: compiler printed non-numeric standard macro {raw:?}")
        });
        let floor = std_floor(label);
        // Some compilers accept a C standard selection without defining
        // __STDC_VERSION__ (MSVC maps C99 to its default C mode), so zero
        // means the macro is unreported rather than a silent fallback.
        assert!(
            (kind == "c" && value == 0) || value >= floor,
            "{kind} {label}: macro {value} is below {floor} (standard fell back?)"
        );
        StdProbe {
            supported: true,
            value,
            stderr: String::new(),
        }
    } else {
        let err = stderr(&output);
        let combined = format!("{}\n{}", stdout(&output), err);
        assert!(
            err.contains("never falls back to an older standard"),
            "{kind} {label} failed without a clear error: {combined}"
        );
        StdProbe {
            supported: false,
            value: 0,
            stderr: combined,
        }
    };
    fs::remove_dir_all(&root).unwrap();
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((kind, label), result.clone());
    result
}

fn supports_cpp(label: &'static str) -> bool {
    probe_standard("cpp", label).supported
}

fn preferred_standard(
    kind: &'static str,
    preferred: &'static str,
    all: &[&'static str],
) -> &'static str {
    if probe_standard(kind, preferred).supported {
        return preferred;
    }
    all.iter()
        .copied()
        .find(|label| probe_standard(kind, label).supported)
        .unwrap_or_else(|| panic!("{kind}: installed compiler supports no supported standard"))
}

fn preferred_cpp() -> &'static str {
    preferred_standard("cpp", "c++17", CPP_STANDARDS)
}

fn preferred_c() -> &'static str {
    preferred_standard("c", "c11", C_STANDARDS)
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

    if !supports_cpp("c++20") {
        let output = rivet(&proj, &["build"]);
        assert!(!output.status.success());
        let err = stderr(&output);
        assert!(
            err.contains("never falls back to an older standard"),
            "stderr: {err}"
        );
        assert!(err.contains("cpp_std = c++20"), "stderr: {err}");
        fs::remove_dir_all(&root).unwrap();
        return;
    }

    let output = rivet(&proj, &["build"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let exe = proj
        .join("build/debug")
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

    if !probe_standard("c", "c17").supported {
        let output = rivet(&proj, &["run"]);
        assert!(!output.status.success());
        let err = stderr(&output);
        assert!(
            err.contains("never falls back to an older standard"),
            "stderr: {err}"
        );
        assert!(err.contains("c_std = c17"), "stderr: {err}");
        fs::remove_dir_all(&root).unwrap();
        return;
    }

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
    let proj = root.join("myapp");
    let std = preferred_cpp();
    write_project(
        &proj,
        &manifest_with(&format!("cpp_std = \"{std}\"")),
        &[("src/main.cpp", "int main() { return 0; }\n")],
    );
    let nested = proj.join("src");
    let output = rivet(&nested, &["build"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(proj.join("build/debug").is_dir());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn build_and_run_in_path_with_spaces_and_dollar() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("special-path");
    let proj = root.join("my app $x");
    let std = preferred_cpp();
    write_project(
        &proj,
        &manifest_with(&format!("cpp_std = \"{std}\"")),
        &[(
            "src/main.cpp",
            "#include <iostream>\nint main() { std::cout << \"Hello from myapp!\\n\"; }\n",
        )],
    );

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
    let c_std = preferred_c();
    let cpp_std = preferred_cpp();
    write_project(
        &root,
        &format!(
            "return {{\n  name = \"mixed\",\n  version = \"0.1.0\",\n  c_std = \"{c_std}\",\n  cpp_std = \"{cpp_std}\",\n  deps = {{}},\n}}\n"
        ),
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
    assert!(cmake.contains(&format!("set(CMAKE_C_STANDARD {})", std_number(c_std))));
    assert!(cmake.contains(&format!("set(CMAKE_CXX_STANDARD {})", std_number(cpp_std))));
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

    let cpp_probes: Vec<(&'static str, u64)> = CPP_STANDARDS
        .iter()
        .copied()
        .filter_map(|label| {
            let probe = probe_standard("cpp", label);
            probe.supported.then_some((label, probe.value))
        })
        .collect();
    let some_pair = cpp_probes.iter().enumerate().find_map(|(i, first)| {
        cpp_probes[i + 1..]
            .iter()
            .find(|second| second.1 != first.1)
            .map(|second| (*first, *second))
    });
    let Some(((cpp_first, cpp_first_num), (cpp_second, cpp_second_num))) = some_pair else {
        eprintln!(
            "skipping standard change check: compiler supports no two distinct C++ macro levels: {cpp_probes:?}"
        );
        return;
    };
    let cpp_first_value = cpp_first_num.to_string();
    let cpp_second_value = cpp_second_num.to_string();

    let cpp_root = temp_dir("change-std-cpp");
    write_project(
        &cpp_root,
        &manifest_with(&format!("cpp_std = \"{cpp_first}\"")),
        &[("src/main.cpp", CPP_STD_SOURCE)],
    );
    let first = rivet(&cpp_root, &["run"]);
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    assert_eq!(
        last_line(&first),
        cpp_first_value,
        "stdout: {}",
        stdout(&first)
    );
    assert!(cpp_root.join("build/debug").is_dir());
    fs::write(
        cpp_root.join("package.lua"),
        manifest_with(&format!("cpp_std = \"{cpp_second}\"")),
    )
    .unwrap();
    let second = rivet(&cpp_root, &["run"]);
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    assert_eq!(
        last_line(&second),
        cpp_second_value,
        "stdout: {}",
        stdout(&second)
    );
    assert!(cpp_root.join("build/debug").is_dir());
    fs::remove_dir_all(&cpp_root).unwrap();

    let c_probes: Vec<(&'static str, u64)> = C_STANDARDS
        .iter()
        .copied()
        .filter_map(|label| {
            let probe = probe_standard("c", label);
            probe.supported.then_some((label, probe.value))
        })
        .collect();
    let some_pair = c_probes.iter().enumerate().find_map(|(i, first)| {
        c_probes[i + 1..]
            .iter()
            .find(|second| second.1 != first.1)
            .map(|second| (*first, *second))
    });
    let Some(((c_first, c_first_num), (c_second, c_second_num))) = some_pair else {
        eprintln!(
            "skipping C standard change check: compiler supports no two distinct C macro levels: {c_probes:?}"
        );
        return;
    };
    let c_first_value = c_first_num.to_string();
    let c_second_value = c_second_num.to_string();

    let c_root = temp_dir("change-std-c");
    write_project(
        &c_root,
        &manifest_with(&format!("c_std = \"{c_first}\"")),
        &[("src/main.c", C_STD_SOURCE)],
    );
    let first = rivet(&c_root, &["run"]);
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    assert_eq!(
        last_line(&first),
        c_first_value,
        "stdout: {}",
        stdout(&first)
    );
    fs::write(
        c_root.join("package.lua"),
        manifest_with(&format!("c_std = \"{c_second}\"")),
    )
    .unwrap();
    let second = rivet(&c_root, &["run"]);
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    assert_eq!(
        last_line(&second),
        c_second_value,
        "stdout: {}",
        stdout(&second)
    );
    assert!(c_root.join("build/debug").is_dir());
    fs::remove_dir_all(&c_root).unwrap();
}

#[test]
fn build_and_run_every_supported_standard() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let mut passed = 0;
    let mut unsupported = 0;

    for label in C_STANDARDS {
        let probe = probe_standard("c", label);
        if probe.supported {
            eprintln!("{label}: PASS (__STDC_VERSION__ = {})", probe.value);
            passed += 1;
        } else {
            eprintln!(
                "{label}: UNSUPPORTED ({})",
                probe.stderr.lines().last().unwrap_or("")
            );
            unsupported += 1;
        }
    }

    for label in CPP_STANDARDS {
        let probe = probe_standard("cpp", label);
        if probe.supported {
            eprintln!("{label}: PASS (macro = {})", probe.value);
            passed += 1;
        } else {
            eprintln!(
                "{label}: UNSUPPORTED ({})",
                probe.stderr.lines().last().unwrap_or("")
            );
            unsupported += 1;
        }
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
    let combined = format!("{}\n{}", stdout(&output), err).to_ascii_lowercase();
    assert!(combined.contains("c++26"), "output: {combined}");
    fs::remove_dir_all(&root).unwrap();
}

const PROFILE_SOURCE: &str = r#"#include <iostream>

int main() {
#ifdef NDEBUG
    std::cout << "release\n";
#else
    std::cout << "debug\n";
#endif
    return 0;
}
"#;

#[test]
fn build_rejects_cmake_reserved_names() {
    for name in ["all", "clean", "help", "install", "test"] {
        let root = temp_dir(&format!("reserved-{name}"));
        write_project(
            &root,
            &format!(
                "return {{\n  name = \"{name}\",\n  version = \"0.1.0\",\n  cpp_std = \"c++17\",\n  deps = {{}},\n}}\n"
            ),
            &[("src/main.cpp", "int main() { return 0; }\n")],
        );
        let output = rivet(&root, &["build"]);
        assert!(
            !output.status.success(),
            "{name}: build unexpectedly succeeded"
        );
        let err = stderr(&output);
        assert!(err.contains("reserved"), "{name}: stderr: {err}");
        assert!(
            !root.join(".pkg").exists(),
            "{name}: name should be rejected before writing CMake files"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn debug_is_default_and_release_uses_separate_build_folder() {
    if !have_build_tools() {
        eprintln!("skipping: cmake/ninja not available");
        return;
    }
    let root = temp_dir("profiles");
    let std = preferred_cpp();
    write_project(
        &root,
        &manifest_with(&format!("cpp_std = \"{std}\"")),
        &[("src/main.cpp", PROFILE_SOURCE)],
    );

    let debug_run = rivet(&root, &["run"]);
    assert!(
        debug_run.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&debug_run),
        stdout(&debug_run)
    );
    assert_eq!(last_line(&debug_run), "debug");
    let debug_dir = root.join("build/debug");
    let debug_cache = fs::read_to_string(debug_dir.join("CMakeCache.txt")).unwrap();
    assert!(
        debug_cache.contains("CMAKE_BUILD_TYPE:STRING=Debug"),
        "debug cache: {debug_cache}"
    );
    assert!(
        debug_dir
            .join(format!("app{}", std::env::consts::EXE_SUFFIX))
            .is_file()
    );

    let release_run = rivet(&root, &["run", "--release"]);
    assert!(
        release_run.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&release_run),
        stdout(&release_run)
    );
    assert_eq!(last_line(&release_run), "release");
    let release_dir = root.join("build/release");
    let release_cache = fs::read_to_string(release_dir.join("CMakeCache.txt")).unwrap();
    assert!(
        release_cache.contains("CMAKE_BUILD_TYPE:STRING=Release"),
        "release cache: {release_cache}"
    );
    assert!(
        release_dir
            .join(format!("app{}", std::env::consts::EXE_SUFFIX))
            .is_file()
    );
    assert_ne!(debug_dir, release_dir);

    let release_build = rivet(&root, &["build", "--release"]);
    assert!(
        release_build.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&release_build),
        stdout(&release_build)
    );
    assert!(
        stdout(&release_build).contains("build/release"),
        "stdout: {}",
        stdout(&release_build)
    );

    let debug_build = rivet(&root, &["build"]);
    assert!(
        debug_build.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&debug_build),
        stdout(&debug_build)
    );
    assert!(
        stdout(&debug_build).contains("build/debug"),
        "stdout: {}",
        stdout(&debug_build)
    );
    assert!(debug_dir.is_dir());
    assert!(release_dir.is_dir());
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
