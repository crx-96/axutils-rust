//! 下游真实消费者跨 crate 编译与行为契约测试。
//!
//! 复用 `tests/fixtures/` 中受 Git 跟踪的下游 fixture（`config/arbitrary_precision`、
//! `http_compression`、`scheduler_abort`），所有子 `cargo` 进程强制携带 `--offline` 与
//! `-j 6` 限流并在 `CARGO_TARGET_TMPDIR` 下复用隔离 target 目录、退出后自动清理临时副本。

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, id},
    sync::atomic::{AtomicUsize, Ordering},
};

/// 临时目录自增编号，保证并行用例互不覆盖。
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// 临时工作目录守卫，退出或 panic 时自动清理副本。
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("downstream-contracts");
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("{prefix}-{}-{seq}", id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("创建下游契约临时目录");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 递归复制 fixture 目录（跳过嵌套 `target/`）。
fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("创建目标目录");
    for entry in fs::read_dir(src).expect("读取 fixture 目录") {
        let entry = entry.expect("读取目录项");
        let name = entry.file_name();
        if name == "target" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(name);
        if entry.file_type().expect("读取文件类型").is_dir() {
            copy_dir_recursive(&from, &to);
        } else {
            fs::copy(&from, &to).expect("复制 fixture 文件");
        }
    }
}

/// 重写临时副本中的相对 `axutils` 路径依赖为仓库根绝对路径，避免副本迁出后路径失效。
fn rewrite_axutils_path(manifest: &Path) {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .to_string_lossy()
        .replace('\\', "/");
    let content = fs::read_to_string(manifest).expect("读取 fixture Cargo.toml");
    let mut rewritten = content
        .replace("path = \"../../../..\"", &format!("path = \"{repo_root}\""))
        .replace("path = \"../../..\"", &format!("path = \"{repo_root}\""));
    // 独立临时工程声明空 `[workspace]` 防止向上并入父工作区，并关闭第三方包 debug 避免 Windows 中文路径 MSVC D8050。
    if !rewritten.contains("[workspace]") {
        rewritten.push_str(
            "\n[workspace]\n\n[profile.dev.package.\"*\"]\ndebug = false\n\n[profile.test.package.\"*\"]\ndebug = false\n",
        );
    }
    fs::write(manifest, rewritten).expect("写入临时 fixture Cargo.toml");
}

/// 在隔离临时目录与受限并发（`-j 6 --offline`）下运行单个下游 fixture。
fn run_downstream_fixture(fixture_rel: &str, subcommand: &str, feature_sets: &[&str]) {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src_dir = repo_root.join("tests").join("fixtures").join(fixture_rel);
    let safe_name = fixture_rel.replace(['/', '\\'], "_");
    let temp = TempDirGuard::new(&safe_name);
    copy_dir_recursive(&src_dir, temp.path());

    let manifest = temp.path().join("Cargo.toml");
    rewrite_axutils_path(&manifest);

    // 将根仓库锁文件（若存在）复用到独立工程，保障 `--offline` 解析顺畅。
    let root_lock = repo_root.join("Cargo.lock");
    if root_lock.exists() {
        let _ = fs::copy(&root_lock, temp.path().join("Cargo.lock"));
    }

    let shared_target = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("downstream-contracts-target")
        .join(&safe_name);

    for &features in feature_sets {
        let mut cmd = Command::new("cargo");
        cmd.args([subcommand, "--offline", "--no-default-features", "-j", "6"])
            .arg("--manifest-path")
            .arg(&manifest)
            .arg("--target-dir")
            .arg(&shared_target)
            .env("CARGO_TERM_COLOR", "never");
        if env::var_os("AWS_LC_SYS_PREBUILT_NASM").is_none()
            && env::var_os("AWS_LC_SYS_NO_ASM").is_none()
        {
            cmd.env("AWS_LC_SYS_PREBUILT_NASM", "1");
        }
        if !features.is_empty() {
            cmd.arg("--features").arg(features);
        }
        if subcommand == "test" {
            cmd.args(["--", "--test-threads=1"]);
        }
        let output = cmd.output().expect("启动下游契约子 cargo 进程");
        assert!(
            output.status.success(),
            "下游契约 fixture `{fixture_rel}` (features={features:?}) 执行失败: {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
#[ignore = "spawns offline cargo subprocess for serde_json arbitrary_precision & JWT provider contract"]
fn config_and_jwt_downstream_arbitrary_precision_contract() {
    run_downstream_fixture(
        "config/arbitrary_precision",
        "test",
        &["", "jwt", "jwt-dual-provider"],
    );
}

#[test]
#[ignore = "spawns offline cargo subprocess for HTTP compression feature unification contract"]
fn http_downstream_compression_contract() {
    run_downstream_fixture("http_compression", "test", &["", "compression"]);
}

#[test]
#[ignore = "spawns offline cargo subprocess for panic=abort scheduler runtime contract"]
fn scheduler_abort_runtime_contract() {
    run_downstream_fixture("scheduler_abort", "run", &[""]);
}

#[test]
fn retired_legacy_features_are_absent_from_root_manifest() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let manifest = fs::read_to_string(manifest_path).expect("读取根 Cargo.toml");
    let features_section = manifest
        .split("[features]")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("根 Cargo.toml 应包含 [features] 段");

    let defined_keys: Vec<&str> = features_section
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            trimmed.split_once('=').map(|(k, _)| k.trim())
        })
        .collect();

    for retired in [
        "ryu",
        "regex",
        "fs-temp-async",
        "logging",
        "tokio",
        "sqlx",
        "sqlx-postgres",
        "sqlx-mysql",
        "sqlx-sqlite",
        "http",
        "redis",
        "email",
        "itoa",
        "zmij",
        "uuid",
        "encoding_rs",
    ] {
        assert!(
            !defined_keys.contains(&retired),
            "已退役的 3.x feature `{retired}` 不应出现在 4.0 根门面 [features] 中"
        );
    }
}
