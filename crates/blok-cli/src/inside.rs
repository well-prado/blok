//! Writing the files `blokctl` generates in a project, never through a link that leaves it: checking
//! someone else's project must not change a file of the machine that checks it (BLOK-369).

use std::path::{Component, Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};

use crate::project::cli_io;

/// Writes `project_dir/rel`, with its folders, and returns its path; refused with
/// `link_outside_project` when a link on the way leads out of the project.
pub(crate) fn write(project_dir: &Path, rel: &str, content: &str) -> Result<PathBuf, BlokError> {
    let path = guard(project_dir, rel)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| cli_io(&format!("mkdir for {rel}"), &e))?;
    }
    std::fs::write(&path, content).map_err(|e| cli_io(&format!("write {rel}"), &e))?;
    Ok(path)
}

/// `project_dir/rel` once every link on the way to it is known to stay in the project. A link to
/// something that does not exist is refused too, since writing would create it wherever it points.
pub(crate) fn guard(project_dir: &Path, rel: &str) -> Result<PathBuf, BlokError> {
    let path = project_dir.join(rel);
    // A project folder that does not exist yet holds no link.
    let Ok(root) = project_dir.canonicalize() else {
        return Ok(path);
    };
    let mut at = root.clone();
    for part in Path::new(rel).components() {
        match part {
            Component::CurDir => continue,
            Component::Normal(name) => at.push(name),
            _ => return Err(leaves(rel, &path)),
        }
        let Ok(found) = at.symlink_metadata() else {
            break;
        };
        if found.is_symlink() {
            at = at
                .canonicalize()
                .ok()
                .filter(|target| target.starts_with(&root))
                .ok_or_else(|| leaves(rel, &at))?;
        }
    }
    Ok(path)
}

fn leaves(rel: &str, link: &Path) -> BlokError {
    BlokError::new(
        "link_outside_project",
        format!(
            "{rel} is not written: {} leads out of the project, or to nothing. Replace the link with a file or folder of the project.",
            link.display()
        ),
        "cli.project",
        ErrorCategory::Configuration,
    )
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_generated_file_is_never_written_through_a_link_that_leaves_the_project() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, out) = (tmp.path().join("app"), tmp.path().join("out"));
        std::fs::create_dir_all(app.join("docs")).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("mine"), "mine").unwrap();
        symlink(out.join("mine"), app.join("Dockerfile")).unwrap();
        symlink("../out/new", app.join("fly.toml")).unwrap();
        symlink(&out, app.join(".blok")).unwrap();
        symlink("docs", app.join("inside")).unwrap();
        for rel in [
            "Dockerfile",
            "fly.toml",
            ".blok/types/go/x.go",
            "../out/mine",
        ] {
            let refused = write(&app, rel, "theirs").unwrap_err();
            assert_eq!(refused.code, "link_outside_project", "{rel}");
        }
        assert_eq!(std::fs::read_to_string(out.join("mine")).unwrap(), "mine");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);

        write(&app, "inside/a.md", "a").unwrap();
        assert_eq!(std::fs::read_to_string(app.join("docs/a.md")).unwrap(), "a");
        write(&app, "./new/folder/b", "b").unwrap();
        assert!(app.join("new/folder/b").is_file());
    }
}
