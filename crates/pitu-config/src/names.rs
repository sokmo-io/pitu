//! Ask the deserializer for the keys it actually accepts, including optional ones.

use serde::de::{DeserializeOwned, Deserializer, Error, Visitor, value};

#[derive(Default)]
struct Keys(&'static [&'static str]);

impl<'de> Deserializer<'de> for &mut Keys {
    type Error = value::Error;

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, Self::Error> {
        self.0 = fields;
        Err(Error::custom("only the names are needed"))
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_struct(name, variants, visitor)
    }

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
        Err(Error::custom("expected a table or an enum"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map identifier ignored_any
    }
}

pub fn names<T: DeserializeOwned>() -> &'static [&'static str] {
    let mut keys = Keys::default();
    let result = T::deserialize(&mut keys);
    debug_assert!(result.is_err());
    #[cfg(test)]
    assert!(
        !keys.0.is_empty(),
        "missing names for {}",
        std::any::type_name::<T>()
    );
    keys.0
}
