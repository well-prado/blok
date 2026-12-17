//! `$ref` in node contracts, as JSON Schema writes it: `#/$defs/Money` inside the contract, or a
//! file of the project (`../../../schemas/money.json`, `../../../schemas/order.json#/$defs/Line`)
//! relative to the file that holds the `$ref`. Resolved when the contract loads, so the checker,
//! the engine, `OpenAPI` and the generated types all see plain schemas. A `$ref` that leads nowhere,
//! out of the project, or back into itself fails the load: before, it was dropped in silence and
//! that part of the schema accepted anything.

use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use serde_json::{Map, Value};

/// How deep `$ref`s may lead into each other; a schema that refers to itself never ends.
const MAX_DEPTH: usize = 32;

/// Replaces every `$ref` in `doc` (read from `file`) by the schema it names. Keys next to a `$ref`
/// (a `description`, say) win over the referenced schema's.
pub(crate) fn resolve_refs(doc: &mut Value, file: &Path, root: &Path) -> Result<(), BlokError> {
    let root = root
        .canonicalize()
        .map_err(|e| BlokError::invalid_input(format!("{}: {e}", root.display()), "cli.project"))?;
    let source = doc.clone();
    let at = Place {
        doc: &source,
        file,
        root: &root,
        depth: 0,
    };
    at.walk(doc)
}

/// Where a schema was read: its whole document and file, for the `$ref`s inside it.
struct Place<'a> {
    doc: &'a Value,
    file: &'a Path,
    root: &'a Path,
    depth: usize,
}

impl Place<'_> {
    fn walk(&self, node: &mut Value) -> Result<(), BlokError> {
        match node {
            Value::Object(map) => {
                if let Some(Value::String(target)) = map.remove("$ref") {
                    self.inline(map, &target)?;
                }
                map.values_mut().try_for_each(|v| self.walk(v))
            }
            Value::Array(items) => items.iter_mut().try_for_each(|v| self.walk(v)),
            _ => Ok(()),
        }
    }

    /// Puts the schema `target` names under the keys already in `map`.
    fn inline(&self, map: &mut Map<String, Value>, target: &str) -> Result<(), BlokError> {
        let fail = |why: &str| {
            BlokError::invalid_input(
                format!("{}: $ref \"{target}\" {why}", self.file.display()),
                "cli.project",
            )
        };
        if self.depth >= MAX_DEPTH {
            return Err(fail("refers back to itself"));
        }
        let (path, pointer) = target.split_once('#').unwrap_or((target, ""));
        let (doc, file) = if path.is_empty() {
            (self.doc.clone(), self.file.to_path_buf())
        } else {
            self.read(path).map_err(|why| fail(&why))?
        };
        let found = if pointer.is_empty() {
            Some(&doc)
        } else {
            doc.pointer(pointer)
        };
        let Some(Value::Object(found)) = found else {
            return Err(fail("names no schema"));
        };
        let mut found = Value::Object(found.clone());
        let deeper = Place {
            doc: &doc,
            file: &file,
            root: self.root,
            depth: self.depth + 1,
        };
        deeper.walk(&mut found)?;
        if let Value::Object(mut found) = found {
            found.append(map);
            *map = found;
        }
        Ok(())
    }

    /// A JSON file of the project, relative to this one.
    fn read(&self, path: &str) -> Result<(Value, PathBuf), String> {
        let dir = self.file.parent().unwrap_or(self.root);
        let file = dir
            .join(path)
            .canonicalize()
            .map_err(|_| "names no file".to_owned())?;
        if !file.starts_with(self.root) {
            return Err("leads out of the project".to_owned());
        }
        let raw = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
        let doc = serde_json::from_str(&raw).map_err(|e| format!("names invalid JSON: {e}"))?;
        Ok((doc, file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("blok-refs-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("schemas")).unwrap();
        std::fs::create_dir_all(dir.join("nodes/v1/pay")).unwrap();
        dir
    }

    fn resolve(dir: &Path, mut doc: Value) -> Result<Value, String> {
        let file = dir.join("nodes/v1/pay/pay.contract.json");
        resolve_refs(&mut doc, &file, dir).map_err(|e| e.message)?;
        Ok(doc)
    }

    #[test]
    fn refs_to_defs_and_project_files_become_plain_schemas() {
        let dir = project("ok");
        let money = json!({"$defs": {"Money": {"type": "integer", "minimum": 0}}});
        std::fs::write(dir.join("schemas/money.json"), money.to_string()).unwrap();
        let line = json!({"type": "object", "properties": {
            "price": {"$ref": "money.json#/$defs/Money"}}});
        std::fs::write(dir.join("schemas/line.json"), line.to_string()).unwrap();
        let doc = json!({
            "$defs": {"Id": {"type": "string", "pattern": "^p_"}},
            "input": {"type": "object", "properties": {
                "id": {"$ref": "#/$defs/Id", "description": "the payment"},
                "line": {"$ref": "../../../schemas/line.json"}}}
        });
        let got = resolve(&dir, doc).unwrap();
        assert_eq!(
            got["input"]["properties"],
            json!({
                "id": {"type": "string", "pattern": "^p_", "description": "the payment"},
                "line": {"type": "object", "properties": {
                    "price": {"type": "integer", "minimum": 0}}}
            })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ref_that_leads_nowhere_out_or_in_a_circle_fails() {
        let dir = project("bad");
        std::fs::write(dir.join("schemas/loop.json"), r##"{"$ref": "#"}"##).unwrap();
        let cases = [
            ("#/$defs/Missing", "names no schema"),
            ("../../../schemas/missing.json", "names no file"),
            ("../../../../outside.json", "leads out of the project"),
            ("../../../schemas/loop.json", "refers back to itself"),
        ];
        std::fs::write(dir.parent().unwrap().join("outside.json"), "{}").unwrap();
        for (target, why) in cases {
            let doc = json!({"input": {"$ref": target}});
            let err = resolve(&dir, doc).unwrap_err();
            assert!(err.contains(why), "{target}: {err}");
        }
        let _ = std::fs::remove_file(dir.parent().unwrap().join("outside.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
