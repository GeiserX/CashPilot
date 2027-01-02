/// The plain files in `folder` (`""` or `"name/"`), by their path there, so a file in a deeper
/// folder cannot pass for one that is directly in it.
/// Docker puts one folder or one file into an archive and starts each name with it. `None` when
/// the archive is cut off or damaged, or when a file has a name that only an extra header holds.
pub fn files<'a>(mut archive: &'a [u8], folder: &str) -> Option<Vec<(&'a str, &'a [u8])>> {
    let mut files = Vec::new();
    loop {
        let (header, rest) = archive.split_at_checked(512)?;
        if header.iter().all(|&byte| byte == 0) {
            return Some(files);
        }
        let size = octal(&header[124..136])?;
        let data = rest.get(..size)?;
        match header[156] {
            b'0' | 0 => {
                // The first part of a name that is too long for the field.
                if &header[257..263] == b"ustar\0" && header[345] != 0 {
                    return None;
                }
                let name = header[..100].split(|&byte| byte == 0).next()?;
                let name = std::str::from_utf8(name).ok()?;
                if let Some(name) = name.strip_prefix(folder) {
                    files.push((name, data));
                }
            }
            b'L' | b'K' => return None,
            b'x' | b'g' if renames(data) => return None,
            // Folders, links and the extra headers for dates.
            _ => {}
        }
        archive = rest.get(size.checked_next_multiple_of(512)?..)?;
    }
}

/// An extra header that changes the name or the size of the file behind it. Its lines are
/// `<length> <key>=<value>`.
fn renames(header: &[u8]) -> bool {
    header.split(|&byte| byte == b'\n').any(|line| {
        let key = line.splitn(2, |&byte| byte == b' ').nth(1);
        key.is_some_and(|key| {
            [&b"path="[..], b"linkpath=", b"size=", b"GNU.sparse."]
                .iter()
                .any(|name| key.starts_with(name))
        })
    })
}

fn octal(field: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(field).ok()?;
    usize::from_str_radix(text.trim_matches(['\0', ' ']), 8).ok()
}
