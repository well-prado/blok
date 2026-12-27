//! What `blokctl dev` could not reload, kept for Studio (BLOK-588): the terminal that says it is
//! behind the browser where the person looks.

use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use blok_domain::BlokError;
use blok_engine::{Clock as _, SystemClock};
use blok_server::studio_api::files::NotReloaded;

use super::Files;

impl Files {
    /// The pages' dev server did not start, and why.
    pub(crate) fn no_client(&self, why: String) {
        let _first = self.client_off.set(why);
    }

    /// Keeps what the reload of `of` (the engine, a language) after `edited` said, or forgets the
    /// last one when it went well.
    pub(crate) fn reloaded(&self, of: &str, edited: &[PathBuf], err: Option<&BlokError>) {
        let mut trouble = self.trouble.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(err) = err else {
            trouble.remove(of);
            return;
        };
        let (file, line) = place(&self.root, edited, &err.message);
        let found = NotReloaded {
            file,
            line,
            message: err.message.clone(),
            at_ms: SystemClock.now_ms(),
        };
        trouble.insert(of.to_owned(), found);
    }
}

/// The edited file `message` is about and its line there. One file edited alone is at fault even
/// when the message does not name it.
fn place(root: &Path, edited: &[PathBuf], message: &str) -> (Option<String>, Option<u32>) {
    let named = |path: &Path| {
        let file = path.strip_prefix(root).unwrap_or(path);
        let file = file.to_string_lossy().replace('\\', "/");
        let at = message.replace('\\', "/").find(&file);
        (file, at)
    };
    for path in edited {
        if let (file, Some(at)) = named(path) {
            let after = message.get(at + file.len()..).unwrap_or_default();
            return (Some(file), line_in(after));
        }
    }
    match edited {
        [only] => (Some(named(only).0), line_in(message)),
        _ => (None, None),
    }
}

/// The line in `:12:4: ..`, or in `.. at line 12 column 4`.
fn line_in(text: &str) -> Option<u32> {
    let number = |text: &str| {
        let digits = text.find(|c: char| !c.is_ascii_digit());
        text[..digits.unwrap_or(text.len())].parse().ok()
    };
    text.strip_prefix(':')
        .and_then(number)
        .or_else(|| text.split_once("line ").and_then(|(_, rest)| number(rest)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_placed_on_the_edited_file_it_names() {
        let root = Path::new("/p");
        let edited = [root.join("nodes/v1/a/a.go"), root.join("nodes/v1/b/b.go")];
        let at = |edited: &[PathBuf], message: &str| {
            let (file, line) = place(root, edited, message);
            (file.unwrap_or_default(), line)
        };
        assert_eq!(
            at(&edited, "/p/nodes/v1/b/b.go:4:9: syntax error"),
            ("nodes/v1/b/b.go".into(), Some(4))
        );
        assert_eq!(at(&edited, "no worker answered"), (String::new(), None));
        assert_eq!(
            at(&edited[..1], "expected `,` at line 12 column 3"),
            ("nodes/v1/a/a.go".into(), Some(12))
        );
        assert_eq!(
            at(&edited[..1], "nodes/v1/a/a.go: step \"x\" is unknown"),
            ("nodes/v1/a/a.go".into(), None)
        );
    }
}
