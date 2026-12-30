//! 面向 DTO 的确定性 `serde` 反序列化辅助模块（启用 `serde` feature 后可用）。
//!
//! - [`decimal_i64`]：严格将纯 ASCII 十进制数字字符串反序列化为 `i64`，避免 JSON `Number`
//!   丢失 bigint 精度；不内置业务正数校验（如 `min = 1`）。
//! - [`patch`]：配合 `#[serde(default)]` 保留部分更新字段的“缺省 / 显式值”语义。

/// 纯 ASCII 十进制数字字符串到 `i64` 的严格反序列化辅助。
///
/// 仅接受非空、无空白、无前导 `+`/`-` 且处于 `0..=i64::MAX` 范围内的纯 ASCII 数字字符串，
/// 拒绝 JSON 数值、布尔、空串、非法字符与溢出。正数等业务取值约束应由调用方 DTO 自行校验。
///
/// # Examples
///
/// ```
/// use axutils_codec::serde::decimal_i64;
/// use serde::Deserialize;
///
/// #[derive(Debug, PartialEq, Deserialize)]
/// struct Query {
///     #[serde(deserialize_with = "decimal_i64::deserialize")]
///     id: i64,
///     #[serde(default, deserialize_with = "decimal_i64::deserialize_option_patch")]
///     parent_id: Option<Option<i64>>,
/// }
///
/// let q: Query = serde_json::from_str(r#"{"id":"9007199254740993","parent_id":null}"#).unwrap();
/// assert_eq!(q.id, 9_007_199_254_740_993);
/// assert_eq!(q.parent_id, Some(None));
/// ```
pub mod decimal_i64 {
    use std::fmt;

    use serde::{
        Deserialize, Deserializer, Serializer,
        de::{self, Visitor},
        ser::SerializeSeq,
    };

    /// 将 `i64` 序列化为十进制字符串（避免前端 JSON `Number` 丢失 53 位以上精度）。
    ///
    /// 可与 [`deserialize`] 配合 `#[serde(with = "decimal_i64")]` 实现非负大整数的无损往返；
    /// 负值会按标准十进制格式输出带 `-` 前缀的字符串。
    pub fn serialize<S: Serializer>(value: &i64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    /// 将 `Option<i64>` 序列化为可空十进制字符串（`None` 输出 `null`）。
    pub fn serialize_option<S: Serializer>(
        value: &Option<i64>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(inner) => serializer.collect_str(inner),
            None => serializer.serialize_none(),
        }
    }

    /// 将 `i64` 切片（含 `&Vec<i64>`）序列化为十进制字符串数组。
    pub fn serialize_vec<S: Serializer>(values: &[i64], serializer: S) -> Result<S::Ok, S::Error> {
        /// 零临时堆分配的字符串序列化包装器。
        struct DisplayDecimal(i64);

        impl serde::Serialize for DisplayDecimal {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(&self.0)
            }
        }

        let mut seq = serializer.serialize_seq(Some(values.len()))?;
        for &value in values {
            seq.serialize_element(&DisplayDecimal(value))?;
        }
        seq.end()
    }

    /// 将严格 ASCII 十进制字符串反序列化为 `i64`。
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
        deserializer.deserialize_str(DecimalI64Visitor)
    }

    /// 将可空字符串字段反序列化为 `Option<i64>`；JSON `null` 返回 `None`。
    ///
    /// 若需允许字段缺省，请同时声明 `#[serde(default)]`。
    pub fn deserialize_option<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<i64>, D::Error> {
        Option::<DecimalI64>::deserialize(deserializer).map(|opt| opt.map(|wrapper| wrapper.0))
    }

    /// 面向 PATCH DTO 的三态反序列化：`Option<Option<i64>>`。
    ///
    /// 配合 `#[serde(default)]` 使用：字段缺省为 `None`，显式 `null` 为 `Some(None)`，
    /// 合法数字字符串为 `Some(Some(value))`。
    pub fn deserialize_option_patch<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Option<i64>>, D::Error> {
        deserialize_option(deserializer).map(Some)
    }

    /// 将严格 ASCII 十进制字符串数组反序列化为 `Vec<i64>`。
    ///
    /// 数组内任一元素为空串、非字符串、含符号/空白或溢出时整批拒绝。
    pub fn deserialize_vec<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<i64>, D::Error> {
        Vec::<DecimalI64>::deserialize(deserializer)
            .map(|items| items.into_iter().map(|wrapper| wrapper.0).collect())
    }

    /// 私有包装类型，使 `Option`/`Vec` 可直接复用零临时字符串分配的 [`DecimalI64Visitor`]。
    struct DecimalI64(i64);

    impl<'de> Deserialize<'de> for DecimalI64 {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_str(DecimalI64Visitor).map(Self)
        }
    }

    /// 仅接受纯 ASCII 十进制字符串且不回显原始输入值的访客。
    struct DecimalI64Visitor;

    impl Visitor<'_> for DecimalI64Visitor {
        type Value = i64;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a non-empty ASCII decimal i64 string")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
            parse_decimal_i64(value)
        }
    }

    /// 先限制为非空纯 ASCII 数字字节，再校验 `i64` 范围；错误消息固定脱敏。
    fn parse_decimal_i64<E: de::Error>(value: &str) -> Result<i64, E> {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(E::custom("invalid decimal i64 string"));
        }
        value
            .parse::<i64>()
            .map_err(|_| E::custom("decimal i64 string out of range"))
    }
}

/// 部分更新（PATCH）DTO 的字段存在性反序列化辅助。
pub mod patch {
    use serde::{Deserialize, Deserializer};

    /// 配合 `#[serde(default)]` 区分“字段缺省（`None`）”与“显式出现（`Some(value)`）”。
    ///
    /// - 当 `T` 为非可空类型时，显式 JSON `null` 会被拒绝；
    /// - 当 `T` 为 `Option<U>` 时，缺省为 `None`、显式 `null` 为 `Some(None)`、值则为 `Some(Some(u))`。
    ///
    /// # Examples
    ///
    /// ```
    /// use axutils_codec::serde::patch;
    /// use serde::Deserialize;
    ///
    /// #[derive(Debug, PartialEq, Deserialize)]
    /// struct PatchBody {
    ///     #[serde(default, deserialize_with = "patch::deserialize_present")]
    ///     title: Option<String>,
    ///     #[serde(default, deserialize_with = "patch::deserialize_present")]
    ///     note: Option<Option<String>>,
    /// }
    ///
    /// let missing: PatchBody = serde_json::from_str("{}").unwrap();
    /// assert_eq!(missing.title, None);
    /// assert_eq!(missing.note, None);
    ///
    /// let cleared: PatchBody = serde_json::from_str(r#"{"note":null}"#).unwrap();
    /// assert_eq!(cleared.note, Some(None));
    /// ```
    pub fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        T::deserialize(deserializer).map(Some)
    }
}
