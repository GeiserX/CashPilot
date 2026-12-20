//! The service catalog the worker reads its catalog-driven routes from.
//!
//! 3.x loads `services/` beside its `app/` folder (`app/catalog.py:33`), which the worker image
//! ships (`Dockerfile.worker` `COPY services/`). The Rust worker reads the same folder: the
//! `CASHPILOT_SERVICES_DIR` override, else `services` under the working folder (`/app` in the
//! image), else the catalog bundled into the binary at build time
//! ([`crate::state::bundled_catalog`]). Nothing is read from the source tree at run time.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use cashpilot_catalog::Catalog;

/// The catalog this worker serves, from the first folder that holds services.
pub fn load(services_dir: Option<&Path>) -> Arc<Catalog> {
    let candidates = [
        services_dir.map(Path::to_path_buf),
        Some(PathBuf::from("services")),
    ];
    for dir in candidates.into_iter().flatten() {
        if dir.is_dir()
            && let Ok(catalog) = Catalog::load(&dir)
            && !catalog.services().is_empty()
        {
            return Arc::new(catalog);
        }
    }
    crate::state::bundled_catalog()
}
