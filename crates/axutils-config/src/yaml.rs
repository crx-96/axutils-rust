//! `serde-saphyr` 后端：受深度、别名与重复键预算约束的 YAML 解析。
//!
//! 统一通过 `serde_saphyr::with_deserializer_from_str_with_options` 接入栈上
//! `&Cell<Option<TypedErrorKind>>` 旁路槽与 [`DepthBudgetDeserializer`]，彻底移除 NUL 字符串哨兵。

use std::cell::Cell;

use serde::de::{DeserializeOwned, DeserializeSeed};
use serde_saphyr::{
    self as yaml, Budget, Error as YamlError, ExternalMessageSource, Options, budget::BudgetBreach,
    granit_parser::ErrorKind, options::DuplicateKeyPolicy,
};

use crate::{
    depth::{DepthBudgetDeserializer, TypedErrorKind},
    error::ConfigError,
    value::{ConfigValue, ConfigValueSeed},
};

/// 单次解析允许回放的别名事件总数上限。
const MAX_ALIAS_REPLAYED_EVENTS: usize = 1_000_000;

/// 单个 anchor 在一次解析中允许展开的最大次数。
const MAX_ALIAS_EXPANSIONS_PER_ANCHOR: usize = 10_000;

/// 在深度与别名预算保护下将 YAML 文本解析为无类型 [`ConfigValue`]。
pub(crate) fn parse_value(text: &str, max_depth: usize) -> Result<ConfigValue, ConfigError> {
    let side_error: Cell<Option<TypedErrorKind>> = Cell::new(None);
    yaml::with_deserializer_from_str_with_options(text, build_options(max_depth), |de| {
        ConfigValueSeed::new(max_depth, &side_error).deserialize(de)
    })
    .map_err(|error| map_error(&error, max_depth, &side_error))
}

/// 在深度与别名预算保护下将 YAML 文本反序列化为目标类型 `T`。
pub(crate) fn parse<T: DeserializeOwned>(text: &str, max_depth: usize) -> Result<T, ConfigError> {
    let side_error: Cell<Option<TypedErrorKind>> = Cell::new(None);
    yaml::with_deserializer_from_str_with_options(text, build_options(max_depth), |de| {
        let wrapped = DepthBudgetDeserializer::new(de, max_depth, &side_error, false);
        T::deserialize(wrapped)
    })
    .map_err(|error| map_error(&error, max_depth, &side_error))
}

/// 构造叠加了加载器深度、别名回放与重复键拒绝策略的 `serde-saphyr` 选项。
fn build_options(max_depth: usize) -> Options {
    let mut budget = Budget::default();
    budget.max_depth = max_depth;
    budget.flow_nesting_limit = max_depth;

    let mut options = Options::default();
    options.budget = Some(budget);
    options.alias_limits = yaml::alias_limits! {
        max_total_replayed_events: MAX_ALIAS_REPLAYED_EVENTS,
        max_replay_stack_depth: max_depth,
        max_alias_expansions_per_anchor: MAX_ALIAS_EXPANSIONS_PER_ANCHOR,
    };
    options.duplicate_keys = DuplicateKeyPolicy::Error;
    options.with_snippet = false;
    options
}

/// 将 YAML 错误映射为脱敏 [`ConfigError`]，优先读取栈上 [`Cell`] 旁路槽。
fn map_error(
    error: &YamlError,
    max_depth: usize,
    side_error: &Cell<Option<TypedErrorKind>>,
) -> ConfigError {
    if let Some(kind) = side_error.take() {
        return kind.into_config_error();
    }

    // 展开外层 AliasError 包装，按最内层根因分类。
    let mut cause = error;
    while let YamlError::AliasError { error: inner, .. } = cause {
        cause = inner;
    }

    match cause {
        YamlError::DuplicateMappingKey { key: Some(key), .. } => {
            ConfigError::DuplicateKey { key: key.clone() }
        }
        YamlError::Budget {
            breach: BudgetBreach::Depth { .. },
            ..
        }
        | YamlError::AliasReplayStackDepthExceeded { .. } => {
            ConfigError::DepthLimitExceeded { limit: max_depth }
        }
        YamlError::ExternalMessage { source, .. } => match source.as_ref() {
            ExternalMessageSource::Parser(scan)
                if scan.kind() == &ErrorKind::RecursionLimitExceeded =>
            {
                ConfigError::DepthLimitExceeded { limit: max_depth }
            }
            _ => map_location_error(error),
        },
        _ => map_location_error(error),
    }
}

/// 仅提取位置行列号构造脱敏 YAML 解析错误。
fn map_location_error(error: &YamlError) -> ConfigError {
    let location = error.location();
    ConfigError::Parse {
        format: "yaml",
        line: location
            .map(|location| location.line() as usize)
            .filter(|line| *line != 0),
        column: location
            .map(|location| location.column() as usize)
            .filter(|column| *column != 0),
    }
}
