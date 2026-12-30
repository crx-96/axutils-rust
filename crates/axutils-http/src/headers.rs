//! 有界、有序且具备敏感头防重与跨源剥离能力的 HTTP Header 容器。

use std::fmt;

use crate::error::HttpError;

/// 单个 Header 集合允许的最大条目数（含重复普通头）。
const MAX_HEADER_ENTRIES: usize = 128;
/// 单个 Header 名称的最大 ASCII 字节长度。
const MAX_HEADER_NAME_BYTES: usize = 256;
/// 单个 Header 值的最大原始字节长度。
const MAX_HEADER_VALUE_BYTES: usize = 8 * 1024;
/// 单个 Header 集合中全部名称与值的总字节上限（64 KiB）。
#[cfg(any(feature = "sync", feature = "async"))]
pub(crate) const MAX_HEADER_BYTES: usize = 64 * 1024;
#[cfg(not(any(feature = "sync", feature = "async")))]
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// 已校验的内部 Header 条目；刻意不实现 `Debug` 以防意外泄露头值。
#[derive(Clone, Eq, Hash, PartialEq)]
pub(crate) struct HeaderEntry {
    /// 规范化为 ASCII 小写的合法 HTTP token 名称。
    pub(crate) name: String,
    /// 已拒绝非法控制字符的原始字节值。
    pub(crate) value: Vec<u8>,
}

/// 保留插入顺序与合法重复项的 HTTP Header 集合。
///
/// 名称按 ASCII 大小写不敏感匹配并以小写存储；值保留原始字节以兼容非 UTF-8 扩展头。
/// `Authorization`、`Proxy-Authorization`、`Cookie` 与 `Set-Cookie` 在请求侧禁止重复合并；
/// 响应侧允许保留多个 `Set-Cookie`。`Debug` 仅打印条目数与总字节数，绝不回显头名或头值。
#[derive(Clone, Default, Eq, Hash, PartialEq)]
pub struct HttpHeaders {
    /// 按插入顺序存储的条目列表。
    entries: Vec<HeaderEntry>,
    /// 所有条目名称与值的累计字节数。
    total_bytes: usize,
}

impl HttpHeaders {
    /// 创建空的 Header 集合。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 创建带有有界预分配容量的 Header 集合。
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity.min(MAX_HEADER_ENTRIES)),
            total_bytes: 0,
        }
    }

    /// 返回当前包含的 Header 条目总数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 返回当前集合是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 设置 Header；若已存在同名条目则全部替换为新值。
    ///
    /// # Errors
    ///
    /// 名称非法返回 [`HttpError::InvalidHeaderName`]；值非法返回 [`HttpError::InvalidHeaderValue`]；
    /// 超出条目或总字节预算返回 [`HttpError::HeaderLimitExceeded`]，且失败时保持原集合不变。
    pub fn set(
        &mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<(), HttpError> {
        let normalized = validate_name(name.as_ref())?;
        let value = validate_value(value.as_ref())?;
        let mut removed_entries = 0usize;
        let mut removed_bytes = 0usize;
        let mut first_match = None;
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.name == normalized {
                if first_match.is_none() {
                    first_match = Some(index);
                }
                removed_entries += 1;
                removed_bytes += entry.name.len() + entry.value.len();
            }
        }
        let remaining_entries = self.entries.len() - removed_entries;
        let remaining_bytes = self.total_bytes - removed_bytes;
        let added_bytes = normalized.len() + value.len();
        if remaining_entries >= MAX_HEADER_ENTRIES
            || remaining_bytes.saturating_add(added_bytes) > MAX_HEADER_BYTES
        {
            return Err(HttpError::HeaderLimitExceeded);
        }
        match removed_entries {
            0 => {}
            1 => {
                if let Some(index) = first_match {
                    self.entries.remove(index);
                }
            }
            _ => {
                self.entries.retain(|entry| entry.name != normalized);
            }
        }
        self.total_bytes = remaining_bytes + added_bytes;
        self.entries.push(HeaderEntry {
            name: normalized,
            value,
        });
        Ok(())
    }

    /// 追加一个 Header 条目并保留相对顺序；敏感头重复追加会被拒绝。
    ///
    /// # Errors
    ///
    /// 名称或值非法、敏感头重复或超出预算时返回对应 [`HttpError`]。
    pub fn append(
        &mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<(), HttpError> {
        let normalized = validate_name(name.as_ref())?;
        let value = validate_value(value.as_ref())?;
        self.push_request_entry(normalized, value)
    }

    /// 删除所有与 `name` 忽略大小写匹配的条目，返回是否至少删除了一项。
    pub fn remove(&mut self, name: impl AsRef<[u8]>) -> bool {
        let raw = name.as_ref();
        let original_len = self.entries.len();
        self.entries
            .retain(|entry| !entry.name.as_bytes().eq_ignore_ascii_case(raw));
        if original_len != self.entries.len() {
            self.recompute_total_bytes();
            true
        } else {
            false
        }
    }

    /// 判断集合中是否存在同名 Header（ASCII 忽略大小写）。
    #[must_use]
    pub fn contains(&self, name: impl AsRef<[u8]>) -> bool {
        let raw = name.as_ref();
        self.entries
            .iter()
            .any(|entry| entry.name.as_bytes().eq_ignore_ascii_case(raw))
    }

    /// 返回首个同名 Header 的原始字节值（ASCII 忽略大小写）。
    #[must_use]
    pub fn get(&self, name: impl AsRef<[u8]>) -> Option<&[u8]> {
        let raw = name.as_ref();
        self.entries
            .iter()
            .find(|entry| entry.name.as_bytes().eq_ignore_ascii_case(raw))
            .map(|entry| entry.value.as_slice())
    }

    /// 按插入顺序遍历所有 `(小写名称, 原始字节值)` 条目。
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.value.as_slice()))
    }

    /// 内部借用条目切片，供传输层编码与合并键计算使用。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn entries(&self) -> &[HeaderEntry] {
        &self.entries
    }

    /// 响应侧内部追加：允许保留多个 `Set-Cookie`，仍严格校验名称、值与总大小上限。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn append_internal(
        &mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<(), HttpError> {
        let normalized = validate_name(name.as_ref())?;
        let value = validate_value(value.as_ref())?;
        self.push_entry(normalized, value)
    }

    /// 移除跨源或降级重定向时禁止携带的敏感头（`Authorization`/`Proxy-Authorization`/`Cookie`/`Set-Cookie`）。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn strip_sensitive_headers(&mut self) {
        let original_len = self.entries.len();
        self.entries.retain(|entry| !is_sensitive_name(&entry.name));
        if self.entries.len() != original_len {
            self.recompute_total_bytes();
        }
    }

    /// 在 301/302/303 重定向转换为无正文 GET 时移除正文相关头。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn strip_body_headers(&mut self) {
        let original_len = self.entries.len();
        self.entries.retain(|entry| {
            !matches!(
                entry.name.as_str(),
                "content-length" | "content-type" | "content-encoding" | "content-language"
            )
        });
        if self.entries.len() != original_len {
            self.recompute_total_bytes();
        }
    }

    /// 合并客户端默认 Header 与请求 Header；跨源时跳过默认敏感头并防止敏感头冲突覆盖。
    #[cfg(any(feature = "sync", feature = "async"))]
    pub(crate) fn merge_request(
        defaults: &Self,
        request: Self,
        strip_sensitive_defaults: bool,
    ) -> Result<Self, HttpError> {
        if defaults.is_empty() {
            // 无默认头时仅检查请求内无重复敏感头（防多值响应头被误复用），直接移交所有权。
            request.ensure_unique_sensitive_headers()?;
            return Ok(request);
        }
        let mut merged = Self::with_capacity(defaults.len() + request.len());
        for entry in &defaults.entries {
            if strip_sensitive_defaults && is_sensitive_name(&entry.name) {
                continue;
            }
            if request.contains_normalized(&entry.name) {
                if is_sensitive_name(&entry.name) {
                    return Err(HttpError::DuplicateSensitiveHeader);
                }
                continue;
            }
            merged.push_request_entry(entry.name.clone(), entry.value.clone())?;
        }
        for entry in request.entries {
            merged.push_request_entry(entry.name, entry.value)?;
        }
        Ok(merged)
    }

    /// 零分配确认集合中不存在重复的敏感头。
    #[cfg(any(feature = "sync", feature = "async"))]
    fn ensure_unique_sensitive_headers(&self) -> Result<(), HttpError> {
        let (mut auth, mut proxy_auth, mut cookie, mut set_cookie) = (false, false, false, false);
        for entry in &self.entries {
            let seen = match entry.name.as_str() {
                "authorization" => &mut auth,
                "proxy-authorization" => &mut proxy_auth,
                "cookie" => &mut cookie,
                "set-cookie" => &mut set_cookie,
                _ => continue,
            };
            if *seen {
                return Err(HttpError::DuplicateSensitiveHeader);
            }
            *seen = true;
        }
        Ok(())
    }

    /// 追加单条已校验请求头，拦截重复敏感头。
    fn push_request_entry(&mut self, name: String, value: Vec<u8>) -> Result<(), HttpError> {
        if is_sensitive_name(&name) && self.contains_normalized(&name) {
            return Err(HttpError::DuplicateSensitiveHeader);
        }
        self.push_entry(name, value)
    }

    /// 在条目数与总字节预算允许时提交条目，否则保持原集合不变。
    fn push_entry(&mut self, name: String, value: Vec<u8>) -> Result<(), HttpError> {
        if self.entries.len() >= MAX_HEADER_ENTRIES
            || self
                .total_bytes
                .saturating_add(name.len())
                .saturating_add(value.len())
                > MAX_HEADER_BYTES
        {
            return Err(HttpError::HeaderLimitExceeded);
        }
        self.total_bytes += name.len() + value.len();
        self.entries.push(HeaderEntry { name, value });
        Ok(())
    }

    /// 按已规范化小写名称查找是否存在匹配条目。
    fn contains_normalized(&self, name: &str) -> bool {
        self.entries.iter().any(|entry| entry.name == name)
    }

    /// 在删除条目后重新累计总字节数，保持统计不变量精确一致。
    fn recompute_total_bytes(&mut self) {
        self.total_bytes = self
            .entries
            .iter()
            .map(|entry| entry.name.len() + entry.value.len())
            .sum();
    }
}

impl fmt::Debug for HttpHeaders {
    /// 仅展示条目数量与总字节数，绝不回显任何头名称或头值。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpHeaders")
            .field("len", &self.entries.len())
            .field("total_bytes", &self.total_bytes)
            .finish()
    }
}

/// 判断已转为小写的名称是否属于禁止重复与跨源默认/重定向传播的敏感头。
pub(crate) fn is_sensitive_name(name: &str) -> bool {
    matches!(
        name,
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
    )
}

/// 单遍校验 HTTP token 名称并转换为小写 `String`。
fn validate_name(name: &[u8]) -> Result<String, HttpError> {
    if name.is_empty() || name.len() > MAX_HEADER_NAME_BYTES {
        return Err(HttpError::InvalidHeaderName);
    }
    let mut normalized = String::with_capacity(name.len());
    for &byte in name {
        if !is_token_byte(byte) {
            return Err(HttpError::InvalidHeaderName);
        }
        normalized.push(byte.to_ascii_lowercase() as char);
    }
    Ok(normalized)
}

/// 校验 Header 原始字节值：限制单值 8 KiB，拒绝 CR/LF/NUL/DEL 等控制字符（保留水平 TAB）。
fn validate_value(value: &[u8]) -> Result<Vec<u8>, HttpError> {
    if value.len() > MAX_HEADER_VALUE_BYTES
        || value
            .iter()
            .copied()
            .any(|byte| byte < 0x20 && byte != b'\t' || byte == 0x7f)
    {
        return Err(HttpError::InvalidHeaderValue);
    }
    Ok(value.to_vec())
}

/// 判断单字节是否属于 RFC 9110 HTTP token 字符集（`tchar`）。
pub(crate) const fn is_token_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'0'..=b'9'
            | b'a'..=b'z'
            | b'A'..=b'Z'
            | b'!'
            | b'#'
            | b'$'
            | b'%'
            | b'&'
            | b'\''
            | b'*'
            | b'+'
            | b'-'
            | b'.'
            | b'^'
            | b'_'
            | b'`'
            | b'|'
            | b'~'
    )
}

/// 校验非空且仅含可见 ASCII 字符（`0x21..=0x7E`）的 Bearer 令牌并拼接为 `Bearer <token>` 头值。
pub(crate) fn format_bearer_header(token: &str) -> Result<String, HttpError> {
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(HttpError::InvalidHeaderValue);
    }
    let mut value = String::with_capacity(token.len().saturating_add(7));
    value.push_str("Bearer ");
    value.push_str(token);
    Ok(value)
}
