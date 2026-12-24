//! 日志配置、错误与同步 tracing subscriber 初始化入口。
//!
//! 本模块只在 `logging` feature 下编译。它不会在库加载时自动安装全局 subscriber；应用必须
//! 显式调用 [`crate::utils::LogUtils::init`]。初始化成功后 subscriber 与文件 writer 会持续到进程结束，
//! 不能 reset、replace 或重新配置。

mod config;
mod error;
pub(crate) mod facade;

pub use config::{LogConfig, LogFileConfig, LogLevel, LogRotation};
pub use error::LogError;
