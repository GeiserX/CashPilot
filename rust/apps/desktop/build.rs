fn main() {
    #[cfg(feature = "gui")]
    {
        println!("cargo:rerun-if-changed=../web/dist");
        tauri_build::build();
    }
}
