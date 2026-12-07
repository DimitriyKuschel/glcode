//! Unified Profiler model: Flame Graph, Call Tree, hot-line gutter weights,
//! snapshot comparison, and folded-stack / V8 CPU profile parsers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlameNode {
    pub name: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub self_samples: u64,
    pub total_samples: u64,
    pub children: Vec<FlameNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileSnapshot {
    pub source: String, // "pprof" | "samply" | "py-spy" | "v8" | "xdebug" | "jfr"
    pub total_samples: u64,
    pub root: FlameNode,
    /// Hot-line heat map: `(rel_path, line) -> sample_count` for editor gutter highlights.
    pub hot_lines: BTreeMap<String, BTreeMap<u32, u64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileDiffEntry {
    pub symbol: String,
    pub before_samples: u64,
    pub after_samples: u64,
    pub delta_samples: i64,
    pub delta_percent: f64,
}

/// Parses folded stack format (`main;auth::verify(auth.go:42) 120`) produced by perf/samply/pprof/py-spy.
pub fn parse_folded_stacks(source: &str, text: &str) -> ProfileSnapshot {
    let mut root = FlameNode {
        name: "root".into(),
        file: None,
        line: None,
        self_samples: 0,
        total_samples: 0,
        children: Vec::new(),
    };
    let mut hot_lines: BTreeMap<String, BTreeMap<u32, u64>> = BTreeMap::new();
    let mut total = 0u64;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((stack_str, count_str)) = line.rsplit_once(' ') else {
            continue;
        };
        let Ok(samples) = count_str.trim().parse::<u64>() else {
            continue;
        };
        total += samples;
        root.total_samples += samples;

        let frames: Vec<&str> = stack_str.split(';').filter(|s| !s.is_empty()).collect();
        insert_stack(&mut root, &frames, samples, &mut hot_lines);
    }

    ProfileSnapshot {
        source: source.to_string(),
        total_samples: total,
        root,
        hot_lines,
    }
}

fn insert_stack(
    node: &mut FlameNode,
    frames: &[&str],
    samples: u64,
    hot_lines: &mut BTreeMap<String, BTreeMap<u32, u64>>,
) {
    if frames.is_empty() {
        node.self_samples += samples;
        return;
    }
    let (name, file, line_no) = parse_frame_label(frames[0]);
    if let (Some(ref f), Some(ln)) = (&file, line_no) {
        *hot_lines
            .entry(f.clone())
            .or_default()
            .entry(ln)
            .or_insert(0) += samples;
    }
    let pos = node.children.iter().position(|c| c.name == name);
    let child = if let Some(idx) = pos {
        &mut node.children[idx]
    } else {
        node.children.push(FlameNode {
            name,
            file,
            line: line_no,
            self_samples: 0,
            total_samples: 0,
            children: Vec::new(),
        });
        node.children.last_mut().unwrap()
    };
    child.total_samples += samples;
    insert_stack(child, &frames[1..], samples, hot_lines);
}

fn parse_frame_label(frame: &str) -> (String, Option<String>, Option<u32>) {
    if let Some(open) = frame.rfind('(') {
        if let Some(close) = frame.rfind(')') {
            if close > open {
                let loc = &frame[open + 1..close];
                if let Some((file, ln)) = loc.rsplit_once(':') {
                    if let Ok(line_no) = ln.parse::<u32>() {
                        return (
                            frame[..open].trim().to_string(),
                            Some(file.to_string()),
                            Some(line_no),
                        );
                    }
                }
            }
        }
    }
    (frame.to_string(), None, None)
}

/// Compares two profile snapshots to detect performance regressions per symbol.
pub fn diff_profiles(before: &ProfileSnapshot, after: &ProfileSnapshot) -> Vec<ProfileDiffEntry> {
    let mut map_a = BTreeMap::new();
    let mut map_b = BTreeMap::new();
    collect_totals(&before.root, &mut map_a);
    collect_totals(&after.root, &mut map_b);

    let mut keys: Vec<String> = map_a.keys().chain(map_b.keys()).cloned().collect();
    keys.sort();
    keys.dedup();

    let mut diffs = Vec::new();
    for sym in keys {
        if sym == "root" {
            continue;
        }
        let a = *map_a.get(&sym).unwrap_or(&0);
        let b = *map_b.get(&sym).unwrap_or(&0);
        let delta = b as i64 - a as i64;
        let pct = if a == 0 {
            if b == 0 {
                0.0
            } else {
                100.0
            }
        } else {
            (delta as f64 / a as f64) * 100.0
        };
        diffs.push(ProfileDiffEntry {
            symbol: sym,
            before_samples: a,
            after_samples: b,
            delta_samples: delta,
            delta_percent: pct,
        });
    }
    diffs.sort_by_key(|d| std::cmp::Reverse(d.delta_samples.abs()));
    diffs
}

fn collect_totals(node: &FlameNode, out: &mut BTreeMap<String, u64>) {
    *out.entry(node.name.clone()).or_insert(0) += node.total_samples;
    for ch in &node.children {
        collect_totals(ch, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_flamegraph_hot_lines_and_snapshot_diff() {
        let before = parse_folded_stacks(
            "pprof",
            "main(cmd/main.go:10);IssueToken(internal/auth/service.go:42) 100\nmain(cmd/main.go:10);Verify(internal/auth/service.go:65) 50\n",
        );
        let after = parse_folded_stacks(
            "pprof",
            "main(cmd/main.go:10);IssueToken(internal/auth/service.go:42) 180\nmain(cmd/main.go:10);Verify(internal/auth/service.go:65) 40\n",
        );
        assert_eq!(before.total_samples, 150);
        assert_eq!(before.hot_lines["internal/auth/service.go"][&42], 100);
        let diff = diff_profiles(&before, &after);
        let issue = diff.iter().find(|d| d.symbol == "IssueToken").unwrap();
        assert_eq!(issue.delta_samples, 80);
    }
}
