use serde_json::Value;

/// Map a worker heartbeat (Rust ARCH or platform.machine()) to a catalog key.
pub fn arch_family(machine: &str) -> Option<&'static str> {
    match machine.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => Some("amd64"),
        "aarch64" | "arm64" | "arm64-v8a" | "armv8l" => Some("arm64"),
        "armv7l" | "armv6l" | "armhf" | "armeabi-v7a" | "arm" => Some("arm"),
        _ => None,
    }
}

/// Only an explicit override replaces the caller's default or recorded image.
pub fn image_override<'a>(docker: &'a Value, machine: Option<&str>) -> Option<&'a str> {
    let family = arch_family(machine?)?;
    docker["image_by_arch"][family]
        .as_str()
        .map(str::trim)
        .filter(|image| !image.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn worker_names_select_only_supported_families() {
        let docker = json!({"image_by_arch":{"arm64":" a64 ","arm":"a32","amd64":"x64","riscv64":"unknown"}});
        for (expected, names) in [
            ("x64", &["x86_64", "amd64"][..]),
            (
                "a64",
                &["aarch64", " AArch64 ", "arm64", "arm64-v8a", "armv8l"],
            ),
            ("a32", &["arm", "armv6l", "armv7l", "armhf", "armeabi-v7a"]),
        ] {
            for &name in names {
                assert_eq!(
                    image_override(&docker, Some(name)),
                    Some(expected),
                    "{name}"
                );
            }
        }
        for machine in [None, Some(""), Some("riscv64"), Some("i386")] {
            assert_eq!(image_override(&docker, machine), None);
        }
        for absent in [json!({}), json!({"image_by_arch":{"arm64":"  "}})] {
            assert_eq!(image_override(&absent, Some("aarch64")), None);
        }
    }
}
