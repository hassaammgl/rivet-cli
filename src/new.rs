use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::manifest::validate_name;

const GITIGNORE: &str = "/build/\n/.pkg/\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    C,
    Cpp,
}

pub fn new_project(parent: &Path, name: &str, lang: Lang) -> Result<PathBuf> {
    validate_name(name)?;
    let dir = parent.join(name);
    if dir.exists() {
        bail!("`{}` already exists", dir.display());
    }
    fs::create_dir(&dir).with_context(|| format!("cannot create `{}`", dir.display()))?;
    let src = dir.join("src");
    fs::create_dir(&src).with_context(|| format!("cannot create `{}`", src.display()))?;
    write_file(&dir.join("package.lua"), &manifest(name, lang))?;
    write_file(&dir.join(".gitignore"), GITIGNORE)?;
    match lang {
        Lang::C => write_file(&src.join("main.c"), &main_c(name))?,
        Lang::Cpp => write_file(&src.join("main.cpp"), &main_cpp(name))?,
    }
    Ok(dir)
}

fn write_file(path: &Path, contents: &str) -> Result<()> {
    fs::write(path, contents).with_context(|| format!("cannot write `{}`", path.display()))
}

fn manifest(name: &str, lang: Lang) -> String {
    let std_field = match lang {
        Lang::C => r#"  c_std = "c17","#,
        Lang::Cpp => r#"  cpp_std = "c++20","#,
    };
    format!(
        "return {{\n  name = \"{name}\",\n  version = \"0.1.0\",\n{std_field}\n  deps = {{}},\n}}\n"
    )
}

fn main_c(name: &str) -> String {
    format!(
        r#"#include <stdio.h>

int main(void) {{
    puts("Hello from {name}!");
    return 0;
}}
"#
    )
}

fn main_cpp(name: &str) -> String {
    format!(
        r#"#include <iostream>

int main() {{
    std::cout << "Hello from {name}!\n";
    return 0;
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rivet-unit-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn creates_cpp_project_files() {
        let root = temp_dir("create-cpp");
        let dir = new_project(&root, "myapp", Lang::Cpp).unwrap();

        assert_eq!(
            fs::read_to_string(dir.join("package.lua")).unwrap(),
            "return {\n  name = \"myapp\",\n  version = \"0.1.0\",\n  cpp_std = \"c++20\",\n  deps = {},\n}\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join(".gitignore")).unwrap(),
            GITIGNORE
        );
        assert!(
            fs::read_to_string(dir.join("src/main.cpp"))
                .unwrap()
                .contains("Hello from myapp!")
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn creates_c_project_files() {
        let root = temp_dir("create-c");
        let dir = new_project(&root, "capp", Lang::C).unwrap();

        let manifest = fs::read_to_string(dir.join("package.lua")).unwrap();
        assert!(manifest.contains("c_std = \"c17\""));
        assert!(!manifest.contains("cpp_std"));
        assert!(
            fs::read_to_string(dir.join("src/main.c"))
                .unwrap()
                .contains("Hello from capp!")
        );
        assert!(!dir.join("src/main.cpp").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_existing_directory() {
        let root = temp_dir("exists");
        fs::create_dir(root.join("taken")).unwrap();
        fs::write(root.join("taken/keep.txt"), "keep").unwrap();

        let err = new_project(&root, "taken", Lang::Cpp).unwrap_err();
        assert!(err.to_string().contains("already exists"));
        assert_eq!(
            fs::read_to_string(root.join("taken/keep.txt")).unwrap(),
            "keep"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
