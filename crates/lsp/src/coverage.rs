//! LCOV and Cobertura code coverage parsers for editor gutter coverage bars.

use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct FileCoverage {
    pub rel_path: String,
    /// 1-based line -> execution hit count (`0` = uncovered, `> 0` = covered).
    pub line_hits: BTreeMap<u32, u64>,
}

impl FileCoverage {
    pub fn covered_lines(&self) -> usize {
        self.line_hits.values().filter(|&&h| h > 0).count()
    }

    pub fn total_instrumented_lines(&self) -> usize {
        self.line_hits.len()
    }

    pub fn coverage_percent(&self) -> f64 {
        if self.line_hits.is_empty() {
            100.0
        } else {
            (self.covered_lines() as f64 / self.line_hits.len() as f64) * 100.0
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CoverageReport {
    pub files: BTreeMap<String, FileCoverage>,
}

impl CoverageReport {
    pub fn hits_for_line(&self, rel_path: &str, line_1based: u32) -> Option<u64> {
        self.files
            .get(rel_path)
            .and_then(|fc| fc.line_hits.get(&line_1based).copied())
    }

    pub fn total_percent(&self) -> f64 {
        let total: usize = self
            .files
            .values()
            .map(|f| f.total_instrumented_lines())
            .sum();
        if total == 0 {
            return 100.0;
        }
        let covered: usize = self.files.values().map(|f| f.covered_lines()).sum();
        (covered as f64 / total as f64) * 100.0
    }
}

/// Parses standard LCOV (`lcov.info`) format.
pub fn parse_lcov(content: &str) -> CoverageReport {
    let mut report = CoverageReport::default();
    let mut current_file: Option<String> = None;

    for raw in content.lines() {
        let line = raw.trim();
        if let Some(sf) = line.strip_prefix("SF:") {
            let rel = sf.trim().replace('\\', "/");
            report
                .files
                .entry(rel.clone())
                .or_insert_with(|| FileCoverage {
                    rel_path: rel.clone(),
                    line_hits: BTreeMap::new(),
                });
            current_file = Some(rel);
        } else if let Some(da) = line.strip_prefix("DA:") {
            if let Some(ref f) = current_file {
                let mut parts = da.split(',');
                if let (Some(ln_s), Some(hits_s)) = (parts.next(), parts.next()) {
                    if let (Ok(ln), Ok(hits)) =
                        (ln_s.trim().parse::<u32>(), hits_s.trim().parse::<u64>())
                    {
                        if let Some(fc) = report.files.get_mut(f) {
                            *fc.line_hits.entry(ln).or_insert(0) += hits;
                        }
                    }
                }
            }
        } else if line == "end_of_record" {
            current_file = None;
        }
    }

    report
}

/// Parses Cobertura XML coverage format.
pub fn parse_cobertura_xml(xml: &str) -> CoverageReport {
    let re_class = Regex::new(r#"(?s)<class\b[^>]*filename="([^"]+)"[^>]*>(.*?)</class>"#).unwrap();
    let re_line = Regex::new(r#"<line\b[^>]*number="(\d+)"[^>]*hits="(\d+)""#).unwrap();

    let mut report = CoverageReport::default();
    for cap in re_class.captures_iter(xml) {
        let rel = cap[1].replace('\\', "/");
        let body = &cap[2];
        let entry = report
            .files
            .entry(rel.clone())
            .or_insert_with(|| FileCoverage {
                rel_path: rel,
                line_hits: BTreeMap::new(),
            });
        for lcap in re_line.captures_iter(body) {
            if let (Ok(ln), Ok(hits)) = (lcap[1].parse::<u32>(), lcap[2].parse::<u64>()) {
                *entry.line_hits.entry(ln).or_insert(0) += hits;
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lcov_and_cobertura_coverage() {
        let lcov = "SF:internal/auth/service.go\nDA:10,3\nDA:11,0\nDA:12,1\nend_of_record\n";
        let rep = parse_lcov(lcov);
        assert_eq!(rep.hits_for_line("internal/auth/service.go", 10), Some(3));
        assert_eq!(rep.hits_for_line("internal/auth/service.go", 11), Some(0));
        assert!((rep.total_percent() - 66.666).abs() < 0.1);

        let cob = r#"<coverage><packages><package><classes>
            <class filename="src/app.py"><lines>
                <line number="5" hits="4"/><line number="6" hits="0"/>
            </lines></class>
        </classes></package></packages></coverage>"#;
        let rep2 = parse_cobertura_xml(cob);
        assert_eq!(rep2.hits_for_line("src/app.py", 5), Some(4));
        assert_eq!(rep2.total_percent(), 50.0);
    }
}
