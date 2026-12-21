use flate2::{Compression, write::GzEncoder};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

fn repo_root() -> PathBuf {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    for candidate in ["../../..", "../../../../server"] {
        let root = manifest.join(candidate);
        if root.join("services").is_dir() && root.join("app/i18n/en.json").is_file() {
            return root;
        }
    }
    panic!(
        "could not locate CashPilot services/ and app/i18n/ relative to {}",
        manifest.display()
    );
}

fn posix_rel(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn collect_catalog(root: &Path, rel: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let dir = root.join(rel);
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .collect::<Result<_, _>>()
        .unwrap_or_else(|e| panic!("read_dir entry {}: {e}", dir.display()));
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let child_rel = rel.join(&name);
        let child_abs = root.join(&child_rel);
        let ft = entry
            .file_type()
            .unwrap_or_else(|e| panic!("file_type {}: {e}", child_abs.display()));

        if rel.as_os_str().is_empty() && name_str.starts_with('_') {
            if name_str == "_ratings.yml" && child_abs.is_file() {
                println!("cargo:rerun-if-changed={}", child_abs.display());
                let bytes = fs::read(&child_abs)
                    .unwrap_or_else(|e| panic!("read {}: {e}", child_abs.display()));
                out.insert("_ratings.yml".to_owned(), bytes);
            } else if name_str == "_i18n" && ft.is_dir() {
                println!("cargo:rerun-if-changed={}", child_abs.display());
                let mut overlays: Vec<_> = fs::read_dir(&child_abs)
                    .unwrap_or_else(|e| panic!("read_dir {}: {e}", child_abs.display()))
                    .collect::<Result<_, _>>()
                    .unwrap();
                overlays.sort_by_key(|e| e.file_name());
                for ov in overlays {
                    let ov_rel = child_rel.join(ov.file_name());
                    let ov_abs = root.join(&ov_rel);
                    if ov_abs.is_file()
                        && matches!(
                            ov_abs.extension().and_then(|e| e.to_str()),
                            Some("yml" | "yaml")
                        )
                    {
                        println!("cargo:rerun-if-changed={}", ov_abs.display());
                        let bytes = fs::read(&ov_abs)
                            .unwrap_or_else(|e| panic!("read {}: {e}", ov_abs.display()));
                        out.insert(posix_rel(&ov_rel), bytes);
                    }
                }
            }
            continue;
        }

        if name_str.starts_with('_') {
            continue;
        }

        if ft.is_dir() {
            collect_catalog(root, &child_rel, out);
        } else if matches!(
            child_abs.extension().and_then(|e| e.to_str()),
            Some("yml" | "yaml")
        ) && child_abs.is_file()
        {
            println!("cargo:rerun-if-changed={}", child_abs.display());
            let bytes = fs::read(&child_abs)
                .unwrap_or_else(|e| panic!("read {}: {e}", child_abs.display()));
            out.insert(posix_rel(&child_rel), bytes);
        }
    }
}

fn collect_locales(dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .collect::<Result<_, _>>()
        .unwrap();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json") {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("UTF-8 locale filename");
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            out.insert(stem.to_owned(), bytes);
        }
    }
}

fn collect_static(root: &Path, rel: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let dir = root.join(rel);
    if !dir.is_dir() {
        return;
    }
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .collect::<Result<_, _>>()
        .unwrap();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let child_rel = rel.join(entry.file_name());
        let child_abs = root.join(&child_rel);
        let ft = entry
            .file_type()
            .unwrap_or_else(|e| panic!("file_type {}: {e}", child_abs.display()));
        if ft.is_dir() {
            collect_static(root, &child_rel, out);
        } else if child_abs.is_file() {
            println!("cargo:rerun-if-changed={}", child_abs.display());
            let bytes = fs::read(&child_abs)
                .unwrap_or_else(|e| panic!("read {}: {e}", child_abs.display()));
            out.insert(posix_rel(&child_rel), bytes);
        }
    }
}

fn write_bundle(dest: &Path, entries: &BTreeMap<String, Vec<u8>>) {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    for (key, data) in entries {
        let key_bytes = key.as_bytes();
        let key_len = u32::try_from(key_bytes.len()).expect("key len fits u32");
        let data_len = u32::try_from(data.len()).expect("data len fits u32");
        encoder.write_all(&key_len.to_le_bytes()).unwrap();
        encoder.write_all(key_bytes).unwrap();
        encoder.write_all(&data_len.to_le_bytes()).unwrap();
        encoder.write_all(data).unwrap();
    }
    let compressed = encoder.finish().unwrap();
    fs::write(dest, compressed).unwrap_or_else(|e| panic!("write {}: {e}", dest.display()));
}

fn main() {
    let root = repo_root();
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

    let mut catalog = BTreeMap::new();
    collect_catalog(&root.join("services"), Path::new(""), &mut catalog);
    write_bundle(&out_dir.join("catalog.bin.gz"), &catalog);

    let mut locales = BTreeMap::new();
    collect_locales(&root.join("app/i18n"), &mut locales);
    write_bundle(&out_dir.join("locales.bin.gz"), &locales);

    let mut templates = BTreeMap::new();
    for name in [
        "base.html",
        "dashboard.html",
        "api_docs.html",
        "_theme_prepaint.html",
        "_language_picker.html",
        "_base_path.html",
        "_i18n_scripts.html",
    ] {
        let path = root.join("app/templates").join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        templates.insert(name.to_owned(), fs::read(path).expect("read page template"));
    }
    write_bundle(&out_dir.join("templates.bin.gz"), &templates);

    let themes_src = root.join("app/themes.json");
    println!("cargo:rerun-if-changed={}", themes_src.display());
    let themes =
        fs::read(&themes_src).unwrap_or_else(|e| panic!("read {}: {e}", themes_src.display()));
    fs::write(out_dir.join("themes.json"), themes).expect("write themes.json");

    let mut static_files = BTreeMap::new();
    collect_static(&root.join("app/static"), Path::new(""), &mut static_files);
    write_bundle(&out_dir.join("static.bin.gz"), &static_files);
    // Preserve the source file clock alongside the bytes. The bundle itself
    // has no per-entry timestamps and its build date is not a validator.
    let mut mtimes = BTreeMap::new();
    for key in static_files.keys() {
        let modified = fs::metadata(root.join("app/static").join(key))
            .unwrap()
            .modified()
            .unwrap();
        let since_epoch = modified
            .duration_since(std::time::UNIX_EPOCH)
            .expect("static source predates epoch");
        let nanos = u64::try_from(since_epoch.as_nanos()).expect("source file time fits u64");
        mtimes.insert(key.clone(), nanos.to_le_bytes().to_vec());
    }
    write_bundle(&out_dir.join("static-times.bin.gz"), &mtimes);

    let openapi_src = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("../../compat/http/openapi.json");
    println!("cargo:rerun-if-changed={}", openapi_src.display());
    let openapi_raw =
        fs::read(&openapi_src).unwrap_or_else(|e| panic!("read {}: {e}", openapi_src.display()));
    let mut openapi_gz = GzEncoder::new(Vec::new(), Compression::default());
    openapi_gz.write_all(&openapi_raw).unwrap();
    fs::write(
        out_dir.join("openapi.json.gz"),
        openapi_gz.finish().unwrap(),
    )
    .expect("write openapi.json.gz");
}
