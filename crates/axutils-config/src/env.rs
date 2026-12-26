//! 自研 `.env`（dotenv）词法扫描与有界变量插值解析器。
//!
//! 固定支持：`KEY=VALUE`（可选 `export ` 前缀），键名限定 `[A-Za-z_][A-Za-z0-9_]*`；
//! 值支持无引号（含 ` #` 行内注释）、单引号（纯字面量）与双引号（`\n`/`\r`/`\t`/`\\`/`\"`/`\$`
//! 转义与 `${VAR}` 插值）。插值优先查找当前文件已解析的先前键，缺失时按开关决定是否
//! 回退至进程环境变量，均缺失则返回 [`ConfigError::UndefinedVariable`]。

use std::{
    borrow::Cow,
    collections::{BTreeMap, btree_map::Entry},
    env as process_env,
};

use crate::{error::ConfigError, value::ConfigValue};

/// 解析 `.env` 文本为顶层表，严格约束累计键与展开值的总字节数不超过 `max_expanded_bytes`。
pub(crate) fn parse_value(
    text: &str,
    allow_env_fallback: bool,
    max_expanded_bytes: usize,
) -> Result<ConfigValue, ConfigError> {
    let mut scanner = Scanner::new(text);
    let mut table: BTreeMap<String, ConfigValue> = BTreeMap::new();
    let mut remaining_bytes = max_expanded_bytes;

    loop {
        skip_blank_and_comment_lines(&mut scanner);
        if scanner.eof() {
            break;
        }

        let line = scanner.line;
        consume_optional_export(&mut scanner);
        let key = parse_key(&mut scanner, line)?;
        skip_horizontal_ws(&mut scanner);
        expect_char(&mut scanner, '=', line)?;
        skip_horizontal_ws(&mut scanner);

        let Some(after_key) = remaining_bytes.checked_sub(key.len()) else {
            return Err(ConfigError::ExpandedValueTooLarge {
                limit: max_expanded_bytes,
            });
        };
        let value = parse_value_token(
            &mut scanner,
            &table,
            allow_env_fallback,
            after_key,
            max_expanded_bytes,
        )?;
        // 所有分支已确保 value.len() <= after_key，直接扣减不会下溢。
        remaining_bytes = after_key - value.len();

        match table.entry(key) {
            Entry::Occupied(entry) => {
                return Err(ConfigError::DuplicateKey {
                    key: entry.key().clone(),
                });
            }
            Entry::Vacant(entry) => {
                entry.insert(ConfigValue::String(value));
            }
        }

        finish_line(&mut scanner, line)?;
    }

    Ok(ConfigValue::Table(table))
}

/// 在原始 UTF-8 文本上移动并按物理换行维护一基行号的词法游标。
struct Scanner<'a> {
    /// 完整的 dotenv 输入文本。
    text: &'a str,
    /// 下一个字符的字节偏移。
    pos: usize,
    /// 一基物理行号（CRLF 计为一行）。
    line: usize,
}

impl<'a> Scanner<'a> {
    /// 创建位于输入起始处的游标。
    fn new(text: &'a str) -> Self {
        Self {
            text,
            pos: 0,
            line: 1,
        }
    }

    /// 判断游标是否已到达输入末尾。
    fn eof(&self) -> bool {
        self.pos >= self.text.len()
    }

    /// 预读当前字符。
    fn peek(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    /// 预读当前位置之后的第二个字符。
    fn peek2(&self) -> Option<char> {
        let mut chars = self.text[self.pos..].chars();
        chars.next();
        chars.next()
    }

    /// 消费当前字符并按 LF / 独立 CR 维护物理行号。
    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' || (ch == '\r' && self.peek() != Some('\n')) {
            self.line += 1;
        }
        Some(ch)
    }
}

/// 构造 `.env` 语法解析错误（仅保留行号，不含列号或原文）。
fn parse_error(line: usize) -> ConfigError {
    ConfigError::Parse {
        format: "env",
        line: Some(line),
        column: None,
    }
}

/// 跳过当前行内的空格与制表符。
fn skip_horizontal_ws(scanner: &mut Scanner<'_>) {
    while matches!(scanner.peek(), Some(' ' | '\t')) {
        scanner.bump();
    }
}

/// 跳过空行与整行 `#` 注释，停在下一条赋值语句的首字符。
fn skip_blank_and_comment_lines(scanner: &mut Scanner<'_>) {
    loop {
        skip_horizontal_ws(scanner);
        match scanner.peek() {
            Some('\n' | '\r') => {
                scanner.bump();
            }
            Some('#') => {
                while !matches!(scanner.peek(), None | Some('\n' | '\r')) {
                    scanner.bump();
                }
            }
            _ => break,
        }
    }
}

/// 跳过可选的 `export` 关键字前缀（仅在后接水平空白时生效）。
fn consume_optional_export(scanner: &mut Scanner<'_>) {
    if let Some(after_keyword) = scanner.text[scanner.pos..].strip_prefix("export")
        && matches!(after_keyword.chars().next(), Some(' ' | '\t'))
    {
        scanner.pos += "export".len();
        skip_horizontal_ws(scanner);
    }
}

/// 读取并校验符合 `[A-Za-z_][A-Za-z0-9_]*` 约束的键名。
fn parse_key(scanner: &mut Scanner<'_>, line: usize) -> Result<String, ConfigError> {
    let start = scanner.pos;
    if !matches!(scanner.peek(), Some(ch) if ch.is_ascii_alphabetic() || ch == '_') {
        return Err(parse_error(line));
    }
    scanner.bump();
    while matches!(scanner.peek(), Some(ch) if ch.is_ascii_alphanumeric() || ch == '_') {
        scanner.bump();
    }
    Ok(scanner.text[start..scanner.pos].to_owned())
}

/// 判断插值变量名是否符合合法键名规范。
fn is_valid_key_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(ch) if ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// 要求当前字符匹配期望字符并消费之。
fn expect_char(scanner: &mut Scanner<'_>, expected: char, line: usize) -> Result<(), ConfigError> {
    if scanner.peek() == Some(expected) {
        scanner.bump();
        Ok(())
    } else {
        Err(parse_error(line))
    }
}

/// 消费赋值行尾空白及换行符；遇到多余非空白尾随字符时报错。
fn finish_line(scanner: &mut Scanner<'_>, line: usize) -> Result<(), ConfigError> {
    skip_horizontal_ws(scanner);
    match scanner.peek() {
        None => Ok(()),
        Some('\n') => {
            scanner.bump();
            Ok(())
        }
        Some('\r') => {
            scanner.bump();
            if scanner.peek() == Some('\n') {
                scanner.bump();
            }
            Ok(())
        }
        _ => Err(parse_error(line)),
    }
}

/// 根据值起始引号类型分派解析无引号、单引号或双引号值。
fn parse_value_token(
    scanner: &mut Scanner<'_>,
    table: &BTreeMap<String, ConfigValue>,
    allow_env_fallback: bool,
    remaining_bytes: usize,
    configured_limit: usize,
) -> Result<String, ConfigError> {
    match scanner.peek() {
        Some('"') => parse_double_quoted(
            scanner,
            table,
            allow_env_fallback,
            remaining_bytes,
            configured_limit,
        ),
        Some('\'') => parse_single_quoted(scanner, remaining_bytes, configured_limit),
        _ => parse_unquoted(scanner, remaining_bytes, configured_limit),
    }
}

/// 解析无引号值，截断行内 ` #` 注释并裁剪末尾水平空白。
fn parse_unquoted(
    scanner: &mut Scanner<'_>,
    remaining_bytes: usize,
    configured_limit: usize,
) -> Result<String, ConfigError> {
    let start = scanner.pos;
    while !matches!(scanner.peek(), None | Some('\n' | '\r')) {
        scanner.bump();
    }
    let raw = &scanner.text[start..scanner.pos];
    let content = match raw.find(" #") {
        Some(index) => &raw[..index],
        None => raw,
    };
    let content = content.trim_end_matches([' ', '\t']);
    if content.len() > remaining_bytes {
        return Err(ConfigError::ExpandedValueTooLarge {
            limit: configured_limit,
        });
    }
    Ok(content.to_owned())
}

/// 解析单引号字面量，不执行任何转义或插值。
fn parse_single_quoted(
    scanner: &mut Scanner<'_>,
    remaining_bytes: usize,
    configured_limit: usize,
) -> Result<String, ConfigError> {
    let line = scanner.line;
    scanner.bump(); // opening '
    let start = scanner.pos;
    loop {
        match scanner.peek() {
            Some('\'') => {
                let content = &scanner.text[start..scanner.pos];
                if content.len() > remaining_bytes {
                    return Err(ConfigError::ExpandedValueTooLarge {
                        limit: configured_limit,
                    });
                }
                let content = content.to_owned();
                scanner.bump(); // closing '
                return Ok(content);
            }
            Some(_) => {
                scanner.bump();
            }
            None => return Err(parse_error(line)),
        }
    }
}

/// 解析双引号值，处理转义序列与 `${VAR}` 展开并实时检查字节预算。
fn parse_double_quoted(
    scanner: &mut Scanner<'_>,
    table: &BTreeMap<String, ConfigValue>,
    allow_env_fallback: bool,
    remaining_bytes: usize,
    configured_limit: usize,
) -> Result<String, ConfigError> {
    let line = scanner.line;
    scanner.bump(); // opening "
    let mut result = String::new();

    loop {
        match scanner.peek() {
            Some('"') => {
                scanner.bump();
                return Ok(result);
            }
            None => return Err(parse_error(line)),
            Some('\\') => {
                scanner.bump();
                match scanner.peek() {
                    Some('n') => {
                        push_char_bounded(&mut result, '\n', remaining_bytes, configured_limit)?;
                        scanner.bump();
                    }
                    Some('r') => {
                        push_char_bounded(&mut result, '\r', remaining_bytes, configured_limit)?;
                        scanner.bump();
                    }
                    Some('t') => {
                        push_char_bounded(&mut result, '\t', remaining_bytes, configured_limit)?;
                        scanner.bump();
                    }
                    Some('\\') => {
                        push_char_bounded(&mut result, '\\', remaining_bytes, configured_limit)?;
                        scanner.bump();
                    }
                    Some('"') => {
                        push_char_bounded(&mut result, '"', remaining_bytes, configured_limit)?;
                        scanner.bump();
                    }
                    Some('$') => {
                        push_char_bounded(&mut result, '$', remaining_bytes, configured_limit)?;
                        scanner.bump();
                    }
                    Some(other) => {
                        // 未定义的转义序列保留反斜杠与原字符，不静默丢弃。
                        push_char_bounded(&mut result, '\\', remaining_bytes, configured_limit)?;
                        push_char_bounded(&mut result, other, remaining_bytes, configured_limit)?;
                        scanner.bump();
                    }
                    None => return Err(parse_error(line)),
                }
            }
            Some('$') if scanner.peek2() == Some('{') => {
                let interpolation_line = scanner.line;
                scanner.bump(); // $
                scanner.bump(); // {
                let name_start = scanner.pos;
                while !matches!(scanner.peek(), None | Some('}')) {
                    scanner.bump();
                }
                if scanner.peek() != Some('}') {
                    return Err(parse_error(interpolation_line));
                }
                let name = &scanner.text[name_start..scanner.pos];
                if !is_valid_key_name(name) {
                    return Err(parse_error(interpolation_line));
                }
                scanner.bump(); // }

                push_str_bounded(
                    &mut result,
                    &resolve_variable(name, table, allow_env_fallback, interpolation_line)?,
                    remaining_bytes,
                    configured_limit,
                )?;
            }
            Some(ch) => {
                push_char_bounded(&mut result, ch, remaining_bytes, configured_limit)?;
                scanner.bump();
            }
        }
    }
}

/// 优先从已解析文件表读取插值变量，缺失时按开关决定是否回退读取进程环境变量。
fn resolve_variable<'a>(
    name: &str,
    table: &'a BTreeMap<String, ConfigValue>,
    allow_env_fallback: bool,
    line: usize,
) -> Result<Cow<'a, str>, ConfigError> {
    if let Some(value) = table.get(name).and_then(ConfigValue::as_str) {
        return Ok(Cow::Borrowed(value));
    }
    if allow_env_fallback && let Ok(value) = process_env::var(name) {
        return Ok(Cow::Owned(value));
    }
    Err(ConfigError::UndefinedVariable {
        key: name.to_owned(),
        line,
    })
}

/// 受预算保护追加单个字符。
fn push_char_bounded(
    output: &mut String,
    value: char,
    remaining_bytes: usize,
    configured_limit: usize,
) -> Result<(), ConfigError> {
    if output
        .len()
        .checked_add(value.len_utf8())
        .is_none_or(|length| length > remaining_bytes)
    {
        return Err(ConfigError::ExpandedValueTooLarge {
            limit: configured_limit,
        });
    }
    output.push(value);
    Ok(())
}

/// 受预算保护追加字符串切片。
fn push_str_bounded(
    output: &mut String,
    value: &str,
    remaining_bytes: usize,
    configured_limit: usize,
) -> Result<(), ConfigError> {
    if output
        .len()
        .checked_add(value.len())
        .is_none_or(|length| length > remaining_bytes)
    {
        return Err(ConfigError::ExpandedValueTooLarge {
            limit: configured_limit,
        });
    }
    output.push_str(value);
    Ok(())
}
