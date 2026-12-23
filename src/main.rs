mod build;
mod deps;
mod edit;
mod manage;
mod manifest;
mod new;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "rivet",
    version,
    about = "A package manager and build tool for C++"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a new package
    New {
        /// Package name (also the directory to create)
        name: String,
        /// Create a C project instead of C++
        #[arg(long)]
        c: bool,
    },
    /// Build the current package
    Build {
        /// Build with optimizations (Release profile)
        #[arg(long)]
        release: bool,
    },
    /// Build and run the current package
    Run {
        /// Build and run with optimizations (Release profile)
        #[arg(long)]
        release: bool,
    },
    /// Resolve dependencies and write package.lock and .pkg/deps.cmake
    Fetch,
    /// Add a dependency to package.lua
    Add {
        /// GitHub repository in `owner/repo` form
        github: String,
        /// Tag to depend on
        #[arg(long, conflicts_with = "commit")]
        tag: Option<String>,
        /// Full 40-character commit SHA to depend on
        #[arg(long, conflicts_with = "tag")]
        commit: Option<String>,
        /// CMake target provided by the dependency
        #[arg(long)]
        target: String,
    },
    /// Remove a dependency from package.lua
    Remove {
        /// Dependency name as declared in package.lua
        name: String,
    },
    /// Update dependencies to newer compatible tags
    Update {
        /// Only update this dependency
        name: Option<String>,
    },
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::New { name, c } => {
            let cwd = std::env::current_dir()?;
            let lang = if c { new::Lang::C } else { new::Lang::Cpp };
            let dir = new::new_project(&cwd, &name, lang)?;
            println!("Created package `{name}` in {}", dir.display());
        }
        Command::Build { release } => {
            let root = build::find_root()?;
            let profile = if release {
                build::BuildProfile::Release
            } else {
                build::BuildProfile::Debug
            };
            let built = build::build(&root, profile)?;
            println!("Built {}", built.path.display());
        }
        Command::Run { release } => {
            let root = build::find_root()?;
            let profile = if release {
                build::BuildProfile::Release
            } else {
                build::BuildProfile::Debug
            };
            let built = build::build(&root, profile)?;
            if built.package_type == manifest::PackageType::Lib {
                anyhow::bail!(
                    "this package is a library; `rivet run` requires an executable package"
                );
            }
            let exe = built.path;
            let status = std::process::Command::new(&exe)
                .current_dir(&root)
                .status()
                .map_err(|err| anyhow::anyhow!("failed to run `{}`: {err}", exe.display()))?;
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1));
            }
        }
        Command::Fetch => {
            let root = build::find_root()?;
            build::fetch(&root)?;
            println!("Fetched dependencies in {}", root.display());
        }
        Command::Add {
            github,
            tag,
            commit,
            target,
        } => {
            let root = build::find_root()?;
            let name = manage::add(
                &root,
                manage::AddSpec {
                    github,
                    tag,
                    commit,
                    target,
                },
            )?;
            println!("Added dependency `{name}` to package.lua");
        }
        Command::Remove { name } => {
            let root = build::find_root()?;
            manage::remove(&root, &name)?;
            println!("Removed dependency `{name}` from package.lua");
        }
        Command::Update { name } => {
            let root = build::find_root()?;
            let changed = manage::update(&root, name)?;
            if changed {
                println!("Updated dependencies in {}", root.display());
            } else {
                println!("All dependencies are already up to date");
            }
        }
    }
    Ok(())
}
