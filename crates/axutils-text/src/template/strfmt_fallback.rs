//! `strfmt` 嵌套集合、映射、结构体与枚举变体的局部紧凑 JSON 回退编码器。

use serde::{
    Serialize,
    ser::{
        SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
        SerializeTupleStruct, SerializeTupleVariant,
    },
};

use super::strfmt_flat::{FlatSerError, MapKeySerializer};

/// 嵌套序列/元组的局部紧凑 JSON 缓冲编码器。
pub(super) struct JsonFallbackSeq {
    /// 累加输出字节缓冲区。
    buf: Vec<u8>,
    /// 是否尚未写入首个元素。
    first: bool,
}

impl JsonFallbackSeq {
    /// 初始化带起始 `[` 的紧凑 JSON 序列缓冲区。
    pub(super) fn new() -> Self {
        Self {
            buf: vec![b'['],
            first: true,
        }
    }

    /// 序列化并追加一个序列元素。
    fn push_elem<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), FlatSerError> {
        if !self.first {
            self.buf.push(b',');
        }
        self.first = false;
        serde_json::to_writer(&mut self.buf, value).map_err(|_| FlatSerError)
    }

    /// 追加收尾 `]` 并转换为 `String`。
    fn finish(mut self) -> Result<String, FlatSerError> {
        self.buf.push(b']');
        String::from_utf8(self.buf).map_err(|_| FlatSerError)
    }
}

impl SerializeSeq for JsonFallbackSeq {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.push_elem(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

impl SerializeTuple for JsonFallbackSeq {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.push_elem(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

impl SerializeTupleStruct for JsonFallbackSeq {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.push_elem(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

/// 嵌套元组枚举变体的局部紧凑 JSON 编码器（格式为 `{"Variant":[...]}`）。
pub(super) struct JsonFallbackVariantSeq {
    /// 累加输出字节缓冲区。
    buf: Vec<u8>,
    /// 是否尚未写入首个元素。
    first: bool,
}

impl JsonFallbackVariantSeq {
    /// 写入外层对象键与起始 `[`。
    pub(super) fn new(variant: &str) -> Result<Self, FlatSerError> {
        let mut buf = vec![b'{'];
        serde_json::to_writer(&mut buf, variant).map_err(|_| FlatSerError)?;
        buf.extend_from_slice(b":[");
        Ok(Self { buf, first: true })
    }
}

impl SerializeTupleVariant for JsonFallbackVariantSeq {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        if !self.first {
            self.buf.push(b',');
        }
        self.first = false;
        serde_json::to_writer(&mut self.buf, value).map_err(|_| FlatSerError)
    }
    fn end(mut self) -> Result<Self::Ok, Self::Error> {
        self.buf.extend_from_slice(b"]}");
        String::from_utf8(self.buf).map_err(|_| FlatSerError)
    }
}

/// 嵌套映射的局部紧凑 JSON 编码器。
pub(super) struct JsonFallbackMap {
    /// 累加输出字节缓冲区。
    buf: Vec<u8>,
    /// 是否尚未写入首个键值项。
    first: bool,
}

impl JsonFallbackMap {
    /// 初始化带起始 `{` 的紧凑 JSON 对象缓冲区。
    pub(super) fn new() -> Self {
        Self {
            buf: vec![b'{'],
            first: true,
        }
    }

    /// 转为结构体字段编码器。
    pub(super) fn into_struct(self) -> JsonFallbackStruct {
        JsonFallbackStruct(self)
    }

    /// 先按 JSON 对象键规则将键归一化为字符串再转义写入，确保合法且与 `serde_json` 一致。
    fn write_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), FlatSerError> {
        let key_str = key.serialize(MapKeySerializer)?;
        if !self.first {
            self.buf.push(b',');
        }
        self.first = false;
        serde_json::to_writer(&mut self.buf, &key_str).map_err(|_| FlatSerError)?;
        self.buf.push(b':');
        Ok(())
    }

    /// 写入一个 JSON 对象值。
    fn write_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), FlatSerError> {
        serde_json::to_writer(&mut self.buf, value).map_err(|_| FlatSerError)
    }

    /// 追加收尾 `}` 并转换为 `String`。
    fn finish(mut self) -> Result<String, FlatSerError> {
        self.buf.push(b'}');
        String::from_utf8(self.buf).map_err(|_| FlatSerError)
    }
}

impl SerializeMap for JsonFallbackMap {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), Self::Error> {
        self.write_key(key)
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        self.write_value(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.finish()
    }
}

/// 嵌套结构体的局部紧凑 JSON 编码器。
pub(super) struct JsonFallbackStruct(JsonFallbackMap);

impl SerializeStruct for JsonFallbackStruct {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.0.write_key(key)?;
        self.0.write_value(value)
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.0.finish()
    }
}

/// 嵌套结构体枚举变体的局部紧凑 JSON 编码器（格式为 `{"Variant":{...}}`）。
pub(super) struct JsonFallbackStructVariant {
    /// 内层对象缓冲区。
    inner: JsonFallbackMap,
}

impl JsonFallbackStructVariant {
    /// 写入外层变体键与内层起始 `{`。
    pub(super) fn new(variant: &str) -> Result<Self, FlatSerError> {
        let mut buf = vec![b'{'];
        serde_json::to_writer(&mut buf, variant).map_err(|_| FlatSerError)?;
        buf.extend_from_slice(b":{");
        Ok(Self {
            inner: JsonFallbackMap { buf, first: true },
        })
    }
}

impl SerializeStructVariant for JsonFallbackStructVariant {
    type Ok = String;
    type Error = FlatSerError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.inner.write_key(key)?;
        self.inner.write_value(value)
    }
    fn end(mut self) -> Result<Self::Ok, Self::Error> {
        self.inner.buf.extend_from_slice(b"}}");
        String::from_utf8(self.inner.buf).map_err(|_| FlatSerError)
    }
}
