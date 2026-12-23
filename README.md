# rivet

A package manager and build tool for C and C++.

```sh
cargo build
cargo test
cargo run -- new myapp          # C++ project (cpp_std = "c++20")
cargo run -- new capp --c       # C project (c_std = "c17")
cd myapp
rivet build                 # Debug build in build/debug/
rivet run                   # Debug build and run
rivet build --release       # Release build in build/release/
rivet run --release         # Release build and run
rivet fetch                 # Resolve dependencies and write .pkg/deps.cmake
rivet add owner/repo --tag v1 --target repo   # Add a dependency
rivet remove repo           # Remove a dependency
rivet update                # Update dependencies to newer compatible tags
rivet update repo           # Update only one dependency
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
older standard. Every dependency compiles with the project's `c_std` and
`cpp_std`, not its own. Before changing dependency targets, rivet reads their
compile features and `-std=` flags (including targets they link to). If a
dependency needs a newer standard than the project, the build stops with an
error naming the dependency, the standard it needs, and the project standard.
Otherwise `.pkg/deps.cmake` isolates dependency CMake scopes, removes standard
flags from dependency interfaces, and applies the project standard to the
dependency targets themselves. Standard requirements inside CMake generator
expressions are detected too, so they cannot be silently dropped.

If the dependency graph contains C code and the root `package.lua` does not set
`c_std`, rivet uses the highest `c_std` declared by dependency libraries and
prints the chosen standard.

## GitHub dependencies and transitive graphs

Dependencies are declared in `package.lua` with `github` (`owner/repo`), either
a `tag` or a full 40-character `commit`, and the CMake `target` to link:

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

Packages are named before any files or commands are written. Besides invalid
and platform-reserved names (such as Windows device names), names reserved by
CMake (`all`, `clean`, `help`, `install`, `test`, `package`, `package_source`,
`preinstall`, `edit_cache`, `rebuild_cache`, `list_install_components`,
`ALL_BUILD`, `ZERO_CHECK`, `RUN_TESTS`, and similar) are rejected.

Dependency names, `owner/repo`, tags, commits and targets are validated before
any path or command is used; values starting with `-` are rejected; dependency
targets cannot use CMake-reserved names either. A dependency repo must either
have a root `CMakeLists.txt` defining the requested target, or be a rivet
library package (a `package.lua` with `type = "lib"` and public headers in
`include/`) exposing its package name as the target. Both are added with
`add_subdirectory` and linked into the project.

Rivet reads every dependency's `package.lua` in the sandbox and resolves the
whole dependency graph before building (or fetching). A rivet library can have
its own `deps`, including diamonds where two libraries depend on the same
repository. Requests for the same repository at different semver tags with the
same major version select the highest requested tag. Before `1.0.0`, different
minor versions are incompatible: `0.1.0` and `0.1.3` can be combined, while
`0.1` and `0.9` conflict. Different major versions, incompatible pre-`1.0.0`
minor versions, conflicting non-semver tags, or different commits are errors
showing both dependency chains. Only a direct dependency in the root
`package.lua` can override a conflicting transitive request; when an override
replaces an incompatible request, rivet prints a warning with both versions and
the dependency chain of the overridden request. The same dependency name pointing
to different repositories, and dependency cycles (excluding an incoming
dependency that merely shares the root package's name), are errors.

`rivet build` writes `package.lock`, which stores the full resolved graph: every
direct and transitive dependency's repository, selected tag/commit, resolved
commit SHA, and dependency edges. A locked commit is reused even if the tag
moves. If `package.lua` changes, only the changed part of the graph is
re-resolved; unchanged locked entries stay pinned.

`rivet fetch` resolves the whole graph and writes `package.lock` and
`.pkg/deps.cmake` without requiring a `src/` directory or running CMake. Plain
CMake projects can include `.pkg/deps.cmake` and link `${RIVET_DEP_TARGETS}`.
Both `rivet fetch` and builds work offline with the full lock file and a
populated cache. Use `rivet build --release` / `rivet run --release` for a
Release build in a separate `build/release/` directory; the default profile is
Debug in `build/debug/`.

Downloads go into a shared cache (download to a temporary folder, then atomic
rename to `<cache>/github/<owner>/<repo>/<commit>`), with a small bounded worker
pool for parallel fetches. `package.lock` output is deterministic regardless of
download order. Override the cache location with `RIVET_CACHE_DIR`; otherwise the
OS user cache directory is used. A project with `package.lock` and a populated
cache builds and fetches without network access.

## Managing dependencies

`rivet add owner/repo --tag v1 --target repo` adds the dependency using the
repository name as the dependency name (or use `--commit <40-char-sha>` instead
of `--tag`). `rivet remove name` removes a declared dependency. Both update
`package.lock` and `.pkg/deps.cmake`, and preserve comments and formatting in
`package.lua` by editing only the affected lines. If `package.lua` uses a
dynamic `deps` expression or another form that cannot be edited safely, rivet
stops before writing anything and prints the exact line to edit by hand.

`rivet update` moves direct and transitive semver-tagged dependencies to the
newest newer tag that is compatible under the major-version rule (and, before
`1.0.0`, the same-minor rule); `rivet update name` updates only that dependency.
Non-semver tags and commit pins are left unchanged. Any failure in `add`,
`remove`, or `update` leaves `package.lua` and `package.lock` byte-for-byte
unchanged.

The network test against `fmtlib/fmt` is ignored by default:

```sh
cargo test --test deps_cli real_fmtlib_fmt_dependency -- --ignored --nocapture
```

## Library packages

Set `type = "lib"` in `package.lua` to build a static library. Put public headers
in `include/` and sources in `src/`:

```lua
return {
  name = "mathlib",
  version = "0.1.0",
  type = "lib",
  cpp_std = "c++17",
  deps = {},
}
```

`rivet build` produces the library archive under `build/debug/` (or
`build/release/` with `--release`); `rivet run` rejects library packages because
they have no executable. Another rivet project can depend on a rivet library
repository directly (even when it has no `CMakeLists.txt`):

```lua
deps = {
  mathlib = { github = "owner/mathlib", tag = "v1", target = "mathlib" },
}
```

The dependency's package name (`mathlib`) is the generated CMake target; its
`include/` directory is exported to the dependent project. The generated
wrapper enables the languages actually used by the library, so a C rivet library
builds inside a C++-only application. The library is compiled using the
depending project's standards. If the library's `package.lua` declares a newer
standard than the project, rivet stops with an error.

Library packages may have their own `deps`. Their transitive dependencies are
resolved and locked as part of the graph, and the generated library wrapper
links them publicly so headers and targets propagate to consumers.
