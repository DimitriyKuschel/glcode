//! Sets `GLCODE_VERSION`: the crate version plus the Git commit of the build, for example
//! `0.1.1 (81e616a)`, or `0.1.1 (81e616a-dirty)` when the sources have uncommitted changes.

use std::env;
use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let version = env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    let version = match git_commit() {
        Some(commit) => format!("{version} ({commit})"),
        None => version,
    };
    println!("cargo:rustc-env=GLCODE_VERSION={version}");
}

/// What the binary is built from.
const SOURCES: [&str; 3] = ["../../crates", "../../Cargo.toml", "../../Cargo.lock"];

fn git_commit() -> Option<String> {
    // Built from a source archive: Git would report the commit of whatever repository the
    // archive was unpacked in.
    if !Path::new("../../.git").exists() {
        return None;
    }
    let commit = git(&["rev-parse", "--short=7", "HEAD"])?;
    // Commit, checkout, reset and pull all append to the reflog of HEAD.
    let head_log = git(&["rev-parse", "--git-path", "logs/HEAD"])?;
    for path in SOURCES.into_iter().chain([head_log.as_str()]) {
        println!("cargo:rerun-if-changed={path}");
    }
    let mut status = vec!["--no-optional-locks", "status", "--porcelain", "-uno", "--"];
    status.extend(SOURCES);
    let dirty = git(&status).is_some();
    Some(if dirty {
        format!("{commit}-dirty")
    } else {
        commit
    })
}

/// Trimmed output of a Git command, `None` if it failed or printed nothing.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (out.status.success() && !text.is_empty()).then(|| text.to_string())
}
