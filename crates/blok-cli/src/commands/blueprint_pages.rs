//! A blueprint's page app over its resources (`spa` with `@blok/auth`): sign-in, sign-up and
//! sign-out pages that keep the session in the `blok_session` cookie, and for each resource the
//! pages to list, create, edit and delete its rows (`/app/<r>`), all served by the built-in nodes
//! and the resource's own queries. The workflows sit beside the resource's API ones
//! (`workflows/v1/<r>/page-*`), the React pages in `client/src/pages/`, and `blok.json`
//! `inertia.login` sends a visitor who is not signed in to `/login`.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::commands::blueprint_resources::{
    Field, ID, ID_NODE, OWNER, PAGE, ROW, Resource, SCHEMA_REF, body_params, created_errors,
    errors, parse_fields, pascal, rows_output, save_query, sql_step,
};
use crate::commands::client::HOME_TSX;
use crate::project::{BlokProjectConfig, cli_io};

/// Where a page app keeps its session: the cookie `JwtAuthenticator` (and `blokctl dev`) reads.
const SESSION_COOKIE: &str = "blok_session";
/// The access token `auth/verify-credentials@1` signs lasts 15 minutes; the cookie as long.
const SESSION_SECONDS: i64 = 900;

/// A page workflow, its keys in the order people read them.
#[derive(Serialize)]
struct PageWorkflow {
    #[serde(rename = "$schema")]
    schema: &'static str,
    name: String,
    description: String,
    version: &'static str,
    trigger: Value,
    steps: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    response: Value,
}

/// `(what it does, trigger, steps, result, response)`; its name is its path.
type Page = (String, Value, Vec<Value>, Option<Value>, Value);

fn workflow_text(file: &str, page: Page) -> (String, String) {
    let (description, trigger, steps, result, response) = page;
    let name = file.rsplit_once('/').map_or(file, |(folder, _)| folder);
    let doc = PageWorkflow {
        schema: SCHEMA_REF,
        name: name.to_owned(),
        description,
        version: "1.0.0",
        trigger,
        steps,
        result,
        response,
    };
    let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    (format!("workflows/v1/{file}.json"), format!("{text}\n"))
}

/// Writes the page app's sign-in and resource pages; refuses before writing anything when one
/// would land on a file the app already has.
pub fn write_pages(
    project_dir: &Path,
    blueprint: &str,
    resources: &[Resource],
) -> Result<String, BlokError> {
    let home = resources
        .first()
        .map_or_else(|| "/".to_owned(), |r| format!("/app/{}", r.name));
    let mut files = auth_files(&home, blueprint);
    for resource in resources {
        let fields = parse_fields(resource)?;
        files.extend(resource_pages(&resource.name, &fields, blueprint));
    }
    if let Some((taken, _)) = files.iter().find(|(rel, _)| project_dir.join(rel).exists()) {
        return Err(BlokError::invalid_input(
            format!(
                "{taken} already exists: remove it, or start the app without the blueprint's pages."
            ),
            "cli.blueprint",
        ));
    }
    for (rel, text) in &files {
        let path = project_dir.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| cli_io("create page folder", &e))?;
        }
        std::fs::write(&path, text).map_err(|e| cli_io("write page file", &e))?;
    }
    let first = project_dir.join("client/src/pages/Home.tsx");
    if std::fs::read_to_string(&first).is_ok_and(|text| text == HOME_TSX) {
        std::fs::write(&first, home_tsx(resources))
            .map_err(|e| cli_io("write the home page", &e))?;
    }
    let mut project = BlokProjectConfig::load(project_dir)?;
    if project.inertia.login.is_none() {
        project.inertia.login = Some("/login".to_owned());
        project.save(project_dir)?;
    }
    if let Ok(loaded) = crate::project::load_project_units(project_dir) {
        let contracts = crate::project::with_system_contracts(&loaded.contracts);
        let (_, shapes) = blok_domain::check_workflows(&loaded.workflows, &contracts);
        crate::workflow_types::write_page_types(project_dir, &loaded.workflows, &shapes)?;
    }
    let mut out = String::from(
        "Pages: /login, /signup and POST /logout (the session in the blok_session cookie; blok.json inertia.login).\n",
    );
    for resource in resources {
        let r = &resource.name;
        let _ = writeln!(
            out,
            "Pages for {r}: /app/{r}, /app/{r}/new, /app/{r}/:id/edit (workflows/v1/{r}/page-*, client/src/pages/{}/).",
            pascal(r)
        );
    }
    Ok(out)
}

fn page_http(method: &str, path: &str, auth: bool, errors: Value) -> Value {
    let mut trigger = json!({ "method": method, "path": path });
    if auth {
        trigger["auth"] = json!({ "mode": "required" });
    }
    if errors.as_object().is_some_and(|e| !e.is_empty()) {
        trigger["errors"] = errors;
    }
    trigger
}

/// `{ "http": trigger }`.
fn http(trigger: Value) -> Value {
    Value::Object(Map::from_iter([("http".to_owned(), trigger)]))
}

/// A page whose props are fixed: `data/map@1` hands them on (a workflow has at least one step).
fn props_step(props: Value) -> Value {
    let mut step = json!({ "name": "props", "node": "data/map@1" });
    step["inputs"] = props;
    step
}

fn title_of(page: &str) -> &'static str {
    if page == "Signup" {
        "Create an account"
    } else {
        "Sign in"
    }
}

/// The page a visitor asked for before signing in (`returnTo`): a path on this site.
const LOCAL_PATH: &str = r"^/([^/\\].*)?$";

/// The page's address may say where to go after: declared, so the page's props type it as a text.
fn show_trigger(path: &str) -> Value {
    let mut trigger = page_http("GET", path, false, json!({}));
    trigger["query"] =
        json!({ "type": "object", "properties": { "returnTo": { "type": "string" } } });
    trigger
}

fn session_cookie(value: &str, max_age: i64) -> Value {
    json!({ SESSION_COOKIE: { "value": value, "maxAge": max_age } })
}

/// Sign-in (`auth/verify-credentials@2`), sign-up (`@1`), and sign-out.
fn auth_files(home: &str, blueprint: &str) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for (path, signup, page) in [("/login", false, "Login"), ("/signup", true, "Signup")] {
        let slug = page.to_ascii_lowercase();
        let show = (
            format!("Shows the {slug} page (blueprint {blueprint})."),
            http(show_trigger(path)),
            vec![props_step(
                json!({ "title": title_of(page), "returnTo": "${request.query.returnTo}" }),
            )],
            Some(json!("${props}")),
            json!({ "page": format!("Auth/{page}") }),
        );
        files.push(workflow_text(
            &format!("auth/page-{slug}/page-{slug}"),
            show,
        ));
        let submit = credentials_post(path, signup, home, blueprint);
        let file = format!("auth/page-{slug}-post/page-{slug}-post");
        files.push(workflow_text(&file, submit));
        files.push((
            format!("client/src/pages/Auth/{page}.tsx"),
            credentials_tsx(path, signup),
        ));
    }
    let logout = (
        format!("Signs out: drops the session cookie and the history (blueprint {blueprint})."),
        http(page_http("POST", "/logout", false, json!({}))),
        vec![props_step(json!({ "signedOut": true }))],
        None,
        json!({ "redirect": "/login", "clearHistory": true,
            "cookies": session_cookie("signed-out", 0) }),
    );
    files.push(workflow_text("auth/page-logout/page-logout", logout));
    files
}

fn credentials_post(path: &str, signup: bool, home: &str, blueprint: &str) -> Page {
    let min = if signup { 8 } else { 1 };
    let mut trigger = page_http("POST", path, false, credential_errors(signup));
    trigger["body"] = json!({
        "type": "object",
        "required": ["email", "password"],
        "properties": {
            "email": { "type": "string", "format": "email" },
            "password": { "type": "string", "minLength": min },
            "totpCode": { "type": ["string", "null"] },
            "returnTo": { "type": "string", "default": home, "pattern": LOCAL_PATH }
        }
    });
    trigger["rateLimit"] = json!({ "limit": 10, "per": "1m", "by": "ip" });
    let what = if signup {
        "Creates an account from the sign-up form and signs it in"
    } else {
        "Signs in from the sign-in form"
    };
    (
        format!("{what}: the session goes in the {SESSION_COOKIE} cookie (blueprint {blueprint})."),
        http(trigger),
        vec![credentials_step(signup)],
        None,
        json!({ "redirect": "${request.body.returnTo}", "cookies": session_cookie("${session.token}", SESSION_SECONDS) }),
    )
}

/// What the form's route answers each error of its step with (422, so the form shows it).
fn credential_errors(signup: bool) -> Value {
    if signup {
        json!({ "invalid_credentials": 422 })
    } else {
        json!({ "invalid_credentials": 422, "totp_required": 422, "invalid_totp": 422 })
    }
}

/// Sign-in asks a user with two-factor sign-in on for the code (`auth/verify-credentials@2`);
/// sign-up makes a new user, who has none, so it keeps `@1` and its one error.
fn credentials_step(signup: bool) -> Value {
    let message = if signup {
        "This email is taken, or the password does not match it."
    } else {
        "These credentials do not match an account."
    };
    let mut on_error = vec![json!({
        "fail": "invalid_credentials",
        "field": "email",
        "message": message,
        "if": "${error.code} == 'invalid_credentials'"
    })];
    let mut inputs = json!({
        "email": "${request.body.email}",
        "password": "${request.body.password}",
        "allowSignup": signup
    });
    if !signup {
        inputs["totpCode"] = json!("${request.body.totpCode}");
        on_error.push(json!({
            "fail": "totp_required",
            "field": "totpCode",
            "message": "Two-factor sign-in is on: enter the code from your authenticator app.",
            "if": "${error.code} == 'totp_required'"
        }));
        on_error.push(json!({
            "fail": "invalid_totp",
            "field": "totpCode",
            "message": "This code is wrong or was already used: enter the newest one.",
            "if": "${error.code} == 'invalid_totp'"
        }));
    }
    let node = if signup {
        "auth/verify-credentials@1"
    } else {
        "auth/verify-credentials@2"
    };
    json!({
        "name": "session",
        "node": node,
        "inputs": inputs,
        "connect": { "jwt": "jwt" },
        "onError": on_error
    })
}

/// What a form sends, field by field: a required field cannot be left empty, and an optional
/// number or yes/no left empty arrives as `null` (`coerce_form_fields`), so saving clears it.
fn body_schema(fields: &[Field]) -> Value {
    let mut props = Map::new();
    let mut required = Vec::new();
    for f in fields {
        let kind = if f.optional {
            json!([f.kind, "null"])
        } else {
            json!(f.kind)
        };
        let mut prop = json!({ "type": kind });
        if !f.optional {
            required.push(json!(f.name));
            if f.kind == "string" {
                prop["minLength"] = json!(1);
            }
        }
        props.insert(f.name.clone(), prop);
    }
    json!({ "type": "object", "required": required, "properties": props })
}

fn resource_pages(r: &str, fields: &[Field], blueprint: &str) -> Vec<(String, String)> {
    let name = pascal(r);
    let mut files: Vec<(String, String)> = resource_workflows(r, fields, blueprint)
        .into_iter()
        .map(|(file, page)| workflow_text(&format!("{r}/{file}/{file}"), page))
        .collect();
    files.push(save_query(r, fields));
    files.push((
        format!("client/src/pages/{name}/Index.tsx"),
        index_tsx(r, fields),
    ));
    files.push((
        format!("client/src/pages/{name}/Create.tsx"),
        form_tsx(r, fields, false),
    ));
    files.push((
        format!("client/src/pages/{name}/Edit.tsx"),
        form_tsx(r, fields, true),
    ));
    files
}

fn resource_workflows(r: &str, fields: &[Field], blueprint: &str) -> Vec<(&'static str, Page)> {
    let name = pascal(r);
    let (all, each) = (format!("/app/{r}"), format!("/app/{r}/:id"));
    let one = json!({ "id": ID, "owner": OWNER });
    let page = |what: &str, trigger: Value, steps, result, response| -> Page {
        (
            format!("{what} {r} (blueprint {blueprint})."),
            http(trigger),
            steps,
            result,
            response,
        )
    };
    let edit = page(
        "The page that changes one of the signed-in user's",
        page_http("GET", &format!("{each}/edit"), true, errors(true)),
        vec![sql_step(r, "row", "db/query@1", "get", &one, true)],
        Some(json!({ "row": ROW })),
        json!({ "page": format!("{name}/Edit") }),
    );
    let new = page(
        "The page that creates one of the signed-in user's",
        page_http("GET", &format!("{all}/new"), true, json!({})),
        vec![props_step(
            json!({ "title": format!("Add to {}", label(r)) }),
        )],
        Some(json!("${props}")),
        json!({ "page": format!("{name}/Create") }),
    );
    let mut out = vec![("page-list", list_page(r, blueprint)), ("page-new", new)];
    out.push(("page-edit", edit));
    out.extend(write_pages_of(r, fields, blueprint));
    out
}

/// The list page: a page of the signed-in user's rows at a time, newest first.
fn list_page(r: &str, blueprint: &str) -> Page {
    let name = pascal(r);
    let mine = json!({ "owner": OWNER, "after": "${cursor.after}" });
    let mut trigger = page_http(
        "GET",
        &format!("/app/{r}"),
        true,
        json!({ "invalid_cursor": 400, "cursor_field_missing": 500 }),
    );
    trigger["query"] = json!({ "type": "object", "additionalProperties": false,
        "properties": { "cursor": { "type": "string" } } });
    let items = rows_output(r)["properties"]["rows"].clone();
    let steps = vec![
        json!({ "name": "cursor", "node": "data/cursor@1",
            "inputs": { "cursor": "${request.query.cursor}" } }),
        sql_step(r, "list", "db/query@1", "list", &mine, false),
        json!({ "name": "page", "node": "data/page@1",
            "inputs": { "rows": "${list.rows}", "limit": PAGE, "cursorField": "id" },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["items", "hasMore", "nextCursor"],
                "properties": { "items": items, "hasMore": { "type": "boolean" },
                    "nextCursor": { "type": ["string", "null"] } } } }),
    ];
    (
        format!(
            "The page that lists, newest first, the signed-in user's {r} (blueprint {blueprint})."
        ),
        http(trigger),
        steps,
        Some(json!({ r: "${page.items}", "nextCursor": "${page.nextCursor}" })),
        json!({ "page": format!("{name}/Index") }),
    )
}

/// The forms' targets: each goes back to the list with a flash message.
fn write_pages_of(r: &str, fields: &[Field], blueprint: &str) -> Vec<(&'static str, Page)> {
    let (all, each) = (format!("/app/{r}"), format!("/app/{r}/:id"));
    let back = |flash: &str| json!({ "redirect": all, "flash": { "success": flash } });
    let new_id = json!({ "name": "id", "node": ID_NODE, "inputs": { "version": 7 } });
    let create = body_params(fields, [("id", "${id.id}"), ("owner", OWNER)]);
    let update = body_params(fields, [("id", ID), ("owner", OWNER)]);
    let one = json!({ "id": ID, "owner": OWNER });
    let mut create_trigger = page_http("POST", &all, true, created_errors());
    create_trigger["body"] = body_schema(fields);
    let mut update_trigger = page_http("PUT", &each, true, errors(true));
    update_trigger["body"] = body_schema(fields);
    let page = |what: &str, trigger: Value, steps, flash: &str| -> Page {
        (
            format!("{what} {r} from its form (blueprint {blueprint})."),
            http(trigger),
            steps,
            None,
            back(flash),
        )
    };
    vec![
        (
            "page-create",
            page(
                "Creates one of the signed-in user's",
                create_trigger,
                vec![
                    new_id,
                    sql_step(r, "row", "db/write@1", "create", &create, false),
                ],
                "Saved.",
            ),
        ),
        (
            "page-update",
            page(
                "Changes one of the signed-in user's",
                update_trigger,
                vec![sql_step(r, "row", "db/write@1", "save", &update, true)],
                "Saved.",
            ),
        ),
        (
            "page-delete",
            page(
                "Deletes one of the signed-in user's",
                page_http("DELETE", &each, true, errors(true)),
                vec![sql_step(r, "row", "db/write@1", "delete", &one, true)],
                "Deleted.",
            ),
        ),
    ]
}

fn label(name: &str) -> String {
    let text = name.replace('_', " ");
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_ascii_uppercase().to_string() + chars.as_str()
    })
}

/// The first page with a way to each other one: who is not signed in passes by the sign-in page
/// and arrives where the link goes.
fn home_tsx(resources: &[Resource]) -> String {
    let links = resources.iter().fold(String::new(), |mut out, r| {
        let _ = write!(
            out,
            "\n        <Link href=\"/app/{}\">{}</Link>",
            r.name,
            label(&r.name)
        );
        out
    });
    format!(
        r#"import {{ Link }} from "@inertiajs/react";

// Made by the blueprint: the props are what workflows/v1/home/home.json returns
// (`BlokPages["Home"]`, .blok/pages.d.ts). A visitor who is not signed in goes by /login first.
export default function Home({{ greeting }}: BlokPages["Home"]) {{
  return (
    <main>
      <h1>{{greeting}}</h1>
      <nav>{links}
        <Link href="/login">Sign in</Link>
        <Link href="/signup">Create an account</Link>
      </nav>
    </main>
  );
}}
"#
    )
}

fn credentials_tsx(path: &str, signup: bool) -> String {
    let (button, other, other_label) = if signup {
        ("Sign up", "/login", "I have an account")
    } else {
        ("Sign in", "/signup", "Create an account")
    };
    let page = if signup { "Signup" } else { "Login" };
    let autocomplete = if signup {
        "new-password"
    } else {
        "current-password"
    };
    format!(
        r#"import {{ Form, Link, usePage }} from "@inertiajs/react";

// Made by the blueprint: posts to {path} (workflows/v1/auth/page-{slug}-post), which sets the
// blok_session cookie and goes on; a failed form comes back with `errors.<field>`. A user with
// two-factor sign-in on (@blok/auth POST /auth/totp/enroll, then /auth/totp/confirm) comes back
// with `errors.totpCode`, and the form then asks for the authenticator code too. `returnTo` is the
// page the visitor asked for before the server sent them here to sign in.
export default function {page}({{ title, returnTo, errors }}: BlokPages["Auth/{page}"]) {{
  // Why the server turned away the session this browser had: "expired" or "refused".
  const {{ flash }} = usePage() as unknown as {{ flash?: {{ session?: string }} }};
  return (
    <main>
      <h1>{{title}}</h1>
      {{flash?.session && <p className="flash">Your session ended. Sign in again.</p>}}
      <Form action="{path}" method="post">
        {{({{ processing }}) => (
          <>
            {{returnTo && <input type="hidden" name="returnTo" value={{returnTo}} />}}
            <label>
              Email
              <input id="email" name="email" type="email" autoComplete="email" required />
            </label>
            {{errors.email && <p className="error">{{errors.email}}</p>}}
            <label>
              Password
              <input id="password" name="password" type="password" autoComplete="{autocomplete}" required />
            </label>
            {{errors.password && <p className="error">{{errors.password}}</p>}}
            {{errors.totpCode && (
              <>
                <label>
                  Authenticator code
                  <input id="totpCode" name="totpCode" inputMode="numeric" autoComplete="one-time-code" pattern="[0-9]{{6}}" maxLength={{6}} autoFocus required />
                </label>
                <p className="error">{{errors.totpCode}}</p>
              </>
            )}}
            <button type="submit" disabled={{processing}}>{button}</button>
          </>
        )}}
      </Form>
      <Link href={{returnTo ? `{other}?returnTo=${{encodeURIComponent(returnTo)}}` : "{other}"}}>{other_label}</Link>
    </main>
  );
}}
"#,
        slug = page.to_ascii_lowercase()
    )
}

/// A cell of the list: a yes/no reads back as 1 or 0.
fn cell(f: &Field) -> String {
    let n = &f.name;
    if f.kind == "boolean" {
        format!(r#"<td>{{row.{n} == null ? "" : row.{n} ? "Yes" : "No"}}</td>"#)
    } else {
        format!(r#"<td>{{String(row.{n} ?? "")}}</td>"#)
    }
}

fn index_tsx(r: &str, fields: &[Field]) -> String {
    let name = pascal(r);
    let (mut heads, mut cells) = (String::new(), String::new());
    for f in fields {
        let _ = write!(heads, "\n            <th>{}</th>", label(&f.name));
        let _ = write!(cells, "\n              {}", cell(f));
    }
    format!(
        r#"import {{ Link, usePage }} from "@inertiajs/react";

// Made by the blueprint: the props are what workflows/v1/{r}/page-list returns
// (`BlokPages["{name}/Index"]`, .blok/pages.d.ts).
export default function Index({{ {r}, nextCursor }}: BlokPages["{name}/Index"]) {{
  const {{ flash }} = usePage() as unknown as {{ flash?: {{ success?: string }} }};
  return (
    <main>
      <header>
        <h1>{label}</h1>
        <Link href="/app/{r}/new">New</Link>
        <Link href="/logout" method="post" as="button">Sign out</Link>
      </header>
      {{flash?.success && <p className="flash">{{flash.success}}</p>}}
      <table>
        <thead>
          <tr>{heads}
            <th />
          </tr>
        </thead>
        <tbody>
          {{{r}.map((row) => (
            <tr key={{row.id}}>{cells}
              <td>
                <Link href={{`/app/{r}/${{row.id}}/edit`}}>Edit</Link>
                <Link href={{`/app/{r}/${{row.id}}`}} method="delete" as="button">Delete</Link>
              </td>
            </tr>
          ))}}
        </tbody>
      </table>
      {{nextCursor && <Link href={{`/app/{r}?cursor=${{encodeURIComponent(nextCursor)}}`}}>Next page</Link>}}
    </main>
  );
}}
"#,
        label = label(r)
    )
}

/// One form control, filled with the row's value on the edit page.
fn control(f: &Field, edit: bool) -> String {
    let n = &f.name;
    let required = if f.optional { "" } else { " required" };
    match f.kind {
        "boolean" => {
            let value = if edit {
                format!(r#"{{row.{n} == null ? "" : row.{n} ? "true" : "false"}}"#)
            } else {
                r#""""#.to_owned()
            };
            format!(
                r#"<select id="{n}" name="{n}" defaultValue={value}{required}>
                <option value="">-</option>
                <option value="true">Yes</option>
                <option value="false">No</option>
              </select>"#
            )
        }
        kind => {
            let value = if edit {
                format!(r#" defaultValue={{row.{n} ?? ""}}"#)
            } else {
                String::new()
            };
            let kind = match kind {
                "integer" => r#" type="number" step="1""#,
                "number" => r#" type="number" step="any""#,
                _ => "",
            };
            format!(r#"<input id="{n}" name="{n}"{kind}{value}{required} />"#)
        }
    }
}

fn form_tsx(r: &str, fields: &[Field], edit: bool) -> String {
    let name = pascal(r);
    let mut controls = String::new();
    for f in fields {
        let _ = write!(
            controls,
            "\n            <label>\n              {}\n              {}\n            </label>\n            {{errors.{n} && <p className=\"error\">{{errors.{n}}}</p>}}",
            label(&f.name),
            control(f, edit),
            n = f.name
        );
    }
    let (page, props, action, method, title, source) = if edit {
        (
            "Edit",
            "{ row, errors }",
            format!("{{`/app/{r}/${{row.id}}`}}"),
            "put",
            "Edit",
            "page-edit, and the form goes to page-update",
        )
    } else {
        (
            "Create",
            "{ title, errors }",
            format!("\"/app/{r}\""),
            "post",
            "{title}",
            "page-new, and the form goes to page-create",
        )
    };
    format!(
        r#"import {{ Form, Link }} from "@inertiajs/react";

// Made by the blueprint: workflows/v1/{r}/{source}; a field the server
// refuses comes back in `errors.<field>`.
export default function {page}({props}: BlokPages["{name}/{page}"]) {{
  return (
    <main>
      <h1>{title}</h1>
      <Form action={action} method="{method}">
        {{({{ processing }}) => (
          <>{controls}
            <button type="submit" disabled={{processing}}>Save</button>
          </>
        )}}
      </Form>
      <Link href="/app/{r}">Back</Link>
    </main>
  );
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records() -> Resource {
        Resource {
            name: "records".to_owned(),
            fields: vec![
                "title:string".to_owned(),
                "amount:number?".to_owned(),
                "done:boolean?".to_owned(),
            ],
        }
    }

    #[test]
    fn a_resource_gets_its_pages_and_forms() {
        let r = records();
        let fields = parse_fields(&r).expect("fields");
        let files = resource_pages("records", &fields, "t");
        let names: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
        assert!(names.contains(&"workflows/v1/records/page-list/page-list.json"));
        assert!(names.contains(&"workflows/v1/records/page-update/page-update.json"));
        assert!(names.contains(&"client/src/pages/Records/Edit.tsx"));
        let create = &files
            .iter()
            .find(|(p, _)| p.ends_with("page-create.json"))
            .expect("create")
            .1;
        let doc: Value = serde_json::from_str(create).expect("json");
        let body = &doc["trigger"]["http"]["body"];
        assert_eq!(body["required"], json!(["title"]));
        assert_eq!(body["properties"]["title"]["minLength"], json!(1));
        assert_eq!(doc["response"]["redirect"], json!("/app/records"));
        let edit = &files
            .iter()
            .find(|(p, _)| p.ends_with("Edit.tsx"))
            .expect("edit")
            .1;
        assert!(edit.contains(r#"method="put""#));
        // BLOK-169: an optional field takes null (an input left empty), and the edit form saves
        // every field as sent instead of keeping the old value of one left empty.
        assert_eq!(
            body["properties"]["amount"]["type"],
            json!(["number", "null"])
        );
        let update = &files
            .iter()
            .find(|(p, _)| p.ends_with("page-update.json"))
            .expect("update")
            .1;
        let update: Value = serde_json::from_str(update).expect("json");
        assert_eq!(update["steps"][0]["inputs"]["query"], json!("records/save"));
        let save = &files
            .iter()
            .find(|(p, _)| p == "queries/records/save.sql")
            .expect("save query")
            .1;
        assert!(save.contains("amount = :amount, done = CAST(:done AS INTEGER)"));
        assert!(!save.contains("COALESCE"));
        assert!(edit.contains("defaultValue={row.title ?? \"\"}"));
    }

    #[test]
    fn the_first_page_leads_to_each_resource_and_to_an_account() {
        let home = home_tsx(&[records()]);
        assert!(home.contains(r#"<Link href="/app/records">Records</Link>"#));
        assert!(home.contains(r#"<Link href="/signup">Create an account</Link>"#));
    }

    #[test]
    fn sign_in_sets_the_session_cookie_and_sign_out_drops_it() {
        let files = auth_files("/app/records", "t");
        let find = |end: &str| -> Value {
            let text = &files.iter().find(|(p, _)| p.ends_with(end)).expect(end).1;
            serde_json::from_str(text).expect("json")
        };
        let login = find("page-login-post.json");
        assert_eq!(
            login["response"]["redirect"],
            json!("${request.body.returnTo}")
        );
        let back = &login["trigger"]["http"]["body"]["properties"]["returnTo"];
        assert_eq!(back["default"], json!("/app/records"));
        assert_eq!(
            login["response"]["cookies"]["blok_session"]["value"],
            json!("${session.token}")
        );
        assert_eq!(login["steps"][0]["inputs"]["allowSignup"], json!(false));
        // BLOK-168: a user with two-factor sign-in on is asked for the code on the same form.
        assert_eq!(
            login["steps"][0]["inputs"]["totpCode"],
            json!("${request.body.totpCode}")
        );
        let fields: Vec<&Value> = login["steps"][0]["onError"]
            .as_array()
            .expect("onError")
            .iter()
            .map(|e| &e["field"])
            .collect();
        assert_eq!(
            fields,
            [&json!("email"), &json!("totpCode"), &json!("totpCode")]
        );
        let page = &files
            .iter()
            .find(|(p, _)| p.ends_with("Auth/Login.tsx"))
            .expect("login page")
            .1;
        assert!(page.contains(r#"name="totpCode""#));
        let logout = find("page-logout.json");
        assert_eq!(logout["response"]["clearHistory"], json!(true));
        assert_eq!(
            logout["response"]["cookies"]["blok_session"]["maxAge"],
            json!(0)
        );
    }
}
