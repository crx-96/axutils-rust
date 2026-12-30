//! `strfmt` 顶层字段值序列化器：标量零 JSON 树直写，嵌套容器分派至紧凑 JSON 回退编码器。

use axutils_codec::{float, int};
use serde::{
    Serialize,
    ser::{SerializeMap, Serializer},
};

use super::{
    strfmt_fallback::{
        JsonFallbackMap, JsonFallbackSeq, JsonFallbackStruct, JsonFallbackStructVariant,
        JsonFallbackVariantSeq,
    },
    strfmt_flat::FlatSerError,
};

/// 顶层字段值序列化器：标量零 JSON 树直写，嵌套容器局部回退紧凑 JSON。
pub(super) struct TopLevelValueSerializer;

impl Serializer for TopLevelValueSerializer {
    type Ok = String;
    type Error = FlatSerError;

    type SerializeSeq = JsonFallbackSeq;
    type SerializeTuple = JsonFallbackSeq;
    type SerializeTupleStruct = JsonFallbackSeq;
    type SerializeTupleVariant = JsonFallbackVariantSeq;
    type SerializeMap = JsonFallbackMap;
    type SerializeStruct = JsonFallbackStruct;
    type SerializeStructVariant = JsonFallbackStructVariant;

    fn serialize_bool(self, v: bool) -> Result<Self::Ok, Self::Error> {
        Ok(if v { "true" } else { "false" }.to_owned())
    }
    fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_i128(self, v: i128) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_u128(self, v: u128) -> Result<Self::Ok, Self::Error> {
        Ok(int::integer_to_string(v))
    }
    fn serialize_f32(self, v: f32) -> Result<Self::Ok, Self::Error> {
        if !v.is_finite() {
            return Err(FlatSerError);
        }
        Ok(float::float_to_string(v))
    }
    fn serialize_f64(self, v: f64) -> Result<Self::Ok, Self::Error> {
        if !v.is_finite() {
            return Err(FlatSerError);
        }
        Ok(float::float_to_string(v))
    }
    fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
        Ok(v.to_string())
    }
    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        Ok(v.to_owned())
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<Self::Ok, Self::Error> {
        serde_json::to_string(v).map_err(|_| FlatSerError)
    }
    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Ok("null".to_owned())
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Ok("null".to_owned())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, Self::Error> {
        Ok("null".to_owned())
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        Ok(variant.to_owned())
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        let mut out = Vec::new();
        let mut json = serde_json::Serializer::new(&mut out);
        let mut map = json.serialize_map(Some(1)).map_err(|_| FlatSerError)?;
        map.serialize_entry(variant, value)
            .map_err(|_| FlatSerError)?;
        SerializeMap::end(map).map_err(|_| FlatSerError)?;
        String::from_utf8(out).map_err(|_| FlatSerError)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Ok(JsonFallbackSeq::new())
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Ok(JsonFallbackSeq::new())
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Ok(JsonFallbackSeq::new())
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        JsonFallbackVariantSeq::new(variant)
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Ok(JsonFallbackMap::new())
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        Ok(JsonFallbackMap::new().into_struct())
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        JsonFallbackStructVariant::new(variant)
    }
}
