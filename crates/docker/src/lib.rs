//! `glcode-docker`: Docker, Podman, Colima, OrbStack, remote SSH/TCP daemon,
//! native Unix domain socket HTTP/1.1 API client, and pure-Rust Docker Compose
//! parser with host volume exclusion extraction and gutter Run Line Markers
//!.

pub mod client;
pub mod compose;
pub mod error;

pub use client::{
    format_bytes_human, parse_cli_images_json, parse_cli_networks_json, parse_cli_ps_json,
    parse_cli_version_json, parse_cli_volumes_json, parse_compose_ps_json, parse_containers_json,
    parse_http_response, parse_human_size_bytes, parse_images_json, parse_ls_la_output,
    parse_networks_json, parse_stats_json, parse_version_json, parse_volumes_json,
    ContainerFileEntry, ContainerInfo, ContainerPort, ContainerRuntime, ContainerStats,
    DockerClient, DockerCommandSpec, EngineVersionInfo, ImageInfo, NetworkInfo, VolumeInfo,
};
pub use compose::{
    compose_run_markers, discover_compose_files, excluded_volume_dirs, parse_compose_file,
    parse_compose_yaml, BuildConfig, ComposeProject, ComposeRunMarker, ComposeRunMarkerKind,
    ComposeService, PortMapping, VolumeMount,
};
pub use error::{DockerError, DockerResult};

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_COMPOSE: &str = r#"
name: glcode-demo
services:
  postgres:
    image: postgres:16-alpine
    ports:
      - "127.0.0.1:5432:5432"
    environment:
      POSTGRES_DB: app_db
      POSTGRES_USER: postgres
      POSTGRES_PASSWORD: dev
    volumes:
      - ./pgdata:/var/lib/postgresql/data
      - type: bind
        source: ./data/postgres
        target: /var/lib/postgresql/archive
        read_only: true
      - pg_named_vol:/var/lib/postgresql/backups

  redis:
    image: redis:7-alpine
    ports:
      - target: 6379
        published: 6379
        protocol: tcp
    volumes:
      - ./redis-data:/data:rw

  api:
    build:
      context: ./services/api
      dockerfile: Dockerfile.dev
      target: dev
      args:
        GO_VERSION: "1.23"
    ports:
      - "8080:8080/tcp"
    environment:
      - APP_ENV=development
      - DB_HOST=postgres
      - REDIS_HOST=redis
    depends_on:
      postgres:
        condition: service_healthy
      redis:
        condition: service_started
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock:ro
      - ./nginx.conf:/etc/nginx/nginx.conf:ro

  swoole:
    image: phpswoole/swoole:php8.3-alpine
    working_dir: /var/www/html
    command: php server.php
    ports:
      - "9501:9501"
    depends_on:
      - postgres
      - redis
    volumes:
      - .:/var/www/html

volumes:
  pg_named_vol:
    driver: local

networks:
  backend:
    driver: bridge
"#;

    #[test]
    fn parse_multi_service_compose_yaml_volumes_and_run_markers() {
        let project = parse_compose_yaml(SAMPLE_COMPOSE).unwrap();
        assert_eq!(project.name.as_deref(), Some("glcode-demo"));
        assert_eq!(project.services.len(), 4);
        assert_eq!(project.named_volumes, vec!["pg_named_vol"]);
        assert_eq!(project.networks, vec!["backend"]);

        let pg = project.service("postgres").unwrap();
        assert_eq!(pg.image.as_deref(), Some("postgres:16-alpine"));
        assert_eq!(pg.line, 4);
        assert_eq!(pg.ports.len(), 1);
        assert_eq!(pg.ports[0].host_ip.as_deref(), Some("127.0.0.1"));
        assert_eq!(pg.ports[0].host_port.as_deref(), Some("5432"));
        assert_eq!(pg.ports[0].container_port, "5432");
        assert_eq!(
            pg.environment.get("POSTGRES_DB"),
            Some(&Some("app_db".to_string()))
        );
        assert_eq!(pg.volumes.len(), 3);
        assert!(pg.volumes[0].is_bind_mount);
        assert_eq!(pg.volumes[0].host_path, "./pgdata");
        assert!(pg.volumes[1].is_bind_mount);
        assert!(pg.volumes[1].read_only);
        assert_eq!(pg.volumes[1].host_path, "./data/postgres");
        assert!(!pg.volumes[2].is_bind_mount);

        let redis = project.service("redis").unwrap();
        assert_eq!(redis.ports.len(), 1);
        assert_eq!(redis.ports[0].host_port.as_deref(), Some("6379"));
        assert_eq!(redis.ports[0].container_port, "6379");

        let api = project.service("api").unwrap();
        let build = api.build.as_ref().unwrap();
        assert_eq!(build.context, "./services/api");
        assert_eq!(build.dockerfile.as_deref(), Some("Dockerfile.dev"));
        assert_eq!(build.target.as_deref(), Some("dev"));
        assert_eq!(
            build.args.get("GO_VERSION").map(String::as_str),
            Some("1.23")
        );
        assert_eq!(
            api.environment.get("APP_ENV"),
            Some(&Some("development".to_string()))
        );
        assert_eq!(api.depends_on, vec!["postgres", "redis"]);

        let swoole = project.service("swoole").unwrap();
        assert_eq!(
            swoole.image.as_deref(),
            Some("phpswoole/swoole:php8.3-alpine")
        );
        assert_eq!(swoole.working_dir.as_deref(), Some("/var/www/html"));
        assert_eq!(swoole.command.as_deref(), Some("php server.php"));
        assert_eq!(swoole.depends_on, vec!["postgres", "redis"]);

        // Excluded host volume directories:
        // Must include ./pgdata, ./data/postgres, ./redis-data; must skip named volume,
        // absolute socket path, single config file, and workspace root `.`.
        let excluded = excluded_volume_dirs(&project);
        assert_eq!(
            excluded,
            vec!["./data/postgres", "./pgdata", "./redis-data"]
        );

        // Gutter Run Line Markers
        let markers = compose_run_markers(&project, "compose.yaml");
        assert_eq!(markers.len(), 8);
        let pg_up = markers
            .iter()
            .find(|m| m.service == "postgres" && m.kind == ComposeRunMarkerKind::Up)
            .unwrap();
        assert_eq!(pg_up.line, pg.line);
        assert_eq!(pg_up.display_name, "docker compose up postgres");
        assert_eq!(
            pg_up.command,
            vec!["docker", "compose", "-f", "compose.yaml", "up", "postgres"]
        );

        let swoole_logs = markers
            .iter()
            .find(|m| m.service == "swoole" && m.kind == ComposeRunMarkerKind::Logs)
            .unwrap();
        assert_eq!(swoole_logs.line, swoole.line);
        assert_eq!(swoole_logs.display_name, "docker compose logs -f swoole");
        assert_eq!(
            swoole_logs.command,
            vec![
                "docker",
                "compose",
                "-f",
                "compose.yaml",
                "logs",
                "-f",
                "swoole"
            ]
        );
    }

    #[test]
    fn parse_docker_engine_json_responses_and_http_chunked() {
        let containers_json = r#"[
            {
                "Id": "abcdef1234567890fedcba",
                "Names": ["/glcode-postgres"],
                "Image": "postgres:16-alpine",
                "State": "running",
                "Status": "Up 2 hours",
                "Created": 1733080000,
                "Ports": [{"IP": "127.0.0.1", "PrivatePort": 5432, "PublicPort": 5432, "Type": "tcp"}],
                "Labels": {"com.docker.compose.service": "postgres"}
            }
        ]"#;
        let containers = parse_containers_json(containers_json).unwrap();
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].short_id, "abcdef123456");
        assert_eq!(containers[0].names, vec!["glcode-postgres"]);
        assert_eq!(containers[0].ports[0].public_port, Some(5432));

        let images = parse_images_json(
            r#"[{"Id":"sha256:1234","RepoTags":["postgres:16-alpine"],"Size":250000000,"Created":1733000000}]"#,
        )
        .unwrap();
        assert_eq!(images[0].repo_tags, vec!["postgres:16-alpine"]);
        assert_eq!(images[0].size_bytes, 250000000);

        let volumes = parse_volumes_json(
            r#"{"Volumes":[{"Name":"pg_data","Driver":"local","Mountpoint":"/var/lib/docker/volumes/pg_data/_data","Labels":{"app":"glcode"}}]}"#,
        )
        .unwrap();
        assert_eq!(volumes[0].name, "pg_data");

        let networks = parse_networks_json(
            r#"[{"Id":"net123","Name":"glcode_backend","Driver":"bridge","Scope":"local"}]"#,
        )
        .unwrap();
        assert_eq!(networks[0].name, "glcode_backend");

        let ver = parse_version_json(
            r#"{"Version":"27.3.1","ApiVersion":"1.47","Os":"linux","Arch":"amd64"}"#,
        )
        .unwrap();
        assert_eq!(ver.version, "27.3.1");
        assert_eq!(ver.api_version, "1.47");

        // Chunked HTTP/1.1 decoding
        let chunked = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"ok\":t\r\n5\r\nrue}\n\r\n0\r\n\r\n";
        let (status, body) = parse_http_response(chunked).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "{\"ok\":true}\n");
    }

    #[cfg(unix)]
    #[test]
    fn native_unix_socket_http_roundtrip() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;
        use std::thread;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sock_path = std::env::temp_dir().join(format!("glcode_docker_mock_{nanos}.sock"));
        let _ = std::fs::remove_file(&sock_path);

        let listener = UnixListener::bind(&sock_path).unwrap();
        let server_handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("GET /version HTTP/1.1\r\n"));
            let body = r#"{"Version":"27.4.0","ApiVersion":"1.47","Os":"linux","Arch":"arm64"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let client = DockerClient::with_socket(ContainerRuntime::DockerEngine, &sock_path);
        let version = client.engine_version().unwrap();
        server_handle.join().unwrap();
        let _ = std::fs::remove_file(&sock_path);

        assert_eq!(version.version, "27.4.0");
        assert_eq!(version.arch, "arm64");
    }

    #[test]
    fn runtime_command_generation_and_ls_parsing() {
        let podman = DockerClient::new(ContainerRuntime::Podman);
        let exec = podman.exec_command("app-1", &["bash"], true);
        assert_eq!(exec.program, "podman");
        assert_eq!(exec.args, vec!["exec", "-it", "app-1", "bash"]);

        let remote = DockerClient::new(ContainerRuntime::RemoteSsh("deploy@prod.internal".into()));
        let logs = remote.logs_command("api", true, Some(200));
        assert_eq!(logs.program, "docker");
        assert_eq!(logs.args, vec!["logs", "-f", "--tail", "200", "api"]);
        assert_eq!(
            logs.env.get("DOCKER_HOST").map(String::as_str),
            Some("ssh://deploy@prod.internal")
        );

        let up = remote.compose_up_command(Some("compose.yaml"), &["postgres", "redis"], true);
        assert_eq!(
            up.args,
            vec![
                "compose",
                "-f",
                "compose.yaml",
                "up",
                "-d",
                "postgres",
                "redis"
            ]
        );

        let ls_out = "\
total 16
drwxr-xr-x 2 root root 4096 Dec  1 12:00 .
drwxr-xr-x 5 root root 4096 Dec  1 12:00 ..
drwxr-xr-x 2 app  app  4096 Dec  1 12:00 config
-rw-r--r-- 1 app  app  1284 Dec  1 12:00 server.php
";
        let files = parse_ls_la_output("/var/www/html", ls_out);
        assert_eq!(files.len(), 2);
        assert!(files[0].is_dir);
        assert_eq!(files[0].path, "/var/www/html/config");
        assert!(!files[1].is_dir);
        assert_eq!(files[1].size, 1284);
        assert_eq!(files[1].path, "/var/www/html/server.php");

        // Verify build fields appearing after `args:` are still parsed on the build block.
        let yaml = r#"
services:
  web:
    build:
      context: ./web
      args:
        NODE_ENV: production
      dockerfile: Dockerfile.web
"#;
        let parsed = parse_compose_yaml(yaml).unwrap();
        let web_build = parsed.service("web").unwrap().build.as_ref().unwrap();
        assert_eq!(
            web_build.args.get("NODE_ENV").map(String::as_str),
            Some("production")
        );
        assert_eq!(web_build.dockerfile.as_deref(), Some("Dockerfile.web"));
    }

    #[test]
    fn parses_cli_fallback_json_stats_and_desktop_commands() {
        let stats_ndjson = r#"{"ID":"abc123456789","Name":"api","CPUPerc":"12.40%","MemUsage":"128MiB / 8GiB","MemPerc":"1.56%","NetIO":"1.2MB / 540kB","BlockIO":"0B / 4.1MB","PIDs":"14"}"#;
        let stats = parse_stats_json(stats_ndjson).unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].name, "api");
        assert_eq!(stats[0].cpu_perc, "12.40%");
        assert_eq!(stats[0].pids, "14");

        let ps_ndjson = r#"{"ID":"deadbeef1234567890","Names":"web-app","Image":"nginx:alpine","State":"running","Status":"Up 3 hours","Ports":"0.0.0.0:8080->80/tcp, 443/tcp","Labels":"com.docker.compose.service=web"}"#;
        let containers = parse_cli_ps_json(ps_ndjson).unwrap();
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].names, vec!["web-app"]);
        assert_eq!(containers[0].ports.len(), 2);
        assert_eq!(containers[0].ports[0].public_port, Some(8080));
        assert_eq!(containers[0].ports[0].private_port, 80);
        assert_eq!(
            containers[0]
                .labels
                .get("com.docker.compose.service")
                .map(String::as_str),
            Some("web")
        );

        let images = parse_cli_images_json(
            r#"{"ID":"sha256:aaa","Repository":"redis","Tag":"7-alpine","Size":"41.5MB"}"#,
        )
        .unwrap();
        assert_eq!(images[0].repo_tags, vec!["redis:7-alpine"]);
        assert_eq!(images[0].size_bytes, 41_500_000);
        assert_eq!(format_bytes_human(images[0].size_bytes), "41.5 MB");

        let client = DockerClient::new(ContainerRuntime::DockerEngine);
        let run_spec = client.run_container_command(
            "redis:7-alpine",
            Some("my-redis"),
            &["6379:6379".into()],
            &["REDIS_ARGS=--save".into()],
            &[],
            true,
        );
        assert_eq!(
            run_spec.args,
            vec![
                "run",
                "-d",
                "--name",
                "my-redis",
                "-p",
                "6379:6379",
                "-e",
                "REDIS_ARGS=--save",
                "redis:7-alpine"
            ]
        );
        let sh_spec = client.exec_shell_command("my-redis", "/bin/sh", Some("root"));
        assert_eq!(
            sh_spec.args,
            vec!["exec", "-it", "-u", "root", "my-redis", "/bin/sh"]
        );
    }
}
