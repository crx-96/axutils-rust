//! 纯本地 SQL URL 安全策略校验与 SQLite 生命周期识别。

use std::borrow::Cow;

use url::Url;

use crate::error::SqlError;

/// 区分常规连接池与需要锁定唯一连接的 SQLite 库形态。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatabaseLifetime {
    /// 普通文件或其他数据库驱动，使用常规连接池。
    Persistent,
    /// 空文件名临时库仅对创建它的唯一连接可见。
    Temporary,
    /// 内存库在最后一个连接关闭时即被释放。
    Memory,
}

/// 校验 SQLite 文件名并判定其是否属于内存库或连接级临时库。
pub(crate) fn database_lifetime(serialized_url: &str) -> Result<DatabaseLifetime, SqlError> {
    // 与旧版 `AnyConnectOptions::database_url` 语义一致：从序列化 URL 去除 `sqlite://`/`sqlite:`。
    let database = serialized_url
        .trim_start_matches("sqlite://")
        .trim_start_matches("sqlite:");
    let (name, params) = database.split_once('?').unwrap_or((database, ""));
    let filename = decode_filename_part(name);
    if filename.contains('\0') {
        return Err(SqlError::InvalidConfig { field: "url" });
    }

    let mut memory = false;
    let mut immutable = false;
    let mut vfs = None;
    for (key, value) in sqlite_params(params) {
        match key.as_ref() {
            "mode" if value == "memory" => memory = true,
            "immutable" => immutable = matches!(value.as_ref(), "1" | "true"),
            "vfs" => vfs = Some(value),
            _ => {}
        }
    }

    let mut path = filename.as_ref();
    let uri_path;
    if let Some(uri) = path
        .strip_prefix("file:")
        .filter(|_| !immutable && vfs.is_none())
    {
        let uri = uri.split('#').next().unwrap_or_default();
        let (name, params) = uri.split_once('?').unwrap_or((uri, ""));
        let name = match name.strip_prefix("//") {
            Some(authority_path) => {
                let end = authority_path.find('/').unwrap_or(authority_path.len());
                if !matches!(&authority_path[..end], "" | "localhost") {
                    return Ok(DatabaseLifetime::Persistent);
                }
                &authority_path[end..]
            }
            None => name,
        };
        uri_path = decode_filename_part(name);
        path = uri_path.split('\0').next().unwrap_or_default();
        for (key, value) in sqlite_params(params) {
            match key.split('\0').next() {
                Some("mode") => memory = value.split('\0').next() == Some("memory"),
                Some("vfs") => vfs = Some(value),
                _ => {}
            }
        }
    }

    let memdb = vfs
        .as_deref()
        .is_some_and(|name| name.split('\0').next() == Some("memdb"));
    Ok(match path {
        ":memory:" => DatabaseLifetime::Memory,
        _ if memory || memdb => DatabaseLifetime::Memory,
        "" => DatabaseLifetime::Temporary,
        _ => DatabaseLifetime::Persistent,
    })
}

/// 拆分查询参数并对键值执行一层 `%HH` 百分号解码。
fn sqlite_params(params: &str) -> impl Iterator<Item = (Cow<'_, str>, Cow<'_, str>)> {
    params.split('&').map(|param| {
        let (key, value) = param.split_once('=').unwrap_or((param, ""));
        (decode_filename_part(key), decode_filename_part(value))
    })
}

/// 解码一层 `%HH` 转义（保留字面 `+`；无 `%` 时零拷贝借用）。
fn decode_filename_part(text: &str) -> Cow<'_, str> {
    let Some((prefix, rest)) = text.split_once('%') else {
        return Cow::Borrowed(text);
    };
    let mut bytes = Vec::with_capacity(text.len());
    bytes.extend_from_slice(prefix.as_bytes());
    for part in rest.split('%') {
        if let Some(hex) = part
            .get(..2)
            .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            bytes.push(byte);
            bytes.extend_from_slice(&part.as_bytes()[2..]);
            continue;
        }
        bytes.push(b'%');
        bytes.extend_from_slice(part.as_bytes());
    }
    Cow::Owned(
        String::from_utf8(bytes)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
    )
}

/// 检测已解析 URL 查询参数中（经百分号解码后）是否包含首版未支持的显式 TLS 要求。
pub(crate) fn has_unsupported_tls(url: &Url) -> bool {
    const UNSUPPORTED_TLS_KEYS: [&str; 9] = [
        "sslrootcert",
        "ssl-root-cert",
        "sslcert",
        "ssl-cert",
        "sslkey",
        "ssl-key",
        "tls",
        "tlsmode",
        "tls-mode",
    ];
    url.query_pairs().any(|(key, value)| {
        if key.eq_ignore_ascii_case("sslmode") || key.eq_ignore_ascii_case("ssl-mode") {
            !(value.eq_ignore_ascii_case("disable") || value.eq_ignore_ascii_case("disabled"))
        } else {
            UNSUPPORTED_TLS_KEYS
                .iter()
                .any(|name| key.eq_ignore_ascii_case(name))
        }
    })
}
