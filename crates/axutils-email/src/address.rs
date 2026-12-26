//! 邮箱地址、DNS 主机名与头部防注入校验辅助函数。

use std::{net::IpAddr, str::FromStr};

use lettre::{Address, message::Mailbox};

use crate::EmailError;

/// ASCII DNS 主机名最大字节数（不含根域点）。
pub(crate) const MAX_HOST_BYTES: usize = 253;
/// 单个邮箱地址或账号字段允许的最大 UTF-8 字节数。
pub(crate) const MAX_CREDENTIAL_BYTES: usize = 4 * 1024;
/// 显示名允许的最大 UTF-8 字节数。
pub(crate) const MAX_FROM_NAME_BYTES: usize = 512;

/// 检查字符串是否包含任何 Unicode 控制字符（含 CR、LF、NUL 与 C1 控制字符）。
pub(crate) fn contains_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

/// 校验字段非空且字节长度未超过 `max_bytes`。
pub(crate) fn validate_non_empty_bounded(
    value: &str,
    max_bytes: usize,
    field: &'static str,
) -> Result<(), EmailError> {
    if value.is_empty() || value.len() > max_bytes {
        return Err(EmailError::invalid_config(field));
    }
    Ok(())
}

/// 校验不带协议、端口、路径或 IP 字面量的 ASCII DNS 主机名。
pub(crate) fn validate_host(host: &str) -> Result<(), EmailError> {
    if host.is_empty() || host.len() > MAX_HOST_BYTES || host.parse::<IpAddr>().is_ok() {
        return Err(EmailError::invalid_config("host"));
    }

    let valid = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    });

    if valid {
        Ok(())
    } else {
        Err(EmailError::invalid_config("host"))
    }
}

/// 校验并解析发件人纯邮箱地址，错误中仅返回固定字段名。
pub(crate) fn parse_from_address(raw: &str) -> Result<Address, EmailError> {
    validate_non_empty_bounded(raw, MAX_CREDENTIAL_BYTES, "from_email")?;
    if raw.trim() != raw || contains_control(raw) {
        return Err(EmailError::invalid_config("from_email"));
    }
    Address::from_str(raw).map_err(|_| EmailError::invalid_config("from_email"))
}

/// 校验可选显示名，拒绝空串、首尾空白、超长与控制字符。
pub(crate) fn validate_from_name(from_name: &str) -> Result<(), EmailError> {
    if from_name.is_empty()
        || from_name.len() > MAX_FROM_NAME_BYTES
        || from_name.trim() != from_name
        || contains_control(from_name)
    {
        return Err(EmailError::invalid_config("from_name"));
    }
    Ok(())
}

/// 校验并解析单个收件人 mailbox 字符串；错误仅暴露其零基索引。
pub(crate) fn parse_mailbox(raw: &str, index: usize) -> Result<Mailbox, EmailError> {
    if raw.is_empty()
        || raw.len() > MAX_CREDENTIAL_BYTES
        || raw.trim() != raw
        || contains_control(raw)
    {
        return Err(EmailError::InvalidRecipient { index });
    }
    Mailbox::from_str(raw).map_err(|_| EmailError::InvalidRecipient { index })
}

/// 批量校验并解析一组收件人 mailbox 字符串。
pub(crate) fn parse_mailbox_list(values: Vec<String>) -> Result<Vec<Mailbox>, EmailError> {
    let mut parsed = Vec::with_capacity(values.len());
    for (index, raw) in values.into_iter().enumerate() {
        parsed.push(parse_mailbox(&raw, index)?);
    }
    Ok(parsed)
}
