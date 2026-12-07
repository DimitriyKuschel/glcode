//! Polyglot test output parsers unifying `cargo test`, `pytest`, `jest/vitest`,
//! and `phpunit` into GLCode's hierarchical `TestTree`.

use regex::Regex;

use crate::test_runner::{PackageTestNode, TestCaseNode, TestStatus, TestTree};

/// Parses `cargo test` stdout into `TestTree`.
pub fn parse_cargo_test_output(crate_name: &str, stdout: &str) -> TestTree {
    let re = Regex::new(r"^test\s+([^\s]+)\s+\.\.\.\s+(ok|FAILED|ignored)").unwrap();
    let mut tree = TestTree::default();
    let pkg = tree
        .packages
        .entry(crate_name.to_string())
        .or_insert_with(|| PackageTestNode {
            package: crate_name.to_string(),
            status: TestStatus::Running,
            elapsed_secs: None,
            output: Vec::new(),
            tests: Default::default(),
        });

    for line in stdout.lines() {
        if let Some(cap) = re.captures(line.trim()) {
            let name = cap[1].to_string();
            let status = match &cap[2] {
                "ok" => {
                    tree.passed += 1;
                    TestStatus::Pass
                }
                "FAILED" => {
                    tree.failed += 1;
                    TestStatus::Fail
                }
                _ => {
                    tree.skipped += 1;
                    TestStatus::Skip
                }
            };
            tree.raw_events += 1;
            pkg.tests.insert(
                name.clone(),
                TestCaseNode {
                    name: name.clone(),
                    full_name: name,
                    status,
                    elapsed_secs: None,
                    output: Vec::new(),
                    children: Default::default(),
                },
            );
        }
    }
    pkg.status = if tree.failed > 0 {
        TestStatus::Fail
    } else {
        TestStatus::Pass
    };
    tree
}

/// Parses `pytest -v` output (`tests/test_auth.py::test_login PASSED`) into `TestTree`.
pub fn parse_pytest_output(stdout: &str) -> TestTree {
    let re = Regex::new(r"^([^\s:]+)::([^\s]+)\s+(PASSED|FAILED|SKIPPED|ERROR)").unwrap();
    let mut tree = TestTree::default();
    for line in stdout.lines() {
        if let Some(cap) = re.captures(line.trim()) {
            let file = cap[1].to_string();
            let test_name = cap[2].to_string();
            let status = match &cap[3] {
                "PASSED" => {
                    tree.passed += 1;
                    TestStatus::Pass
                }
                "SKIPPED" => {
                    tree.skipped += 1;
                    TestStatus::Skip
                }
                _ => {
                    tree.failed += 1;
                    TestStatus::Fail
                }
            };
            tree.raw_events += 1;
            let pkg = tree
                .packages
                .entry(file.clone())
                .or_insert_with(|| PackageTestNode {
                    package: file,
                    status: TestStatus::Pass,
                    elapsed_secs: None,
                    output: Vec::new(),
                    tests: Default::default(),
                });
            if status == TestStatus::Fail {
                pkg.status = TestStatus::Fail;
            }
            pkg.tests.insert(
                test_name.clone(),
                TestCaseNode {
                    name: test_name.clone(),
                    full_name: test_name,
                    status,
                    elapsed_secs: None,
                    output: Vec::new(),
                    children: Default::default(),
                },
            );
        }
    }
    tree
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cargo_and_pytest_trees() {
        let cargo_out = "running 3 tests\ntest rope::tests::insert ... ok\ntest rope::tests::fail_case ... FAILED\ntest rope::tests::slow ... ignored\n";
        let ct = parse_cargo_test_output("glcode-editor", cargo_out);
        assert_eq!(ct.passed, 1);
        assert_eq!(ct.failed, 1);
        assert_eq!(ct.skipped, 1);

        let py_out = "tests/test_api.py::test_ok PASSED\ntests/test_api.py::test_bad FAILED\n";
        let pt = parse_pytest_output(py_out);
        assert_eq!(pt.passed, 1);
        assert_eq!(pt.failed, 1);
    }
}
