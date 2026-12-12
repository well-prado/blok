//! The JSON schema of a Rust type, for node contracts.
use blok_domain::JsonSchema;
use blok_domain::schema::SchemaType;
use serde_json::Value;

/// A type whose JSON form a node contract can describe. Derive it on structs.
pub trait Shape {
    fn schema() -> JsonSchema;
}

macro_rules! kind {
    ($kind:literal: $($t:ty),+) => {
        $(impl Shape for $t {
            fn schema() -> JsonSchema {
                JsonSchema::kind($kind)
            }
        })+
    };
}

kind!("string": String, char);
kind!("boolean": bool);
kind!("integer": i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);
kind!("number": f32, f64);

impl Shape for Value {
    fn schema() -> JsonSchema {
        JsonSchema::any()
    }
}

impl<T: Shape> Shape for Vec<T> {
    fn schema() -> JsonSchema {
        JsonSchema::array(T::schema())
    }
}

/// `None` is written as `null`, so the field's type also takes `null`.
impl<T: Shape> Shape for Option<T> {
    fn schema() -> JsonSchema {
        let mut schema = T::schema();
        if let Some(SchemaType::Single(kind)) = schema.schema_type.take() {
            schema.schema_type = Some(SchemaType::Multiple(vec![kind, "null".to_owned()]));
        }
        schema
    }
}
