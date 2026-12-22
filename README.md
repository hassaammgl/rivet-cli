# rivet

A package manager and build tool for C and C++.

```sh
cargo build
cargo test
cargo run -- new myapp          # C++ project (cpp_std = "c++20")
cargo run -- new capp --c       # C project (c_std = "c17")
cd myapp
rivet build
rivet run
```

## Standards

`package.lua` sets one standard per language for the whole project:

```lua
return {
  name = "myapp",
  version = "0.1.0",
  c_std = "c17",       -- c90, c99, c11, c17, c23
  cpp_std = "c++20",   -- c++98, c++11, c++14, c++17, c++20, c++23, c++26
  deps = {},
}
```

Rivet generates CMake with `*_STANDARD_REQUIRED ON` and never falls back to an
older standard. A dependency cannot raise or change the project's standard:
`.pkg/deps.cmake` isolates dependency CMake scopes and removes standard compile
features/options from dependency interfaces.

## GitHub dependencies (direct dependencies only)

Direct dependencies are declared in `package.lua` with `github` (`owner/repo`),
either a `tag` or a full 40-character `commit`, and the CMake `target` to link:

```lua
return {
  name = "myapp",
  version = "0.1.0",
  cpp_std = "c++17",
  deps = {
    fmt = { github = "fmtlib/fmt", tag = "11.0.2", target = "fmt" },
    -- exact = { github = "owner/repo", commit = "0123456789abcdef0123456789abcdef01234567", target = "repo" },
  },
}
```

Dependency names, `owner/repo`, tags, commits and targets are validated before
any path or command is used; values starting with `-` are rejected. Dependency
repos must have a root `CMakeLists.txt` and define the requested target. They
are added with `add_subdirectory` and linked into the project.

`rivet build` writes `package.lock`, which stores the full resolved commit SHA
for each direct dependency. A locked commit is reused even if the tag moves.
If `package.lua` changes, only the changed dependency entry is re-resolved;
other locked entries stay pinned.

Downloads go into a shared cache (download to a temporary folder, then atomic
rename to `<cache>/github/<owner>/<repo>/<commit>`). Override the cache location
with `RIVET_CACHE_DIR`; otherwise the OS user cache directory is used. A project
with `package.lock` and a populated cache builds without network access.

The network test against `fmtlib/fmt` is ignored by default:

```sh
cargo test --test deps_cli real_fmtlib_fmt_dependency -- --ignored --nocapture
```
