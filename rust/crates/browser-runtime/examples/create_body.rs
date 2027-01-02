//! Prints the create body of a browser, for the live check of the image:
//! `create_body <image> <fenced network> [start page]`.

use cashpilot_browser_runtime::{BrowserSpec, MIN_MEMORY_MB, Network, create_body};
use cashpilot_desktop_instances::InstanceId;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let image = args.next().ok_or("no image")?;
    let name = args.next().ok_or("no network")?;
    let body = create_body(&BrowserSpec {
        id: InstanceId::new("livecheck")?,
        image,
        network: Network::Fenced { name, dns: vec![] },
        memory_mb: MIN_MEMORY_MB,
        start_url: args.next(),
    })?;
    println!("{body}");
    Ok(())
}
