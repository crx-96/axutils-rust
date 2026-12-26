//! `axutils` 4.0 工作区内部自动化工具（`cargo xtask`）。
//!
//! 当前提供以下子命令：
//! - `check-deps`：通过单次 `cargo metadata --format-version 1 --offline` 校验四层单向 DAG、
//!   子包内部依赖白名单、默认零外部依赖契约与已退役旧依赖禁令；
//! - `check-docs`：将 `docs/examples/*.md` 合并生成为单一临时 Workspace 执行最小 feature
//!   隔离编译检查与 `compile_fail` 负向断言；
//! - `live-env [up|down|status]`：编排 `docker/compose.services.yml` 受控外部服务测试栈。

#![cfg_attr(not(test), forbid(unsafe_code))]
#![warn(missing_docs, missing_debug_implementations, unreachable_pub)]

mod check_deps;
mod check_docs;
mod live_env;

use std::{env, process::ExitCode};

/// CLI 入口：分发 `cargo xtask` 子命令并将错误以清晰中文诊断输出到 stderr。
fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check-deps") => {
            let verbose = args
                .iter()
                .skip(1)
                .any(|arg| arg == "--verbose" || arg == "-v");
            match check_deps::run(verbose) {
                Ok(report) => {
                    println!(
                        "check-deps 通过：共核验 {} 个工作区成员，执行 {} 项规则检查，0 违规。",
                        report.checked_packages, report.checks_executed
                    );
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("check-deps 失败：\n{error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("check-docs") => match check_docs::run(&args[1..]) {
            Ok(report) => {
                println!(
                    "check-docs 通过：共扫描 {} 篇文档，正向 check {} 项，compile_fail {} 项。",
                    report.files_scanned, report.checked_examples, report.compile_fail_examples
                );
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("check-docs 失败：\n{error}");
                ExitCode::FAILURE
            }
        },
        Some("live-env") => match live_env::run(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("live-env 失败：{error}");
                ExitCode::FAILURE
            }
        },
        Some("-h" | "--help" | "help") | None => {
            print_usage();
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("未知子命令：{other}");
            print_usage();
            ExitCode::FAILURE
        }
    }
}

/// 输出 `cargo xtask` 支持的命令说明。
fn print_usage() {
    println!(
        "用法: cargo xtask <子命令> [选项]\n\n子命令:\n  check-deps [--verbose|-v]              基于单次 cargo metadata 校验 4.0 分层 DAG 与依赖隔离规则\n  check-docs [--dir <PATH>]              解析并编译 docs/examples/*.md 示例（单临时 Workspace）\n  live-env <up|down|status> [SERVICES…]  编排 docker/compose.services.yml 受控测试服务栈"
    );
}
