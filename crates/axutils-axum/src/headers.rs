//! HTTP 严格 Bearer Token 提取、RFC 9110 `Accept-Language` 内容协商与幂等 `Vary` 头辅助。
//!
//! 本模块仅复用 `axum::http`，零额外外部依赖，全路径脱敏且尽量零堆分配。

use std::{error::Error, fmt};

use axum::http::{HeaderMap, HeaderValue, header};
use axutils_core::error::{ErrorCategory, ErrorMeta};

/// 严格 RFC 6750 Bearer Token 提取失败原因（不含原始请求头或令牌文本）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BearerError {
    /// 请求缺少 `Authorization` 头。
    Missing,
    /// 请求携带了多个 `Authorization` 头（拒绝以防范代理走私歧义）。
    DuplicateHeader,
    /// `Authorization` 头非合法 UTF-8、scheme 非 `Bearer`、空 token 或包含 ASCII 空白。
    InvalidSyntax,
}

impl fmt::Display for BearerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Missing => "missing Authorization header",
            Self::DuplicateHeader => "multiple Authorization headers are not allowed",
            Self::InvalidSyntax => "invalid Bearer Authorization header syntax",
        })
    }
}

impl Error for BearerError {}

impl ErrorMeta for BearerError {
    fn category(&self) -> ErrorCategory {
        ErrorCategory::Auth
    }

    fn error_code(&self) -> &'static str {
        match self {
            Self::Missing => "axum_bearer_missing",
            Self::DuplicateHeader => "axum_bearer_duplicate",
            Self::InvalidSyntax => "axum_bearer_invalid_syntax",
        }
    }

    fn is_retryable(&self) -> bool {
        false
    }
}

/// 严格按 RFC 6750 从 `HeaderMap` 提取 Bearer 凭据，零堆分配返回原始切片。
///
/// 校验规则：
/// - 拒绝缺失（[`BearerError::Missing`]）或多个 `Authorization` 头（[`BearerError::DuplicateHeader`]）；
/// - `scheme` 大小写不敏感匹配 `Bearer`，后接单个 ASCII 空格；
/// - 拒绝非 UTF-8、空 token、多空格、Tab、换行及 token 内部任意 ASCII 空白（[`BearerError::InvalidSyntax`]）。
///
/// # Examples
///
/// ```
/// use axum::http::{HeaderMap, HeaderValue, header};
/// use axutils_axum::headers::{BearerError, extract_bearer_token};
///
/// let mut headers = HeaderMap::new();
/// headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok.123"));
/// assert_eq!(extract_bearer_token(&headers), Ok("tok.123"));
///
/// headers.append(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok.456"));
/// assert_eq!(extract_bearer_token(&headers), Err(BearerError::DuplicateHeader));
/// ```
pub fn extract_bearer_token(headers: &HeaderMap) -> Result<&str, BearerError> {
    let mut authorizations = headers.get_all(header::AUTHORIZATION).iter();
    let first = authorizations.next().ok_or(BearerError::Missing)?;
    if authorizations.next().is_some() {
        return Err(BearerError::DuplicateHeader);
    }
    let raw = first.to_str().map_err(|_| BearerError::InvalidSyntax)?;
    let (scheme, token) = raw.split_once(' ').ok_or(BearerError::InvalidSyntax)?;
    if !scheme.eq_ignore_ascii_case("Bearer")
        || token.is_empty()
        || token.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(BearerError::InvalidSyntax);
    }
    Ok(token)
}

/// 单个受支持语言在请求偏好中的最具体匹配项。
#[derive(Clone, Copy)]
struct Preference {
    /// 权重千分位整数（`0..=1000`），`0` 表示显式排除。
    quality: u16,
    /// 子标签段数（通配符 `*` 为 `0`，主标签为 `1`，`zh-CN` 为 `2`）。
    specificity: usize,
    /// 在 `Accept-Language` 列表中的出现序号（越小越靠前）。
    order: usize,
}

/// 按 RFC 9110 解析全部 `Accept-Language` 头并协商受支持语言，无匹配时返回 `default`。
///
/// - 使用整数千分位 `qvalue`（`0..=1000`），零浮点精度误差；
/// - 校验完整 BCP-47 子标签（每段 `1..=8` 个 ASCII 字母数字），忽略非法标签；
/// - 显式语言范围（含 `q=0`）按更高具体度覆盖通配符 `*`；同等具体度保留首次声明；
/// - 支持最多 8 种候选语言零堆分配栈上协商。
///
/// # Examples
///
/// ```
/// use axum::http::{HeaderMap, HeaderValue, header};
/// use axutils_axum::headers::negotiate_language;
///
/// #[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// enum Lang { Zh, En }
///
/// let mut headers = HeaderMap::new();
/// headers.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static("en;q=0, *;q=0.5"));
/// assert_eq!(
///     negotiate_language(&headers, &[("zh", Lang::Zh), ("en", Lang::En)], Lang::Zh),
///     Lang::Zh
/// );
/// ```
#[must_use]
pub fn negotiate_language<L: Copy + Eq>(
    headers: &HeaderMap,
    supported_primary_tags: &[(&str, L)],
    default: L,
) -> L {
    if supported_primary_tags.is_empty() {
        return default;
    }

    const STACK_CAP: usize = 8;
    let mut stack_prefs = [None; STACK_CAP];
    let mut heap_prefs = if supported_primary_tags.len() > STACK_CAP {
        vec![None; supported_primary_tags.len()]
    } else {
        Vec::new()
    };
    let preferences: &mut [Option<Preference>] = if supported_primary_tags.len() <= STACK_CAP {
        &mut stack_prefs[..supported_primary_tags.len()]
    } else {
        &mut heap_prefs
    };

    for (order, item) in headers
        .get_all(header::ACCEPT_LANGUAGE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .enumerate()
    {
        let Some((matched_primary, quality, specificity)) = parse_preference(item) else {
            continue;
        };
        for (index, &(tag, _)) in supported_primary_tags.iter().enumerate() {
            if matched_primary.is_some_and(|primary| !primary.eq_ignore_ascii_case(tag)) {
                continue;
            }
            if preferences[index].is_none_or(|previous| specificity > previous.specificity) {
                preferences[index] = Some(Preference {
                    quality,
                    specificity,
                    order,
                });
            }
        }
    }

    let mut selected = default;
    let mut best: Option<Preference> = None;
    for (&(_, locale), &preference) in supported_primary_tags.iter().zip(preferences.iter()) {
        let Some(preference) = preference.filter(|value| value.quality > 0) else {
            continue;
        };
        let wins = match best {
            None => true,
            Some(previous) => {
                preference.quality > previous.quality
                    || (preference.quality == previous.quality && preference.order < previous.order)
                    || (preference.quality == previous.quality
                        && preference.order == previous.order
                        && locale == default)
            }
        };
        if wins {
            best = Some(preference);
            selected = locale;
        }
    }
    selected
}

/// 幂等追加响应 `Vary` 头项；若已存在 `*` 或大小写不敏感同名项则跳过。
///
/// 若 `header_name` 包含非法 HTTP 头值字节则静默忽略而不 panic。
///
/// # Examples
///
/// ```
/// use axum::http::{HeaderMap, header};
/// use axutils_axum::headers::append_vary;
///
/// let mut headers = HeaderMap::new();
/// append_vary(&mut headers, "Accept-Language");
/// append_vary(&mut headers, "accept-language");
/// assert_eq!(headers.get_all(header::VARY).iter().count(), 1);
/// ```
pub fn append_vary(headers: &mut HeaderMap, header_name: &'static str) {
    let trimmed = header_name.trim();
    if trimmed.is_empty() {
        return;
    }
    let already_varies = headers.get_all(header::VARY).iter().any(|value| {
        value.to_str().is_ok_and(|text| {
            text.split(',')
                .any(|name| name.trim() == "*" || name.trim().eq_ignore_ascii_case(trimmed))
        })
    });
    if !already_varies && let Ok(value) = HeaderValue::from_str(trimmed) {
        headers.append(header::VARY, value);
    }
}

/// 解析单项 `Accept-Language` 偏好；返回 `(可选主标签, 千分位权重, 子标签具体度)`。
fn parse_preference(item: &str) -> Option<(Option<&str>, u16, usize)> {
    let mut parts = item.trim().split(';');
    let range = parts.next()?.trim();
    if range.is_empty() {
        return None;
    }
    let quality = match parts.next() {
        None => 1000,
        Some(parameter) => {
            let (name, value) = parameter.trim().split_once('=')?;
            if !name.trim().eq_ignore_ascii_case("q") || parts.next().is_some() {
                return None;
            }
            parse_quality(value.trim())?
        }
    };
    if range == "*" {
        return Some((None, quality, 0));
    }

    let mut tags = range.split('-');
    let primary = tags.next()?;
    if primary.is_empty() || primary.len() > 8 || !primary.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return None;
    }
    let mut specificity = 1usize;
    for tag in tags {
        if tag.is_empty() || tag.len() > 8 || !tag.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        specificity += 1;
    }
    Some((Some(primary), quality, specificity))
}

/// 按 RFC 9110 `qvalue` 语法解析为整数千分位（`0..=1000`），拒绝非法小数或越界值。
fn parse_quality(value: &str) -> Option<u16> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if !matches!(whole, "0" | "1")
        || fraction.len() > 3
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || (whole == "1" && fraction.bytes().any(|byte| byte != b'0'))
    {
        return None;
    }
    let mut quality = if whole == "1" { 1000 } else { 0 };
    for (digit, factor) in fraction.bytes().zip([100, 10, 1]) {
        quality += u16::from(digit - b'0') * factor;
    }
    Some(quality)
}
