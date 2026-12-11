//! Output fixes for languages whose JSON model is lossier than the contract.

use blok_domain::JsonSchema;
use blok_domain::schema::AdditionalProperties;
use serde_json::{Map, Value};

/// PHP has one `array` type for lists and maps, so an empty map encodes as `[]`. Wherever the
/// contract says `object`, an empty array becomes `{}` — through properties, `additionalProperties`
/// schemas and array items. Values the schema leaves untyped are left as they are.
pub(super) fn php_empty_maps(value: &mut Value, schema: &JsonSchema) {
    match value {
        Value::Array(items) if items.is_empty() => {
            if expects_object(schema) {
                *value = Value::Object(Map::new());
            }
        }
        Value::Array(items) => {
            if let Some(item_schema) = &schema.items {
                for item in items {
                    php_empty_maps(item, item_schema);
                }
            }
        }
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                let declared = schema.properties.as_ref().and_then(|p| p.get(key));
                let extra = match &schema.additional_properties {
                    Some(AdditionalProperties::Schema(s)) => Some(s.as_ref()),
                    _ => None,
                };
                if let Some(child_schema) = declared.or(extra) {
                    php_empty_maps(child, child_schema);
                }
            }
        }
        _ => {}
    }
}

fn expects_object(schema: &JsonSchema) -> bool {
    schema.schema_type.as_ref().is_some_and(|t| {
        let kinds = t.kinds();
        kinds.contains(&"object") && !kinds.contains(&"array")
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use blok_domain::JsonSchema;
    use serde_json::json;

    use super::php_empty_maps;

    #[test]
    fn empty_arrays_become_objects_only_where_the_schema_says_object() {
        let mut props = BTreeMap::new();
        props.insert("meta".to_owned(), JsonSchema::kind("object"));
        props.insert("tags".to_owned(), JsonSchema::kind("array"));
        props.insert("any".to_owned(), JsonSchema::default());
        let schema = JsonSchema::object(props, vec![]);
        let mut out = json!({ "meta": [], "tags": [], "any": [] });
        php_empty_maps(&mut out, &schema);
        assert_eq!(out, json!({ "meta": {}, "tags": [], "any": [] }));
    }
}
