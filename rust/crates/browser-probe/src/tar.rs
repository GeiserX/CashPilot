/// The plain files of an archive, by the last part of their name. `None` when the archive is
/// cut off or damaged.
pub fn files(mut archive: &[u8]) -> Option<Vec<(&str, &[u8])>> {
    let mut files = Vec::new();
    loop {
        let (header, rest) = archive.split_at_checked(512)?;
        if header.iter().all(|&byte| byte == 0) {
            return Some(files);
        }
        let size = octal(&header[124..136])?;
        let data = rest.get(..size)?;
        // Links, folders and the extra headers for long names and dates are passed over.
        if matches!(header[156], b'0' | 0) {
            let name = header[..100].split(|&byte| byte == 0).next()?;
            let name = std::str::from_utf8(name).ok()?;
            files.push((name.rsplit('/').next()?, data));
        }
        archive = rest.get(size.checked_next_multiple_of(512)?..)?;
    }
}

fn octal(field: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(field).ok()?;
    usize::from_str_radix(text.trim_matches(['\0', ' ']), 8).ok()
}
