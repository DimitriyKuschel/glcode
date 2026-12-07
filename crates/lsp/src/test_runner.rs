//! GoLand-style `go test -json` runner and hierarchical test tree builder.
//!
//! Executes gutter `RunLineMarker` targets (packages, `Test*`, table-driven `t.Run`
//! subtests, benchmarks), parses Go's `test2json` NDJSON event stream into a
//! Package -> Test -> Subtest tree, and synthesizes `-run` filters for "Rerun Failed Tests".

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

use glcode_index::metadata::{escape_go_regex, RunLineMarker, RunMarkerKind};

use crate::json::parse_json;

/// Execution status of a package, test, or subtest node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestStatus {
    Running,
    Pass,
    Fail,
    Skip,
}

impl TestStatus {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Running => "RUN",
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Skip => "SKIP",
        }
    }
}

/// A node in the hierarchical test tree (`TestXxx` -> `subtest_a` -> `nested`).
#[derive(Debug, Clone)]
pub struct TestCaseNode {
    /// Segment display name (e.g. `valid_user`).
    pub name: String,
    /// Full Go test path (e.g. `TestTokenService_IssueAndVerify/valid_user`).
    pub full_name: String,
    pub status: TestStatus,
    pub elapsed_secs: Option<f64>,
    pub output: Vec<String>,
    pub children: BTreeMap<String, TestCaseNode>,
}

impl TestCaseNode {
    fn new(name: String, full_name: String) -> Self {
        Self {
            name,
            full_name,
            status: TestStatus::Running,
            elapsed_secs: None,
            output: Vec::new(),
            children: BTreeMap::new(),
        }
    }

    fn collect_failed_leaves(&self, out: &mut Vec<String>) {
        if self.children.is_empty() {
            if self.status == TestStatus::Fail {
                out.push(self.full_name.clone());
            }
            return;
        }
        let mut child_failed = false;
        for child in self.children.values() {
            let before = out.len();
            child.collect_failed_leaves(out);
            if out.len() > before {
                child_failed = true;
            }
        }
        if !child_failed && self.status == TestStatus::Fail {
            out.push(self.full_name.clone());
        }
    }
}

/// Package-level root inside a [`TestTree`].
#[derive(Debug, Clone)]
pub struct PackageTestNode {
    pub package: String,
    pub status: TestStatus,
    pub elapsed_secs: Option<f64>,
    pub tests: BTreeMap<String, TestCaseNode>,
    pub output: Vec<String>,
}

/// Complete hierarchical test execution tree built from `go test -json` events.
#[derive(Debug, Default, Clone)]
pub struct TestTree {
    pub packages: BTreeMap<String, PackageTestNode>,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub raw_events: usize,
}

impl TestTree {
    /// Parses newline-delimited `go test -json` events into a hierarchical tree.
    pub fn from_go_test_json(ndjson: &str) -> Self {
        let mut tree = Self::default();

        for line in ndjson.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            let Ok(ev) = parse_json(trimmed) else {
                continue;
            };
            tree.raw_events += 1;

            let action = ev.get("Action").and_then(|v| v.as_str()).unwrap_or("");
            let package = ev
                .get("Package")
                .and_then(|v| v.as_str())
                .unwrap_or("<unknown>")
                .to_string();
            let test_name = ev.get("Test").and_then(|v| v.as_str());
            let elapsed = ev.get("Elapsed").and_then(|v| v.as_f64());
            let output = ev.get("Output").and_then(|v| v.as_str());

            let pkg_node =
                tree.packages
                    .entry(package.clone())
                    .or_insert_with(|| PackageTestNode {
                        package,
                        status: TestStatus::Running,
                        elapsed_secs: None,
                        tests: BTreeMap::new(),
                        output: Vec::new(),
                    });

            match test_name {
                None => {
                    if let Some(out) = output {
                        pkg_node.output.push(out.to_string());
                    }
                    match action {
                        "pass" => {
                            pkg_node.status = TestStatus::Pass;
                            pkg_node.elapsed_secs = elapsed;
                        }
                        "fail" => {
                            pkg_node.status = TestStatus::Fail;
                            pkg_node.elapsed_secs = elapsed;
                        }
                        "skip" => {
                            pkg_node.status = TestStatus::Skip;
                            pkg_node.elapsed_secs = elapsed;
                        }
                        _ => {}
                    }
                }
                Some(full_test) => {
                    let node = get_or_insert_test_node(&mut pkg_node.tests, full_test);
                    if let Some(out) = output {
                        node.output.push(out.to_string());
                    }
                    match action {
                        "run" => node.status = TestStatus::Running,
                        "pass" => {
                            node.status = TestStatus::Pass;
                            node.elapsed_secs = elapsed;
                        }
                        "fail" => {
                            node.status = TestStatus::Fail;
                            node.elapsed_secs = elapsed;
                        }
                        "skip" => {
                            node.status = TestStatus::Skip;
                            node.elapsed_secs = elapsed;
                        }
                        _ => {}
                    }
                }
            }
        }

        tree.recompute_counts();
        tree
    }

    /// Synthesizes a `go test -run` regex matching ONLY failed leaf tests/subtests
    /// ("Rerun Failed Tests").
    pub fn rerun_failed_filter(&self) -> Option<String> {
        let mut failed_paths = Vec::new();
        for pkg in self.packages.values() {
            for t in pkg.tests.values() {
                t.collect_failed_leaves(&mut failed_paths);
            }
        }
        if failed_paths.is_empty() {
            return None;
        }
        // `go test -run` splits the pattern at unbracketed `/` into one regex per subtest
        // level, so `^A$/^x$|^B$` would become levels `^A$` and `^x$|^B$` and never run
        // `TestB`. Build one alternation per level instead. This can also match other
        // combinations of the same names (e.g. `A/y`), which is harmless: every failed test
        // is rerun.
        let mut levels: Vec<std::collections::BTreeSet<String>> = Vec::new();
        for full in failed_paths {
            for (depth, seg) in full.split('/').enumerate() {
                if levels.len() <= depth {
                    levels.push(Default::default());
                }
                levels[depth].insert(escape_go_regex(seg));
            }
        }
        Some(
            levels
                .into_iter()
                .map(|alts| {
                    let alts: Vec<String> = alts.into_iter().collect();
                    if alts.len() == 1 {
                        format!("^{}$", alts[0])
                    } else {
                        format!("^({})$", alts.join("|"))
                    }
                })
                .collect::<Vec<_>>()
                .join("/"),
        )
    }

    fn recompute_counts(&mut self) {
        self.passed = 0;
        self.failed = 0;
        self.skipped = 0;
        for pkg in self.packages.values() {
            for t in pkg.tests.values() {
                count_nodes(t, &mut self.passed, &mut self.failed, &mut self.skipped);
            }
        }
    }
}

fn get_or_insert_test_node<'a>(
    roots: &'a mut BTreeMap<String, TestCaseNode>,
    full_test: &str,
) -> &'a mut TestCaseNode {
    let mut parts = full_test.split('/');
    let top = parts.next().unwrap_or(full_test);
    let mut current = roots
        .entry(top.to_string())
        .or_insert_with(|| TestCaseNode::new(top.to_string(), top.to_string()));

    let mut prefix = top.to_string();
    for seg in parts {
        prefix.push('/');
        prefix.push_str(seg);
        current = current
            .children
            .entry(seg.to_string())
            .or_insert_with(|| TestCaseNode::new(seg.to_string(), prefix.clone()));
    }
    current
}

fn count_nodes(node: &TestCaseNode, passed: &mut usize, failed: &mut usize, skipped: &mut usize) {
    if node.children.is_empty() {
        match node.status {
            TestStatus::Pass => *passed += 1,
            TestStatus::Fail => *failed += 1,
            TestStatus::Skip => *skipped += 1,
            TestStatus::Running => {}
        }
    } else {
        for child in node.children.values() {
            count_nodes(child, passed, failed, skipped);
        }
    }
}

/// Executes Go tests via `go test -json` and parses results into a [`TestTree`].
pub struct GoTestRunner {
    pub go_binary: String,
    pub isolated_cache: bool,
}

impl Default for GoTestRunner {
    fn default() -> Self {
        Self {
            go_binary: "go".to_string(),
            // Use the user's GOCACHE/GOMODCACHE: an empty per-run cache means cold builds and
            // re-downloading modules (which fails offline) on every gutter run.
            isolated_cache: false,
        }
    }
}

/// Full result of invoking `go test -json`.
#[derive(Debug, Clone)]
pub struct TestRunOutput {
    pub exit_code: i32,
    pub command: Vec<String>,
    pub tree: TestTree,
    pub stderr: String,
}

impl GoTestRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs a gutter `RunLineMarker` (test, table-driven subtest, or benchmark).
    pub fn run_marker(
        &self,
        workspace_root: &Path,
        marker: &RunLineMarker,
    ) -> io::Result<TestRunOutput> {
        let mut args = vec![
            "test".to_string(),
            "-json".to_string(),
            "-count=1".to_string(),
        ];
        match marker.kind {
            RunMarkerKind::GoTest | RunMarkerKind::GoSubtest | RunMarkerKind::GoExample => {
                if let Some(ref filter) = marker.test_filter {
                    args.push("-run".to_string());
                    args.push(filter.clone());
                }
            }
            RunMarkerKind::GoBenchmark => {
                args.push("-run".to_string());
                args.push("^$".to_string());
                if let Some(ref filter) = marker.test_filter {
                    args.push("-bench".to_string());
                    args.push(filter.clone());
                }
            }
            RunMarkerKind::GoFuzz => {
                if let Some(ref filter) = marker.test_filter {
                    args.push("-run".to_string());
                    args.push(filter.clone());
                }
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("RunMarkerKind::{other:?} is not a Go test target"),
                ));
            }
        }
        args.push(marker.package_dir.clone());
        self.run_raw(workspace_root, &args)
    }

    /// Runs all tests in `package_pattern` (e.g. `"./..."`) with optional `-run` regex.
    pub fn run_package(
        &self,
        workspace_root: &Path,
        package_pattern: &str,
        run_filter: Option<&str>,
    ) -> io::Result<TestRunOutput> {
        let mut args = vec![
            "test".to_string(),
            "-json".to_string(),
            "-count=1".to_string(),
        ];
        if let Some(f) = run_filter {
            args.push("-run".to_string());
            args.push(f.to_string());
        }
        args.push(package_pattern.to_string());
        self.run_raw(workspace_root, &args)
    }

    fn run_raw(&self, workspace_root: &Path, args: &[String]) -> io::Result<TestRunOutput> {
        let mut cmd = Command::new(&self.go_binary);
        cmd.args(args).current_dir(workspace_root);

        if self.isolated_cache {
            let tmp_base = std::env::temp_dir().join("glcode-go-test-cache");
            let gocache = tmp_base.join("go-build");
            let gomod = tmp_base.join("gomod");
            let _ = fs::create_dir_all(&gocache);
            let _ = fs::create_dir_all(&gomod);
            cmd.env("GOCACHE", &gocache).env("GOMODCACHE", &gomod);
        }

        let output = cmd.output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let tree = TestTree::from_go_test_json(&stdout);

        let mut full_cmd = Vec::with_capacity(args.len() + 1);
        full_cmd.push(self.go_binary.clone());
        full_cmd.extend(args.iter().cloned());

        Ok(TestRunOutput {
            exit_code: output.status.code().unwrap_or(-1),
            command: full_cmd,
            tree,
            stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_hierarchy_and_computes_rerun_failed_filter() {
        let sample = r#"
{"Action":"run","Package":"example.com/app/auth","Test":"TestAuth"}
{"Action":"run","Package":"example.com/app/auth","Test":"TestAuth/valid_user"}
{"Action":"pass","Package":"example.com/app/auth","Test":"TestAuth/valid_user","Elapsed":0.01}
{"Action":"run","Package":"example.com/app/auth","Test":"TestAuth/expired_token"}
{"Action":"output","Package":"example.com/app/auth","Test":"TestAuth/expired_token","Output":"    auth_test.go:42: token did not expire\n"}
{"Action":"fail","Package":"example.com/app/auth","Test":"TestAuth/expired_token","Elapsed":0.02}
{"Action":"fail","Package":"example.com/app/auth","Test":"TestAuth","Elapsed":0.03}
{"Action":"fail","Package":"example.com/app/auth","Elapsed":0.04}
"#;
        let tree = TestTree::from_go_test_json(sample);
        assert_eq!(tree.passed, 1);
        assert_eq!(tree.failed, 1);
        assert_eq!(tree.skipped, 0);

        let pkg = &tree.packages["example.com/app/auth"];
        let test = &pkg.tests["TestAuth"];
        assert_eq!(test.children.len(), 2);
        assert_eq!(test.children["valid_user"].status, TestStatus::Pass);
        assert_eq!(test.children["expired_token"].status, TestStatus::Fail);

        assert_eq!(
            tree.rerun_failed_filter().as_deref(),
            Some("^TestAuth$/^expired_token$")
        );
    }
}
