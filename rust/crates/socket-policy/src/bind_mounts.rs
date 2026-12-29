//! Shared lexical checks for host bind-mount allowlists.
//!
//! Used by both `cashpilot-socket-proxy` (at startup) and `cashpilot-worker`
//! (on deploy validation). Comparison is purely lexical: the socket proxy runs
//! in its own container filesystem and cannot inspect host bind-mount folders
//! to resolve host symlinks.

/// Lexically normalize an absolute POSIX path for nesting comparison:
/// collapse repeated slashes, resolve `.` and `..` segments, and strip
/// trailing slashes (preserving `"/"` for root).
///
/// Returns `None` for non-absolute paths.
pub fn normalize_posix_path(path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        Some("/".to_owned())
    } else {
        Some(format!("/{}", parts.join("/")))
    }
}

fn is_normalized_inside(inner: &str, outer: &str) -> bool {
    inner != outer
        && (outer == "/"
            || inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('/')))
}

/// Return `true` when `inner` sits strictly inside `outer` (not equal to it),
/// comparing normalized POSIX path components so `/data2` is never treated as
/// inside `/data`.
pub fn path_inside(inner: &str, outer: &str) -> bool {
    let (Some(norm_inner), Some(norm_outer)) =
        (normalize_posix_path(inner), normalize_posix_path(outer))
    else {
        return false;
    };
    is_normalized_inside(&norm_inner, &norm_outer)
}

/// Return the first `(outer, inner)` pair in `paths` where `inner` sits
/// strictly inside `outer`, preserving the caller's original path strings.
///
/// Identical paths (even if spelled differently before normalization, such as
/// `/data` and `/data/`) are not considered nested.
pub fn find_nested_pair<'a, S: AsRef<str>>(paths: &'a [S]) -> Option<(&'a str, &'a str)> {
    let normalized: Vec<(&'a str, Option<String>)> = paths
        .iter()
        .map(|p| {
            let raw = p.as_ref();
            (raw, normalize_posix_path(raw))
        })
        .collect();

    for (i, (raw_a, norm_a)) in normalized.iter().enumerate() {
        let Some(na) = norm_a.as_deref() else {
            continue;
        };
        for (raw_b, norm_b) in &normalized[i + 1..] {
            let Some(nb) = norm_b.as_deref() else {
                continue;
            };
            if na == nb {
                continue;
            }
            if is_normalized_inside(nb, na) {
                return Some((*raw_a, *raw_b));
            }
            if is_normalized_inside(na, nb) {
                return Some((*raw_b, *raw_a));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{find_nested_pair, normalize_posix_path, path_inside};

    #[test]
    fn normalize_handles_trailing_slashes_dots_and_dotdot() {
        assert_eq!(normalize_posix_path(""), None);
        assert_eq!(normalize_posix_path("relative/path"), None);
        assert_eq!(normalize_posix_path("/").as_deref(), Some("/"));
        assert_eq!(normalize_posix_path("///").as_deref(), Some("/"));
        assert_eq!(normalize_posix_path("/data/").as_deref(), Some("/data"));
        assert_eq!(
            normalize_posix_path("/data//sub/").as_deref(),
            Some("/data/sub")
        );
        assert_eq!(
            normalize_posix_path("/data/./sub").as_deref(),
            Some("/data/sub")
        );
        assert_eq!(
            normalize_posix_path("/data/a/../sub").as_deref(),
            Some("/data/sub")
        );
        assert_eq!(normalize_posix_path("/data/..").as_deref(), Some("/"));
    }

    #[test]
    fn path_inside_respects_component_boundaries_and_normalization() {
        assert!(path_inside("/data/sub", "/data"));
        assert!(path_inside("/data/sub/", "/data/"));
        assert!(path_inside("/data/./sub", "/data"));
        assert!(path_inside("/data/a/../sub", "/data"));
        assert!(path_inside("/data", "/"));

        assert!(!path_inside("/data2", "/data"));
        assert!(!path_inside("/data", "/data"));
        assert!(!path_inside("/data/", "/data"));
        assert!(!path_inside("/", "/"));
        assert!(!path_inside("data/sub", "/data"));
    }

    #[test]
    fn find_nested_pair_detects_nesting_and_allows_disjoint_or_duplicates() {
        assert_eq!(
            find_nested_pair(&["/data", "/data/sub"]),
            Some(("/data", "/data/sub"))
        );
        assert_eq!(
            find_nested_pair(&["/data/sub", "/data"]),
            Some(("/data", "/data/sub"))
        );
        assert_eq!(
            find_nested_pair(&["/data/", "/data/sub"]),
            Some(("/data/", "/data/sub"))
        );
        assert_eq!(
            find_nested_pair(&["/data", "/data/./sub"]),
            Some(("/data", "/data/./sub"))
        );
        assert_eq!(
            find_nested_pair(&["/data", "/data/a/../sub"]),
            Some(("/data", "/data/a/../sub"))
        );
        assert_eq!(
            find_nested_pair(&["/data/a/..", "/data/sub"]),
            Some(("/data/a/..", "/data/sub"))
        );
        assert_eq!(find_nested_pair(&["/", "/data"]), Some(("/", "/data")));

        // Duplicates and different spellings of the same path are not nested.
        assert_eq!(find_nested_pair(&["/data", "/data"]), None);
        assert_eq!(find_nested_pair(&["/data", "/data/"]), None);
        assert_eq!(find_nested_pair(&["/data", "/data/./"]), None);
        assert_eq!(find_nested_pair(&["/data", "/data/a/.."]), None);

        // Shared string prefixes and sibling folders are allowed.
        assert_eq!(find_nested_pair(&["/data", "/data2"]), None);
        assert_eq!(
            find_nested_pair(&["/mnt/user/storj/identity", "/mnt/user/storj/data"]),
            None
        );
    }
}
