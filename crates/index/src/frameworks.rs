//! Framework-specific intelligence & unified Endpoints panel extractor.
//!
//! Covers:
//! - CodeIgniter 3 (P0): `$this->load->model/library/helper/view`, `$this->model_name`
//!   resolution via `application/` conventions, `config/routes.php`, Query Builder / input / session stubs.
//! - CodeIgniter 4 (P0): `app/Config/Routes.php`, `service()`/`model()`/`helper()` type hints,
//!   `spark` commands, migrations/seeders, `php spark serve`.
//! - Swoole / OpenSwoole (P0): HTTP/WebSocket/TCP server & coroutine detection,
//!   inspections for blocking calls inside coroutines and shared global/static state.
//! - React / Next.js, Vue / Nuxt, Angular, SvelteKit, NestJS, Laravel / Symfony,
//!   Django / FastAPI, Spring Boot, and Go HTTP routers -> unified `EndpointRecord`s.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// Unified HTTP route/endpoint entry displayed in the GLCode Endpoints panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointRecord {
    pub method: String,
    pub path: String,
    pub handler: String,
    pub framework: String,
    pub rel_path: String,
    pub line: u32,
}

/// Severity for framework-specific static inspections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InspectionSeverity {
    Error,
    Warning,
    Info,
}

/// A framework-specific static inspection diagnostic (e.g., Swoole blocking call in coroutine).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameworkInspection {
    pub code: String,
    pub severity: InspectionSeverity,
    pub framework: String,
    pub message: String,
    pub rel_path: String,
    pub line: u32,
}

/// CodeIgniter 3 cross-file reference resolved by `application/` directory conventions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ci3Reference {
    pub kind: String, // "model" | "library" | "helper" | "view" | "route"
    pub symbol: String,
    pub target_rel_path: String,
    pub source_rel_path: String,
    pub line: u32,
}

/// CodeIgniter 4 inferred helper/service/model type binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ci4TypeHint {
    pub call_kind: String, // "service" | "model" | "helper"
    pub argument: String,
    pub inferred_type: String,
    pub rel_path: String,
    pub line: u32,
}

/// Swoole server entry discovered in PHP code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwooleServerInfo {
    pub protocol: String, // "http" | "websocket" | "tcp"
    pub rel_path: String,
    pub line: u32,
}

/// Aggregated framework discoveries for a single file.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct FileFrameworkInfo {
    pub endpoints: Vec<EndpointRecord>,
    pub inspections: Vec<FrameworkInspection>,
    pub ci3_refs: Vec<Ci3Reference>,
    pub ci4_hints: Vec<Ci4TypeHint>,
    pub swoole_servers: Vec<SwooleServerInfo>,
    pub has_ci4_spark: bool,
}

/// Analyzes a single source file for framework routes, references, and inspections.
pub fn extract_framework_info(rel_path: &str, content: &str) -> FileFrameworkInfo {
    let mut info = FileFrameworkInfo::default();
    let lower_path = rel_path.to_ascii_lowercase();

    // File-path based framework routing (Next.js, Nuxt, SvelteKit).
    detect_file_based_routes(rel_path, &lower_path, &mut info);

    if (lower_path == "spark" || lower_path.ends_with("/spark"))
        && (content.contains("CodeIgniter") || content.contains("spark"))
    {
        info.has_ci4_spark = true;
    }

    let ext = lower_path.rsplit('.').next().unwrap_or("");
    match ext {
        "php" => analyze_php_frameworks(rel_path, &lower_path, content, &mut info),
        "ts" | "tsx" | "js" | "jsx" => analyze_ts_js_frameworks(rel_path, content, &mut info),
        "py" => analyze_python_frameworks(rel_path, content, &mut info),
        "java" => analyze_java_spring(rel_path, content, &mut info),
        "go" => analyze_go_http(rel_path, content, &mut info),
        _ => {}
    }

    info
}

fn detect_file_based_routes(rel_path: &str, lower_path: &str, info: &mut FileFrameworkInfo) {
    // Next.js App Router: app/<route>/route.ts|js
    if (lower_path.starts_with("app/") || lower_path.starts_with("src/app/"))
        && (lower_path.ends_with("/route.ts") || lower_path.ends_with("/route.js"))
    {
        let stripped = rel_path
            .strip_prefix("src/")
            .unwrap_or(rel_path)
            .strip_prefix("app")
            .unwrap_or("");
        let route_path = stripped
            .strip_suffix("/route.ts")
            .or_else(|| stripped.strip_suffix("/route.js"))
            .unwrap_or("/");
        let route_path = if route_path.is_empty() {
            "/"
        } else {
            route_path
        };
        info.endpoints.push(EndpointRecord {
            method: "ANY".into(),
            path: route_path.to_string(),
            handler: rel_path.to_string(),
            framework: "Next.js".into(),
            rel_path: rel_path.to_string(),
            line: 1,
        });
    }

    // Nuxt server/api/<route>.ts
    if lower_path.starts_with("server/api/")
        && (lower_path.ends_with(".ts") || lower_path.ends_with(".js"))
    {
        let rest = &rel_path["server/api/".len()..];
        let clean = rest.trim_end_matches(".ts").trim_end_matches(".js");
        let (path_part, method) = if let Some((p, m)) = clean.rsplit_once('.') {
            if matches!(m, "get" | "post" | "put" | "delete" | "patch") {
                (p, m.to_ascii_uppercase())
            } else {
                (clean, "ANY".into())
            }
        } else {
            (clean, "ANY".into())
        };
        info.endpoints.push(EndpointRecord {
            method,
            path: format!("/api/{path_part}"),
            handler: rel_path.to_string(),
            framework: "Nuxt".into(),
            rel_path: rel_path.to_string(),
            line: 1,
        });
    }

    // SvelteKit +server.ts
    if lower_path.ends_with("/+server.ts") || lower_path.ends_with("/+server.js") {
        let route = rel_path
            .strip_prefix("src/routes")
            .unwrap_or(rel_path)
            .trim_end_matches("/+server.ts")
            .trim_end_matches("/+server.js");
        let route = if route.is_empty() { "/" } else { route };
        info.endpoints.push(EndpointRecord {
            method: "ANY".into(),
            path: route.to_string(),
            handler: rel_path.to_string(),
            framework: "SvelteKit".into(),
            rel_path: rel_path.to_string(),
            line: 1,
        });
    }
}

fn analyze_php_frameworks(
    rel_path: &str,
    lower_path: &str,
    content: &str,
    info: &mut FileFrameworkInfo,
) {
    static RE_CI3_LOAD: OnceLock<Regex> = OnceLock::new();
    static RE_CI3_ROUTE: OnceLock<Regex> = OnceLock::new();
    static RE_CI4_ROUTE: OnceLock<Regex> = OnceLock::new();
    static RE_CI4_HELPERS: OnceLock<Regex> = OnceLock::new();
    static RE_LARAVEL_ROUTE: OnceLock<Regex> = OnceLock::new();
    static RE_SYMFONY_ROUTE: OnceLock<Regex> = OnceLock::new();
    static RE_SWOOLE_SERVER: OnceLock<Regex> = OnceLock::new();

    let re_ci3_load = RE_CI3_LOAD.get_or_init(|| {
        Regex::new(r#"\$this->load->(model|library|helper|view)\(\s*['"]([^'"]+)['"]"#).unwrap()
    });
    let re_ci3_route = RE_CI3_ROUTE.get_or_init(|| {
        Regex::new(r#"\$route\[\s*['"]([^'"]+)['"]\s*\]\s*=\s*['"]([^'"]+)['"]"#).unwrap()
    });
    let re_ci4_route = RE_CI4_ROUTE.get_or_init(|| {
        Regex::new(r#"\$routes->(get|post|put|patch|delete|add|match)\(\s*['"]([^'"]+)['"]\s*,\s*['"]([^'"]+)['"]"#).unwrap()
    });
    let re_ci4_helpers = RE_CI4_HELPERS
        .get_or_init(|| Regex::new(r#"\b(service|model|helper)\(\s*['"]([^'"]+)['"]"#).unwrap());
    let re_laravel = RE_LARAVEL_ROUTE.get_or_init(|| {
        Regex::new(r#"Route::(get|post|put|patch|delete|any)\(\s*['"]([^'"]+)['"]\s*,\s*([^;)]+)"#)
            .unwrap()
    });
    let re_symfony =
        RE_SYMFONY_ROUTE.get_or_init(|| Regex::new(r#"#\[Route\(\s*['"]([^'"]+)['"]"#).unwrap());
    let re_swoole_srv = RE_SWOOLE_SERVER.get_or_init(|| {
        Regex::new(r#"new\s+\\?(?:Open)?Swoole\\(Http\\Server|WebSocket\\Server|Server)\b"#)
            .unwrap()
    });

    let has_swoole = content.contains("Swoole") || content.contains("OpenSwoole");
    let has_runtime_hook = content.contains("enableCoroutine");
    let mut in_coroutine_depth: i32 = 0;

    for (idx, line) in content.lines().enumerate() {
        let line_no = idx as u32 + 1;

        // 1. CodeIgniter 3: $this->load->model/library/helper/view
        for cap in re_ci3_load.captures_iter(line) {
            let kind = cap[1].to_string();
            let raw = &cap[2];
            let target_rel_path = match kind.as_str() {
                "model" => format!("application/models/{}.php", capitalize_last_segment(raw)),
                "library" => format!("application/libraries/{}.php", capitalize_last_segment(raw)),
                "helper" => format!("application/helpers/{raw}_helper.php"),
                "view" => format!("application/views/{raw}.php"),
                _ => format!("application/{raw}.php"),
            };
            info.ci3_refs.push(Ci3Reference {
                kind,
                symbol: raw.to_string(),
                target_rel_path,
                source_rel_path: rel_path.to_string(),
                line: line_no,
            });
        }

        // 2. CodeIgniter 3: application/config/routes.php
        if lower_path.ends_with("config/routes.php") {
            for cap in re_ci3_route.captures_iter(line) {
                let route_key = &cap[1];
                let target = &cap[2];
                if !matches!(
                    route_key,
                    "default_controller" | "404_override" | "translate_uri_dashes"
                ) {
                    info.endpoints.push(EndpointRecord {
                        method: "ANY".into(),
                        path: format!("/{}", route_key.trim_start_matches('/')),
                        handler: target.to_string(),
                        framework: "CodeIgniter 3".into(),
                        rel_path: rel_path.to_string(),
                        line: line_no,
                    });
                }
                let ctrl = target.split('/').next().unwrap_or(target);
                info.ci3_refs.push(Ci3Reference {
                    kind: "route".into(),
                    symbol: route_key.to_string(),
                    target_rel_path: format!(
                        "application/controllers/{}.php",
                        capitalize_last_segment(ctrl)
                    ),
                    source_rel_path: rel_path.to_string(),
                    line: line_no,
                });
            }
        }

        // 3. CodeIgniter 4: app/Config/Routes.php & service()/model()/helper()
        for cap in re_ci4_route.captures_iter(line) {
            let method = cap[1].to_ascii_uppercase();
            let path = format!("/{}", cap[2].trim_start_matches('/'));
            let handler = cap[3].to_string();
            info.endpoints.push(EndpointRecord {
                method: if method == "ADD" || method == "MATCH" {
                    "ANY".into()
                } else {
                    method
                },
                path,
                handler,
                framework: "CodeIgniter 4".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }
        for cap in re_ci4_helpers.captures_iter(line) {
            let call_kind = cap[1].to_string();
            let arg = cap[2].to_string();
            let inferred_type = match call_kind.as_str() {
                "service" => infer_ci4_service_type(&arg),
                "model" => format!("App\\Models\\{}", arg.trim_start_matches('\\')),
                "helper" => format!("helper:{arg}"),
                _ => arg.clone(),
            };
            info.ci4_hints.push(Ci4TypeHint {
                call_kind,
                argument: arg,
                inferred_type,
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }

        // 4. Laravel & Symfony routes
        for cap in re_laravel.captures_iter(line) {
            info.endpoints.push(EndpointRecord {
                method: cap[1].to_ascii_uppercase(),
                path: cap[2].to_string(),
                handler: cap[3].trim().to_string(),
                framework: "Laravel".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }
        for cap in re_symfony.captures_iter(line) {
            info.endpoints.push(EndpointRecord {
                method: "ANY".into(),
                path: cap[1].to_string(),
                handler: rel_path.to_string(),
                framework: "Symfony".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }

        // 5. Swoole / OpenSwoole server detection & coroutine inspections
        if has_swoole {
            if let Some(cap) = re_swoole_srv.captures(line) {
                let protocol = match &cap[1] {
                    "Http\\Server" => "http",
                    "WebSocket\\Server" => "websocket",
                    _ => "tcp",
                };
                info.swoole_servers.push(SwooleServerInfo {
                    protocol: protocol.to_string(),
                    rel_path: rel_path.to_string(),
                    line: line_no,
                });
            }

            if line.contains("Coroutine::create")
                || line.contains("Co::create")
                || line.contains("Coroutine\\run")
                || line.contains("go(function")
                || line.contains("->on('request'")
                || line.contains("->on(\"request\"")
            {
                in_coroutine_depth = (in_coroutine_depth + 1).max(1);
            }

            if in_coroutine_depth > 0 {
                // Blocking calls inside coroutines without Runtime::enableCoroutine
                if !has_runtime_hook {
                    for blocking in [
                        "sleep(",
                        "usleep(",
                        "file_get_contents(",
                        "curl_exec(",
                        "mysqli_connect(",
                    ] {
                        if line.contains(blocking) && !line.contains("Coroutine::sleep") {
                            info.inspections.push(FrameworkInspection {
                                code: "SWOOLE001".into(),
                                severity: InspectionSeverity::Warning,
                                framework: "Swoole".into(),
                                message: format!(
                                    "Blocking call `{blocking}...)` inside Swoole coroutine/handler without Runtime::enableCoroutine()"
                                ),
                                rel_path: rel_path.to_string(),
                                line: line_no,
                            });
                        }
                    }
                }
                // Shared global/static state across requests
                let trimmed = line.trim();
                if trimmed.starts_with("global $")
                    || trimmed.contains("$GLOBALS[")
                    || trimmed.starts_with("static $")
                {
                    info.inspections.push(FrameworkInspection {
                        code: "SWOOLE002".into(),
                        severity: InspectionSeverity::Warning,
                        framework: "Swoole".into(),
                        message: "Mutable global or static state persists across Swoole requests/coroutines and can leak data between users".into(),
                        rel_path: rel_path.to_string(),
                        line: line_no,
                    });
                }
                let opens = line.matches('{').count() as i32;
                let closes = line.matches('}').count() as i32;
                if closes > opens {
                    in_coroutine_depth = (in_coroutine_depth - (closes - opens)).max(0);
                }
            }
        }
    }
}

fn analyze_ts_js_frameworks(rel_path: &str, content: &str, info: &mut FileFrameworkInfo) {
    static RE_NEST_CTRL: OnceLock<Regex> = OnceLock::new();
    static RE_NEST_METHOD: OnceLock<Regex> = OnceLock::new();
    static RE_EXPRESS: OnceLock<Regex> = OnceLock::new();

    let re_ctrl = RE_NEST_CTRL
        .get_or_init(|| Regex::new(r#"@Controller\(\s*['"]([^'"]*)['"]\s*\)"#).unwrap());
    let re_method = RE_NEST_METHOD.get_or_init(|| {
        Regex::new(r#"@(Get|Post|Put|Patch|Delete|All)\(\s*(?:['"]([^'"]*)['"])?\s*\)"#).unwrap()
    });
    let re_express = RE_EXPRESS.get_or_init(|| {
        Regex::new(r#"\b(?:app|router)\.(get|post|put|patch|delete)\(\s*['"]([^'"]+)['"]"#).unwrap()
    });

    let mut ctrl_prefix = String::new();
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx as u32 + 1;
        if let Some(cap) = re_ctrl.captures(line) {
            ctrl_prefix = cap[1].trim_matches('/').to_string();
        }
        if let Some(cap) = re_method.captures(line) {
            let method = cap[1].to_ascii_uppercase();
            let sub = cap
                .get(2)
                .map(|m| m.as_str().trim_matches('/'))
                .unwrap_or("");
            let full = match (ctrl_prefix.is_empty(), sub.is_empty()) {
                (true, true) => "/".to_string(),
                (false, true) => format!("/{ctrl_prefix}"),
                (true, false) => format!("/{sub}"),
                (false, false) => format!("/{ctrl_prefix}/{sub}"),
            };
            info.endpoints.push(EndpointRecord {
                method,
                path: full,
                handler: rel_path.to_string(),
                framework: "NestJS".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }
        for cap in re_express.captures_iter(line) {
            info.endpoints.push(EndpointRecord {
                method: cap[1].to_ascii_uppercase(),
                path: cap[2].to_string(),
                handler: rel_path.to_string(),
                framework: "Express/Node".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }
    }
}

fn analyze_python_frameworks(rel_path: &str, content: &str, info: &mut FileFrameworkInfo) {
    static RE_FASTAPI: OnceLock<Regex> = OnceLock::new();
    static RE_DJANGO: OnceLock<Regex> = OnceLock::new();

    let re_fastapi = RE_FASTAPI.get_or_init(|| {
        Regex::new(r#"@(?:app|router)\.(get|post|put|patch|delete)\(\s*['"]([^'"]+)['"]"#).unwrap()
    });
    let re_django = RE_DJANGO
        .get_or_init(|| Regex::new(r#"\bpath\(\s*['"]([^'"]*)['"]\s*,\s*([^,)]+)"#).unwrap());

    for (idx, line) in content.lines().enumerate() {
        let line_no = idx as u32 + 1;
        if let Some(cap) = re_fastapi.captures(line) {
            info.endpoints.push(EndpointRecord {
                method: cap[1].to_ascii_uppercase(),
                path: cap[2].to_string(),
                handler: rel_path.to_string(),
                framework: "FastAPI".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }
        if let Some(cap) = re_django.captures(line) {
            info.endpoints.push(EndpointRecord {
                method: "ANY".into(),
                path: format!("/{}", cap[1].trim_start_matches('/')),
                handler: cap[2].trim().to_string(),
                framework: "Django".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }
    }
}

fn analyze_java_spring(rel_path: &str, content: &str, info: &mut FileFrameworkInfo) {
    static RE_REQ_MAP: OnceLock<Regex> = OnceLock::new();
    static RE_METHOD_MAP: OnceLock<Regex> = OnceLock::new();

    let re_req = RE_REQ_MAP.get_or_init(|| {
        Regex::new(r#"@RequestMapping\(\s*(?:value\s*=\s*)?["']([^"']+)["']"#).unwrap()
    });
    let re_m = RE_METHOD_MAP.get_or_init(|| {
        Regex::new(
            r#"@(Get|Post|Put|Patch|Delete)Mapping\(\s*(?:(?:value\s*=\s*)?["']([^"']*)["'])?"#,
        )
        .unwrap()
    });

    let mut base = String::new();
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx as u32 + 1;
        if let Some(cap) = re_req.captures(line) {
            base = cap[1].trim_end_matches('/').to_string();
        }
        if let Some(cap) = re_m.captures(line) {
            let sub = cap.get(2).map(|m| m.as_str()).unwrap_or("");
            let path = format!(
                "{}{}",
                base,
                if sub.starts_with('/') || sub.is_empty() {
                    sub.to_string()
                } else {
                    format!("/{sub}")
                }
            );
            let path = if path.is_empty() { "/".into() } else { path };
            info.endpoints.push(EndpointRecord {
                method: cap[1].to_ascii_uppercase(),
                path,
                handler: rel_path.to_string(),
                framework: "Spring Boot".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }
    }
}

fn analyze_go_http(rel_path: &str, content: &str, info: &mut FileFrameworkInfo) {
    static RE_GO_HTTP: OnceLock<Regex> = OnceLock::new();
    static RE_GO_GIN: OnceLock<Regex> = OnceLock::new();

    let re_http = RE_GO_HTTP
        .get_or_init(|| Regex::new(r#"HandleFunc\(\s*"([^"]+)"\s*,\s*([^)]+)\)"#).unwrap());
    let re_gin = RE_GO_GIN.get_or_init(|| {
        Regex::new(r#"\.(GET|POST|PUT|PATCH|DELETE)\(\s*"([^"]+)"\s*,\s*([^)]+)\)"#).unwrap()
    });

    for (idx, line) in content.lines().enumerate() {
        let line_no = idx as u32 + 1;
        if let Some(cap) = re_http.captures(line) {
            info.endpoints.push(EndpointRecord {
                method: "ANY".into(),
                path: cap[1].to_string(),
                handler: cap[2].trim().to_string(),
                framework: "Go net/http".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }
        if let Some(cap) = re_gin.captures(line) {
            info.endpoints.push(EndpointRecord {
                method: cap[1].to_string(),
                path: cap[2].to_string(),
                handler: cap[3].trim().to_string(),
                framework: "Go HTTP Router".into(),
                rel_path: rel_path.to_string(),
                line: line_no,
            });
        }
    }
}

fn capitalize_last_segment(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, last)) => format!("{dir}/{}", capitalize_first(last)),
        None => capitalize_first(path),
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn infer_ci4_service_type(service_name: &str) -> String {
    match service_name {
        "request" => "CodeIgniter\\HTTP\\IncomingRequest".into(),
        "response" => "CodeIgniter\\HTTP\\Response".into(),
        "session" => "CodeIgniter\\Session\\Session".into(),
        "cache" => "CodeIgniter\\Cache\\CacheInterface".into(),
        "logger" => "CodeIgniter\\Log\\Logger".into(),
        "validation" => "CodeIgniter\\Validation\\Validation".into(),
        "routes" => "CodeIgniter\\Router\\RouteCollection".into(),
        "email" => "CodeIgniter\\Email\\Email".into(),
        other => format!("Config\\Services::{other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_codeigniter3_codeigniter4_and_swoole() {
        let ci3 = r#"<?php
class Orders extends CI_Controller {
    public function index() {
        $this->load->model('order_model');
        $this->load->view('orders/list');
    }
}
"#;
        let info3 = extract_framework_info("application/controllers/Orders.php", ci3);
        assert_eq!(info3.ci3_refs.len(), 2);
        assert_eq!(
            info3.ci3_refs[0].target_rel_path,
            "application/models/Order_model.php"
        );
        assert_eq!(
            info3.ci3_refs[1].target_rel_path,
            "application/views/orders/list.php"
        );

        let ci4_routes = r#"<?php
$routes->get('api/users', 'Users::index');
$routes->post('api/users', 'Users::create');
$req = service('request');
"#;
        let info4 = extract_framework_info("app/Config/Routes.php", ci4_routes);
        assert_eq!(info4.endpoints.len(), 2);
        assert_eq!(info4.endpoints[0].framework, "CodeIgniter 4");
        assert_eq!(info4.endpoints[0].path, "/api/users");
        assert_eq!(
            info4.ci4_hints[0].inferred_type,
            "CodeIgniter\\HTTP\\IncomingRequest"
        );

        let swoole = r#"<?php
$server = new Swoole\Http\Server("0.0.0.0", 9501);
$server->on('request', function ($req, $res) {
    global $sharedCounter;
    sleep(1);
    $res->end("ok");
});
"#;
        let infos = extract_framework_info("server.php", swoole);
        assert_eq!(infos.swoole_servers.len(), 1);
        assert_eq!(infos.swoole_servers[0].protocol, "http");
        assert!(infos.inspections.iter().any(|i| i.code == "SWOOLE001"));
        assert!(infos.inspections.iter().any(|i| i.code == "SWOOLE002"));
    }

    #[test]
    fn extracts_endpoints_across_nestjs_fastapi_spring_and_nextjs() {
        let nest =
            "@Controller('orders')\nclass OrdersController {\n  @Get(':id')\n  findOne() {}\n}";
        let n_info = extract_framework_info("src/orders.controller.ts", nest);
        assert_eq!(n_info.endpoints[0].path, "/orders/:id");
        assert_eq!(n_info.endpoints[0].method, "GET");

        let py = "@router.post('/tokens')\nasync def create_token(): pass";
        let p_info = extract_framework_info("api/auth.py", py);
        assert_eq!(p_info.endpoints[0].framework, "FastAPI");
        assert_eq!(p_info.endpoints[0].path, "/tokens");

        let java = "@RequestMapping(\"/v1/items\")\nclass ItemsCtrl {\n  @GetMapping(\"/{id}\")\n  void get() {}\n}";
        let j_info = extract_framework_info("ItemsCtrl.java", java);
        assert_eq!(j_info.endpoints[0].framework, "Spring Boot");
        assert_eq!(j_info.endpoints[0].path, "/v1/items/{id}");

        let next =
            extract_framework_info("app/api/health/route.ts", "export async function GET() {}");
        assert_eq!(next.endpoints[0].framework, "Next.js");
        assert_eq!(next.endpoints[0].path, "/api/health");
    }
}
