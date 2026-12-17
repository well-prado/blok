//! `render/template@1` renders `templates/<name>` with a step's data, and a step naming a
//! template that does not exist stops the engine's build.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use blok_domain::Workflow;
use blok_engine::EngineBuilder;
use serde_json::json;

fn workflow(template: &str) -> Workflow {
    serde_json::from_value(json!({ "name": "mail", "version": "1.0.0", "steps": [
        { "name": "body", "node": "render/template@1",
          "inputs": { "template": template, "data": { "name": "${request.body.name}", "items": "${request.body.items}" } } }
    ] }))
    .unwrap()
}

fn templates() -> BTreeMap<String, String> {
    BTreeMap::from([(
        "emails/welcome.html".to_owned(),
        "<p>Hi {{name}}</p><ul>{{#items}}<li>{{.}}</li>{{/items}}</ul>".to_owned(),
    )])
}

#[tokio::test]
async fn a_step_renders_an_escaped_html_template() {
    let (engine, _) = EngineBuilder::new()
        .templates(templates())
        .workflow("workflows/mail@1", workflow("emails/welcome.html"))
        .build()
        .unwrap();
    let body = json!({ "body": { "name": "Ana <3", "items": ["pen", "ink"] } });
    let out = engine.call("workflows/mail@1", body).await.unwrap();
    assert_eq!(
        out["text"],
        "<p>Hi Ana &lt;3</p><ul><li>pen</li><li>ink</li></ul>"
    );
}

#[test]
fn a_step_naming_a_missing_template_stops_the_build() {
    let problems = EngineBuilder::new()
        .templates(templates())
        .workflow("workflows/mail@1", workflow("emails/welcom.html"))
        .build()
        .err()
        .unwrap_or_default();
    assert!(
        problems
            .iter()
            .any(|p| p.contains("there is no templates/emails/welcom.html")),
        "{problems:?}"
    );
}
