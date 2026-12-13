//! libkrun, loaded at run time: `blokctl` builds and runs without it, and only a VM worker needs it.
#![allow(unsafe_code)]

use std::ffi::{CString, c_char};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;

use libloading::Library;

use crate::Args;
use crate::script::TAG;

/// `KRUN_TSI_HIJACK_INET` in libkrun.h: the guest's TCP goes through the host's sockets.
const TSI_HIJACK_INET: u32 = 1;
const GUEST_ENV: [&str; 3] = [
    "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
    "HOME=/root",
    "LANG=C.UTF-8",
];

/// Where the loader looks for a library opened by bare name.
const LOADER_PATH: &str = if cfg!(target_os = "macos") {
    "DYLD_FALLBACK_LIBRARY_PATH"
} else {
    "LD_LIBRARY_PATH"
};

type CtxFn = unsafe extern "C" fn(u32) -> i32;

/// The libkrun calls `blok-vm` makes, with their C signatures from libkrun.h.
struct Krun {
    create_ctx: unsafe extern "C" fn() -> i32,
    set_log_level: CtxFn,
    set_vm_config: unsafe extern "C" fn(u32, u8, u32) -> i32,
    set_root: unsafe extern "C" fn(u32, *const c_char) -> i32,
    add_virtiofs: unsafe extern "C" fn(u32, *const c_char, *const c_char) -> i32,
    disable_implicit_vsock: CtxFn,
    add_vsock: unsafe extern "C" fn(u32, u32) -> i32,
    set_exec:
        unsafe extern "C" fn(u32, *const c_char, *const *const c_char, *const *const c_char) -> i32,
    start_enter: CtxFn,
}

/// Configures the VM and enters it: on success this never returns, and the process exits with the
/// guest command's status.
pub(crate) fn enter(args: &Args, start: &[String]) -> Result<(), String> {
    // SAFETY: libkrun is a C library whose load runs no initializer that touches Rust state.
    let lib = unsafe { Library::new(&args.libkrun) }
        .map_err(|e| format!("{}: {e}", args.libkrun.display()))?;
    let krun = load(&lib)?;
    let root = c_bytes(args.root.as_os_str().as_bytes())?;
    let share = c_bytes(args.share.as_bytes())?;
    let tag = c_bytes(TAG.as_bytes())?;
    let shell = c_bytes(b"/bin/sh")?;
    let start = start
        .iter()
        .map(|arg| c_bytes(arg.as_bytes()))
        .collect::<Result<Vec<_>, _>>()?;
    let env = GUEST_ENV
        .iter()
        .map(|var| c_bytes(var.as_bytes()))
        .collect::<Result<Vec<_>, _>>()?;
    let guest_argv: Vec<*const c_char> = start
        .iter()
        .map(|arg| arg.as_ptr())
        .chain([std::ptr::null()])
        .collect();
    let envp: Vec<*const c_char> = env
        .iter()
        .map(|var| var.as_ptr())
        .chain([std::ptr::null()])
        .collect();
    // SAFETY: the signatures match libkrun.h, and every pointer is a NUL-terminated string, or a
    // NULL-terminated array of them, that lives until the process ends.
    unsafe {
        let ctx = check((krun.create_ctx)(), "create_ctx")?;
        check((krun.set_log_level)(0), "set_log_level")?;
        check(
            (krun.set_vm_config)(ctx, args.cpus, args.ram_mib),
            "set_vm_config",
        )?;
        check((krun.set_root)(ctx, root.as_ptr()), "set_root")?;
        check(
            (krun.add_virtiofs)(ctx, tag.as_ptr(), share.as_ptr()),
            "add_virtiofs",
        )?;
        // TSI set explicitly: the implicit vsock decides by heuristics.
        check((krun.disable_implicit_vsock)(ctx), "disable_implicit_vsock")?;
        check((krun.add_vsock)(ctx, TSI_HIJACK_INET), "add_vsock")?;
        check(
            (krun.set_exec)(ctx, shell.as_ptr(), guest_argv.as_ptr(), envp.as_ptr()),
            "set_exec",
        )?;
        check((krun.start_enter)(ctx), "start_enter")?;
    }
    Ok(())
}

/// libkrun opens libkrunfw by its bare name, which the loader does not look for beside libkrun.
/// Without libkrun's folder on the loader's path, this re-runs `blok-vm` with it: set by whoever
/// starts `blok-vm`, it would not survive a system program in between (macOS drops `DYLD_*` there).
pub(crate) fn find_firmware_beside_libkrun(args: &Args) -> Result<(), String> {
    let Some(dir) = args
        .libkrun
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
    else {
        return Ok(());
    };
    let current = std::env::var_os(LOADER_PATH).unwrap_or_default();
    if std::env::split_paths(&current).any(|path| path == dir) {
        return Ok(());
    }
    let paths = std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&current));
    let joined = std::env::join_paths(paths).map_err(|e| format!("{LOADER_PATH}: {e}"))?;
    let me = std::env::current_exe().map_err(|e| format!("blok-vm's own path: {e}"))?;
    let err = std::process::Command::new(me)
        .args(std::env::args_os().skip(1))
        .env(LOADER_PATH, joined)
        .exec();
    Err(format!("re-running blok-vm: {err}"))
}

fn load(lib: &Library) -> Result<Krun, String> {
    // SAFETY: each symbol is read with its C signature from libkrun.h; `lib` outlives the process's
    // use of the pointers, since `enter` never returns once the VM starts.
    unsafe {
        Ok(Krun {
            create_ctx: *sym(lib, "krun_create_ctx")?,
            set_log_level: *sym(lib, "krun_set_log_level")?,
            set_vm_config: *sym(lib, "krun_set_vm_config")?,
            set_root: *sym(lib, "krun_set_root")?,
            add_virtiofs: *sym(lib, "krun_add_virtiofs")?,
            disable_implicit_vsock: *sym(lib, "krun_disable_implicit_vsock")?,
            add_vsock: *sym(lib, "krun_add_vsock")?,
            set_exec: *sym(lib, "krun_set_exec")?,
            start_enter: *sym(lib, "krun_start_enter")?,
        })
    }
}

unsafe fn sym<'lib, T>(
    lib: &'lib Library,
    name: &str,
) -> Result<libloading::Symbol<'lib, T>, String> {
    // SAFETY: the caller names the symbol's true type.
    unsafe { lib.get(name.as_bytes()) }.map_err(|e| format!("libkrun has no {name}: {e}"))
}

fn check(rc: i32, call: &str) -> Result<u32, String> {
    u32::try_from(rc).map_err(|_| format!("krun_{call} failed: {rc}"))
}

fn c_bytes(bytes: &[u8]) -> Result<CString, String> {
    CString::new(bytes).map_err(|_| format!("{} has a NUL byte", String::from_utf8_lossy(bytes)))
}
