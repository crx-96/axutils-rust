//! Header 容器和安全合并逻辑。

use std::fmt;

use super::HttpError;

/// 单个 header 集合允许的条目总数，重复项也计数。
const MAX_HEADER_ENTRIES: usize = 128;
/// 单个 header 名称的 ASCII 字节上限。
const MAX_HEADER_NAME_BYTES: usize = 256;
/// 单个 header 值的原始字节上限。
const MAX_HEADER_VALUE_BYTES: usize = 8 * 1024;
/// 集合内全部名称和值的总字节上限。
pub(super) const MAX_HEADER_BYTES: usize = 64 * 1024;

/// 已验证的内部 header 项；不实现 Debug 以避免值被意外展示。
#[derive(Clone, Eq, Hash, PartialEq)]
pub(super) struct HeaderEntry {
    /// 已转为 ASCII 小写的合法 header token。
    pub(super) name: String,
    /// 已通过控制字符与字节数校验的原始 header 值。
    pub(super) value: Vec<u8>,
}

/// 保留重复项顺序的 HTTP Header 集合。
///
/// Header 名称按 ASCII 不区分大小写处理；值以字节保存，因此不会因强制 UTF-8 转换而
/// 损坏合法的扩展 Header。`Authorization`、`Cookie` 和 `Set-Cookie` 在追加及合并请求时
/// 必须各自唯一。响应可以保留多个 `Set-Cookie`。
#[derive(Clone, Default, Eq, Hash, PartialEq)]
pub struct HttpHeaders {
    /// 按插入顺序保存的 header 项，同名普通 header 可重复。
    entries: Vec<HeaderEntry>,
    /// 所有名称和值的字节数之和，随增删同步维护。
    total_bytes: usize,
}

impl HttpHeaders {
    /// 创建空 Header 集合。
    pub fn new() -> Self {
        Self::default()
    }

    /// 创建带有预分配容量的 Header 集合。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity.min(MAX_HEADER_ENTRIES)),
            total_bytes: 0,
        }
    }

    /// 返回 Header 条目数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 返回是否没有 Header。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 设置 Header；同名的旧条目会被全部替换。
    pub fn set(
        &mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<(), HttpError> {
        // 先校验名称与值，再单遍统计待移除旧项并在原地或无匹配快路径完成更新，失败时不改动原集合。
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

    /// 追加一个 Header 条目，并保留其相对顺序。
    pub fn append(
        &mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<(), HttpError> {
        // 先规范化名称并校验原始值，再按请求规则追加。
        let normalized = validate_name(name.as_ref())?;
        let value = validate_value(value.as_ref())?;
        self.push_request_entry(normalized, value)
    }

    /// 删除所有同名 Header，返回是否删除了条目。
    pub fn remove(&mut self, name: impl AsRef<[u8]>) -> bool {
        // 已存储名称恒为合法小写 ASCII token，直接按 ASCII 忽略大小写比对即可免分配。
        let raw = name.as_ref();
        let original_len = self.entries.len();
        self.entries
            .retain(|entry| !entry.name.as_bytes().eq_ignore_ascii_case(raw));
        if original_len != self.entries.len() {
            self.total_bytes = self
                .entries
                .iter()
                .map(|entry| entry.name.len() + entry.value.len())
                .sum();
            true
        } else {
            false
        }
    }

    /// 检查是否存在同名 Header。
    pub fn contains(&self, name: impl AsRef<[u8]>) -> bool {
        // 非法名称不会与已校验的小写 ASCII token 相等，无需先分配规范化字符串。
        let raw = name.as_ref();
        self.entries
            .iter()
            .any(|entry| entry.name.as_bytes().eq_ignore_ascii_case(raw))
    }

    /// 返回第一个同名 Header 值。
    pub fn get(&self, name: impl AsRef<[u8]>) -> Option<&[u8]> {
        // 只返回第一个同名值；调用方需要全部值时可按顺序遍历。
        let raw = name.as_ref();
        self.entries
            .iter()
            .find(|entry| entry.name.as_bytes().eq_ignore_ascii_case(raw))
            .map(|entry| entry.value.as_slice())
    }

    /// 按插入顺序遍历 Header 名称和值。
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.value.as_slice()))
    }

    /// 借用有序内部项，供传输编码和 single-flight key 生成使用。
    pub(super) fn entries(&self) -> &[HeaderEntry] {
        &self.entries
    }

    /// 收集响应 header；保留合法的重复 Set-Cookie 等项，同时执行同样的大小限制。
    pub(super) fn append_internal(
        &mut self,
        name: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<(), HttpError> {
        let normalized = validate_name(name.as_ref())?;
        let value = validate_value(value.as_ref())?;
        self.push_entry(normalized, value)
    }

    /// 合并客户端默认 header 与拥有所有权的请求 header；跨源时跳过默认敏感项。
    pub(super) fn merge_request(
        defaults: &Self,
        request: Self,
        strip_sensitive_defaults: bool,
    ) -> Result<Self, HttpError> {
        if defaults.is_empty() {
            // 无默认头时只需零分配确认请求内无重复敏感头（防止复用的响应头绕过检查），直接移交所有权。
            request.ensure_unique_sensitive_headers()?;
            return Ok(request);
        }
        // 先排除跨源敏感默认项与被请求覆盖的普通默认项，避免先构造中间过滤副本。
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
        // 请求项直接转移所有权，同时保留对重复敏感项的防御检查。
        for entry in request.entries {
            merged.push_request_entry(entry.name, entry.value)?;
        }
        Ok(merged)
    }

    /// 零分配确认集合中不存在重复的敏感请求头，防止将多值响应头直接复用于请求。
    fn ensure_unique_sensitive_headers(&self) -> Result<(), HttpError> {
        let (mut auth, mut cookie, mut set_cookie) = (false, false, false);
        for entry in &self.entries {
            let seen = match entry.name.as_str() {
                "authorization" => &mut auth,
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

    /// 测试辅助入口：按同源语义合并借用的默认与请求 header。
    #[cfg(test)]
    pub(super) fn merge(defaults: &Self, request: &Self) -> Result<Self, HttpError> {
        Self::merge_request(defaults, request.clone(), false)
    }

    /// 追加名称和值已校验的请求项，拒绝同一敏感名称出现多次。
    fn push_request_entry(&mut self, name: String, value: Vec<u8>) -> Result<(), HttpError> {
        // 普通项可重复；敏感项先按规范化名称判重，再计入最终请求的预算。
        if is_sensitive_name(&name) && self.contains_normalized(&name) {
            return Err(HttpError::DuplicateSensitiveHeader);
        }
        self.push_entry(name, value)
    }

    /// 在条目数及总字节预算允许时提交一个已校验项，否则保持集合不变。
    fn push_entry(&mut self, name: String, value: Vec<u8>) -> Result<(), HttpError> {
        // 先用饱和计算检查预算，再更新计数和容器，避免部分提交或算术溢出。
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

    /// 检查已经规范化的小写名称，不重复分配或解析名称。
    fn contains_normalized(&self, name: &str) -> bool {
        self.entries.iter().any(|entry| entry.name == name)
    }
}

impl fmt::Debug for HttpHeaders {
    /// 调试输出仅展示数量和大小，所有名称和值均不回显。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpHeaders")
            .field("len", &self.entries.len())
            .field("total_bytes", &self.total_bytes)
            .finish()
    }
}

/// 标识本库禁止重复/跨源默认传播的敏感 header；输入必须已转为小写。
pub(super) fn is_sensitive_name(name: &str) -> bool {
    matches!(name, "authorization" | "cookie" | "set-cookie")
}

/// 单遍校验 ASCII token 并转为小写名称，避免二次扫描与重复 UTF-8 校验。
fn validate_name(name: &[u8]) -> Result<String, HttpError> {
    if name.is_empty() || name.len() > MAX_HEADER_NAME_BYTES {
        return Err(HttpError::InvalidHeaderName);
    }
    let mut normalized = String::with_capacity(name.len());
    for &byte in name {
        if !is_token_byte(byte) {
            return Err(HttpError::InvalidHeaderName);
        }
        // is_token_byte 已保证字节属于 ASCII 子集，按 char 写入单字节 UTF-8 无额外校验开销。
        normalized.push(byte.to_ascii_lowercase() as char);
    }
    Ok(normalized)
}

/// 限制 header 值大小并拒绝控制字符，保留合法的非 UTF-8 扩展字节。
fn validate_value(value: &[u8]) -> Result<Vec<u8>, HttpError> {
    // 水平 TAB 是允许的 header 空白；CR/LF/NUL/DEL 等均不能进入传输层。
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

/// 判断一个字节是否属于 HTTP token 的 ASCII 字符集合（header 名称与方法 token 共用）。
pub(super) fn is_token_byte(byte: u8) -> bool {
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

#[cfg(test)]
mod tests {
    use super::{HttpError, HttpHeaders};

    #[test]
    fn header_merge_rejects_reused_multivalue_response_on_either_side() {
        let mut response = HttpHeaders::new();
        response.append_internal("Set-Cookie", "a=1").unwrap();
        let empty = HttpHeaders::new();
        assert_eq!(HttpHeaders::merge(&response, &empty).unwrap(), response);
        assert_eq!(HttpHeaders::merge(&empty, &response).unwrap(), response);
        assert_eq!(
            HttpHeaders::merge(&response, &response),
            Err(HttpError::DuplicateSensitiveHeader)
        );

        response.append_internal("set-cookie", "b=2").unwrap();
        assert_eq!(
            response.iter().collect::<Vec<_>>(),
            [("set-cookie", b"a=1".as_slice()), ("set-cookie", b"b=2")]
        );

        assert_eq!(
            [
                HttpHeaders::merge(&response, &empty),
                HttpHeaders::merge(&empty, &response),
            ],
            [
                Err(HttpError::DuplicateSensitiveHeader),
                Err(HttpError::DuplicateSensitiveHeader),
            ]
        );
    }
}
