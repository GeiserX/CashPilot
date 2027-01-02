//! `peer <address>...`: what this container says about each address. For a live check.
#[tokio::main(flavor = "current_thread")]
async fn main() {
    for raw in std::env::args().skip(1) {
        let near = match raw.parse() {
            Ok(ip) => cashpilot_docker_peer::is_container_on_our_network(ip).await,
            Err(_) => false,
        };
        println!("{raw} {near}");
    }
}
