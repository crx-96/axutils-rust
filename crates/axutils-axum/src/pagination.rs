//! 通用分页模型与白名单排序解析辅助（启用 `pagination` feature 后可用）。
//!
//! 本模块仅依赖可选 `serde`，不引入 `validator`，也不内置任何业务最大页大小或历史默认值；
//! 业务方可在字段白名单 `FromStr` 与领域校验层自行定义合法字段与页大小上限。

use std::{error::Error, fmt, str::FromStr};

use axutils_core::error::{ErrorCategory, ErrorMeta};
use serde::{
    Deserialize, Deserializer,
    de::{Error as DeError, Visitor},
};

/// [`deserialize_sort`] 默认允许的原始排序查询字符串最大字节数（512 字节）。
pub const DEFAULT_SORT_MAX_BYTES: usize = 512;

/// 受控的排序方向枚举，不接受任意 SQL 片段。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SortDirection {
    /// 按字段值升序排列（`asc`）。
    Asc,
    /// 按字段值降序排列（`desc`）。
    Desc,
}

impl SortDirection {
    /// 返回小写协议方向字符串（`"asc"` 或 `"desc"`）。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

/// 已通过业务字段白名单解析的单项排序规则。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SortOrder<F> {
    /// 业务定义的可排序字段，查询层应将其映射为固定数据库列名。
    pub field: F,
    /// 该字段的升序或降序方向。
    pub direction: SortDirection,
}

/// 排序字符串解析失败原因（全链路脱敏，绝不回显原始输入文本）。
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SortParseError {
    /// 原始排序字符串为空。
    Empty,
    /// 原始排序字符串字节长度超过调用方指定的 `max_bytes` 上限。
    TooLong,
    /// 包含 NUL 字节、任意空白字符，或单项缺少 `field:direction` 冒号分隔。
    InvalidSyntax,
    /// 排序项中字段名为空（例如 `:asc`）。
    EmptyField,
    /// 字段名不在业务字段白名单 [`FromStr`] 中。
    UnknownField,
    /// 同一字段在排序列表中重复出现。
    DuplicateField,
    /// 排序方向不是协议约定的小写 `asc` 或 `desc`。
    InvalidDirection,
}

impl fmt::Display for SortParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "sort parameter must not be empty",
            Self::TooLong => "sort parameter exceeds maximum allowed byte length",
            Self::InvalidSyntax => "invalid sort parameter syntax",
            Self::EmptyField => "sort field must not be empty",
            Self::UnknownField => "unknown sort field",
            Self::DuplicateField => "duplicate sort field",
            Self::InvalidDirection => "invalid sort direction",
        })
    }
}

impl Error for SortParseError {}

impl ErrorMeta for SortParseError {
    fn category(&self) -> ErrorCategory {
        ErrorCategory::InvalidInput
    }

    fn error_code(&self) -> &'static str {
        match self {
            Self::Empty => "axum_sort_empty",
            Self::TooLong => "axum_sort_too_long",
            Self::InvalidSyntax => "axum_sort_invalid_syntax",
            Self::EmptyField => "axum_sort_empty_field",
            Self::UnknownField => "axum_sort_unknown_field",
            Self::DuplicateField => "axum_sort_duplicate_field",
            Self::InvalidDirection => "axum_sort_invalid_direction",
        }
    }

    fn is_retryable(&self) -> bool {
        false
    }
}

/// 按白名单解析逗号分隔的排序字符串（例如 `created_at:desc,id:asc`）。
///
/// 校验顺序：
/// 1. 拒绝空串（[`SortParseError::Empty`]）与超长串（[`SortParseError::TooLong`]）；
/// 2. 拒绝 NUL 字节与任意 Unicode 空白字符（[`SortParseError::InvalidSyntax`]）；
/// 3. 逐项按 `field:direction` 拆分，要求字段非空、命中 `F::from_str` 白名单且不重复、
///    方向严格为小写 `asc` 或 `desc`，并保持输入优先级顺序返回。
///
/// # Errors
///
/// 任意语法、长度、重复字段或白名单校验失败均返回脱敏的 [`SortParseError`]。
///
/// # Examples
///
/// ```
/// use std::str::FromStr;
/// use axutils_axum::pagination::{SortDirection, SortOrder, parse_sort};
///
/// #[derive(Debug, PartialEq, Eq)]
/// enum Field { Id, CreatedAt }
///
/// impl FromStr for Field {
///     type Err = ();
///     fn from_str(s: &str) -> Result<Self, Self::Err> {
///         match s {
///             "id" => Ok(Self::Id),
///             "created_at" => Ok(Self::CreatedAt),
///             _ => Err(()),
///         }
///     }
/// }
///
/// let orders = parse_sort::<Field>("created_at:desc,id:asc", 64).unwrap();
/// assert_eq!(
///     orders,
///     vec![
///         SortOrder { field: Field::CreatedAt, direction: SortDirection::Desc },
///         SortOrder { field: Field::Id, direction: SortDirection::Asc },
///     ]
/// );
/// ```
pub fn parse_sort<F>(raw: &str, max_bytes: usize) -> Result<Vec<SortOrder<F>>, SortParseError>
where
    F: FromStr + PartialEq,
{
    if raw.is_empty() {
        return Err(SortParseError::Empty);
    }
    if raw.len() > max_bytes {
        return Err(SortParseError::TooLong);
    }
    if raw.contains('\0') || raw.chars().any(char::is_whitespace) {
        return Err(SortParseError::InvalidSyntax);
    }

    let mut orders: Vec<SortOrder<F>> = Vec::new();
    for item in raw.split(',') {
        let (field, direction) = item.split_once(':').ok_or(SortParseError::InvalidSyntax)?;
        if field.is_empty() {
            return Err(SortParseError::EmptyField);
        }
        let field = field
            .parse::<F>()
            .map_err(|_| SortParseError::UnknownField)?;
        if orders.iter().any(|order| order.field == field) {
            return Err(SortParseError::DuplicateField);
        }
        let direction = match direction {
            "asc" => SortDirection::Asc,
            "desc" => SortDirection::Desc,
            _ => return Err(SortParseError::InvalidDirection),
        };
        orders.push(SortOrder { field, direction });
    }
    Ok(orders)
}

/// Serde 反序列化辅助：按 [`DEFAULT_SORT_MAX_BYTES`]（512 字节）上限解析排序字段列表。
///
/// 错误消息来自脱敏后的 [`SortParseError`]，绝不回显非法输入原文。
///
/// # Errors
///
/// 当输入不是合法字符串或 [`parse_sort`] 返回错误时返回反序列化错误。
pub fn deserialize_sort<'de, D, F>(deserializer: D) -> Result<Vec<SortOrder<F>>, D::Error>
where
    D: Deserializer<'de>,
    F: FromStr + PartialEq,
{
    let raw = String::deserialize(deserializer)?;
    parse_sort(&raw, DEFAULT_SORT_MAX_BYTES).map_err(DeError::custom)
}

/// 解析正整数查询参数，并将空字符串或非正整数（`<= 0`）归一为 `DEFAULT`。
///
/// 兼容 `serde_urlencoded`（含 `#[serde(flatten)]`）的字符串输入与 JSON 等格式的整数输入：
/// - 字符串输入为空串 `""` 时返回 `DEFAULT`；
/// - 非空字符串仅接受可选单个前导 `-` 加连续 ASCII 十进制数字，拒绝空白、前导 `+`、小数、
///   `null` 及 `i64` 溢出；
/// - 解析后的整数若 `<= 0` 则归一为 `DEFAULT`，正整数原样返回，由业务层自行校验最大页上限。
///
/// # Errors
///
/// 输入类型非法、非严格十进制整数或超出 `i64` 范围时返回脱敏反序列化错误。
pub fn deserialize_positive_or_default_i64<'de, D, const DEFAULT: i64>(
    deserializer: D,
) -> Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    struct PositiveOrDefaultVisitor<const DEFAULT: i64>;

    impl<const DEFAULT: i64> Visitor<'_> for PositiveOrDefaultVisitor<DEFAULT> {
        type Value = i64;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a decimal integer or empty string")
        }

        fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
        where
            E: DeError,
        {
            Ok(if value <= 0 { DEFAULT } else { value })
        }

        fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
        where
            E: DeError,
        {
            let parsed = i64::try_from(value).map_err(|_| E::custom("integer out of range"))?;
            Ok(if parsed <= 0 { DEFAULT } else { parsed })
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: DeError,
        {
            if value.is_empty() {
                return Ok(DEFAULT);
            }
            // 仅允许可选单个前导负号加纯 ASCII 数字，拒绝前导 `+`、空白或非数字字符。
            let digits = value.strip_prefix('-').unwrap_or(value);
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(E::custom("invalid integer"));
            }
            // 先完成完整 i64 范围解析，避免溢出值被静默回退为 DEFAULT。
            let parsed: i64 = value
                .parse()
                .map_err(|_| E::custom("integer out of range"))?;
            Ok(if parsed <= 0 { DEFAULT } else { parsed })
        }
    }

    deserializer.deserialize_any(PositiveOrDefaultVisitor::<DEFAULT>)
}

/// 通用分页参数模型（页码从 1 开始，不内置业务最大页大小）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Pagination {
    /// 从 1 开始的目标页码。
    pub page: i64,
    /// 单页最多返回的记录数量。
    pub page_size: i64,
}

impl Pagination {
    /// 创建分页参数实例。
    #[must_use]
    pub const fn new(page: i64, page_size: i64) -> Self {
        Self { page, page_size }
    }

    /// 安全计算零基查询偏移量 `(page - 1) * page_size`。
    ///
    /// 当 `page < 1`、`page_size < 1` 或乘法溢出 `i64` 时返回 `None`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_axum::pagination::Pagination;
    ///
    /// assert_eq!(Pagination::new(1, 20).checked_offset(), Some(0));
    /// assert_eq!(Pagination::new(3, 20).checked_offset(), Some(40));
    /// assert_eq!(Pagination::new(0, 20).checked_offset(), None);
    /// assert_eq!(Pagination::new(i64::MAX, 2).checked_offset(), None);
    /// ```
    #[must_use]
    pub const fn checked_offset(&self) -> Option<i64> {
        if self.page < 1 || self.page_size < 1 {
            return None;
        }
        match self.page.checked_sub(1) {
            Some(zero_based) => zero_based.checked_mul(self.page_size),
            None => None,
        }
    }

    /// 在调用方显式提供的 `max_page_size` 上限约束下计算 `(limit, offset)` SQL 分页参数。
    ///
    /// 本包不内置业务最大页大小；若 `max_page_size < 1`、`page_size > max_page_size` 或
    /// [`Self::checked_offset`] 返回 `None`，则返回 `None`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_axum::pagination::Pagination;
    ///
    /// assert_eq!(Pagination::new(2, 20).limit_and_offset(100), Some((20, 20)));
    /// assert_eq!(Pagination::new(2, 200).limit_and_offset(100), None);
    /// assert_eq!(Pagination::new(1, 20).limit_and_offset(0), None);
    /// ```
    #[must_use]
    pub const fn limit_and_offset(&self, max_page_size: i64) -> Option<(i64, i64)> {
        if max_page_size < 1 || self.page_size > max_page_size {
            return None;
        }
        match self.checked_offset() {
            Some(offset) => Some((self.page_size, offset)),
            None => None,
        }
    }
}

/// 业务查询的分页结果容器，保留分页参数供 HTTP 层转换为业务响应结构。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Page<T> {
    /// 当前页记录列表，可能为空或少于 `pagination.page_size`。
    pub items: Vec<T>,
    /// 满足完整筛选条件的记录总数。
    pub total: i64,
    /// 生成该页结果时使用的分页参数。
    pub pagination: Pagination,
}

impl<T> Page<T> {
    /// 构造分页结果容器。
    #[must_use]
    pub const fn new(items: Vec<T>, total: i64, pagination: Pagination) -> Self {
        Self {
            items,
            total,
            pagination,
        }
    }

    /// 计算向上取整的总页数；当 `total <= 0` 或 `pagination.page_size < 1` 时返回 `0`。
    ///
    /// 采用 `(total - 1) / page_size + 1` 计算，避免 `total + page_size` 在大数下溢出。
    #[must_use]
    pub const fn total_pages(&self) -> i64 {
        if self.total <= 0 || self.pagination.page_size < 1 {
            return 0;
        }
        (self.total - 1) / self.pagination.page_size + 1
    }

    /// 判断当前页之后是否仍有下一页记录。
    #[must_use]
    pub const fn has_next(&self) -> bool {
        self.pagination.page >= 1 && self.pagination.page < self.total_pages()
    }

    /// 将当前页元素逐项映射为目标类型 `U`，保留 `total` 与 `pagination` 元数据。
    #[must_use]
    pub fn map<U>(self, f: impl FnMut(T) -> U) -> Page<U> {
        Page {
            items: self.items.into_iter().map(f).collect(),
            total: self.total,
            pagination: self.pagination,
        }
    }
}
