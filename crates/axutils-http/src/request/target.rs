//! 请求目标地址解析与安全校验（拒绝控制字符、userinfo、fragment 与跨主机相对路径伪装）。

use url::Url;

use crate::error::HttpError;

/// 原始 URL 文本与规范化后绝对 URL 各自允许的最大字节长度（8 KiB）。
const MAX_URL_BYTES: usize = 8 * 1024;

/// 已解析或待结合基地址解析的请求目标地址。
#[derive(Clone)]
pub(crate) enum RequestTarget {
    /// 已校验的绝对 HTTP/HTTPS URL。
    Absolute(Url),
    /// 已通过原始长度与跨主机检查、待结合客户端基地址解析的相对路径。
    Relative(String),
}

/// 消费目标地址并结合可选基地址解析为最终已验证绝对 URL。
pub(crate) fn resolve_target(
    target: RequestTarget,
    base_url: Option<&Url>,
) -> Result<Url, HttpError> {
    match target {
        RequestTarget::Absolute(url) => Ok(url),
        RequestTarget::Relative(value) => {
            let resolved = base_url
                .ok_or(HttpError::InvalidUrl)?
                .join(&value)
                .map_err(|_| HttpError::InvalidUrl)?;
            validate_absolute_url(&resolved)?;
            Ok(resolved)
        }
    }
}

/// 校验原始地址并区分绝对/相对目标，拒绝伪装跨主机相对写法。
pub(crate) fn parse_target(value: &str) -> Result<RequestTarget, HttpError> {
    validate_raw_url(value)?;
    match Url::parse(value) {
        Ok(url) => {
            validate_absolute_url(&url)?;
            Ok(RequestTarget::Absolute(url))
        }
        Err(_) => validate_relative_target(value.to_owned()),
    }
}

/// 校验相对目标长度与跨主机特征，构造成 [`RequestTarget::Relative`]。
pub(crate) fn validate_relative_target(value: String) -> Result<RequestTarget, HttpError> {
    if value.len() > MAX_URL_BYTES
        || value.trim_matches(' ').starts_with("//")
        || value.contains('\\')
        || value.contains("://")
    {
        return Err(HttpError::InvalidUrl);
    }
    Ok(RequestTarget::Relative(value))
}

/// 在 URL 解析器规范化或剔除控制字符前，统一检查原始输入长度、控制字符与隐式空 userinfo。
pub(crate) fn validate_raw_url(value: &str) -> Result<(), HttpError> {
    if value.is_empty()
        || value.len() > MAX_URL_BYTES
        || value.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(HttpError::InvalidUrl);
    }
    if let Some((scheme, rest)) = value.trim_matches(' ').split_once(':')
        && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
    {
        let authority = rest
            .trim_start_matches(['/', '\\'])
            .split(['/', '\\', '?', '#'])
            .next()
            .unwrap_or_default();
        if authority.contains('@') {
            return Err(HttpError::InvalidUrl);
        }
    }
    Ok(())
}

/// 校验规范化后的最终 HTTP(S) 绝对地址，拒绝 userinfo、fragment 与超 8 KiB URL。
pub(crate) fn validate_absolute_url(url: &Url) -> Result<(), HttpError> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.password().is_some()
        || !url.username().is_empty()
        || url.fragment().is_some()
        || url.as_str().len() > MAX_URL_BYTES
    {
        return Err(HttpError::InvalidUrl);
    }
    Ok(())
}
