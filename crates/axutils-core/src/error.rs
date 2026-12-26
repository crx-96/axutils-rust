//! 跨子包统一的脱敏错误分类与错误元数据契约。
//!
//! 所有领域错误枚举都应实现 [`ErrorMeta`]，向调用方、重试策略和可观测性系统提供稳定、
//! 不含敏感业务值的错误分类与错误码。

use std::{error::Error, fmt};

/// 跨领域共享的高层错误分类。
///
/// 分类语义与具体传输协议或底层库解耦，便于调用方统一制定重试、熔断、告警和 HTTP/RPC
/// 状态映射策略。枚举标注 `#[non_exhaustive]`，后续次版本可扩展新分类而不破坏匹配。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum ErrorCategory {
    /// 调用方输入参数不合法、越界或违反前置条件。
    InvalidInput,
    /// 配置缺失、格式无效或未完成必要的初始化契约。
    Config,
    /// 操作超过调用方或底层客户端设定的时间预算。
    Timeout,
    /// 触发本地或远端限流、配额上限或并发准入饱和。
    RateLimited,
    /// 远端服务、连接池或本地关键资源暂时不可用。
    Unavailable,
    /// 唯一性约束、乐观锁、事务序列化或键占用等状态冲突。
    Conflict,
    /// 认证失败、签名无效、令牌过期或权限不足。
    Auth,
    /// 序列化、反序列化、编码或协议帧解码失败。
    Codec,
    /// 文件系统或底层网络读写 I/O 失败。
    Io,
    /// 未归入上述外部原因的内部状态错误或不可恢复故障。
    Internal,
}

impl ErrorCategory {
    /// 返回用于日志、指标与告警的稳定小写蛇形分类名。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::Config => "config",
            Self::Timeout => "timeout",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "unavailable",
            Self::Conflict => "conflict",
            Self::Auth => "auth",
            Self::Codec => "codec",
            Self::Io => "io",
            Self::Internal => "internal",
        }
    }
}

impl fmt::Display for ErrorCategory {
    /// 以稳定蛇形字符串输出错误分类，不含任何运行时业务数据。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 所有 `axutils` 领域错误统一实现的脱敏元数据契约。
///
/// 实现者必须保证 [`Self::error_code`]、[`fmt::Display`]、[`fmt::Debug`] 与
/// [`Error::source`] 全链路脱敏，不泄露密钥、密码、连接 URL、敏感路径或未经脱敏的底层错误文本。
pub trait ErrorMeta: Error + Send + Sync + 'static {
    /// 返回当前错误对应的高层稳定分类。
    fn category(&self) -> ErrorCategory;

    /// 返回当前错误对应的稳定脱敏错误码（建议使用小写蛇形命名，如 `"http_timeout"`）。
    fn error_code(&self) -> &'static str;

    /// 判断当前错误在常规退避策略下是否具备可重试语义。
    ///
    /// 默认将 [`ErrorCategory::Timeout`]、[`ErrorCategory::RateLimited`] 与
    /// [`ErrorCategory::Unavailable`] 判定为可重试；具体错误枚举可按自身语义覆盖。
    fn is_retryable(&self) -> bool {
        matches!(
            self.category(),
            ErrorCategory::Timeout | ErrorCategory::RateLimited | ErrorCategory::Unavailable
        )
    }

    /// 判断当前错误是否属于超时类别。
    fn is_timeout(&self) -> bool {
        self.category() == ErrorCategory::Timeout
    }
}
