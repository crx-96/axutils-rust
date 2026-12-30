//! `tracing::Dispatch` 构建、过滤指令规范化与进程级全局安装入口。

use std::io;

use tracing::{Dispatch, dispatcher};
use tracing_appender::non_blocking;
use tracing_subscriber::{
    EnvFilter,
    fmt::{
        MakeWriter,
        writer::{BoxMakeWriter, MakeWriterExt},
    },
};

use crate::{LogConfig, LogError, LogGuard, LogStream};

/// 根据日志配置构建局部作用域 [`Dispatch`] 及其异步写盘守卫 [`LogGuard`]。
///
/// 在启动任何后台写入线程或创建目录前，会先完成输出目标开关与过滤规则校验，确保失败
/// 路径不产生副作用。
pub fn build_dispatch(config: &LogConfig) -> Result<(Dispatch, LogGuard), LogError> {
    if !config.stdout && config.file.is_none() {
        return Err(LogError::InvalidConfig { field: "output" });
    }
    let filter = build_filter(config)?;
    let mut workers = Vec::new();

    // 先准备文件 appender，避免文件初始化失败时已经启动无用的 stdout 后台线程。
    let file_writer = match config.file.as_ref() {
        Some(file) => {
            let appender = file.build_appender()?;
            let (writer, guard) = non_blocking(appender);
            workers.push(guard);
            Some(writer)
        }
        None => None,
    };

    let writer = match (config.stdout, config.stream, file_writer) {
        (true, LogStream::Stdout, Some(file_writer)) => {
            let (console_writer, guard) = non_blocking(io::stdout());
            workers.push(guard);
            BoxMakeWriter::new(console_writer.and(file_writer))
        }
        (true, LogStream::Stderr, Some(file_writer)) => {
            let (console_writer, guard) = non_blocking(io::stderr());
            workers.push(guard);
            BoxMakeWriter::new(console_writer.and(file_writer))
        }
        (true, LogStream::Stdout, None) => {
            let (console_writer, guard) = non_blocking(io::stdout());
            workers.push(guard);
            BoxMakeWriter::new(console_writer)
        }
        (true, LogStream::Stderr, None) => {
            let (console_writer, guard) = non_blocking(io::stderr());
            workers.push(guard);
            BoxMakeWriter::new(console_writer)
        }
        (false, _, Some(file_writer)) => BoxMakeWriter::new(file_writer),
        (false, _, None) => return Err(LogError::InvalidConfig { field: "output" }),
    };

    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(config.ansi)
        .with_target(true)
        .with_thread_ids(config.thread_ids)
        .with_file(config.file_line)
        .with_line_number(config.file_line)
        .with_writer(writer)
        .finish();

    Ok((Dispatch::new(subscriber), LogGuard::new(workers)))
}

/// 根据日志配置的过滤规则与自定义 `MakeWriter` 构建局部作用域 [`Dispatch`]。
///
/// 不创建文件目录或后台写盘线程；适合在单进程并行测试中配合内存缓冲区捕获日志输出。
pub(crate) fn build_dispatch_with_writer<W>(
    config: &LogConfig,
    writer: W,
) -> Result<Dispatch, LogError>
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    let filter = build_filter(config)?;
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(config.ansi)
        .with_target(true)
        .with_thread_ids(config.thread_ids)
        .with_file(config.file_line)
        .with_line_number(config.file_line)
        .with_writer(writer)
        .finish();
    Ok(Dispatch::new(subscriber))
}

/// 按给定配置安装进程级全局 `tracing` subscriber，并返回负责异步刷盘的 [`LogGuard`]。
///
/// 路径校验、目录创建与过滤规则解析失败不会占用全局 subscriber；若进程中已安装其他全局
/// subscriber（或本函数已被成功调用过），返回 [`LogError::GlobalSubscriberAlreadySet`]，
/// 且本函数内部创建的后台守卫会随错误路径立即析构刷盘。
pub fn init_global(config: LogConfig) -> Result<LogGuard, LogError> {
    init_global_from_ref(&config)
}

/// 供 [`LogConfig::init_global`] 与 [`init_global`] 共用的全局安装实现。
pub(crate) fn init_global_from_ref(config: &LogConfig) -> Result<LogGuard, LogError> {
    let (dispatch, guard) = build_dispatch(config)?;
    dispatcher::set_global_default(dispatch).map_err(|_| LogError::GlobalSubscriberAlreadySet)?;
    tracing::debug!(
        target: "axutils::log",
        operation = "log_init",
        outcome = "success",
    );
    Ok(guard)
}

/// 合并默认日志级别与追加规则，过滤解析错误统一收敛为固定字段分类。
pub(crate) fn build_filter(config: &LogConfig) -> Result<EnvFilter, LogError> {
    // 默认级别置于最前，确保追加的裸级别或具体 target directive 拥有更高覆盖优先级。
    let mut directives = config.level.as_directive().to_owned();
    if let Some(extra) = config.directives.as_deref() {
        let extra =
            normalize_directives(extra).map_err(|_| LogError::InvalidConfig { field: "filter" })?;
        directives.push(',');
        directives.push_str(&extra);
    }

    EnvFilter::try_new(directives).map_err(|_| LogError::InvalidConfig { field: "filter" })
}

/// 规范化分隔符与外层等号两侧空白，并拒绝会被 `EnvFilter` 宽松解释的级别拼写。
pub(crate) fn normalize_directives(value: &str) -> Result<String, ()> {
    let mut normalized = String::new();
    for (index, raw_directive) in value.split(',').enumerate() {
        let directive = raw_directive.trim();
        // 最后一个等号右侧若仍包含 `]`，说明该等号属于 span 属性选择器而非外层级别赋值。
        let assignment = directive
            .rsplit_once('=')
            .filter(|(_, suffix)| !suffix.contains(']'));
        let level_or_selector = assignment.map_or(directive, |(_, level)| level.trim_start());

        // 拒绝空级别、内部空白、裸 warning 与 0..=5 数字级别别名。
        if level_or_selector.is_empty()
            || level_or_selector.chars().any(char::is_whitespace)
            || level_or_selector.eq_ignore_ascii_case("warning")
            || level_or_selector.parse::<usize>().is_ok_and(|n| n <= 5)
        {
            return Err(());
        }

        if index > 0 {
            normalized.push(',');
        }
        if let Some((selector, _)) = assignment {
            let selector = selector.trim_end();
            if selector.is_empty() || selector.chars().any(char::is_whitespace) {
                return Err(());
            }
            normalized.push_str(selector);
            normalized.push('=');
        }
        normalized.push_str(level_or_selector);
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::{build_filter, normalize_directives};
    use crate::{LogConfig, LogError};
    use tracing_subscriber::EnvFilter;

    #[test]
    fn rejects_invalid_level_spellings_as_filter_errors() {
        for directive in [
            "warning",
            "WARNING",
            "2",
            "off,app=2",
            "app=warning",
            "app[work]=02",
            "app[work{count=2}]=",
            "[work{count=2}] =   ",
            "app[work{count=2}]=5",
            "[work{count=2}] = 02",
            "app[work{count = 2}]=warn",
            "app[work{count=2}] = wa rn",
        ] {
            let config = LogConfig::new().with_directives(directive);
            assert!(
                matches!(
                    build_filter(&config),
                    Err(LogError::InvalidConfig { field: "filter" })
                ),
                "accepted {directive:?}"
            );
        }
    }

    #[test]
    fn preserves_named_levels_targets_and_span_selectors() {
        for level in ["off", "error", "warn", "INFO", "debug", "trace"] {
            for directive in [level.to_owned(), format!("app={level}")] {
                let actual = build_filter(&LogConfig::new().with_directives(&directive)).unwrap();
                let expected = EnvFilter::try_new(format!("info,{directive}")).unwrap();
                assert_eq!(actual.to_string(), expected.to_string());
            }
        }
        for (directive, expected) in [
            ("off,app::worker", "off,app::worker=trace"),
            ("404", "info,404=trace"),
            ("warning=debug", "info,warning=debug"),
            ("app[work{count=2}]=warn", "info,app[work{count=2}]=warn"),
            ("app[work{count=2}]", "info,app[work{count=2}]=trace"),
            ("  [work{count=0}]  ", "info,[work{count=0}]=trace"),
            (
                " off , app[work{count=2}] = WARN , [work{count=0}] ",
                "off,app[work{count=2}]=warn,[work{count=0}]=trace",
            ),
        ] {
            let actual = build_filter(&LogConfig::new().with_directives(directive)).unwrap();
            assert_eq!(
                actual.to_string(),
                EnvFilter::try_new(expected).unwrap().to_string()
            );
        }
    }

    #[test]
    fn normalizes_directive_separator_and_assignment_whitespace() {
        assert_eq!(
            normalize_directives("  lettre = off, rustls= off  ").unwrap(),
            "lettre=off,rustls=off"
        );
        assert_eq!(normalize_directives("off").unwrap(), "off");
    }

    #[test]
    fn rejects_empty_or_internal_directive_whitespace() {
        for value in ["lettre=off,,rustls=off", "rust ls=off", "rustls=off now"] {
            assert!(normalize_directives(value).is_err(), "accepted {value:?}");
        }
    }
}
