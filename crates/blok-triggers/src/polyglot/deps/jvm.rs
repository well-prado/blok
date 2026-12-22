//! Java and Kotlin packages (ADR 0042). Maven resolves a generated `pom.xml` once (`deps lock`);
//! BLOK then writes `locks/jvm/jars.lock`, every jar of the closure with its SHA-256, and every
//! later install fetches exactly those jars by coordinates and checks each hash. Maven is needed
//! only to lock; a build (and the image's build stage) needs `curl` and the lock.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use super::{DepsBackend, Wanted, cache_root, run_tool};
use crate::polyglot::{PolyLang, tool};

/// The Java and Kotlin backend: both languages share one lock, `locks/jvm/`.
#[derive(Debug)]
pub struct JvmDeps;

pub static JVM: JvmDeps = JvmDeps;

/// The lock BLOK writes for the JVM (Maven has no lock of its own).
pub const JARS_LOCK: &str = "jars.lock";
/// Where the locked jars are installed, relative to a worker's build directory.
pub const DEPS_DIR: &str = "deps";
const POM: &str = "pom.xml";
const RESOLVED: &str = "resolved.txt";
const DEPENDENCY_PLUGIN: &str = "org.apache.maven.plugins:maven-dependency-plugin:3.8.1";
/// Overrides the Maven repository packages are locked and fetched from (a mirror or a private one).
pub const REPOSITORY_ENV: &str = "BLOK_MAVEN_REPOSITORY";
const CENTRAL: &str = "https://repo.maven.apache.org/maven2";
const LOCK_HEADER: &str = "# BLOK jars.lock (ADR 0042), written by `blokctl deps lock`: do not edit.\n\
     # Every jar installed, with its SHA-256; packages.json beside it lists the contracts' packages.\n";

/// One locked jar: Maven coordinates and the SHA-256 of its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jar {
    pub group: String,
    pub artifact: String,
    pub version: String,
    pub classifier: Option<String>,
    pub sha256: String,
}

impl Jar {
    /// `group:artifact:version[:classifier]`.
    pub fn coords(&self) -> String {
        let mut out = format!("{}:{}:{}", self.group, self.artifact, self.version);
        if let Some(classifier) = &self.classifier {
            let _ = write!(out, ":{classifier}");
        }
        out
    }

    fn maven_file(&self) -> String {
        match &self.classifier {
            Some(c) => format!("{}-{}-{c}.jar", self.artifact, self.version),
            None => format!("{}-{}.jar", self.artifact, self.version),
        }
    }

    /// Path in a Maven repository layout (`org/apache/commons/commons-lang3/3.17.0/...jar`).
    fn repo_path(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.group.replace('.', "/"),
            self.artifact,
            self.version,
            self.maven_file()
        )
    }

    /// File name in `deps/`, unique across groups.
    pub fn file_name(&self) -> String {
        format!("{}_{}", self.group, self.maven_file())
    }
}

/// The jars `jars.lock` lists, in order. A line that is not `coords sha256` is an error.
pub fn parse_lock(text: &str) -> Result<Vec<Jar>, String> {
    let mut jars = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = || format!("{JARS_LOCK} line {}: `{line}`", n + 1);
        let (coords, sha) = line.split_once(' ').ok_or_else(bad)?;
        let parts: Vec<&str> = coords.split(':').collect();
        let sha = sha.trim();
        if !(3..=4).contains(&parts.len())
            || !parts.iter().all(|p| is_maven_word(p))
            || sha.len() != 64
            || !sha.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(bad());
        }
        jars.push(Jar {
            group: parts[0].to_owned(),
            artifact: parts[1].to_owned(),
            version: parts[2].to_owned(),
            classifier: parts.get(3).map(|c| (*c).to_owned()),
            sha256: sha.to_ascii_lowercase(),
        });
    }
    Ok(jars)
}

/// `deps/<jar>` of every locked jar, the classpath entries of a build.
pub fn classpath(jars: &[Jar]) -> Vec<String> {
    jars.iter()
        .map(|jar| format!("{DEPS_DIR}/{}", jar.file_name()))
        .collect()
}

fn is_maven_word(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl DepsBackend for JvmDeps {
    fn lang(&self) -> PolyLang {
        PolyLang::Java
    }

    fn accepts_name(&self, name: &str) -> bool {
        name.split_once(':').is_some_and(|(group, artifact)| {
            is_maven_word(group) && is_maven_word(artifact) && !artifact.contains(':')
        })
    }

    fn check_version(&self, _name: &str, version: &str) -> Result<(), String> {
        let exact = !version.is_empty()
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && !matches!(version, "LATEST" | "RELEASE")
            && !version.ends_with("-SNAPSHOT");
        if exact {
            Ok(())
        } else {
            Err("Java and Kotlin packages need an exact release version (`3.17.0`), not a range, LATEST or a SNAPSHOT".to_owned())
        }
    }

    fn lock_files(&self) -> &'static [&'static str] {
        &[JARS_LOCK]
    }

    fn write_manifest(&self, build_dir: &Path, wanted: &[Wanted]) -> Result<(), String> {
        let mut sorted: Vec<&Wanted> = wanted.iter().collect();
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        let mut deps = String::new();
        for w in sorted {
            let (group, artifact) = w
                .name
                .split_once(':')
                .ok_or_else(|| format!("`{}` is not `group:artifact`", w.name))?;
            let _ = writeln!(
                deps,
                "    <dependency><groupId>{group}</groupId><artifactId>{artifact}</artifactId><version>{}</version></dependency>",
                w.version
            );
        }
        let pom = pom(&deps, &repository());
        std::fs::create_dir_all(build_dir)
            .map_err(|e| format!("create {}: {e}", build_dir.display()))?;
        write(&build_dir.join(POM), &pom)
    }

    fn resolve(&self, build_dir: &Path) -> Result<Vec<PathBuf>, String> {
        let resolved = build_dir.join(RESOLVED);
        let _ = std::fs::remove_file(&resolved);
        let goal = format!("{DEPENDENCY_PLUGIN}:list");
        let output = format!("-DoutputFile={RESOLVED}");
        let args = [
            "-B",
            "-q",
            goal.as_str(),
            output.as_str(),
            "-DoutputAbsoluteArtifactFilename=true",
            "-DincludeScope=runtime",
            // Maven Central answers bursts from shared CI runners with 429: wait and retry
            // (Maven 3.9's resolver and Maven 4's names). The wait grows by the interval on each
            // try, so a file is given up after 5 + 10 + 15 + 20 = 50 s.
            "-Daether.connector.http.retryHandler.count=4",
            "-Daether.connector.http.retryHandler.interval=5000",
            "-Daether.transport.http.retryHandler.count=4",
            "-Daether.transport.http.retryHandler.interval=5000",
        ];
        run_tool(PolyLang::Java, build_dir, "mvn", &args)?;
        let listed = std::fs::read_to_string(&resolved)
            .map_err(|e| format!("read {}: {e}", resolved.display()))?;
        let path = build_dir.join(JARS_LOCK);
        write(&path, &render_lock(&resolved_jars(&listed)?))?;
        Ok(vec![path])
    }

    fn install_frozen(&self, build_dir: &Path) -> Result<(), String> {
        let lock_path = build_dir.join(JARS_LOCK);
        let text = std::fs::read_to_string(&lock_path)
            .map_err(|e| format!("read {}: {e}", lock_path.display()))?;
        install_jars(build_dir, &parse_lock(&text)?)
    }

    fn docker_install(&self) -> &'static str {
        // Nothing beyond the build: `blokctl build` fetches the locked jars in the same stage.
        ""
    }

    fn cache_env(&self, cache_root: &Path) -> Vec<(String, String)> {
        vec![(
            "MAVEN_OPTS".to_owned(),
            format!("-Dmaven.repo.local={}", cache_root.display()),
        )]
    }

    fn latest(&self, name: &str) -> Result<String, String> {
        let (group, artifact) = name
            .split_once(':')
            .ok_or_else(|| format!("`{name}` is not `group:artifact`"))?;
        let url = format!(
            "{}/{}/{artifact}/maven-metadata.xml",
            repository(),
            group.replace('.', "/")
        );
        let output = Command::new(tool("curl"))
            .args(["-fsSL", "--retry", "3", &url])
            .output()
            .map_err(|e| format!("cannot run `curl` to read {url}: {e}"))?;
        if !output.status.success() {
            return Err(format!("{name} is not in {}", repository()));
        }
        let xml = String::from_utf8_lossy(&output.stdout);
        let release = xml
            .split_once("<release>")
            .and_then(|(_, rest)| rest.split_once("</release>"))
            .map(|(version, _)| version.trim().to_owned());
        release
            .filter(|v| self.check_version(name, v).is_ok())
            .ok_or_else(|| format!("{url} names no release of {name}: give the version"))
    }
}

/// The `pom.xml` Maven resolves. Another repository than Maven Central takes the place of
/// `central`, for the packages and for the plugin that lists them, so a lock asks Central nothing.
fn pom(deps: &str, repository: &str) -> String {
    let mut repositories = String::new();
    if repository != CENTRAL {
        let url = repository
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let entry = format!(
            "<id>central</id><url>{url}</url><snapshots><enabled>false</enabled></snapshots>"
        );
        let _ = write!(
            repositories,
            "  <repositories><repository>{entry}</repository></repositories>\n\
             \x20 <pluginRepositories><pluginRepository>{entry}</pluginRepository></pluginRepositories>\n"
        );
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!-- Generated by blokctl from the contracts' uses.packages (ADR 0042). -->\n\
         <project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n\
         \x20 <groupId>blok.generated</groupId>\n  <artifactId>blok-worker</artifactId>\n\
         \x20 <version>0</version>\n  <packaging>pom</packaging>\n{repositories}  <dependencies>\n{deps}  </dependencies>\n</project>\n"
    )
}

fn render_lock(jars: &[Jar]) -> String {
    let mut out = LOCK_HEADER.to_owned();
    for jar in jars {
        let _ = writeln!(out, "{} {}", jar.coords(), jar.sha256);
    }
    out
}

/// Jars from `mvn dependency:list` output (`group:artifact:type[:classifier]:version:scope:/path`
/// `[-- module ...]`), hashed from the files Maven downloaded, sorted by coordinates.
fn resolved_jars(listed: &str) -> Result<Vec<Jar>, String> {
    const SCOPES: [&str; 3] = ["compile", "runtime", "system"];
    let mut jars = Vec::new();
    for line in listed.lines() {
        let line = line.split(" -- ").next().unwrap_or_default().trim();
        let parts: Vec<&str> = line.splitn(7, ':').collect();
        let (classifier, version, path) = match parts.as_slice() {
            [_, _, _, version, scope, path] if SCOPES.contains(scope) => (None, *version, *path),
            [_, _, _, classifier, version, scope, path] if SCOPES.contains(scope) => {
                (Some((*classifier).to_owned()), *version, *path)
            }
            _ => continue,
        };
        if Path::new(path)
            .extension()
            .is_none_or(|ext| !ext.eq_ignore_ascii_case("jar"))
        {
            continue;
        }
        jars.push(Jar {
            group: parts[0].to_owned(),
            artifact: parts[1].to_owned(),
            version: version.to_owned(),
            classifier,
            sha256: sha256_file(Path::new(path))?,
        });
    }
    jars.sort_by_key(Jar::coords);
    jars.dedup();
    Ok(jars)
}

/// Puts every locked jar in `<build_dir>/deps/` (and nothing else), each from the cache or the
/// repository, refusing any whose SHA-256 differs from the lock.
pub fn install_jars(build_dir: &Path, jars: &[Jar]) -> Result<(), String> {
    let deps = build_dir.join(DEPS_DIR);
    std::fs::create_dir_all(&deps).map_err(|e| format!("create {}: {e}", deps.display()))?;
    let keep: Vec<String> = jars.iter().map(Jar::file_name).collect();
    if let Ok(entries) = std::fs::read_dir(&deps) {
        for entry in entries.flatten() {
            if !keep.contains(&entry.file_name().to_string_lossy().into_owned()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    for jar in jars {
        let dest = deps.join(jar.file_name());
        if sha256_file(&dest).is_ok_and(|sha| sha == jar.sha256) {
            continue;
        }
        let cached = fetch(jar)?;
        let tmp = deps.join(format!(".{}.tmp", jar.file_name()));
        std::fs::copy(&cached, &tmp).map_err(|e| format!("copy {}: {e}", cached.display()))?;
        std::fs::rename(&tmp, &dest).map_err(|e| format!("install {}: {e}", dest.display()))?;
    }
    Ok(())
}

/// The cached copy of `jar` (`~/.cache/blok/deps/jvm/<maven layout>`), downloaded when missing or
/// when its bytes do not match the lock.
fn sha_mismatch(jar: &Jar, from: &str, got: &str) -> String {
    format!(
        "{} from {from} has SHA-256 {got}, but {JARS_LOCK} says {}: refusing it (run `blokctl deps lock` if the lock is out of date)",
        jar.coords(),
        jar.sha256
    )
}

fn fetch(jar: &Jar) -> Result<PathBuf, String> {
    let cached = cache_root(PolyLang::Java).join(jar.repo_path());
    if let Ok(sha) = sha256_file(&cached) {
        if sha == jar.sha256 {
            return Ok(cached);
        }
        // A Maven release never changes, so a cached copy with another hash means the lock and
        // the repository disagree: refuse now, without asking the repository again.
        return Err(sha_mismatch(jar, &cached.display().to_string(), &sha));
    }
    let parent = cached.parent().unwrap_or(&cached);
    std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    let url = format!("{}/{}", repository(), jar.repo_path());
    let tmp = cached.with_extension(format!("{}.part", std::process::id()));
    let output = Command::new(tool("curl"))
        .args(["-fsSL", "--retry", "6", "-o"])
        .arg(&tmp)
        .arg(&url)
        .output()
        .map_err(|e| format!("cannot run `curl` to download {url}: {e}"))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "download {url} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let got = sha256_file(&tmp)?;
    if got != jar.sha256 {
        let _ = std::fs::remove_file(&tmp);
        return Err(sha_mismatch(jar, &url, &got));
    }
    std::fs::rename(&tmp, &cached).map_err(|e| format!("cache {}: {e}", cached.display()))?;
    Ok(cached)
}

/// The Maven repository jars come from: [`REPOSITORY_ENV`], else Maven Central.
fn repository() -> String {
    let repo = std::env::var(REPOSITORY_ENV)
        .ok()
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| CENTRAL.to_owned());
    repo.trim_end_matches('/').to_owned()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        }))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_versions() {
        assert!(JVM.accepts_name("org.apache.commons:commons-lang3"));
        assert!(!JVM.accepts_name("commons-lang3"));
        assert!(!JVM.accepts_name("a:b:c"));
        assert!(JVM.check_version("x:y", "3.17.0").is_ok());
        assert!(JVM.check_version("x:y", "33.3.1-jre").is_ok());
        for bad in ["[1.0,2.0)", "1.+", "LATEST", "1.0-SNAPSHOT", "^1.0", ""] {
            assert!(JVM.check_version("x:y", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn another_repository_replaces_central_for_packages_and_plugins() {
        assert!(!pom("", CENTRAL).contains("epositories>"));
        let mirrored = pom("", "https://mirror.example/maven2?a=1&b=2");
        let central = "<id>central</id><url>https://mirror.example/maven2?a=1&amp;b=2</url>";
        assert!(mirrored.contains(&format!("<repository>{central}")));
        assert!(mirrored.contains(&format!("<pluginRepository>{central}")));
    }

    #[test]
    fn lock_round_trips_and_refuses_garbage() {
        let jar = Jar {
            group: "org.apache.commons".into(),
            artifact: "commons-lang3".into(),
            version: "3.17.0".into(),
            classifier: None,
            sha256: "a".repeat(64),
        };
        let text = render_lock(std::slice::from_ref(&jar));
        assert_eq!(parse_lock(&text).unwrap(), vec![jar.clone()]);
        assert_eq!(
            jar.repo_path(),
            "org/apache/commons/commons-lang3/3.17.0/commons-lang3-3.17.0.jar"
        );
        assert!(parse_lock("x:y:1 nothex").is_err());
    }

    #[test]
    fn reads_maven_list_output() {
        let dir = std::env::temp_dir().join(format!("blok-jvm-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("a-1.jar");
        std::fs::write(&jar, b"x").unwrap();
        let listed = format!(
            "\nThe following files have been resolved:\n   g.h:a:jar:1:compile:{p} -- module a\n   g.h:a:jar:tests:1:runtime:{p}\n   g.h:p:pom:1:compile:/x.pom\n",
            p = jar.display()
        );
        let jars = resolved_jars(&listed).unwrap();
        let coords: Vec<String> = jars.iter().map(Jar::coords).collect();
        assert_eq!(coords, ["g.h:a:1", "g.h:a:1:tests"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
