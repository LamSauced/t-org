fn main() {
    // App commands get their own permissions (allow-<command>), granted only to
    // the bundled launcher page (capabilities/launcher.json), never to server pages.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "get_state",
            "start_host",
            "create_admin",
            "connect",
            "open_app",
            "set_autostart",
            "pair_server",
            "connect_paired",
            "switch_server",
        ]),
    ))
    .expect("tauri build failed");
}
