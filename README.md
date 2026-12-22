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
