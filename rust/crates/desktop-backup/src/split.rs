//! Re-exports of the shared `.cpbackup` archive split/verification helpers in
//! [`cashpilot_backup::archive`].

pub use cashpilot_backup::archive::{
    Entry, Header, MAX_ARCHIVE_BYTES, MAX_ARCHIVE_ENTRIES, MAX_STATE_BYTES, ManifestEntry, ROOT,
    go_quote, manifest_differences, read_entries, relative_archive, split_archives, tree_manifest,
};
