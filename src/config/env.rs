//! 自实现的 `.env`（dotenv）解析器。
//!
//! 首期固定支持的语法（详见 API doc）：`KEY=VALUE`，键名限定为
//! `[A-Za-z_][A-Za-z0-9_]*`；值支持无引号、单引号、双引号三种形式，仅双引号形式处理
//! `\n`/`\r`/`\t`/`\\`/`\"`/`\$` 转义并支持 `${VAR}` 插值。插值优先在当前文件中已解析的键里
//! 查找，找不到时按调用方配置决定是否回退到进程环境变量，两者都没有则返回
//! [`ConfigError::UndefinedVariable`]，不会静默替换为空字符串。这些语义与 `dotenv`/`dotenvy`
//! 存在已知差异，本 crate 不声称与其完全兼容。

use std::{
    borrow::Cow,
    collections::{BTreeMap, btree_map::Entry},
    env as process_env,
};

use super::{error::ConfigError, value::ConfigValue};

/// 解析 `.env` 文本为顶层表，按 `max_expanded_bytes` 约束累计键与展开值的总字节数。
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
        // parse_value_token 的所有路径均已保证 value.len() <= after_key，直接扣减不会下溢。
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

/// 在原始文本上移动的游标，引号内的物理换行保留原样。
struct Scanner<'a> {
    /// 完整的 UTF-8 dotenv 输入。
    text: &'a str,
    /// 下一个字符的字节偏移。
    pos: usize,
    /// 从 1 开始的物理行号，CRLF 算一行。
    line: usize,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            pos: 0,
            line: 1,
        }
    }

    fn eof(&self) -> bool {
        self.pos >= self.text.len()
    }

    fn peek(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    fn peek2(&self) -> Option<char> {
        let mut chars = self.text[self.pos..].chars();
        chars.next();
        chars.next()
    }

    /// 消费一个原始字符，将 LF 或单 CR 计作换行，CRLF 在 LF 处统一计数。
    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        // 不合并字符，以便引号内的多行值保留输入中的换行形式。
        if ch == '\n' || (ch == '\r' && self.peek() != Some('\n')) {
            self.line += 1;
        }
        Some(ch)
    }
}

fn parse_error(line: usize) -> ConfigError {
    ConfigError::Parse {
        format: "env",
        line: Some(line),
        column: None,
    }
}

fn skip_horizontal_ws(scanner: &mut Scanner) {
    while matches!(scanner.peek(), Some(' ') | Some('\t')) {
        scanner.bump();
    }
}

/// 跳过空白行和整行注释，停在下一条赋值的第一个字符。
fn skip_blank_and_comment_lines(scanner: &mut Scanner) {
    loop {
        skip_horizontal_ws(scanner);
        match scanner.peek() {
            Some('\n' | '\r') => {
                scanner.bump();
            }
            Some('#') => {
                // 注释在物理行尾结束，留下换行由游标计数。
                while !matches!(scanner.peek(), None | Some('\n' | '\r')) {
                    scanner.bump();
                }
            }
            _ => break,
        }
    }
}

/// 跳过可选的 `export ` 前缀，仅在其后紧跟水平空白时消费。
fn consume_optional_export(scanner: &mut Scanner) {
    if let Some(after_keyword) = scanner.text[scanner.pos..].strip_prefix("export")
        && matches!(after_keyword.chars().next(), Some(' ') | Some('\t'))
    {
        // "export" 为纯 ASCII 且不含换行，直接推进字节偏移即可保持行号准确。
        scanner.pos += "export".len();
        skip_horizontal_ws(scanner);
    }
}

fn parse_key(scanner: &mut Scanner, line: usize) -> Result<String, ConfigError> {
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

fn is_valid_key_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(ch) if ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn expect_char(scanner: &mut Scanner, expected: char, line: usize) -> Result<(), ConfigError> {
    if scanner.peek() == Some(expected) {
        scanner.bump();
        Ok(())
    } else {
        Err(parse_error(line))
    }
}

fn finish_line(scanner: &mut Scanner, line: usize) -> Result<(), ConfigError> {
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

/// 根据当前引号前缀分派解析 `.env` 值，并统一受剩余展开字节预算约束。
fn parse_value_token(
    scanner: &mut Scanner,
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

/// 解析无引号的 `.env` 值，截断行内 ` #` 注释并裁剪末尾水平空白，超预算返回展开上限错误。
fn parse_unquoted(
    scanner: &mut Scanner,
    remaining_bytes: usize,
    configured_limit: usize,
) -> Result<String, ConfigError> {
    let start = scanner.pos;
    while !matches!(scanner.peek(), None | Some('\n') | Some('\r')) {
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

/// 解析单引号 `.env` 字面量，不做转义或变量展开，未闭合返回语法错误。
fn parse_single_quoted(
    scanner: &mut Scanner,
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

/// 解析双引号 `.env` 值，依次处理转义序列与 `${VAR}` 展开并强制校验展开字节预算。
fn parse_double_quoted(
    scanner: &mut Scanner,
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
                        // Unrecognized escape sequences are not defined by the doc; keep both
                        // characters literally rather than silently dropping the backslash.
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
                // 直接借用原始输入切片校验与查找变量名，避免插值名堆分配。
                let text = scanner.text;
                let name = &text[name_start..scanner.pos];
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

/// 优先从已解析文件表查找插值变量，缺失时按开关决定是否回退到进程环境变量。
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

/// 序列化所有会读写进程环境变量的测试，避免与同一测试二进制内并行运行的其他测试竞争。
#[cfg(test)]
pub(crate) mod env_test_lock {
    use std::sync::Mutex;

    pub(crate) static LOCK: Mutex<()> = Mutex::new(());
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, env as process_env};

    use super::{self as env_config, env_test_lock::LOCK};
    use crate::config::{ConfigError, ConfigValue};

    const TEST_MAX_BYTES: usize = 1024 * 1024;

    fn parse_value(text: &str, allow_env_fallback: bool) -> Result<ConfigValue, ConfigError> {
        env_config::parse_value(text, allow_env_fallback, TEST_MAX_BYTES)
    }

    fn table_of(value: &ConfigValue) -> &BTreeMap<String, ConfigValue> {
        value.as_table().expect("env should parse to a table")
    }

    #[test]
    fn empty_and_comment_only_text_parses_to_empty_table() {
        for text in ["", "\n\n", "# just a comment\n# another\n"] {
            let value = parse_value(text, false).expect("parse should succeed");
            assert_eq!(table_of(&value).len(), 0);
        }
    }

    #[test]
    fn parses_unquoted_single_and_double_quoted_values() {
        let text =
            "UNQUOTED = hello world  \nSINGLE='raw $NOT_INTERP\\n'\nDOUBLE=\"line1\\nline2\"\n";
        let value = parse_value(text, false).expect("parse should succeed");
        let table = table_of(&value);
        assert_eq!(
            table.get("UNQUOTED").and_then(|v| v.as_str()),
            Some("hello world")
        );
        assert_eq!(
            table.get("SINGLE").and_then(|v| v.as_str()),
            Some("raw $NOT_INTERP\\n")
        );
        assert_eq!(
            table.get("DOUBLE").and_then(|v| v.as_str()),
            Some("line1\nline2")
        );
    }

    #[test]
    fn strips_full_line_and_inline_comments() {
        let text = "# full line comment\nKEY=value # trailing comment\n";
        let value = parse_value(text, false).expect("parse should succeed");
        assert_eq!(
            table_of(&value).get("KEY").and_then(|v| v.as_str()),
            Some("value")
        );
    }

    #[test]
    fn comments_and_diagnostics_follow_physical_line_endings() {
        for eol in ["\r", "\n", "\r\n"] {
            let text = ["  # full line", "", "A=one#two # inline", "B='#'", "# eof"].join(eol);
            let value = parse_value(&text, false).unwrap();
            assert_eq!(value.get("A").unwrap().as_str(), Some("one#two"));
            assert_eq!(value.get("B").unwrap().as_str(), Some("#"));
            assert_eq!(
                parse_value(&format!("{text}{eol}!"), false),
                Err(env_config::parse_error(6))
            );

            let quoted = ["# first", "A=\"one", "${MISSING}\""].join(eol);
            assert_eq!(
                parse_value(&quoted, false),
                Err(ConfigError::UndefinedVariable {
                    key: "MISSING".into(),
                    line: 3
                })
            );
        }
    }

    #[test]
    fn supports_export_prefix() {
        let text = "export KEY=value\n";
        let value = parse_value(text, false).expect("parse should succeed");
        assert_eq!(
            table_of(&value).get("KEY").and_then(|v| v.as_str()),
            Some("value")
        );
    }

    #[test]
    fn rejects_invalid_key_names() {
        for text in ["1KEY=value\n", "KE-Y=value\n", "=value\n"] {
            assert!(matches!(
                parse_value(text, false),
                Err(ConfigError::Parse { format: "env", .. })
            ));
        }
    }

    #[test]
    fn rejects_duplicate_keys() {
        let text = "KEY=1\nKEY=2\n";
        assert!(matches!(
            parse_value(text, false),
            Err(ConfigError::DuplicateKey { key }) if key == "KEY"
        ));
    }

    #[test]
    fn interpolation_prefers_file_value_over_process_env() {
        let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let env_key = "AXUTILS_CONFIG_ENV_TEST_INTERP_FILE_PRIORITY";
        // SAFETY: 本测试持有全局 `LOCK`，不与其他修改进程环境变量的用例并发。
        unsafe { process_env::set_var(env_key, "from-process-env") };
        let text = format!("BASE=file-value\nDERIVED=\"${{BASE}}\"\nENVVAR=\"${{{env_key}}}\"\n");
        let value = parse_value(&text, true).expect("parse should succeed");
        let table = table_of(&value);
        assert_eq!(
            table.get("DERIVED").and_then(|v| v.as_str()),
            Some("file-value")
        );
        assert_eq!(
            table.get("ENVVAR").and_then(|v| v.as_str()),
            Some("from-process-env")
        );
        unsafe { process_env::remove_var(env_key) };
    }

    #[test]
    fn interpolation_errors_when_fallback_disabled() {
        let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let env_key = "AXUTILS_CONFIG_ENV_TEST_INTERP_FALLBACK_DISABLED";
        // SAFETY: 本测试持有全局 `LOCK`，不与其他修改进程环境变量的用例并发。
        unsafe { process_env::set_var(env_key, "should-not-be-used") };
        let text = format!("DERIVED=\"${{{env_key}}}\"\n");
        let error = parse_value(&text, false).expect_err("fallback disabled should error");
        assert!(matches!(
            error,
            ConfigError::UndefinedVariable { key, .. } if key == env_key
        ));
        unsafe { process_env::remove_var(env_key) };
    }

    #[test]
    fn undefined_variable_is_never_silently_empty() {
        let text = "DERIVED=\"${DOES_NOT_EXIST_ANYWHERE_AXUTILS}\"\n";
        let error = parse_value(text, true).expect_err("undefined variable should error");
        assert!(matches!(error, ConfigError::UndefinedVariable { .. }));
    }

    #[test]
    fn rejects_interpolation_names_that_are_not_valid_keys() {
        for text in ["VALUE=\"${}\"\n", "VALUE=\"${BAD-NAME}\"\n"] {
            assert!(matches!(
                parse_value(text, false),
                Err(ConfigError::Parse { format: "env", .. })
            ));
        }
    }

    #[test]
    fn only_references_keys_defined_earlier_in_the_file() {
        let text = "DERIVED=\"${LATER}\"\nLATER=value\n";
        let error = parse_value(text, false).expect_err("forward reference should error");
        assert!(matches!(
            error,
            ConfigError::UndefinedVariable { key, .. } if key == "LATER"
        ));
    }

    #[test]
    fn backslash_dollar_escapes_interpolation() {
        let text = "KEY=\"\\$NOT_INTERPOLATED\"\n";
        let value = parse_value(text, false).expect("parse should succeed");
        assert_eq!(
            table_of(&value).get("KEY").and_then(|v| v.as_str()),
            Some("$NOT_INTERPOLATED")
        );
    }

    #[test]
    fn bounds_cumulative_interpolation_output() {
        let text = "A=1234\nB=\"${A}${A}\"\nC=\"${B}${B}\"\n";
        assert!(matches!(
            env_config::parse_value(text, false, 20),
            Err(ConfigError::ExpandedValueTooLarge { limit: 20 })
        ));
    }
}
