//! 文本处理与随机采样子包统一脱敏错误类型。
//!
//! 所有错误变体均仅携带静态语义分类，`Display`、`Debug` 与 [`Error::source`] 严禁泄露任何
//! 原始输入文本、模板原文或业务上下文数值。

use std::{error::Error, fmt};

use axutils_core::error::{ErrorCategory, ErrorMeta};

/// `axutils-text` 常规文本处理与非密码学随机采样共享的错误类型。
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextError {
    /// 随机数区间起点大于终点，或底层分布无法构造均匀区间。
    #[cfg(feature = "rand")]
    #[cfg_attr(docsrs, doc(cfg(feature = "rand")))]
    InvalidRandomRange,
    /// 浮点随机区间包含 `NaN` 或正负无穷。
    #[cfg(feature = "rand")]
    #[cfg_attr(docsrs, doc(cfg(feature = "rand")))]
    NonFiniteFloatRange,
    /// 输出缓冲区容量计算溢出或内存预留失败。
    CapacityExceeded,
}

impl fmt::Display for TextError {
    /// 输出稳定脱敏错误说明，不包含任何运行时输入数据。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(feature = "rand")]
            Self::InvalidRandomRange => f.write_str("the random range is invalid"),
            #[cfg(feature = "rand")]
            Self::NonFiniteFloatRange => f.write_str("the float range must be finite"),
            Self::CapacityExceeded => f.write_str("output capacity exceeded"),
        }
    }
}

impl Error for TextError {}

impl ErrorMeta for TextError {
    /// 返回稳定脱敏错误分类；所有变体均为调用方输入或区间契约问题。
    fn category(&self) -> ErrorCategory {
        ErrorCategory::InvalidInput
    }

    /// 返回稳定小写蛇形错误码。
    fn error_code(&self) -> &'static str {
        match self {
            #[cfg(feature = "rand")]
            Self::InvalidRandomRange => "text_invalid_random_range",
            #[cfg(feature = "rand")]
            Self::NonFiniteFloatRange => "text_non_finite_float_range",
            Self::CapacityExceeded => "text_capacity_exceeded",
        }
    }
}
