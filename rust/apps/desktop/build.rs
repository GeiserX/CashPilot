fn main() {
    #[cfg(feature = "gui")]
    {
        println!("cargo:rerun-if-changed=../web/dist-desktop");
        println!("cargo:rerun-if-changed=windows-app-manifest.xml");
        let windows = tauri_build::WindowsAttributes::new()
            .app_manifest(include_str!("windows-app-manifest.xml"));
        tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows))
            .expect("could not build Desktop application resources");
    }
}
