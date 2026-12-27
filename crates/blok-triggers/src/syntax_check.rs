//! Checks an edited handler file without running it, for the languages a worker loads from source
//! at run time (Node.js, Bun, Python, Ruby, PHP, Elixir). `blokctl dev` runs it before it swaps in
//! fresh workers, so a syntax error leaves the previous version serving. Compiled languages are
//! checked by their build.

use std::path::Path;

use blok_domain::{
    BlokError, ErrorCategory, RUNTIME_BUN, RUNTIME_ELIXIR, RUNTIME_NODEJS, RUNTIME_PHP,
    RUNTIME_PYTHON3, RUNTIME_RUBY,
};
use tokio::process::Command;

use crate::polyglot::tool;

/// Compiles without executing and prints `path:line:col: message` (no wrapper traceback).
const PYTHON_CHECK: &str = r#"import sys
path = sys.argv[1]
try:
    with open(path, encoding="utf-8") as source:
        compile(source.read(), path, "exec")
except SyntaxError as err:
    sys.stderr.write(f"{path}:{err.lineno}:{err.offset}: {err.msg}\n{(err.text or '').rstrip()}\n")
    sys.exit(1)
"#;
/// The Elixir worker loads handlers with `Code.compile_file`, so the check is the same call.
const ELIXIR_CHECK: &str = "Code.compile_file(hd(System.argv()))";
const MAX_LOG_LINES: usize = 40;

/// The command that checks `path` for `runtime_id`, or `None` when that runtime has no separate
/// check: compiled languages, and TypeScript on Node.js (whose `--check` does not strip types).
pub fn syntax_check_command(runtime_id: &str, path: &Path) -> Option<(String, Vec<String>)> {
    let file = path.to_str()?.to_owned();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let (program, flags): (String, &[&str]) = match runtime_id {
        RUNTIME_RUBY => (tool("ruby"), &["-c"]),
        RUNTIME_PHP => (tool("php"), &["-l"]),
        RUNTIME_ELIXIR => (tool("elixir"), &["-e", ELIXIR_CHECK]),
        RUNTIME_PYTHON3 => ("python3".to_owned(), &["-c", PYTHON_CHECK]),
        RUNTIME_BUN => ("bun".to_owned(), &["build", "--no-bundle"]),
        RUNTIME_NODEJS if matches!(ext, "mjs" | "js" | "cjs") => ("node".to_owned(), &["--check"]),
        _ => return None,
    };
    let mut args: Vec<String> = flags.iter().map(|f| (*f).to_owned()).collect();
    args.push(file);
    Some((program, args))
}

/// Runs the check of `path` (see [`syntax_check_command`]). A runtime without a check, or whose
/// toolchain cannot be started, passes: the worker reports that itself.
pub async fn check_handler_syntax(runtime_id: &str, path: &Path) -> Result<(), BlokError> {
    let Some((program, args)) = syntax_check_command(runtime_id, path) else {
        return Ok(());
    };
    let mut command = Command::new(&program);
    crate::local_worker::speak_utf8(&mut command);
    let Ok(output) = command.args(&args).kill_on_drop(true).output().await else {
        return Ok(());
    };
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let log = if stderr.trim().is_empty() {
        String::from_utf8_lossy(&output.stdout)
    } else {
        stderr
    };
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(MAX_LOG_LINES)..].join("\n");
    Err(BlokError::new(
        "handler_check_failed",
        format!("{} has errors:\n{tail}", path.display()),
        runtime_id,
        ErrorCategory::Configuration,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use blok_domain::RUNTIME_GO;

    #[test]
    fn compiled_languages_and_node_typescript_have_no_separate_check() {
        assert!(syntax_check_command(RUNTIME_GO, Path::new("/p/n.go")).is_none());
        assert!(syntax_check_command(RUNTIME_NODEJS, Path::new("/p/n.ts")).is_none());
        let (program, args) = syntax_check_command(RUNTIME_NODEJS, Path::new("/p/n.mjs")).unwrap();
        assert_eq!(program, "node");
        assert_eq!(args, ["--check", "/p/n.mjs"]);
        let (_, args) = syntax_check_command(RUNTIME_BUN, Path::new("/p/n.ts")).unwrap();
        assert_eq!(args.last().map(String::as_str), Some("/p/n.ts"));
    }

    #[tokio::test]
    async fn a_python_syntax_error_points_at_the_handler_file() {
        let dir = std::env::temp_dir().join(format!("blok-syntax-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.py");
        let bad = dir.join("bad.py");
        std::fs::write(&good, "def execute(i, c):\n    return {'ok': True}\n").unwrap();
        std::fs::write(&bad, "def execute(i, c):\n    return {'ok': True\n").unwrap();
        if !std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            eprintln!("skip: python3 not installed");
            return;
        }
        assert!(check_handler_syntax(RUNTIME_PYTHON3, &good).await.is_ok());
        let err = check_handler_syntax(RUNTIME_PYTHON3, &bad)
            .await
            .unwrap_err();
        assert_eq!(err.code, "handler_check_failed");
        assert!(
            err.message.contains(&format!("{}:2", bad.display())),
            "{}",
            err.message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
