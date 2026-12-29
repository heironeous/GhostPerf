//! Embeds GhostPerf's icons and version info into the single Windows executable
//! (`GhostPerf.exe`). Does nothing on non-Windows targets.
//!
//! Icon resource IDs:
//! - ID 1 (Explorer / Start Menu / tray idle icon): `ghostperf.ico`
//! - ID 2 (tray recording icon with red dot): `ghostperf-recording.ico`
//! - ID 3 (Session Viewer window icon, also Start Menu icon index 2): `ghostperf-ui.ico`

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let idle = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/icon/ghostperf.ico"
        );
        let recording = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/icon/ghostperf-recording.ico"
        );
        let ui = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/icon/ghostperf-ui.ico"
        );
        println!("cargo:rerun-if-changed={idle}");
        println!("cargo:rerun-if-changed={recording}");
        println!("cargo:rerun-if-changed={ui}");
        winresource::WindowsResource::new()
            .set_icon(idle) // resource ID 1 — matches tray::icons::IDLE_RESOURCE_ID
            .set_icon_with_id(recording, "2") // matches tray::icons::RECORDING_RESOURCE_ID
            .set_icon_with_id(ui, "3") // matches ui::icon::RESOURCE_ID
            .set("ProductName", "GhostPerf")
            .set("FileDescription", "GhostPerf")
            .compile()
            .expect("failed to embed Windows resources (icons/version info)");
    }
}
