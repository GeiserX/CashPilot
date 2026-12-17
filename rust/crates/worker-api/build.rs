// Inject the three synthetic replay defaults when building from a checkout.
// A relocated binary never opens its builder's tree. Standalone harnesses
// without services can supply backup.catalog in their request-local Fixture.
use std::path::Path;

fn main() -> std::io::Result<()> {
    let roots = [
        "../../../services",
        "../../../server/services",
        "../../../../server/services",
    ];
    for root in roots {
        if !Path::new(root).is_dir() {
            continue;
        }
        println!("cargo:rerun-if-changed={root}");
        let catalog = cashpilot_catalog::Catalog::load(root)?;
        for slug in ["proxybase-xyz", "mysterium", "anyone-protocol"] {
            let image = catalog
                .get(slug)
                .and_then(|s| s.data()["docker"]["image"].as_str())
                .filter(|s| !s.is_empty() && !s.contains(char::is_whitespace))
                .ok_or_else(|| {
                    std::io::Error::other(format!("missing or invalid docker.image for {slug}"))
                })?;
            let key = slug.replace('-', "_").to_ascii_uppercase();
            println!("cargo:rustc-env=REPLAY_{key}={image}");
        }
        break;
    }
    Ok(())
}
