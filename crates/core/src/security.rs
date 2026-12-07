//! Secret masking, performance monitor, crash report scrubbing, and update channels.

use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;

use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Masks known secret tokens (GitLab/GitHub/OpenAI-style keys, AWS keys, Bearer/Basic auth,
/// URL credentials, `password=`/`"token": "..."` assignments, PEM private keys) in logs and
/// terminal output.
pub fn mask_secrets(input: &str) -> String {
    // (pattern, replacement): `${1}`/`${3}` keep the non-secret prefix/suffix.
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let res = PATTERNS.get_or_init(|| {
        let r = |p: &str| Regex::new(p).unwrap();
        vec![
            // Token prefixes must start a word: `risk-assessment` is not an `sk-` key.
            (r(r"\bglpat-[A-Za-z0-9_\-]{8,}"), "***REDACTED***"),
            (r(r"\bgh[pousr]_[A-Za-z0-9]{12,}"), "***REDACTED***"),
            (r(r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_\-]{16,}"), "***REDACTED***"),
            (r(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"), "***REDACTED***"),
            (r(r"(?i)\b(Bearer\s+)[A-Za-z0-9._~+/\-]{10,}=*"), "${1}***REDACTED***"),
            (r(r"(?i)\b(Basic\s+)[A-Za-z0-9+/]{8,}=*"), "${1}***REDACTED***"),
            // scheme://user:password@host
            (r(r"([a-zA-Z][a-zA-Z0-9+.\-]*://[^\s:/@]+:)([^\s@/]+)(@)"), "${1}***REDACTED***${3}"),
            // password=..., "token": "...", api_key: '...', PRIVATE-TOKEN: ...
            (
                r(r#"(?i)((?:password|passwd|pwd|secret|token|api[_-]?key|access[_-]?key|private-token|client[_-]?secret)["']?\s*[=:]\s*["']?)([^\s'"&;,]{3,})"#),
                "${1}***REDACTED***",
            ),
            (
                r(r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----"),
                "***REDACTED***",
            ),
        ]
    });

    let mut out = input.to_string();
    for (re, replacement) in res {
        out = re.replace_all(&out, *replacement).into_owned();
    }
    out
}

/// Built-in IDE performance monitor.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PerfMonitor {
    frame_times_ms: VecDeque<f64>,
    pub slow_lsp_requests: Vec<SlowLspRecord>,
    pub subsystem_memory_kb: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlowLspRecord {
    pub server: String,
    pub method: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FrameStats {
    pub samples: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
}

impl PerfMonitor {
    pub fn record_frame_ms(&mut self, ms: f64) {
        if self.frame_times_ms.len() >= 300 {
            self.frame_times_ms.pop_front();
        }
        self.frame_times_ms.push_back(ms);
    }

    pub fn record_lsp_latency(&mut self, server: &str, method: &str, elapsed_ms: u64) {
        if elapsed_ms >= 100 {
            self.slow_lsp_requests.push(SlowLspRecord {
                server: server.into(),
                method: method.into(),
                elapsed_ms,
            });
            if self.slow_lsp_requests.len() > 100 {
                self.slow_lsp_requests.remove(0);
            }
        }
    }

    pub fn set_subsystem_memory_kb(&mut self, name: &str, kb: u64) {
        self.subsystem_memory_kb.insert(name.to_string(), kb);
    }

    pub fn frame_stats(&self) -> FrameStats {
        if self.frame_times_ms.is_empty() {
            return FrameStats {
                samples: 0,
                p50_ms: 0.0,
                p95_ms: 0.0,
                p99_ms: 0.0,
            };
        }
        let mut sorted: Vec<f64> = self.frame_times_ms.iter().copied().collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let idx = |pct: usize| ((sorted.len().saturating_sub(1)) * pct) / 100;
        FrameStats {
            samples: sorted.len(),
            p50_ms: sorted[idx(50)],
            p95_ms: sorted[idx(95)],
            p99_ms: sorted[idx(99)],
        }
    }
}

/// Snapshot of the current IDE process's OS memory footprint (in KiB).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessMemoryInfo {
    /// Resident Set Size (`VmRSS` on Linux) in KiB.
    pub rss_kb: u64,
    /// Peak Resident Set Size (`VmHWM` on Linux) in KiB.
    pub peak_rss_kb: u64,
    /// Virtual memory size (`VmSize` on Linux) in KiB.
    pub virtual_kb: u64,
}

/// Reads the current process memory footprint from the OS (`/proc/self/status` on Linux).
pub fn current_process_memory() -> Option<ProcessMemoryInfo> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/proc/self/status").ok()?;
        let mut info = ProcessMemoryInfo::default();
        for line in raw.lines() {
            let parse_kb = |val: &str| -> u64 {
                val.split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0)
            };
            if let Some(v) = line.strip_prefix("VmRSS:") {
                info.rss_kb = parse_kb(v);
            } else if let Some(v) = line.strip_prefix("VmHWM:") {
                info.peak_rss_kb = parse_kb(v);
            } else if let Some(v) = line.strip_prefix("VmSize:") {
                info.virtual_kb = parse_kb(v);
            }
        }
        (info.rss_kb > 0 || info.virtual_kb > 0).then_some(info)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Formats a KiB memory value into a concise human-readable string (e.g. `"68.4 MB"` or `"1.12 GB"`).
pub fn format_memory_kb(kb: u64) -> String {
    let mb = kb as f64 / 1024.0;
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else if mb >= 100.0 {
        format!("{:.0} MB", mb)
    } else {
        format!("{:.1} MB", mb)
    }
}

/// Formats an elapsed duration in milliseconds into a concise label (`"142 ms"` or `"1.35 s"`).
pub fn format_duration_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.2} s", ms / 1000.0)
    } else {
        format!("{:.0} ms", ms.max(0.0))
    }
}

/// Opt-in local crash report scrubbed of all secrets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalCrashReport {
    pub timestamp_utc: String,
    pub app_version: String,
    pub os: String,
    pub arch: String,
    pub panic_message: String,
    pub recent_logs: Vec<String>,
    pub user_approved_upload: bool,
}

impl LocalCrashReport {
    pub fn create(app_version: &str, panic_msg: &str, logs: &[String]) -> Self {
        Self {
            timestamp_utc: Utc::now().to_rfc3339(),
            app_version: app_version.to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            panic_message: mask_secrets(panic_msg),
            recent_logs: logs.iter().map(|l| mask_secrets(l)).collect(),
            user_approved_upload: false,
        }
    }
}

/// Auto-update channel and SHA-256 delta/artifact verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateChannel {
    Stable,
    Beta,
    Nightly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseArtifact {
    pub version: String,
    pub channel: UpdateChannel,
    pub url: String,
    pub sha256_hex: String,
    pub is_delta: bool,
}

impl ReleaseArtifact {
    pub fn verify_bytes(&self, payload: &[u8]) -> Result<(), String> {
        if !self.url.starts_with("https://") {
            return Err("update artifact URL must use HTTPS".into());
        }
        let actual = hex::encode(Sha256::digest(payload));
        if actual.eq_ignore_ascii_case(&self.sha256_hex) {
            Ok(())
        } else {
            Err(format!(
                "SHA-256 mismatch: expected {}, got {actual}",
                self.sha256_hex
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_secrets() {
        let raw = "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload token=glpat-abcdef123456 password=supersecret";
        let masked = mask_secrets(raw);
        assert!(!masked.contains("eyJhbGci"));
        assert!(!masked.contains("glpat-abcdef123456"));
        assert!(!masked.contains("supersecret"));
    }

    #[test]
    fn verifies_https_and_sha256_on_updates_and_tracks_frame_perf() {
        let data = b"glcode-update-binary";
        let hash = hex::encode(Sha256::digest(data));
        let ok_art = ReleaseArtifact {
            version: "1.0.0".into(),
            channel: UpdateChannel::Stable,
            url: "https://releases.glcode.dev/1.0.0.tar.gz".into(),
            sha256_hex: hash.clone(),
            is_delta: true,
        };
        assert!(ok_art.verify_bytes(data).is_ok());
        assert!(ok_art.verify_bytes(b"tampered").is_err());

        let mut perf = PerfMonitor::default();
        for v in [4.0, 6.0, 8.0, 10.0, 14.0] {
            perf.record_frame_ms(v);
        }
        let st = perf.frame_stats();
        assert_eq!(st.samples, 5);
        assert!(st.p99_ms <= 16.0);

        assert_eq!(format_memory_kb(65_536), "64.0 MB");
        assert_eq!(format_memory_kb(1_572_864), "1.50 GB");
        assert_eq!(format_duration_ms(345.0), "345 ms");
        assert_eq!(format_duration_ms(1450.0), "1.45 s");
        #[cfg(target_os = "linux")]
        {
            let mem = current_process_memory().expect("linux /proc/self/status");
            assert!(mem.rss_kb > 0);
        }
    }

    #[test]
    fn masks_common_secret_formats_without_mangling_text() {
        let cases = [
            ("{\"token\": \"abcd1234\"}", "abcd1234"),
            (
                "Authorization: Basic dXNlcjpwYXNzd29yZA==",
                "dXNlcjpwYXNzd29yZA",
            ),
            ("postgres://app:hunter2@db:5432/x", "hunter2"),
            ("DB_PASSWORD=abc", "=abc"),
            ("PRIVATE-TOKEN: glpat-xxxxxxxxxxxx", "glpat-x"),
        ];
        for (input, secret) in cases {
            let masked = mask_secrets(input);
            assert!(!masked.contains(secret), "{input} -> {masked}");
        }
        assert_eq!(
            mask_secrets("risk-assessment-module ok"),
            "risk-assessment-module ok"
        );
        assert_eq!(mask_secrets("ask-for-review"), "ask-for-review");
    }
}
