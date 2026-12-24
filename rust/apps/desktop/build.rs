#[cfg(feature = "gui")]
#[path = "screens_built.rs"]
mod screens;

fn main() {
    #[cfg(feature = "gui")]
    {
        println!("cargo:rerun-if-changed=build.rs");
        println!("cargo:rerun-if-changed=screens_built.rs");
        println!("cargo:rerun-if-changed=frontend/dist");
        println!("cargo:rerun-if-changed=windows-app-manifest.xml");
        if let Err(missing) = screens::built(std::path::Path::new("frontend/dist")) {
            eprintln!("error: {missing}");
            std::process::exit(1);
        }
        let windows = tauri_build::WindowsAttributes::new()
            .app_manifest(include_str!("windows-app-manifest.xml"));
        tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows))
            .expect("could not build Desktop application resources");
    }
}
