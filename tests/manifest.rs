//! Guards the embedded application manifest against accidental compatibility regressions.

const MANIFEST: &str = include_str!("../resources/rustshot.manifest");

#[test]
fn declares_per_monitor_v2_dpi_awareness_with_a_windows_10_1607_fallback() {
    // Windows 10 1703+ reads dpiAwareness; 1607 only understands dpiAware "true/pm".
    assert!(MANIFEST.contains(">PerMonitorV2</dpiAwareness>"));
    assert!(MANIFEST.contains(">true/pm</dpiAware>"));
    assert!(
        MANIFEST.find("<dpiAware ").unwrap() < MANIFEST.find("<dpiAwareness ").unwrap(),
        "dpiAware must come first so newer Windows prefers dpiAwareness"
    );
}

#[test]
fn declares_windows_10_and_11_support_and_long_paths() {
    assert!(MANIFEST.contains("{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"));
    assert!(MANIFEST.contains(">true</longPathAware>"));
}
