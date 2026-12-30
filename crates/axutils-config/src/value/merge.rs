//! [`ConfigValue`] 显式栈深度预检与原子合并实现。

use std::{
    collections::{BTreeMap, btree_map::IntoIter},
    mem,
};

use crate::{
    error::ConfigError,
    loader::{MAX_MAX_DEPTH, MIN_MAX_DEPTH},
};

use super::ConfigValue;

impl ConfigValue {
    /// 使用显式栈按深度上限 `max_depth` 将覆盖配置 `overlay` 原子合并到当前值中。
    ///
    /// - 当双方均为 [`Self::Table`] 时递归按键合并（新增键插入，同名键递归合并）；
    /// - 其余情况由 `overlay` 完整覆盖当前值（数组按整段替换而非拼接）；
    /// - 修改前先以只读显式栈预检合并结果的完整容器层深（含 `self` 未被覆盖的原有子树与
    ///   `overlay` 子树）：任意容器层深超过 `max_depth` 时返回 [`ConfigError::DepthLimitExceeded`]
    ///   且保持 `self` 完全未被修改；
    /// - `max_depth` 超出 `[MIN_MAX_DEPTH, MAX_MAX_DEPTH]` 返回 [`ConfigError::InvalidLimit`]。
    pub fn merge(&mut self, mut overlay: ConfigValue, max_depth: usize) -> Result<(), ConfigError> {
        if !(MIN_MAX_DEPTH..=MAX_MAX_DEPTH).contains(&max_depth) {
            return Err(ConfigError::InvalidLimit);
        }

        // 先只读预检合并后整棵树的最大深度，既确保 `self` 未触及分支不超限，又保证出错时零脏写。
        validate_merged_depth(self, &overlay, max_depth)?;

        let (Self::Table(root_dst), Self::Table(root_src)) = (&mut *self, &mut overlay) else {
            *self = overlay;
            return Ok(());
        };

        /// 显式栈帧：保存当前层正在合并的目标表、源表剩余迭代器与父键名。
        struct MergeFrame {
            dst: BTreeMap<String, ConfigValue>,
            src_iter: IntoIter<String, ConfigValue>,
            parent_key: Option<String>,
        }

        let mut stack = vec![MergeFrame {
            dst: mem::take(root_dst),
            src_iter: mem::take(root_src).into_iter(),
            parent_key: None,
        }];

        while let Some(frame) = stack.last_mut() {
            let Some((key, mut value)) = frame.src_iter.next() else {
                let completed = stack.pop().expect("栈非空");
                match completed.parent_key {
                    Some(parent_key) => {
                        stack
                            .last_mut()
                            .expect("子帧必有父帧")
                            .dst
                            .insert(parent_key, Self::Table(completed.dst));
                    }
                    None => {
                        *self = Self::Table(completed.dst);
                    }
                }
                continue;
            };

            let both_tables = matches!(
                (frame.dst.get(&key), &value),
                (Some(Self::Table(_)), Self::Table(_))
            );
            if both_tables {
                let mut existing = frame.dst.remove(&key).expect("已确认存在同名表");
                let dst_child = match &mut existing {
                    Self::Table(map) => mem::take(map),
                    _ => unreachable!(),
                };
                let src_child = match &mut value {
                    Self::Table(map) => mem::take(map),
                    _ => unreachable!(),
                };
                stack.push(MergeFrame {
                    dst: dst_child,
                    src_iter: src_child.into_iter(),
                    parent_key: Some(key),
                });
            } else {
                frame.dst.insert(key, value);
            }
        }

        Ok(())
    }
}

/// 显式栈只读预检合并后完整结果树（含 `base` 未被覆盖分支与 `overlay`）的容器深度不超过 `max_depth`。
fn validate_merged_depth(
    base: &ConfigValue,
    overlay: &ConfigValue,
    max_depth: usize,
) -> Result<(), ConfigError> {
    enum CheckItem<'a> {
        Single(&'a ConfigValue, usize),
        Merged(&'a ConfigValue, &'a ConfigValue, usize),
    }

    let mut stack = vec![CheckItem::Merged(base, overlay, 1)];
    while let Some(item) = stack.pop() {
        match item {
            CheckItem::Merged(ConfigValue::Table(dst), ConfigValue::Table(src), depth) => {
                if depth > max_depth {
                    return Err(ConfigError::DepthLimitExceeded { limit: max_depth });
                }
                for (key, dst_val) in dst {
                    if let Some(src_val) = src.get(key) {
                        stack.push(CheckItem::Merged(dst_val, src_val, depth + 1));
                    } else {
                        stack.push(CheckItem::Single(dst_val, depth + 1));
                    }
                }
                for (key, src_val) in src {
                    if !dst.contains_key(key) {
                        stack.push(CheckItem::Single(src_val, depth + 1));
                    }
                }
            }
            CheckItem::Merged(_, replacement, depth) => {
                stack.push(CheckItem::Single(replacement, depth));
            }
            CheckItem::Single(ConfigValue::Table(map), depth) => {
                if depth > max_depth {
                    return Err(ConfigError::DepthLimitExceeded { limit: max_depth });
                }
                for child in map.values() {
                    stack.push(CheckItem::Single(child, depth + 1));
                }
            }
            CheckItem::Single(ConfigValue::Array(items), depth) => {
                if depth > max_depth {
                    return Err(ConfigError::DepthLimitExceeded { limit: max_depth });
                }
                for child in items {
                    stack.push(CheckItem::Single(child, depth + 1));
                }
            }
            CheckItem::Single(_, _) => {}
        }
    }
    Ok(())
}
