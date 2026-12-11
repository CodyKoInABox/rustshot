fn main() {
    println!("cargo:rerun-if-changed=resources/rustshot.manifest");
    println!("cargo:rerun-if-changed=resources/rustshot.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    println!("cargo:rerun-if-changed=resources/rustshot-tray.png");

    decode_tray_icon();

    let package_version = std::env::var("CARGO_PKG_VERSION")
        .expect("Cargo always provides the package version to build scripts");
    let numeric_version = package_version
        .split_once('-')
        .map_or(package_version.as_str(), |(version, _)| version);
    let expected_manifest_version = format!("version=\"{numeric_version}.0\"");
    assert!(
        include_str!("resources/rustshot.manifest").contains(&expected_manifest_version),
        "resources/rustshot.manifest must contain {expected_manifest_version}"
    );

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("resources/rustshot.ico");
        resource.set_manifest_file("resources/rustshot.manifest");
        resource
            .compile()
            .expect("failed to embed the Windows application manifest");
    }
}

/// Decodes the tray PNG to raw RGBA once at build time, so the executable
/// needs no PNG decoder and does no decoding work at startup.
fn decode_tray_icon() {
    let png_bytes = std::fs::read("resources/rustshot-tray.png").expect("read the tray icon PNG");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder
        .read_info()
        .expect("decode the tray icon PNG header");
    let mut rgba = vec![
        0;
        reader
            .output_buffer_size()
            .expect("tray icon size fits memory")
    ];
    let info = reader
        .next_frame(&mut rgba)
        .expect("decode the tray icon PNG pixels");
    assert_eq!(
        (info.color_type, info.bit_depth),
        (png::ColorType::Rgba, png::BitDepth::Eight),
        "the tray icon must decode to 8-bit RGBA"
    );
    rgba.truncate(info.buffer_size());
    let out_dir = std::path::PathBuf::from(
        std::env::var_os("OUT_DIR").expect("Cargo always provides OUT_DIR to build scripts"),
    );
    std::fs::write(out_dir.join("rustshot-tray.rgba"), &rgba).expect("write the tray icon RGBA");
    std::fs::write(
        out_dir.join("rustshot-tray-size.rs"),
        format!("({}, {})", info.width, info.height),
    )
    .expect("write the tray icon size");
}
