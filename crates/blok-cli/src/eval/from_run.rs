//! `blokctl eval <workflow> --add-run <run id>`: a run the app kept becomes a case. What it answered
//! is written as what is expected, for the person to correct.

use std::path::Path;

use blok_domain::BlokError;
use serde_json::{Value, json};

use super::file::{self, EvalCase, EvalFile};
use super::{SCOPE, find};
use crate::mcp::runs::App;
use crate::project::cli_io;

/// What Studio puts in place of a value it hides.
const HIDDEN: &str = "[REDACTED]";

pub(crate) async fn cmd_eval_add_run(
    dir: &Path,
    workflow: &str,
    run: &str,
    app: &str,
) -> Result<String, BlokError> {
    let (_, id, path) = find(dir, workflow)?;
    let answer = App::new(app)?.run(run).await?;
    let case = case_of(&answer["run"], &id, run)?;
    let mut eval = if path.is_file() {
        file::read(&path)?
    } else {
        // Exactly the same answer, until the person says what matters in it.
        serde_json::from_value(json!({ "metrics": { "answer": { "equal": "" } } }))
            .map_err(|e| BlokError::unexpected(e.to_string(), SCOPE))?
    };
    let hidden = holds_hidden(&case.input) || holds_hidden(&case.expected);
    add(&mut eval, case)?;
    let text = serde_json::to_string_pretty(&eval)
        .map_err(|e| BlokError::unexpected(e.to_string(), SCOPE))?;
    std::fs::write(&path, format!("{text}\n")).map_err(|e| cli_io("write the evaluation", &e))?;
    let shown = path.strip_prefix(dir).unwrap_or(&path).display();
    let hidden = if hidden {
        format!("It has values the app hides: put made-up ones where it says {HIDDEN}.\n")
    } else {
        String::new()
    };
    Ok(format!(
        "Run {run} is a case of {shown}. Its \"expected\" is what the run answered: correct it if that was wrong, and take out what is personal before you commit it.\n{hidden}"
    ))
}

fn add(eval: &mut EvalFile, case: EvalCase) -> Result<(), BlokError> {
    if eval.cases.iter().any(|own| own.name == case.name) {
        let message = format!("\"{}\" is a case already.", case.name);
        return Err(BlokError::invalid_input(message, SCOPE));
    }
    eval.cases.push(case);
    Ok(())
}

fn case_of(run: &Value, workflow: &str, id: &str) -> Result<EvalCase, BlokError> {
    let refuse = |why: String| Err(BlokError::invalid_input(why, SCOPE));
    if run["workflow"] != workflow {
        return refuse(format!(
            "Run {id} is of {}, not {workflow}.",
            run["workflow"]
        ));
    }
    if run["input"]["kept"] != true {
        return refuse(format!(
            "The app kept no input of run {id} (blok.json \"observability\": {{ \"keepValues\" }})."
        ));
    }
    let sent = &run["input"]["value"];
    let mut request = serde_json::Map::new();
    for part in ["body", "query", "params"] {
        let value = &sent[part];
        if !value.is_null() && value.as_object().is_none_or(|all| !all.is_empty()) {
            request.insert(part.to_owned(), value.clone());
        }
    }
    let output = &run["output"];
    let expected = if output["kept"] == true {
        output["value"].clone()
    } else {
        Value::Null
    };
    Ok(EvalCase {
        name: format!("run {id}"),
        input: Value::Object(request),
        expected,
    })
}

fn holds_hidden(value: &Value) -> bool {
    value.to_string().contains(HIDDEN)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_a_case_with_what_it_answered() {
        let run = json!({ "workflow": "workflows/a@1",
            "input": { "kept": true, "value": { "body": { "text": "hi" }, "query": {}, "headers": { "x": "y" } } },
            "output": { "kept": true, "value": { "label": "a" } } });
        let case = case_of(&run, "workflows/a@1", "r1").unwrap();
        assert_eq!(case.name, "run r1");
        assert_eq!(case.input, json!({ "body": { "text": "hi" } }));
        assert_eq!(case.expected, json!({ "label": "a" }));
        assert!(case_of(&run, "workflows/b@1", "r1").is_err());
        let none = json!({ "workflow": "workflows/a@1", "input": { "kept": false } });
        assert!(case_of(&none, "workflows/a@1", "r1").is_err());
        let mut eval = EvalFile::default();
        add(&mut eval, case.clone()).unwrap();
        assert!(add(&mut eval, case).is_err());
    }
}
