fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto/xray");
    let protoc = protoc_bin_vendored::protoc_bin_path()?;
    let mut config = tonic_prost_build::Config::new();
    config.protoc_executable(protoc);
    config.include_file("_includes.rs");
    tonic_prost_build::configure()
        .build_server(false)
        .compile_with_config(
            config,
            &[
                "proto/xray/app/proxyman/command/command.proto",
                "proto/xray/app/router/command/command.proto",
                "proto/xray/app/router/config.proto",
                "proto/xray/proxy/vless/outbound/config.proto",
            ],
            &["proto/xray"],
        )?;
    Ok(())
}
