//! `ConvertUtils` 无状态工具入口定义。
//!
//! 与 `ConfigUtils` 一样，`ConvertUtils` 不保存全局可变状态，也不需要实例化。
//! 整数、浮点和 UUID 的后端实现分别位于 [`crate::convert`] 子模块；本文件定义
//! `ConvertUtils`，并由 [`crate::utils`] 统一重导出为公共工具入口 `axutils::utils::ConvertUtils`。

/// 提供整数、浮点数和 UUID 转换入口的无状态工具类。
///
/// `ConvertUtils` 不保存解析器、全局 buffer 或运行时状态。可用的关联方法由对应 feature
/// 决定：`itoa` 提供整数方法，`ryu`/`zmij` 提供浮点方法，`uuid` 提供 UUID 方法。
///
/// # Examples
///
/// ```
/// use axutils::utils::ConvertUtils;
///
/// let _utils = ConvertUtils;
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct ConvertUtils;
