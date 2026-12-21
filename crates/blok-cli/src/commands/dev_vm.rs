//! `blokctl dev --vm`: the Node.js, Bun and Python workers run in a libkrun microVM whose root is
//! built from the production image's own steps, so a package with a native addon behaves as it will
//! deployed (ADR 0026). `serve` never uses it.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use blok_domain::{BlokError, ErrorCategory, ProjectRuntimeConfig, RUNTIME_PYTHON3};
use blok_triggers::{LocalWorkerKind, WorkerLaunch};
use sha2::{Digest, Sha256};

use crate::commands::deploy::{PIP_INSTALL, js_deps_step, runtime_steps};
use crate::commands::{dev_vm_bundle, dev_vm_image};
use crate::project::cli_io;

const HELPER: &str = "blok-vm";
pub(crate) const LIBKRUN: &str = if cfg!(target_os = "macos") {
    "libkrun.dylib"
} else {
    "libkrun.so.1"
};
const RAM_MIB: &str = "2048";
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

/// The VM the Node.js, Bun and Python workers of one `dev` run in.
#[derive(Debug)]
pub(crate) struct DevVm {
    vm: Vm,
    root: PathBuf,
    project: String,
    node_modules: Option<String>,
    python_packages: Option<String>,
}

impl DevVm {
    /// `launch` run in the VM, one VM per language.
    pub(crate) fn wrap(&self, kind: LocalWorkerKind, launch: WorkerLaunch) -> WorkerLaunch {
        let mut args = self.vm.args(&self.root, &self.project);
        if let (LocalWorkerKind::NodeJs | LocalWorkerKind::Bun, Some(packages)) =
            (kind, &self.node_modules)
        {
            args.extend([
                "--bind".to_owned(),
                format!("{packages}={}/node_modules", self.project),
            ]);
        }
        args.push("--".to_owned());
        match (kind, &self.python_packages) {
            (LocalWorkerKind::NodeJs, _) => args.push("node".to_owned()),
            (LocalWorkerKind::Bun, _) => args.push("bun".to_owned()),
            (LocalWorkerKind::Python3, None) => args.push("python3".to_owned()),
            (LocalWorkerKind::Python3, Some(path)) => {
                args.extend([
                    "env".to_owned(),
                    format!("PYTHONPATH={path}"),
                    "python3".to_owned(),
                ]);
            }
        }
        args.extend(launch.args);
        WorkerLaunch {
            program: self.vm.helper.display().to_string(),
            args,
            // A Node.js or Bun worker takes many requests (ADR 0025); a Python one takes one at a
            // time, but each process here is a whole VM: one per language, not one per CPU.
            max_processes: Some(1),
            ..launch
        }
    }
}

/// Finds libkrun and the helper, builds the image and installs the packages, as needed.
pub(crate) async fn prepare(
    project_dir: &Path,
    runtimes: &ProjectRuntimeConfig,
) -> Result<DevVm, BlokError> {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return Err(vm_error("`dev --vm` runs on macOS and Linux".to_owned()));
    }
    let js_step = js_deps_step(runtimes);
    let python = runtimes.enabled.contains_key(RUNTIME_PYTHON3);
    if js_step.is_none() && !python {
        return Err(vm_error(
            "`dev --vm` runs Node.js, Bun and Python workers, and blok.json enables none"
                .to_owned(),
        ));
    }
    let project =
        std::path::absolute(project_dir).map_err(|e| cli_io("resolve the project", &e))?;
    let project = utf8(&project)?.to_owned();
    let home = vm_home()?;
    if locate(&home)?.is_none() {
        dev_vm_bundle::install(&home).await?;
    }
    let (helper, libkrun) = locate(&home)?.ok_or_else(|| {
        let dir = dev_vm_bundle::dir(&home);
        vm_error(format!("{} lacks libkrun or blok-vm", dir.display()))
    })?;
    let vm = Vm {
        helper: signed_helper(&home, &helper)?,
        libkrun,
    };
    let root = dev_vm_image::ensure(&vm, &home, &runtime_steps(runtimes)).await?;
    let node_modules = match js_step {
        Some(step) => install_packages(&vm, &root, Path::new(&project), step).await?,
        None => None,
    };
    let python_packages = if python {
        install_python_packages(&vm, &root, Path::new(&project)).await?
    } else {
        None
    };
    eprintln!(
        "blok: Node.js, Bun and Python workers run in a VM built from {}",
        root.display()
    );
    Ok(DevVm {
        vm,
        root,
        project,
        node_modules,
        python_packages,
    })
}

/// How to start `blok-vm`.
#[derive(Debug)]
pub(crate) struct Vm {
    helper: PathBuf,
    libkrun: PathBuf,
}

impl Vm {
    fn args(&self, root: &Path, share: &str) -> Vec<String> {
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
            RAM_MIB,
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
            .args(self.args(root, utf8(share)?))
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
    use blok_triggers::LocalWorkerKind;

    use super::{DevVm, Vm};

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
        }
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
}
