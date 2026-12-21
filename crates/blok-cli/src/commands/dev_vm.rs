//! `blokctl dev --vm`: the workers of every local language run in a libkrun microVM whose root is
//! built from the production image's own steps, so a package with a native addon behaves as it will
//! deployed; a compiled language's worker is built for Linux in a VM of its `deploy init` build
//! image (ADR 0026). `serve` never uses it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use blok_domain::{BlokError, ErrorCategory, ProjectRuntimeConfig, RUNTIME_PYTHON3};
use blok_triggers::polyglot::deps;
use blok_triggers::{LocalWorkerKind, PolyLang, PolyglotHost, WorkerLaunch};
use sha2::{Digest, Sha256};

use crate::commands::deploy::{
    PIP_INSTALL, build_image, js_deps_step, local_polyglot_langs, runtime_steps,
};
use crate::commands::dev_vm_image::{Recipe, shell_quote};
use crate::commands::{dev_vm_bundle, dev_vm_image};
use crate::project::cli_io;

const HELPER: &str = "blok-vm";
pub(crate) const LIBKRUN: &str = if cfg!(target_os = "macos") {
    "libkrun.dylib"
} else {
    "libkrun.so.1"
};
const RAM_MIB: &str = "2048";
/// A compiler takes more than a worker.
const BUILD_RAM_MIB: &str = "4096";
/// What `npm ci` / `bun install` read, copied to where the VM installs the packages.
const PACKAGE_FILES: [&str; 6] = [
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    ".npmrc",
    "bun.lock",
    "bun.lockb",
];
const ENTITLEMENTS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>com.apple.security.hypervisor</key><true/></dict></plist>
"#;

/// Where the Python packages go, under the project: on the guest's `PYTHONPATH`.
const PYTHON_PACKAGES: &str = ".blok/vm/python/site-packages";
/// Where the compiled workers are built for Linux; `.blok/build` stays the host's own.
const BUILD_DIR: &str = ".blok/vm/build";
/// One script per compiler, each running it in the VM of its build image (`route_tools`).
const TOOLS_DIR: &str = ".blok/vm/bin";
/// The compiled languages' package caches (ADR 0042): the VM sees only the project.
const DEPS_DIR: &str = ".blok/vm/deps";
/// Runs the guest command with its build image's `ENV` (a toolchain's `PATH`, `JAVA_HOME`).
const WITH_IMAGE_ENV: [&str; 4] = ["/bin/sh", "-c", ". /.blok-image.env && exec \"$@\"", "sh"];

/// The programs a compiled language's build runs (the names `blok_triggers` resolves with
/// `tool_binary`), each run in the VM of that language's build image.
const fn build_tools(lang: PolyLang) -> &'static [&'static str] {
    match lang {
        PolyLang::Go => &["go"],
        PolyLang::Rust => &["cargo"],
        PolyLang::Swift => &["swift"],
        PolyLang::Java => &["javac"],
        PolyLang::Kotlin => &["kotlinc", "javac"],
        PolyLang::CSharp => &["dotnet"],
        PolyLang::Dart => &["dart"],
        PolyLang::Ruby | PolyLang::Php | PolyLang::Elixir => &[],
    }
}

/// Whether a compiled worker runs on its build image rather than the production base: the final
/// image copies the .NET runtime and Swift's libraries from those images, and the base lacks them.
const fn runs_on_build_image(lang: PolyLang) -> bool {
    matches!(lang, PolyLang::Swift | PolyLang::CSharp)
}

/// The VMs the workers of one `dev` run in.
#[derive(Debug)]
pub(crate) struct DevVm {
    vm: Vm,
    root: PathBuf,
    project: String,
    node_modules: Option<String>,
    python_packages: Option<String>,
    /// Each compiled language's build image.
    toolchains: BTreeMap<PolyLang, PathBuf>,
}

impl DevVm {
    /// `launch` run in the VM, one VM per language.
    pub(crate) fn wrap(&self, kind: LocalWorkerKind, launch: WorkerLaunch) -> WorkerLaunch {
        let mut binds = Vec::new();
        if let (LocalWorkerKind::NodeJs | LocalWorkerKind::Bun, Some(packages)) =
            (kind, &self.node_modules)
        {
            binds.extend([
                "--bind".to_owned(),
                format!("{packages}={}/node_modules", self.project),
            ]);
        }
        let mut command = Vec::new();
        match (kind, &self.python_packages) {
            (LocalWorkerKind::NodeJs, _) => command.push("node".to_owned()),
            (LocalWorkerKind::Bun, _) => command.push("bun".to_owned()),
            (LocalWorkerKind::Python3, None) => command.push("python3".to_owned()),
            (LocalWorkerKind::Python3, Some(path)) => {
                command.extend([
                    "env".to_owned(),
                    format!("PYTHONPATH={path}"),
                    "python3".to_owned(),
                ]);
            }
        }
        command.extend(launch.args.iter().cloned());
        self.in_vm(&self.root, binds, command, launch)
    }

    /// `launch` as a VM on `root` running `command`. A Node.js or Bun worker takes many requests
    /// (ADR 0025); the others take one at a time, but each process here is a whole VM: one per
    /// language, not one per CPU.
    fn in_vm(
        &self,
        root: &Path,
        binds: Vec<String>,
        command: Vec<String>,
        launch: WorkerLaunch,
    ) -> WorkerLaunch {
        let mut args = self.vm.args(root, &self.project, RAM_MIB);
        args.extend(binds);
        args.push("--".to_owned());
        args.extend(command);
        WorkerLaunch {
            program: self.vm.helper.display().to_string(),
            args,
            max_processes: Some(1),
            ..launch
        }
    }

    /// The program as the guest names it: a file the project holds (a built worker) by its path,
    /// anything else (an interpreter, `java`, a routed `dotnet`) by its name on the image's `PATH`.
    fn guest_program(&self, program: &str) -> String {
        let path = Path::new(program);
        let tools = Path::new(&self.project).join(TOOLS_DIR);
        if path.starts_with(&self.project) && !path.starts_with(&tools) {
            return program.to_owned();
        }
        path.file_name().map_or_else(
            || program.to_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    /// The script `tool` (one of `lang`'s [`build_tools`]) runs as: the same command in the VM of
    /// the build image `root`, in the same folder, with the package cache inside the project.
    fn tool_script(&self, lang: PolyLang, root: &Path, tool: &str) -> String {
        let mut words = vec![self.vm.helper.display().to_string()];
        words.extend(self.vm.args(root, &self.project, BUILD_RAM_MIB));
        let mut command: Vec<String> = WITH_IMAGE_ENV.map(str::to_owned).to_vec();
        command.push("env".to_owned());
        let cache = Path::new(&self.project)
            .join(DEPS_DIR)
            .join(deps::locks_slug(lang));
        if let Some(backend) = deps::backend(lang) {
            command.extend(
                backend
                    .cache_env(&cache)
                    .into_iter()
                    .map(|(name, value)| format!("{name}={value}")),
            );
        }
        command.push(tool.to_owned());
        let quoted = |words: Vec<String>| {
            words
                .iter()
                .map(|w| shell_quote(w))
                .collect::<Vec<_>>()
                .join(" ")
        };
        format!(
            "#!/bin/sh\n\
             # blokctl dev --vm (ADR 0026): {tool} in the VM of the {} build image.\n\
             exec {} --cwd \"$(pwd)\" -- {} \"$@\"\n",
            lang.slug(),
            quoted(words),
            quoted(command)
        )
    }

    /// Writes [`Self::tool_script`] for every compiler of the enabled compiled languages into
    /// `.blok/vm/bin`, which `blok_triggers` then runs them from.
    fn write_build_tools(&self) -> Result<PathBuf, BlokError> {
        let dir = Path::new(&self.project).join(TOOLS_DIR);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| cli_io("clear .blok/vm/bin", &e))?;
        }
        std::fs::create_dir_all(&dir).map_err(|e| cli_io("create .blok/vm/bin", &e))?;
        // Kotlin comes after Java: its image has kotlinc and javac, so its javac serves both.
        for (lang, root) in &self.toolchains {
            for tool in build_tools(*lang) {
                let path = dir.join(tool);
                std::fs::write(&path, self.tool_script(*lang, root, tool))
                    .map_err(|e| cli_io("write a build tool", &e))?;
                make_executable(&path)?;
            }
        }
        Ok(dir)
    }
}

impl PolyglotHost for DevVm {
    fn build_dir(&self, _project_dir: &Path, lang: PolyLang) -> PathBuf {
        Path::new(&self.project).join(BUILD_DIR).join(lang.slug())
    }

    fn launch(&self, lang: PolyLang, launch: WorkerLaunch) -> WorkerLaunch {
        let toolchain = self
            .toolchains
            .get(&lang)
            .filter(|_| runs_on_build_image(lang));
        let mut command: Vec<String> = match toolchain {
            Some(_) => WITH_IMAGE_ENV.map(str::to_owned).to_vec(),
            None => Vec::new(),
        };
        command.push(self.guest_program(&launch.program));
        command.extend(launch.args.iter().cloned());
        self.in_vm(toolchain.unwrap_or(&self.root), Vec::new(), command, launch)
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), BlokError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| cli_io("make a build tool executable", &e))
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> Result<(), BlokError> {
    Ok(())
}

/// Finds libkrun and the helper, builds the images and installs the packages, as needed.
pub(crate) async fn prepare(
    project_dir: &Path,
    runtimes: &ProjectRuntimeConfig,
) -> Result<DevVm, BlokError> {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return Err(vm_error("`dev --vm` runs on macOS and Linux".to_owned()));
    }
    let js_step = js_deps_step(runtimes);
    let python = runtimes.enabled.contains_key(RUNTIME_PYTHON3);
    let langs = local_polyglot_langs(runtimes);
    if js_step.is_none() && !python && langs.is_empty() {
        return Err(vm_error(
            "`dev --vm` runs the workers of blok.json's runtimes, and it enables none that runs \
             locally"
                .to_owned(),
        ));
    }
    let project =
        std::path::absolute(project_dir).map_err(|e| cli_io("resolve the project", &e))?;
    let project = utf8(&project)?.to_owned();
    let home = vm_home()?;
    let vm = find_vm(&home).await?;
    let steps = runtime_steps(runtimes);
    let base = Recipe {
        base: crate::commands::deploy::BASE_IMAGE,
        steps: &steps,
        path: None,
    };
    let root = dev_vm_image::ensure(&vm, &home, base).await?;
    let toolchains = build_images(&vm, &home, &langs).await?;
    let node_modules = match js_step {
        Some(step) => install_packages(&vm, &root, Path::new(&project), step).await?,
        None => None,
    };
    let python_packages = if python {
        install_python_packages(&vm, &root, Path::new(&project)).await?
    } else {
        None
    };
    let dev_vm = DevVm {
        vm,
        root,
        project,
        node_modules,
        python_packages,
        toolchains,
    };
    blok_triggers::route_tools(dev_vm.write_build_tools()?);
    eprintln!(
        "blok: the workers run in a VM built from {}",
        dev_vm.root.display()
    );
    Ok(dev_vm)
}

/// libkrun and the helper, downloaded first when this machine has neither.
async fn find_vm(home: &Path) -> Result<Vm, BlokError> {
    if locate(home)?.is_none() {
        dev_vm_bundle::install(home).await?;
    }
    let (helper, libkrun) = locate(home)?.ok_or_else(|| {
        let dir = dev_vm_bundle::dir(home);
        vm_error(format!("{} lacks libkrun or blok-vm", dir.display()))
    })?;
    Ok(Vm {
        helper: signed_helper(home, &helper)?,
        libkrun,
    })
}

/// The build image of each compiled language in `langs`, as its `deploy init` stage makes it.
async fn build_images(
    vm: &Vm,
    home: &Path,
    langs: &std::collections::BTreeSet<PolyLang>,
) -> Result<BTreeMap<PolyLang, PathBuf>, BlokError> {
    let mut roots = BTreeMap::new();
    for lang in langs {
        let Some(image) = build_image(*lang) else {
            continue;
        };
        let recipe = Recipe {
            base: &image.image,
            steps: &image.steps,
            path: image.path,
        };
        roots.insert(*lang, dev_vm_image::ensure(vm, home, recipe).await?);
    }
    Ok(roots)
}

/// How to start `blok-vm`.
#[derive(Debug)]
pub(crate) struct Vm {
    helper: PathBuf,
    libkrun: PathBuf,
}

impl Vm {
    fn args(&self, root: &Path, share: &str, ram_mib: &str) -> Vec<String> {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        [
            "--libkrun",
            &self.libkrun.display().to_string(),
            "--root",
            &root.display().to_string(),
            "--share",
            share,
            "--cpus",
            &cpus.to_string(),
            "--ram",
            ram_mib,
        ]
        .map(str::to_owned)
        .to_vec()
    }

    /// Runs `script` as root in a VM on `root` with `share` mounted, its output in `log`.
    pub(crate) async fn run(
        &self,
        root: &Path,
        share: &Path,
        script: &str,
        log: &Path,
    ) -> Result<(), BlokError> {
        let out = std::fs::File::create(log).map_err(|e| cli_io("create the VM log", &e))?;
        let err = out
            .try_clone()
            .map_err(|e| cli_io("create the VM log", &e))?;
        let status = tokio::process::Command::new(&self.helper)
            .args(self.args(root, utf8(share)?, RAM_MIB))
            .args(["--", "/bin/sh", "-c", script])
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .status()
            .await
            .map_err(|e| cli_io("start blok-vm", &e))?;
        if status.success() {
            return Ok(());
        }
        let text = std::fs::read_to_string(log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines[lines.len().saturating_sub(15)..].join("\n");
        Err(vm_error(format!(
            "the VM step failed ({status}); log: {}\n{tail}",
            log.display()
        )))
    }
}

/// Installs the project's packages for Linux, with the production image's step, in
/// `.blok/vm/packages/`: mounted over `node_modules` in the VM, the project's own stays the
/// developer's. Runs again only when a package file changes.
async fn install_packages(
    vm: &Vm,
    root: &Path,
    project: &Path,
    step: &str,
) -> Result<Option<String>, BlokError> {
    if !project.join("package.json").is_file() {
        return Ok(None);
    }
    let stage = project.join(".blok/vm/packages");
    std::fs::create_dir_all(&stage).map_err(|e| cli_io("create .blok/vm/packages", &e))?;
    let mut hash = Sha256::new();
    hash.update(root.as_os_str().as_encoded_bytes());
    for name in PACKAGE_FILES {
        let staged = stage.join(name);
        match std::fs::read(project.join(name)) {
            Ok(bytes) => {
                hash.update(name);
                hash.update(&bytes);
                std::fs::write(&staged, bytes).map_err(|e| cli_io("stage package files", &e))?;
            }
            Err(_) if staged.exists() => {
                std::fs::remove_file(&staged).map_err(|e| cli_io("stage package files", &e))?;
            }
            Err(_) => {}
        }
    }
    let stamp = format!("{:x}", hash.finalize());
    let node_modules = stage.join("node_modules");
    let stamp_path = stage.join(".stamp");
    if std::fs::read_to_string(&stamp_path).ok().as_deref() != Some(stamp.as_str()) {
        eprintln!("blok: installing the project's packages for Linux in the VM, as the image does");
        vm.run(root, &stage, step, &stage.join("install.log"))
            .await?;
        std::fs::write(&stamp_path, stamp).map_err(|e| cli_io("write .blok/vm stamp", &e))?;
    }
    if !node_modules.is_dir() {
        return Ok(None);
    }
    Ok(Some(utf8(&node_modules)?.to_owned()))
}

/// Installs `requirements.txt` for Linux with the production image's pip, into
/// `.blok/vm/python/site-packages` (the guest's `PYTHONPATH`), from the project's folder so that a
/// relative path in it resolves. Runs again only when the file or the image changes.
async fn install_python_packages(
    vm: &Vm,
    root: &Path,
    project: &Path,
) -> Result<Option<String>, BlokError> {
    let Ok(requirements) = std::fs::read(project.join("requirements.txt")) else {
        return Ok(None);
    };
    let target = project.join(PYTHON_PACKAGES);
    let stage = target
        .parent()
        .ok_or_else(|| vm_error(format!("{} has no parent", target.display())))?;
    std::fs::create_dir_all(stage).map_err(|e| cli_io("create .blok/vm/python", &e))?;
    let mut hash = Sha256::new();
    hash.update(root.as_os_str().as_encoded_bytes());
    hash.update(&requirements);
    let stamp = format!("{:x}", hash.finalize());
    let stamp_path = stage.join(".stamp");
    let target = utf8(&target)?.to_owned();
    if std::fs::read_to_string(&stamp_path).ok().as_deref() != Some(stamp.as_str()) {
        eprintln!("blok: installing requirements.txt for Linux in the VM, as the image does");
        let quoted = format!("'{}'", target.replace('\'', "'\\''"));
        let step = format!("rm -rf {quoted} && {PIP_INSTALL} --target {quoted}");
        vm.run(root, project, &step, &stage.join("install.log"))
            .await?;
        std::fs::write(&stamp_path, stamp).map_err(|e| cli_io("write .blok/vm stamp", &e))?;
    }
    Ok(Some(target))
}

/// `BLOK_VM_HOME`, else `~/.blok/vm`: shared by every project on the machine.
fn vm_home() -> Result<PathBuf, BlokError> {
    if let Some(dir) = std::env::var_os("BLOK_VM_HOME") {
        return Ok(dir.into());
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".blok/vm"))
        .ok_or_else(|| vm_error("HOME is not set: set BLOK_VM_HOME".to_owned()))
}

/// `blok-vm` and libkrun, when this machine has both.
pub(crate) fn locate(home: &Path) -> Result<Option<(PathBuf, PathBuf)>, BlokError> {
    Ok(helper_source(home)?.zip(find_libkrun(home)?))
}

/// `BLOK_VM_HELPER`, else `blok-vm` beside `blokctl` (a source build), else the bundle's.
fn helper_source(home: &Path) -> Result<Option<PathBuf>, BlokError> {
    if let Some(path) = env_file("BLOK_VM_HELPER")? {
        return Ok(Some(path));
    }
    let beside = std::env::current_exe()
        .map_err(|e| cli_io("find blokctl", &e))?
        .with_file_name(HELPER);
    Ok([beside, dev_vm_bundle::dir(home).join(HELPER)]
        .into_iter()
        .find(|path| path.is_file()))
}

/// `BLOK_VM_LIBKRUN`, else the bundle's, else libkrun where an install puts it.
fn find_libkrun(home: &Path) -> Result<Option<PathBuf>, BlokError> {
    if let Some(path) = env_file("BLOK_VM_LIBKRUN")? {
        return Ok(Some(path));
    }
    let system = [
        "/opt/homebrew/lib",
        "/usr/local/lib",
        "/usr/local/lib64",
        "/usr/lib64",
        "/usr/lib",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
    ];
    Ok(std::iter::once(dev_vm_bundle::dir(home))
        .chain(system.into_iter().map(PathBuf::from))
        .map(|dir| dir.join(LIBKRUN))
        .find(|path| path.exists()))
}

/// The file the variable `name` points at, when it is set.
fn env_file(name: &str) -> Result<Option<PathBuf>, BlokError> {
    let Some(path) = std::env::var_os(name).map(PathBuf::from) else {
        return Ok(None);
    };
    if path.is_file() {
        return Ok(Some(path));
    }
    Err(vm_error(format!(
        "{name}: {} is not a file",
        path.display()
    )))
}

/// On macOS a copy of `source` signed with the hypervisor entitlement, made again when it changes.
fn signed_helper(home: &Path, source: &Path) -> Result<PathBuf, BlokError> {
    let meta = std::fs::metadata(source).map_err(|e| cli_io("read blok-vm", &e))?;
    if !cfg!(target_os = "macos") {
        return Ok(source.to_owned());
    }
    let modified = meta
        .modified()
        .ok()
        .map(|t| format!("{t:?}"))
        .unwrap_or_default();
    let version = format!("{} {} {modified}", source.display(), meta.len());
    let bin = home.join("bin");
    let signed = bin.join(HELPER);
    let stamp = bin.join("blok-vm.source");
    if signed.exists() && std::fs::read_to_string(&stamp).ok() == Some(version.clone()) {
        return Ok(signed);
    }
    std::fs::create_dir_all(&bin).map_err(|e| cli_io("create the VM bin folder", &e))?;
    let entitlements = bin.join("entitlements.plist");
    std::fs::write(&entitlements, ENTITLEMENTS).map_err(|e| cli_io("write entitlements", &e))?;
    std::fs::copy(source, &signed).map_err(|e| cli_io("copy blok-vm", &e))?;
    let signing = std::process::Command::new("codesign")
        .arg("--entitlements")
        .arg(&entitlements)
        .args(["--force", "-s", "-"])
        .arg(&signed)
        .output()
        .map_err(|e| cli_io("run codesign", &e))?;
    if !signing.status.success() {
        let why = String::from_utf8_lossy(&signing.stderr);
        return Err(vm_error(format!("signing {}: {why}", signed.display())));
    }
    std::fs::write(&stamp, version).map_err(|e| cli_io("write blok-vm stamp", &e))?;
    Ok(signed)
}

fn utf8(path: &Path) -> Result<&str, BlokError> {
    path.to_str()
        .ok_or_else(|| vm_error(format!("{} is not UTF-8", path.display())))
}

pub(crate) fn vm_error(message: String) -> BlokError {
    BlokError::new(
        "dev_vm_failed",
        message,
        "cli.dev_vm",
        ErrorCategory::Dependency,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Arc;

    use blok_triggers::{
        LocalWorkerKind, PolyHandler, PolyLang, PolyglotHost, PolyglotWorkers, WorkerLaunch,
    };

    use super::{DevVm, Vm, WITH_IMAGE_ENV};
    use crate::commands::dev_vm_image::IMAGE_ENV;

    fn vm(node_modules: Option<&str>, python_packages: Option<&str>) -> DevVm {
        DevVm {
            vm: Vm {
                helper: "/h/blok-vm".into(),
                libkrun: "/l/libkrun.dylib".into(),
            },
            root: "/images/abc".into(),
            project: "/p/app".to_owned(),
            node_modules: node_modules.map(str::to_owned),
            python_packages: python_packages.map(str::to_owned),
            toolchains: BTreeMap::new(),
        }
    }

    /// A project at `project` with the build images of Go, Java, Kotlin and C#.
    fn compiled_vm(project: &str) -> DevVm {
        let mut vm = vm(None, None);
        project.clone_into(&mut vm.project);
        for lang in [
            PolyLang::Go,
            PolyLang::Java,
            PolyLang::Kotlin,
            PolyLang::CSharp,
        ] {
            vm.toolchains
                .insert(lang, format!("/images/{}", lang.slug()).into());
        }
        vm
    }

    /// The `--root` a wrapped launch boots.
    fn root(args: &[String]) -> &str {
        let at = args.iter().position(|a| a == "--root").unwrap();
        &args[at + 1]
    }

    /// The guest command: what follows the helper's `--`.
    fn guest(args: &[String]) -> &[String] {
        let dashes = args.iter().position(|a| a == "--").unwrap();
        &args[dashes + 1..]
    }

    #[test]
    fn node_runs_in_one_vm_over_the_linux_packages() {
        let launch = LocalWorkerKind::NodeJs.launch();
        let wrapped = vm(Some("/p/app/.blok/vm/packages/node_modules"), None)
            .wrap(LocalWorkerKind::NodeJs, launch.clone());
        assert_eq!(wrapped.program, "/h/blok-vm");
        assert_eq!(wrapped.max_processes, Some(1));
        let args = wrapped.args.join(" ");
        assert!(args.starts_with("--libkrun /l/libkrun.dylib --root /images/abc --share /p/app "));
        assert!(args.contains(
            " --bind /p/app/.blok/vm/packages/node_modules=/p/app/node_modules -- node "
        ));
        assert_eq!(guest(&wrapped.args)[1..], launch.args[..]);
    }

    #[test]
    fn python_runs_in_the_vm_with_its_linux_packages_on_the_path() {
        let launch = LocalWorkerKind::Python3.launch();
        let packages = "/p/app/.blok/vm/python/site-packages";
        let wrapped = vm(
            Some("/p/app/.blok/vm/packages/node_modules"),
            Some(packages),
        )
        .wrap(LocalWorkerKind::Python3, launch.clone());
        assert_eq!(wrapped.program, "/h/blok-vm");
        assert_eq!(wrapped.max_processes, Some(1));
        assert!(
            !wrapped.args.contains(&"--bind".to_owned()),
            "node_modules is Node's"
        );
        let command = guest(&wrapped.args);
        assert_eq!(
            command[..3],
            ["env", &format!("PYTHONPATH={packages}"), "python3"]
        );
        assert_eq!(command[3..], launch.args[..]);

        let bare = vm(None, None).wrap(LocalWorkerKind::Python3, launch.clone());
        assert_eq!(guest(&bare.args)[0], "python3");
        assert_eq!(guest(&bare.args)[1..], launch.args[..]);
    }

    #[test]
    fn no_packages_means_no_bind() {
        let bun = vm(None, None).wrap(LocalWorkerKind::Bun, LocalWorkerKind::Bun.launch());
        assert!(!bun.args.contains(&"--bind".to_owned()));
        assert!(bun.args.join(" ").contains(" -- bun "));
    }

    #[tokio::test]
    async fn ruby_php_and_elixir_run_in_the_vm_whatever_interpreter_the_host_has() {
        let project = std::env::temp_dir().join(format!("blok-vm-scripted-{}", std::process::id()));
        let host = Arc::new(compiled_vm(project.to_str().unwrap()));
        let handlers = [PolyLang::Ruby, PolyLang::Php, PolyLang::Elixir].map(|lang| PolyHandler {
            lang,
            node_id: format!("greet/{}@1", lang.slug()),
            path: project.join(format!("nodes/v1/greet/greet.{}", lang.extensions()[0])),
            types: None,
        });
        let workers = PolyglotWorkers::new(&project, handlers.to_vec())
            .hosted_by(host as Arc<dyn PolyglotHost>);
        for (lang, interpreter) in [
            (PolyLang::Ruby, "ruby"),
            (PolyLang::Php, "php"),
            (PolyLang::Elixir, "elixir"),
        ] {
            let launch = workers.launch(lang).await.unwrap();
            assert_eq!(launch.program, "/h/blok-vm");
            assert_eq!(launch.max_processes, Some(1));
            assert_eq!(root(&launch.args), "/images/abc", "the production base");
            let command = guest(&launch.args);
            assert_eq!(command[0], interpreter, "{command:?}");
            assert!(command.len() > 2, "the worker's own arguments follow");
        }
        let elixir = workers.launch(PolyLang::Elixir).await.unwrap();
        let handler = project.join("nodes/v1/greet/greet.ex");
        assert_eq!(
            guest(&elixir.args).last().unwrap(),
            handler.to_str().unwrap()
        );
    }

    #[test]
    fn a_compiled_worker_is_built_apart_from_the_hosts_and_runs_where_production_runs_it() {
        let vm = compiled_vm("/p/app");
        assert_eq!(
            vm.build_dir(Path::new("relative"), PolyLang::Go),
            Path::new("/p/app/.blok/vm/build/go")
        );
        // A native binary runs on the production base.
        let go = WorkerLaunch::new(
            "runtime.go",
            "/p/app/.blok/vm/build/go/worker",
            Vec::<String>::new(),
        );
        let go = vm.launch(PolyLang::Go, go);
        assert_eq!(root(&go.args), "/images/abc");
        assert_eq!(guest(&go.args), ["/p/app/.blok/vm/build/go/worker"]);
        // The final image's JRE runs Java, whatever `java` the host would have used.
        let java = WorkerLaunch::new("runtime.java", "/usr/lib/jvm/bin/java", ["-cp", "x"]);
        let java = vm.launch(PolyLang::Java, java);
        assert_eq!(root(&java.args), "/images/abc");
        assert_eq!(guest(&java.args), ["java", "-cp", "x"]);
        // The .NET runtime is the build image's: there, with its environment.
        let dll = "/p/app/.blok/vm/build/csharp/out/BlokWorker.dll";
        let csharp = WorkerLaunch::new("runtime.csharp", "/p/app/.blok/vm/bin/dotnet", [dll]);
        let csharp = vm.launch(PolyLang::CSharp, csharp);
        assert_eq!(root(&csharp.args), "/images/csharp");
        assert_eq!(csharp.max_processes, Some(1));
        let command = guest(&csharp.args);
        assert_eq!(command[..4], WITH_IMAGE_ENV);
        assert_eq!(command[4..], ["dotnet", dll]);
        assert!(WITH_IMAGE_ENV[2].contains(IMAGE_ENV));
    }

    #[test]
    fn each_compiler_runs_in_the_vm_of_its_build_image() {
        let project = std::env::temp_dir().join(format!("blok-vm-tools-{}", std::process::id()));
        let vm = compiled_vm(project.to_str().unwrap());
        let dir = vm.write_build_tools().unwrap();
        let mut tools: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        tools.sort();
        assert_eq!(tools, ["dotnet", "go", "javac", "kotlinc"]);
        let go = std::fs::read_to_string(dir.join("go")).unwrap();
        assert!(go.starts_with("#!/bin/sh\n"), "{go}");
        let p = project.display();
        assert!(
            go.contains(&format!(
                "exec '/h/blok-vm' '--libkrun' '/l/libkrun.dylib' '--root' '/images/go' '--share' '{p}' "
            )),
            "{go}"
        );
        assert!(
            go.contains("'--ram' '4096' --cwd \"$(pwd)\" -- '/bin/sh' '-c' "),
            "{go}"
        );
        // The locked modules (ADR 0042) download into the project, which the VM sees.
        assert!(
            go.contains(&format!("'env' 'GOMODCACHE={p}/.blok/vm/deps/go")),
            "{go}"
        );
        assert!(go.ends_with("'go' \"$@\"\n"), "{go}");
        // Kotlin's image has javac too, and serves Java's.
        let javac = std::fs::read_to_string(dir.join("javac")).unwrap();
        assert!(javac.contains("'--root' '/images/kotlin'"), "{javac}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("go"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
        }
        // A language turned off loses its script.
        let mut fewer = compiled_vm(project.to_str().unwrap());
        fewer.toolchains.retain(|lang, _| *lang == PolyLang::Go);
        fewer.write_build_tools().unwrap();
        assert!(!dir.join("dotnet").exists());
        std::fs::remove_dir_all(project).unwrap();
    }
}
