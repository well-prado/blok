//! Build script compiling the single canonical `proto/blok/runtime/v1/runtime.proto`.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let protoc = protoc_bin_vendored::protoc_bin_path()?;
    // SAFETY: Cargo build scripts run single-threaded before invoking `tonic_build`.
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("PROTOC", protoc);
    }

    let proto_root = "../../proto";
    let proto_file = "../../proto/blok/runtime/v1/runtime.proto";

    tonic_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_protos(&[proto_file], &[proto_root])?;

    println!("cargo:rerun-if-changed={proto_file}");
    println!("cargo:rerun-if-changed={proto_root}");
    Ok(())
}
