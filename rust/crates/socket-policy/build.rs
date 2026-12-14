use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let services_dir = manifest_dir.join("../../../services");
    println!("cargo:rerun-if-changed={}", services_dir.display());
    emit_rerun_entries(&services_dir);

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let out_file = out_dir.join("embedded_services_dir.txt");
    // Embed all non-underscore YAML files under services/ so standalone binaries
    // can render the release policy without shipping services/ in the image.
    let mut files = Vec::new();
    collect_yaml_files(&services_dir, &mut files);
    files.sort();

    let mut code = String::from("pub const EMBEDDED_SERVICE_YAMLS: &[(&str, &str)] = &[\n");
    for path in &files {
        let rel = path
            .strip_prefix(&services_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let content = fs::read_to_string(path).unwrap_or_else(|e| {
            panic!("failed to read {}: {e}", path.display());
        });
        code.push_str(&format!("    ({rel:?}, {content:?}),\n"));
    }
    code.push_str("];\n");
    fs::write(out_dir.join("embedded_catalog.rs"), code).unwrap();
    fs::write(out_file, services_dir.display().to_string()).unwrap();
}

fn emit_rerun_entries(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        println!("cargo:rerun-if-changed={}", path.display());
        if path.is_dir() {
            emit_rerun_entries(&path);
        }
    }
}

fn collect_yaml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_yaml_files(&path, out);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && !name.starts_with('_')
            && (name.ends_with(".yml") || name.ends_with(".yaml"))
        {
            out.push(path);
        }
    }
}
