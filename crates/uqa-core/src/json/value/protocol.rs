//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Observe the installed public Serde representations without naming dependency-private fields.

use serde::{
    ser::{Impossible, SerializeStruct},
    Serialize, Serializer,
};
/// Field names observed from the installed public scalar serializers. The JSON observer uses their first-key semantics without importing a dependency-private token.
#[derive(Clone, Copy)]
pub struct JsonScalarProtocol {
    pub number: &'static str,
    pub raw: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarKind {
    Number,
    Raw,
}

impl JsonScalarProtocol {
    /// The field names emitted by the installed public `Number` and `RawValue` serializers.
    pub fn installed() -> Self {
        static PROTOCOL: std::sync::LazyLock<JsonScalarProtocol> = std::sync::LazyLock::new(|| {
            JsonScalarProtocol::from_values(
                &serde_json::Number::from(0u8),
                serde_json::value::RawValue::NULL,
            )
            .expect("JSON scalar serializers have a single field")
        });
        *PROTOCOL
    }

    pub fn kind(self, name: &str) -> Option<ScalarKind> {
        if name == self.number {
            Some(ScalarKind::Number)
        } else if name == self.raw {
            Some(ScalarKind::Raw)
        } else {
            None
        }
    }

    /// Observe the single-field public serialization of a numeric and raw JSON scalar. Callers supply the representations enabled by their own dependency features.
    pub fn from_values<N: ?Sized + Serialize, R: ?Sized + Serialize>(
        number: &N,
        raw: &R,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            number: number.serialize(KeySerializer)?,
            raw: raw.serialize(KeySerializer)?,
        })
    }
}

fn unsupported<T>() -> Result<T, serde_json::Error> {
    Err(serde::ser::Error::custom(
        "unexpected generic JSON scalar representation",
    ))
}
struct KeySerializer;
struct Field(Option<&'static str>);
impl SerializeStruct for Field {
    type Ok = &'static str;
    type Error = serde_json::Error;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        _: &T,
    ) -> Result<(), Self::Error> {
        if self.0.replace(key).is_some() {
            return unsupported();
        }
        Ok(())
    }
    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.0
            .ok_or_else(|| serde::ser::Error::custom("missing scalar field"))
    }
}
macro_rules! primitive {
    ($($method:ident($ty:ty)),* $(,)?) => {$ (
        fn $method(self, _: $ty) -> Result<Self::Ok, Self::Error> { unsupported() }
    )*};
}
impl Serializer for KeySerializer {
    type Ok = &'static str;
    type Error = serde_json::Error;
    type SerializeSeq = Impossible<Self::Ok, Self::Error>;
    type SerializeTuple = Impossible<Self::Ok, Self::Error>;
    type SerializeTupleStruct = Impossible<Self::Ok, Self::Error>;
    type SerializeTupleVariant = Impossible<Self::Ok, Self::Error>;
    type SerializeMap = Impossible<Self::Ok, Self::Error>;
    type SerializeStruct = Field;
    type SerializeStructVariant = Impossible<Self::Ok, Self::Error>;
    primitive!(
        serialize_bool(bool),
        serialize_i8(i8),
        serialize_i16(i16),
        serialize_i32(i32),
        serialize_i64(i64),
        serialize_u8(u8),
        serialize_u16(u16),
        serialize_u32(u32),
        serialize_u64(u64),
        serialize_f32(f32),
        serialize_f64(f64),
        serialize_char(char),
        serialize_str(&str),
        serialize_bytes(&[u8])
    );
    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        unsupported()
    }
    fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<Self::Ok, Self::Error> {
        unsupported()
    }
    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        unsupported()
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, Self::Error> {
        unsupported()
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        unsupported()
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: &T,
    ) -> Result<Self::Ok, Self::Error> {
        unsupported()
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<Self::Ok, Self::Error> {
        unsupported()
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        unsupported()
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
        unsupported()
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        unsupported()
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        unsupported()
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        unsupported()
    }
    fn serialize_struct(
        self,
        _: &'static str,
        length: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        if length != 1 {
            return unsupported();
        }
        Ok(Field(None))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        unsupported()
    }
}
