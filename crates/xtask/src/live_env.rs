//! 受控外部服务测试栈编排子命令（`cargo xtask live-env [up|down|status]`）。
//!
//! 仅管理 `docker/compose.services.yml` 与固定项目名 `axutils-live-env` 下的容器与临时卷，
//! 严禁关闭宿主机共享的 Docker Desktop 守护进程或执行 `wsl --shutdown`。

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// 受控外部服务 Compose 编排文件相对仓库根目录的路径。
const COMPOSE_FILE: &str = "docker/compose.services.yml";

/// 固定 Compose 项目名，隔离容器与网络命名空间。
const PROJECT_NAME: &str = "axutils-live-env";

/// 受支持的服务名称白名单（与 `docker/compose.services.yml` 保持一致）。
const KNOWN_SERVICES: &[&str] = &["postgres", "mysql", "redis", "redis-cluster", "mailpit"];

/// `live-env` 支持的子操作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LiveEnvAction {
    /// 启动全部或指定子集服务并等待健康检查就绪。
    Up,
    /// 销毁本测试栈容器、网络与临时卷（不影响共享 Docker 守护进程）。
    Down,
    /// 查看本测试栈容器当前运行与健康状态。
    Status,
}

/// 解析 `live-env` 子命令参数。
///
/// `up` 与 `status` 允许附带已知服务名子集；`down` 作用于整个测试栈以防残留孤儿容器或临时卷。
pub(crate) fn parse_args(args: &[String]) -> Result<(LiveEnvAction, Vec<String>), String> {
    let Some(action_raw) = args.first().map(String::as_str) else {
        return Err(String::from(
            "缺少 live-env 子操作；可选值：up、down、status",
        ));
    };

    let action = match action_raw {
        "up" => LiveEnvAction::Up,
        "down" => LiveEnvAction::Down,
        "status" => LiveEnvAction::Status,
        other => {
            return Err(format!(
                "不支持的 live-env 子操作 `{other}`；可选值：up、down、status"
            ));
        }
    };

    let services: Vec<String> = args.iter().skip(1).cloned().collect();
    if matches!(action, LiveEnvAction::Down) && !services.is_empty() {
        return Err(String::from(
            "`live-env down` 会完整销毁本测试栈容器与临时卷，不支持指定部分服务名",
        ));
    }

    for service in &services {
        if !KNOWN_SERVICES.contains(&service.as_str()) {
            return Err(format!(
                "未知服务名 `{service}`；可选服务：{KNOWN_SERVICES:?}"
            ));
        }
    }

    Ok((action, services))
}

/// 构造 `docker compose` 参数列表。
fn compose_args(action: LiveEnvAction, compose_path: &Path, services: &[String]) -> Vec<String> {
    let mut cmd = vec![
        String::from("compose"),
        String::from("-f"),
        compose_path.to_string_lossy().into_owned(),
        String::from("-p"),
        String::from(PROJECT_NAME),
    ];

    match action {
        LiveEnvAction::Up => {
            cmd.push(String::from("up"));
            cmd.push(String::from("-d"));
            cmd.push(String::from("--wait"));
            cmd.extend(services.iter().cloned());
        }
        LiveEnvAction::Down => {
            cmd.push(String::from("down"));
            cmd.push(String::from("-v"));
            cmd.push(String::from("--remove-orphans"));
        }
        LiveEnvAction::Status => {
            cmd.push(String::from("ps"));
            cmd.extend(services.iter().cloned());
        }
    }

    cmd
}

/// 定位工作区根目录（基于 `CARGO_MANIFEST_DIR` 向上两级）。
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("xtask must live under crates/xtask")
        .to_path_buf()
}

/// 提取子进程输出中首个非空行并做长度截断，用于脱敏诊断提示。
fn first_non_empty_line(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let truncated: String = line.chars().take(200).collect();
    Some(truncated)
}

/// 依据 `docker info` 的退出码与首行输出构造可操作的中文诊断信息。
fn format_docker_probe_error(code: Option<i32>, stderr: &[u8], stdout: &[u8]) -> String {
    let detail = first_non_empty_line(stderr).or_else(|| first_non_empty_line(stdout));
    let is_permission_denied = detail.as_deref().is_some_and(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("permission denied") || lower.contains("access is denied")
    });

    if is_permission_denied {
        let reason = detail.as_deref().unwrap_or("permission denied");
        return format!(
            "当前 `xtask` 进程无权访问 Docker 管道（退出码 {code:?}：{reason}）；\
请确认当前用户具有 Docker 权限（Windows 上也请检查工作区 `target/` 是否继承了 \
`Mandatory Label\\Low Mandatory Level` 导致子进程被降权，可由管理员核查目录完整性标签或将 \
`CARGO_TARGET_DIR` 指向常规完整性目录后重试）"
        );
    }

    match detail {
        Some(line) => format!(
            "Docker 守护进程未运行或当前不可用（退出码 {code:?}：{line}），请先手动启动 Docker Desktop 后重试"
        ),
        None => format!(
            "Docker 守护进程未运行或当前不可用（退出码 {code:?}），请先手动启动 Docker Desktop 后重试"
        ),
    }
}

/// 校验 Docker CLI 与守护进程当前是否可用，给出区分未安装、权限拒绝与未启动的中文提示。
fn check_docker_available() -> Result<(), String> {
    let output: Output = Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
        .map_err(|error| format!("无法执行 docker CLI（请确认已安装 Docker）: {error}"))?;

    if !output.status.success() {
        return Err(format_docker_probe_error(
            output.status.code(),
            &output.stderr,
            &output.stdout,
        ));
    }

    Ok(())
}

/// 打印已启动测试服务的回环端点摘要（仅含受控测试占位标识，严禁输出真实凭据）。
fn print_ready_endpoints(services: &[String]) {
    let show = |name: &str| services.is_empty() || services.iter().any(|s| s == name);

    println!("axutils-live-env 已就绪（仅绑定 127.0.0.1，全部使用 tmpfs 内存盘与测试占位凭据）：");
    if show("postgres") {
        println!("  - postgres:      127.0.0.1:5432 (db=axutils_test, user=axutils)");
    }
    if show("mysql") {
        println!("  - mysql:         127.0.0.1:3306 (db=axutils_test, user=axutils)");
    }
    if show("redis") {
        println!("  - redis:         127.0.0.1:6379 (no persistence)");
    }
    if show("redis-cluster") {
        println!("  - redis-cluster: 127.0.0.1:7001-7003 (3 primaries)");
    }
    if show("mailpit") {
        println!("  - mailpit:       SMTP 127.0.0.1:1025, Web/API 127.0.0.1:8025");
    }
}

/// 执行 `cargo xtask live-env`。
pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (action, services) = parse_args(args)?;
    let compose_path = repo_root().join(COMPOSE_FILE);
    if !compose_path.is_file() {
        return Err(format!("未找到编排文件：{}", compose_path.display()));
    }

    check_docker_available()?;

    let docker_args = compose_args(action, &compose_path, &services);
    let status = Command::new("docker")
        .args(&docker_args)
        .status()
        .map_err(|error| format!("启动 docker compose 失败: {error}"))?;

    if !status.success() {
        return Err(format!(
            "docker compose 执行失败（退出码 {:?}）",
            status.code()
        ));
    }

    if matches!(action, LiveEnvAction::Up) {
        print_ready_endpoints(&services);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        LiveEnvAction, PROJECT_NAME, compose_args, first_non_empty_line, format_docker_probe_error,
        parse_args,
    };

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| String::from(*item)).collect()
    }

    #[test]
    fn parses_actions_and_service_subsets() {
        assert_eq!(
            parse_args(&args(&["up"])).unwrap(),
            (LiveEnvAction::Up, vec![])
        );
        assert_eq!(
            parse_args(&args(&["up", "postgres", "redis"])).unwrap(),
            (LiveEnvAction::Up, args(&["postgres", "redis"]))
        );
        assert_eq!(
            parse_args(&args(&["status", "mailpit"])).unwrap(),
            (LiveEnvAction::Status, args(&["mailpit"]))
        );
        assert_eq!(
            parse_args(&args(&["down"])).unwrap(),
            (LiveEnvAction::Down, vec![])
        );
    }

    #[test]
    fn rejects_invalid_actions_or_services() {
        assert!(parse_args(&[]).is_err());
        assert!(parse_args(&args(&["restart"])).is_err());
        assert!(parse_args(&args(&["up", "unknown-db"])).is_err());
        assert!(parse_args(&args(&["down", "redis"])).is_err());
    }

    #[test]
    fn builds_expected_compose_commands() {
        let path = Path::new("docker/compose.services.yml");
        assert_eq!(
            compose_args(LiveEnvAction::Up, path, &args(&["redis"])),
            args(&[
                "compose",
                "-f",
                "docker/compose.services.yml",
                "-p",
                PROJECT_NAME,
                "up",
                "-d",
                "--wait",
                "redis"
            ])
        );
        assert_eq!(
            compose_args(LiveEnvAction::Down, path, &[]),
            args(&[
                "compose",
                "-f",
                "docker/compose.services.yml",
                "-p",
                PROJECT_NAME,
                "down",
                "-v",
                "--remove-orphans"
            ])
        );
        assert_eq!(
            compose_args(LiveEnvAction::Status, path, &[]),
            args(&[
                "compose",
                "-f",
                "docker/compose.services.yml",
                "-p",
                PROJECT_NAME,
                "ps"
            ])
        );
    }

    #[test]
    fn formats_docker_probe_diagnostics_with_stderr_and_permission_hint() {
        assert_eq!(
            first_non_empty_line(b"\n  \r\n  first line  \nsecond line\n"),
            Some(String::from("first line"))
        );
        assert_eq!(first_non_empty_line(b"  \r\n\t "), None);

        let long_line = "x".repeat(250);
        assert_eq!(
            first_non_empty_line(long_line.as_bytes())
                .unwrap()
                .chars()
                .count(),
            200
        );

        let perm_err = format_docker_probe_error(
            Some(1),
            b"permission denied while trying to connect to the docker API at npipe:////./pipe/dockerDesktopLinuxEngine\n",
            b"",
        );
        assert!(perm_err.contains("无权访问 Docker 管道"));
        assert!(perm_err.contains("Low Mandatory Level"));
        assert!(perm_err.contains("permission denied"));

        let daemon_err =
            format_docker_probe_error(Some(1), b"", b"Cannot connect to the Docker daemon\n");
        assert!(daemon_err.contains("Cannot connect to the Docker daemon"));
        assert!(daemon_err.contains("手动启动 Docker Desktop"));

        let empty_err = format_docker_probe_error(Some(127), b"", b"");
        assert!(empty_err.contains("Some(127)"));
        assert!(empty_err.contains("手动启动 Docker Desktop"));
    }
}
