//! JetBrains `.idea` importer: converts `.idea/runConfigurations/*.xml` and
//! `.idea/dataSources.xml` into native GLCode `.glcode/run/*.toml` & datasource definitions.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::run_config::RunConfiguration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedDataSource {
    pub name: String,
    pub driver: String,
    pub jdbc_url: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct IdeaImportReport {
    pub run_configs: Vec<RunConfiguration>,
    pub data_sources: Vec<ImportedDataSource>,
}

/// Scans `<project_root>/.idea/` and imports Run Configurations and Data Sources.
pub fn import_from_idea_dir(project_root: &Path) -> IdeaImportReport {
    let mut report = IdeaImportReport::default();
    let idea = project_root.join(".idea");
    if !idea.is_dir() {
        return report;
    }

    // 1. Run Configurations (.idea/runConfigurations/*.xml)
    let rc_dir = idea.join("runConfigurations");
    if let Ok(rd) = fs::read_dir(&rc_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("xml") {
                if let Ok(xml) = fs::read_to_string(&p) {
                    if let Some(rc) = parse_idea_run_config_xml(&xml) {
                        report.run_configs.push(rc);
                    }
                }
            }
        }
    }

    // 2. Data Sources (.idea/dataSources.xml)
    if let Ok(xml) = fs::read_to_string(idea.join("dataSources.xml")) {
        report.data_sources = parse_idea_datasources_xml(&xml);
    }

    report
}

pub fn parse_idea_run_config_xml(xml: &str) -> Option<RunConfiguration> {
    let re_cfg = Regex::new(r#"<configuration\b[^>]*name="([^"]+)"[^>]*type="([^"]+)""#).unwrap();
    let re_opt = Regex::new(r#"<option\b[^>]*name="([^"]+)"[^>]*value="([^"]*)""#).unwrap();
    let re_tag = Regex::new(
        r#"<(kind|package|directory|filePath|working_directory|output_directory|go_parameters|parameters|sudo|run)\b[^>]*value="([^"]*)""#,
    )
    .unwrap();
    let re_env = Regex::new(r#"<env\b[^>]*name="([^"]+)"[^>]*value="([^"]*)""#).unwrap();

    let cap = re_cfg.captures(xml)?;
    let name = cap[1].to_string();
    let jb_type = cap[2].to_string();

    let mut env = BTreeMap::new();
    for e in re_env.captures_iter(xml) {
        env.insert(e[1].to_string(), e[2].to_string());
    }

    let id = format!(
        "idea:{}",
        name.to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
    );

    // Native GoLand GoApplicationRunConfiguration -> GLCode `go-build` template!
    if jb_type.contains("GoApplication") || jb_type == "GoBuildRunConfiguration" {
        let mut cfg = RunConfiguration::from_template("go-build", &name);
        cfg.id = id;
        cfg.env = env;

        let mut go_kind = "package".to_string();
        let mut pkg_val = String::new();
        let mut dir_val = String::new();
        let mut file_val = String::new();
        let mut run_after = true;

        let mut apply_kv = |k: &str, raw_v: &str| {
            let v = raw_v
                .replace("$PROJECT_DIR$/", "")
                .replace("$PROJECT_DIR$", ".");
            match k {
                "kind" => {
                    go_kind = match v.to_ascii_lowercase().as_str() {
                        "directory" => "directory".into(),
                        "file" => "file".into(),
                        _ => "package".into(),
                    };
                }
                "package" => pkg_val = v,
                "directory" => dir_val = v,
                "filePath" => file_val = v,
                "WORKING_DIRECTORY" | "working_directory" => {
                    cfg.working_dir = if v.is_empty() { ".".into() } else { v };
                }
                "output_directory" | "OUTPUT_DIRECTORY" if !v.is_empty() => {
                    cfg.options.insert("go_output_dir".into(), v);
                }
                "go_parameters" if !v.is_empty() => {
                    cfg.options.insert("go_tool_args".into(), v);
                }
                "PARAMETERS" | "parameters" if !v.is_empty() => {
                    cfg.options.insert("program_args".into(), v);
                }
                "sudo" => {
                    cfg.run_with_sudo = v.eq_ignore_ascii_case("true");
                }
                "run" => {
                    run_after = !v.eq_ignore_ascii_case("false");
                }
                _ => {}
            }
        };

        for opt in re_opt.captures_iter(xml) {
            apply_kv(&opt[1], &opt[2]);
        }
        for tag in re_tag.captures_iter(xml) {
            apply_kv(&tag[1], &tag[2]);
        }

        let target = match go_kind.as_str() {
            "directory" if !dir_val.is_empty() => dir_val,
            "file" if !file_val.is_empty() => file_val,
            _ if !pkg_val.is_empty() => pkg_val,
            _ if !dir_val.is_empty() => dir_val,
            _ if !file_val.is_empty() => file_val,
            _ => ".".into(),
        };
        cfg.options.insert("go_kind".into(), go_kind);
        cfg.options.insert("go_target".into(), target);
        cfg.options
            .insert("go_run_after_build".into(), run_after.to_string());
        cfg.sync_command_from_options();
        return Some(cfg);
    }

    let mut program = String::new();
    let mut args = Vec::new();
    let mut working_dir = ".".to_string();

    for opt in re_opt.captures_iter(xml) {
        let k = &opt[1];
        let v = opt[2].replace("$PROJECT_DIR$", ".");
        match k {
            "WORKING_DIRECTORY" | "working_directory" => working_dir = v,
            "SCRIPT_NAME" | "filePath" | "SCRIPT_PATH" => program = v,
            "PARAMETERS" | "parameters" => {
                if let Some(parts) = shlex::split(&v) {
                    args.extend(parts);
                }
            }
            "package" => {
                program = "go".into();
                args = vec!["run".into(), v];
            }
            _ => {}
        }
    }

    if program.is_empty() && jb_type.contains("Go") {
        program = "go".into();
        if args.is_empty() {
            args.push("run".into());
            args.push(".".into());
        }
    }

    Some(RunConfiguration {
        id,
        name,
        kind: format!("imported:{jb_type}"),
        program,
        args,
        working_dir,
        env,
        env_files: vec![],
        before_launch: vec![],
        compound_members: vec![],
        source_file: None,
        source_line: None,
        ..RunConfiguration::default()
    })
}

pub fn parse_idea_datasources_xml(xml: &str) -> Vec<ImportedDataSource> {
    let re_ds =
        Regex::new(r#"(?s)<data-source\b[^>]*name="([^"]+)"[^>]*>(.*?)</data-source>"#).unwrap();
    let re_url = Regex::new(r#"<jdbc-url>([^<]+)</jdbc-url>"#).unwrap();
    let re_drv = Regex::new(r#"<jdbc-driver>([^<]+)</jdbc-driver>"#).unwrap();

    let mut out = Vec::new();
    for cap in re_ds.captures_iter(xml) {
        let name = cap[1].to_string();
        let body = &cap[2];
        let jdbc_url = re_url
            .captures(body)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_default();
        let driver = re_drv
            .captures(body)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_else(|| "unknown".into());
        if !jdbc_url.is_empty() {
            out.push(ImportedDataSource {
                name,
                driver,
                jdbc_url,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_idea_run_configs_and_datasources() {
        let rc_xml = r#"<component name="ProjectRunConfigurationManager">
            <configuration default="false" name="API Server" type="GoApplicationRunConfiguration">
                <kind value="PACKAGE" />
                <package value="gitlab.etech.pw/development/project-templates/go-template/cmd/app" />
                <working_directory value="$PROJECT_DIR$" />
                <parameters value="--config configs/config.yml --debug" />
                <sudo value="true" />
                <env name="PORT" value="8080" />
            </configuration>
        </component>"#;
        let rc = parse_idea_run_config_xml(rc_xml).unwrap();
        assert_eq!(rc.name, "API Server");
        assert_eq!(rc.kind, "go-build");
        assert_eq!(rc.program, "go");
        assert!(rc.go_runs_after_build());
        assert!(rc.run_with_sudo);
        assert_eq!(
            rc.opt("go_target"),
            "gitlab.etech.pw/development/project-templates/go-template/cmd/app"
        );
        assert_eq!(
            rc.opt("program_args"),
            "--config configs/config.yml --debug"
        );
        assert_eq!(rc.working_dir, ".");
        assert_eq!(rc.env.get("PORT").map(|s| s.as_str()), Some("8080"));

        let ds_xml = r#"<project><component name="DataSourceManagerImpl">
            <data-source name="Local Postgres">
                <jdbc-driver>org.postgresql.Driver</jdbc-driver>
                <jdbc-url>jdbc:postgresql://localhost:5432/app</jdbc-url>
            </data-source>
        </component></project>"#;
        let ds = parse_idea_datasources_xml(ds_xml);
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].name, "Local Postgres");
    }
}
