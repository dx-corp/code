use std::env;
use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let proto_dir = manifest_dir.join("../../proto");
    // The public protocol's one source is mono's proto/deixicpublic/v1/sdk.proto.
    // The public Code mirror and the Maestro image carry it at proto/ beside
    // Maestro's own protos instead.
    let mono_public_proto = manifest_dir.join("../../../../proto/deixicpublic/v1/sdk.proto");
    let (public_proto_dir, public_proto) = if mono_public_proto.is_file() {
        let root = mono_public_proto
            .ancestors()
            .nth(3)
            .ok_or("public protocol path has no proto root")?
            .to_path_buf();
        (root, mono_public_proto)
    } else {
        (
            proto_dir.clone(),
            proto_dir.join("deixicpublic/v1/sdk.proto"),
        )
    };
    println!("cargo:rerun-if-changed={}", public_proto.display());
    let proto_file = proto_dir.join("maestro/v1/headless.proto");

    println!("cargo:rerun-if-changed=build.rs");
    embed_model_catalog(&manifest_dir)?;
    println!("cargo:rerun-if-changed={}", proto_file.display());

    let protoc = protoc_bin_vendored::protoc_bin_path()?;
    env::set_var("PROTOC", protoc);

    let mut config = prost_build::Config::new();
    config.extern_path(".google.protobuf.Value", "::prost_types::Value");
    config.extern_path(".google.protobuf.Struct", "::prost_types::Struct");
    config.extern_path(".google.protobuf.ListValue", "::prost_types::ListValue");
    config.extern_path(".google.protobuf.NullValue", "::prost_types::NullValue");
    // The public root goes first so a stale local copy under Maestro's proto/
    // cannot shadow it.
    let mut includes = vec![public_proto_dir];
    if !includes.contains(&proto_dir) {
        includes.push(proto_dir);
    }
    config.compile_protos(&[proto_file, public_proto], &includes)?;

    Ok(())
}

/// Embed the bundled model catalog as JSON, the format the runtime cache at
/// `~/.composer/models-catalog.json` uses, so both are read by one parser.
fn embed_model_catalog(manifest_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let source = manifest_dir.join("src/model_catalog.toml");
    println!("cargo:rerun-if-changed={}", source.display());
    let catalog: toml::Value = toml::from_str(&std::fs::read_to_string(source)?)?;
    let output = PathBuf::from(env::var("OUT_DIR")?).join("model_catalog.json");
    std::fs::write(output, serde_json::to_vec(&catalog)?)?;
    Ok(())
}
