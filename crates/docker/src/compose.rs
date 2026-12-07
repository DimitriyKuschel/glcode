//! Pure-Rust `compose.yaml` / `docker-compose.yml` parser, host volume
//! exclusion extractor for `glcode-index`, and gutter
//! Run Line Markers for Compose services.

use crate::error::DockerResult;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Parsed volume mount entry from a Compose service (short or long syntax).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeMount {
    /// Host path (bind mount) or named volume identifier.
    pub host_path: String,
    /// Target mount path inside the container.
    pub container_path: String,
    /// Whether the mount is read-only (`:ro` or `read_only: true`).
    pub read_only: bool,
    /// `true` for host bind mounts (`./...`, `../...`, `/...`, `type: bind`),
    /// `false` for Docker named volumes (`pgdata:/var/lib/postgresql/data`).
    pub is_bind_mount: bool,
}

/// Parsed port mapping entry (short or long Compose syntax).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortMapping {
    pub host_ip: Option<String>,
    pub host_port: Option<String>,
    pub container_port: String,
    pub protocol: String,
    pub raw: String,
}

/// Build configuration for a Compose service (`build: ./dir` or mapping).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildConfig {
    pub context: String,
    pub dockerfile: Option<String>,
    pub target: Option<String>,
    pub args: BTreeMap<String, String>,
}

/// Service definition parsed from `compose.yaml` / `docker-compose.yml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeService {
    pub name: String,
    pub image: Option<String>,
    pub build: Option<BuildConfig>,
    pub ports: Vec<PortMapping>,
    pub volumes: Vec<VolumeMount>,
    pub environment: BTreeMap<String, Option<String>>,
    pub depends_on: Vec<String>,
    pub command: Option<String>,
    pub working_dir: Option<String>,
    /// 1-based line number of this service declaration for editor gutter markers.
    pub line: u32,
}

/// Parsed Docker Compose project file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeProject {
    pub name: Option<String>,
    pub version: Option<String>,
    pub services: Vec<ComposeService>,
    pub named_volumes: Vec<String>,
    pub networks: Vec<String>,
}

impl ComposeProject {
    pub fn service(&self, name: &str) -> Option<&ComposeService> {
        self.services.iter().find(|s| s.name == name)
    }
}

/// Kind of gutter action for a Compose service line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ComposeRunMarkerKind {
    Up,
    Logs,
}

impl ComposeRunMarkerKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Up => "compose-up",
            Self::Logs => "compose-logs",
        }
    }
}

/// Gutter Run Line Marker anchored to a Compose service definition line
///.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeRunMarker {
    pub id: String,
    pub rel_path: String,
    pub service: String,
    pub line: u32,
    pub kind: ComposeRunMarkerKind,
    pub display_name: String,
    pub command: Vec<String>,
}

/// Discovers standard Docker Compose files in `root`.
pub fn discover_compose_files(root: &Path) -> Vec<PathBuf> {
    const CANDIDATES: &[&str] = &[
        "compose.yaml",
        "compose.yml",
        "docker-compose.yaml",
        "docker-compose.yml",
    ];
    CANDIDATES
        .iter()
        .map(|name| root.join(name))
        .filter(|p| p.is_file())
        .collect()
}

/// Reads and parses a Compose file from disk.
pub fn parse_compose_file(path: &Path) -> DockerResult<ComposeProject> {
    let content = fs::read_to_string(path)?;
    parse_compose_yaml(&content)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopSection {
    None,
    Services,
    Volumes,
    Networks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceField {
    None,
    Build,
    BuildArgs,
    Ports,
    Volumes,
    Environment,
    DependsOn,
}

/// Pure-Rust parser for `compose.yaml` and `docker-compose.yml`.
///
/// Supports both list and map forms for `environment`, `ports`, `volumes`,
/// `depends_on`, and `build` (including long-form `volumes:` and `ports:` maps).
pub fn parse_compose_yaml(content: &str) -> DockerResult<ComposeProject> {
    let mut project = ComposeProject::default();
    let mut top = TopSection::None;
    let mut top_item_indent: Option<usize> = None;
    let mut service_indent: Option<usize> = None;
    let mut current_svc: Option<ComposeService> = None;
    let mut field = ServiceField::None;
    let mut field_indent: usize = 0;
    let mut build_indent: usize = 0;

    // Temporary accumulators for long-syntax YAML list-of-maps items.
    let mut pending_long_volume: Option<BTreeMap<String, String>> = None;
    let mut pending_long_port: Option<BTreeMap<String, String>> = None;
    let mut long_item_indent: usize = 0;

    let flush_long_items =
        |svc: &mut Option<ComposeService>,
         vol: &mut Option<BTreeMap<String, String>>,
         port: &mut Option<BTreeMap<String, String>>| {
            if let Some(s) = svc.as_mut() {
                if let Some(map) = vol.take() {
                    if let Some(vm) = volume_from_map(&map) {
                        s.volumes.push(vm);
                    }
                }
                if let Some(map) = port.take() {
                    if let Some(pm) = port_from_map(&map) {
                        s.ports.push(pm);
                    }
                }
            } else {
                *vol = None;
                *port = None;
            }
        };

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let without_comment = strip_yaml_comment(raw_line);
        let trimmed = without_comment.trim();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
            continue;
        }
        let indent = leading_spaces(raw_line);

        // Top-level keys (indent == 0).
        if indent == 0 {
            flush_long_items(
                &mut current_svc,
                &mut pending_long_volume,
                &mut pending_long_port,
            );
            if let Some(svc) = current_svc.take() {
                project.services.push(svc);
            }
            service_indent = None;
            top_item_indent = None;
            field = ServiceField::None;

            if let Some((key, val)) = split_yaml_kv(trimmed) {
                match key {
                    "name" => {
                        let v = unquote(val);
                        if !v.is_empty() {
                            project.name = Some(v);
                        }
                        top = TopSection::None;
                    }
                    "version" => {
                        let v = unquote(val);
                        if !v.is_empty() {
                            project.version = Some(v);
                        }
                        top = TopSection::None;
                    }
                    "services" => top = TopSection::Services,
                    "volumes" => top = TopSection::Volumes,
                    "networks" => top = TopSection::Networks,
                    _ => top = TopSection::None,
                }
            }
            continue;
        }

        match top {
            TopSection::Volumes => {
                if !trimmed.starts_with('-') {
                    if top_item_indent.is_none() {
                        top_item_indent = Some(indent);
                    }
                    if Some(indent) == top_item_indent {
                        if let Some((key, _)) = split_yaml_kv(trimmed) {
                            if !key.is_empty() {
                                project.named_volumes.push(unquote(key));
                            }
                        }
                    }
                }
                continue;
            }
            TopSection::Networks => {
                if !trimmed.starts_with('-') {
                    if top_item_indent.is_none() {
                        top_item_indent = Some(indent);
                    }
                    if Some(indent) == top_item_indent {
                        if let Some((key, _)) = split_yaml_kv(trimmed) {
                            if !key.is_empty() {
                                project.networks.push(unquote(key));
                            }
                        }
                    }
                }
                continue;
            }
            TopSection::None => continue,
            TopSection::Services => {}
        }

        if service_indent.is_none() {
            service_indent = Some(indent);
        }
        let svc_ind = service_indent.unwrap();

        // New service declaration inside `services:`.
        if indent == svc_ind && !trimmed.starts_with('-') {
            if let Some((svc_name, rest)) = split_yaml_kv(trimmed) {
                if rest.is_empty() {
                    flush_long_items(
                        &mut current_svc,
                        &mut pending_long_volume,
                        &mut pending_long_port,
                    );
                    if let Some(svc) = current_svc.take() {
                        project.services.push(svc);
                    }
                    field = ServiceField::None;
                    current_svc = Some(ComposeService {
                        name: unquote(svc_name),
                        image: None,
                        build: None,
                        ports: Vec::new(),
                        volumes: Vec::new(),
                        environment: BTreeMap::new(),
                        depends_on: Vec::new(),
                        command: None,
                        working_dir: None,
                        line: line_no,
                    });
                    continue;
                }
            }
        }

        // If we stepped back to or above the current sub-field indent, close it.
        if field == ServiceField::BuildArgs && indent <= field_indent && indent > build_indent {
            field = ServiceField::Build;
            field_indent = build_indent;
        } else if field != ServiceField::None && indent <= field_indent {
            flush_long_items(
                &mut current_svc,
                &mut pending_long_volume,
                &mut pending_long_port,
            );
            field = ServiceField::None;
        }

        let Some(svc) = current_svc.as_mut() else {
            continue;
        };

        // Inside a nested service field (`ports`, `volumes`, `environment`, `depends_on`, `build`).
        if field != ServiceField::None {
            match field {
                ServiceField::Build => {
                    if let Some((k, v)) = split_yaml_kv(trimmed) {
                        let build = svc.build.get_or_insert_with(|| BuildConfig {
                            context: ".".to_string(),
                            dockerfile: None,
                            target: None,
                            args: BTreeMap::new(),
                        });
                        match k {
                            "context" => build.context = unquote(v),
                            "dockerfile" => build.dockerfile = Some(unquote(v)),
                            "target" => build.target = Some(unquote(v)),
                            "args" => {
                                field = ServiceField::BuildArgs;
                                field_indent = indent;
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                ServiceField::BuildArgs => {
                    if let Some(build) = svc.build.as_mut() {
                        if let Some(item) = trimmed.strip_prefix('-') {
                            let entry = unquote(item.trim());
                            if let Some((k, v)) = entry.split_once('=') {
                                build
                                    .args
                                    .insert(k.trim().to_string(), v.trim().to_string());
                            }
                        } else if let Some((k, v)) = split_yaml_kv(trimmed) {
                            build.args.insert(unquote(k), unquote(v));
                        }
                    }
                    continue;
                }
                ServiceField::Ports => {
                    if let Some(item) = trimmed.strip_prefix('-') {
                        // Starting a new list item flushes any previous long-syntax port.
                        if let Some(map) = pending_long_port.take() {
                            if let Some(pm) = port_from_map(&map) {
                                svc.ports.push(pm);
                            }
                        }
                        let rest = item.trim();
                        if let Some((k, v)) = split_yaml_kv(rest) {
                            if is_long_port_key(k) {
                                let mut map = BTreeMap::new();
                                map.insert(k.to_string(), unquote(v));
                                pending_long_port = Some(map);
                                long_item_indent = indent;
                            } else {
                                svc.ports.push(parse_short_port(&unquote(rest)));
                            }
                        } else if !rest.is_empty() {
                            svc.ports.push(parse_short_port(&unquote(rest)));
                        }
                    } else if pending_long_port.is_some() && indent > long_item_indent {
                        if let Some((k, v)) = split_yaml_kv(trimmed) {
                            if let Some(map) = pending_long_port.as_mut() {
                                map.insert(k.to_string(), unquote(v));
                            }
                        }
                    }
                    continue;
                }
                ServiceField::Volumes => {
                    if let Some(item) = trimmed.strip_prefix('-') {
                        if let Some(map) = pending_long_volume.take() {
                            if let Some(vm) = volume_from_map(&map) {
                                svc.volumes.push(vm);
                            }
                        }
                        let rest = item.trim();
                        if let Some((k, v)) = split_yaml_kv(rest) {
                            if is_long_volume_key(k) {
                                let mut map = BTreeMap::new();
                                map.insert(k.to_string(), unquote(v));
                                pending_long_volume = Some(map);
                                long_item_indent = indent;
                            } else if let Some(vm) = parse_short_volume(&unquote(rest)) {
                                svc.volumes.push(vm);
                            }
                        } else if let Some(vm) = parse_short_volume(&unquote(rest)) {
                            svc.volumes.push(vm);
                        }
                    } else if pending_long_volume.is_some() && indent > long_item_indent {
                        if let Some((k, v)) = split_yaml_kv(trimmed) {
                            if let Some(map) = pending_long_volume.as_mut() {
                                map.insert(k.to_string(), unquote(v));
                            }
                        }
                    }
                    continue;
                }
                ServiceField::Environment => {
                    if let Some(item) = trimmed.strip_prefix('-') {
                        let entry = unquote(item.trim());
                        if let Some((k, v)) = entry.split_once('=') {
                            svc.environment
                                .insert(k.trim().to_string(), Some(v.trim().to_string()));
                        } else if !entry.is_empty() {
                            svc.environment.insert(entry, None);
                        }
                    } else if let Some((k, v)) = split_yaml_kv(trimmed) {
                        let val = if v.is_empty() || v == "null" || v == "~" {
                            None
                        } else {
                            Some(unquote(v))
                        };
                        svc.environment.insert(unquote(k), val);
                    }
                    continue;
                }
                ServiceField::DependsOn => {
                    if let Some(item) = trimmed.strip_prefix('-') {
                        let dep = unquote(item.trim());
                        if !dep.is_empty() && !svc.depends_on.contains(&dep) {
                            svc.depends_on.push(dep);
                        }
                    } else if indent == field_indent + 2 || indent <= field_indent + 4 {
                        // Map form: `postgres:\n  condition: service_healthy`.
                        if let Some((k, v)) = split_yaml_kv(trimmed) {
                            if v.is_empty() && k != "condition" && k != "restart" {
                                let dep = unquote(k);
                                if !dep.is_empty() && !svc.depends_on.contains(&dep) {
                                    svc.depends_on.push(dep);
                                }
                            }
                        }
                    }
                    continue;
                }
                ServiceField::None => {}
            }
        }

        // Direct service property (`image:`, `build:`, `ports:`, `volumes:`, `environment:`, etc.).
        if let Some((key, val)) = split_yaml_kv(trimmed) {
            match key {
                "image" => {
                    let v = unquote(val);
                    if !v.is_empty() {
                        svc.image = Some(v);
                    }
                }
                "command" => {
                    let v = unquote(val);
                    if !v.is_empty() {
                        svc.command = Some(v);
                    }
                }
                "working_dir" => {
                    let v = unquote(val);
                    if !v.is_empty() {
                        svc.working_dir = Some(v);
                    }
                }
                "build" => {
                    if !val.is_empty() {
                        svc.build = Some(BuildConfig {
                            context: unquote(val),
                            dockerfile: None,
                            target: None,
                            args: BTreeMap::new(),
                        });
                    } else {
                        field = ServiceField::Build;
                        field_indent = indent;
                        build_indent = indent;
                    }
                }
                "ports" => {
                    if let Some(inline) = parse_inline_list(val) {
                        for item in inline {
                            svc.ports.push(parse_short_port(&item));
                        }
                    } else {
                        field = ServiceField::Ports;
                        field_indent = indent;
                    }
                }
                "volumes" => {
                    if let Some(inline) = parse_inline_list(val) {
                        for item in inline {
                            if let Some(vm) = parse_short_volume(&item) {
                                svc.volumes.push(vm);
                            }
                        }
                    } else {
                        field = ServiceField::Volumes;
                        field_indent = indent;
                    }
                }
                "environment" => {
                    if let Some(inline) = parse_inline_list(val) {
                        for item in inline {
                            if let Some((k, v)) = item.split_once('=') {
                                svc.environment
                                    .insert(k.trim().to_string(), Some(v.trim().to_string()));
                            } else if !item.is_empty() {
                                svc.environment.insert(item, None);
                            }
                        }
                    } else {
                        field = ServiceField::Environment;
                        field_indent = indent;
                    }
                }
                "depends_on" => {
                    if let Some(inline) = parse_inline_list(val) {
                        for dep in inline {
                            if !dep.is_empty() && !svc.depends_on.contains(&dep) {
                                svc.depends_on.push(dep);
                            }
                        }
                    } else {
                        field = ServiceField::DependsOn;
                        field_indent = indent;
                    }
                }
                _ => {}
            }
        }
    }

    flush_long_items(
        &mut current_svc,
        &mut pending_long_volume,
        &mut pending_long_port,
    );
    if let Some(svc) = current_svc.take() {
        project.services.push(svc);
    }

    Ok(project)
}

/// Returns normalized relative host bind-mount directories (e.g. `./pgdata`,
/// `./data/postgres`) declared across all Compose services so `glcode-index`
/// automatically excludes Docker data volumes.
///
/// Named volumes, absolute host paths (e.g. `/var/run/docker.sock`), parent
/// references (`..`), the workspace root (`.`), and single-file mounts
/// (e.g. `./nginx.conf`) are skipped.
pub fn excluded_volume_dirs(project: &ComposeProject) -> Vec<String> {
    let mut dirs = BTreeSet::new();

    for svc in &project.services {
        for vol in &svc.volumes {
            if !vol.is_bind_mount {
                continue;
            }
            if let Some(norm) = normalize_relative_volume_dir(&vol.host_path) {
                dirs.insert(norm);
            }
        }
    }

    dirs.into_iter().collect()
}

fn normalize_relative_volume_dir(host_path: &str) -> Option<String> {
    let trimmed = host_path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('~')
        || trimmed.starts_with('$')
        || trimmed.starts_with("..")
    {
        return None;
    }

    let cleaned = trimmed.trim_end_matches('/');
    if cleaned.is_empty() || cleaned == "." {
        return None;
    }

    // Skip obvious single-file configuration bind mounts (e.g. `./nginx.conf`, `./php.ini`).
    if looks_like_config_file(cleaned) {
        return None;
    }

    if cleaned.starts_with("./") {
        Some(cleaned.to_string())
    } else {
        Some(format!("./{cleaned}"))
    }
}

fn looks_like_config_file(path: &str) -> bool {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let Some((_, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "conf"
            | "cnf"
            | "ini"
            | "yml"
            | "yaml"
            | "json"
            | "toml"
            | "sql"
            | "sh"
            | "pem"
            | "crt"
            | "key"
            | "env"
            | "xml"
            | "cfg"
            | "php"
            | "txt"
    )
}

/// Generates gutter Run Line Markers (`docker compose up <service>` and
/// `docker compose logs -f <service>`) for every service in `project`
///.
pub fn compose_run_markers(project: &ComposeProject, rel_path: &str) -> Vec<ComposeRunMarker> {
    let mut markers = Vec::with_capacity(project.services.len() * 2);

    for svc in &project.services {
        let mut up_cmd = vec!["docker".to_string(), "compose".to_string()];
        let mut logs_cmd = vec!["docker".to_string(), "compose".to_string()];
        if !rel_path.is_empty() {
            up_cmd.push("-f".to_string());
            up_cmd.push(rel_path.to_string());
            logs_cmd.push("-f".to_string());
            logs_cmd.push(rel_path.to_string());
        }
        up_cmd.push("up".to_string());
        up_cmd.push(svc.name.clone());

        logs_cmd.push("logs".to_string());
        logs_cmd.push("-f".to_string());
        logs_cmd.push(svc.name.clone());

        markers.push(ComposeRunMarker {
            id: format!("compose-up:{rel_path}:{}", svc.name),
            rel_path: rel_path.to_string(),
            service: svc.name.clone(),
            line: svc.line,
            kind: ComposeRunMarkerKind::Up,
            display_name: format!("docker compose up {}", svc.name),
            command: up_cmd,
        });

        markers.push(ComposeRunMarker {
            id: format!("compose-logs:{rel_path}:{}", svc.name),
            rel_path: rel_path.to_string(),
            service: svc.name.clone(),
            line: svc.line,
            kind: ComposeRunMarkerKind::Logs,
            display_name: format!("docker compose logs -f {}", svc.name),
            command: logs_cmd,
        });
    }

    markers
}

fn is_long_volume_key(k: &str) -> bool {
    matches!(
        k,
        "type" | "source" | "target" | "read_only" | "bind" | "volume" | "consistency"
    )
}

fn is_long_port_key(k: &str) -> bool {
    matches!(
        k,
        "target" | "published" | "host_ip" | "protocol" | "mode" | "name"
    )
}

fn volume_from_map(map: &BTreeMap<String, String>) -> Option<VolumeMount> {
    let container_path = map.get("target")?.clone();
    let host_path = map.get("source").cloned().unwrap_or_default();
    let vol_type = map.get("type").map(String::as_str).unwrap_or("volume");
    let read_only = map
        .get("read_only")
        .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
        .unwrap_or(false);
    let is_bind_mount = vol_type.eq_ignore_ascii_case("bind") || is_bind_source(&host_path);

    Some(VolumeMount {
        host_path,
        container_path,
        read_only,
        is_bind_mount,
    })
}

fn parse_short_volume(spec: &str) -> Option<VolumeMount> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }

    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.as_slice() {
        [container] => Some(VolumeMount {
            host_path: String::new(),
            container_path: (*container).to_string(),
            read_only: false,
            is_bind_mount: false,
        }),
        [host, container] => Some(VolumeMount {
            host_path: (*host).to_string(),
            container_path: (*container).to_string(),
            read_only: false,
            is_bind_mount: is_bind_source(host),
        }),
        [host, container, mode, ..] => {
            let ro = mode.split(',').any(|m| m.trim().eq_ignore_ascii_case("ro"));
            Some(VolumeMount {
                host_path: (*host).to_string(),
                container_path: (*container).to_string(),
                read_only: ro,
                is_bind_mount: is_bind_source(host),
            })
        }
        _ => None,
    }
}

fn is_bind_source(source: &str) -> bool {
    source.starts_with('.')
        || source.starts_with('/')
        || source.starts_with('~')
        || source.contains('/')
        || source.contains('\\')
}

fn port_from_map(map: &BTreeMap<String, String>) -> Option<PortMapping> {
    let container_port = map.get("target")?.clone();
    let host_port = map.get("published").cloned();
    let host_ip = map.get("host_ip").cloned();
    let protocol = map
        .get("protocol")
        .cloned()
        .unwrap_or_else(|| "tcp".to_string());
    let raw = match (&host_ip, &host_port) {
        (Some(ip), Some(hp)) => format!("{ip}:{hp}:{container_port}/{protocol}"),
        (None, Some(hp)) => format!("{hp}:{container_port}/{protocol}"),
        _ => format!("{container_port}/{protocol}"),
    };
    Some(PortMapping {
        host_ip,
        host_port,
        container_port,
        protocol,
        raw,
    })
}

fn parse_short_port(raw: &str) -> PortMapping {
    let (addr_part, proto) = match raw.rsplit_once('/') {
        Some((a, p)) => (a, p.to_ascii_lowercase()),
        None => (raw, "tcp".to_string()),
    };

    let parts: Vec<&str> = addr_part.split(':').collect();
    let (host_ip, host_port, container_port) = match parts.as_slice() {
        [container] => (None, None, (*container).to_string()),
        [host_p, container] => (None, Some((*host_p).to_string()), (*container).to_string()),
        [ip, host_p, container] => (
            Some((*ip).to_string()),
            Some((*host_p).to_string()),
            (*container).to_string(),
        ),
        _ => (None, None, addr_part.to_string()),
    };

    PortMapping {
        host_ip,
        host_port,
        container_port,
        protocol: proto,
        raw: raw.to_string(),
    }
}

fn parse_inline_list(val: &str) -> Option<Vec<String>> {
    let trimmed = val.trim();
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let items = inner
            .split(',')
            .map(|s| unquote(s.trim()))
            .filter(|s| !s.is_empty())
            .collect();
        Some(items)
    } else {
        None
    }
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                return &line[..i];
            }
            _ => {}
        }
    }
    line
}

fn split_yaml_kv(line: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b':' if !in_single
                && !in_double
                && (i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace()) =>
            {
                let key = line[..i].trim();
                let val = line[i + 1..].trim();
                return Some((key, val));
            }
            _ => {}
        }
    }
    None
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}
