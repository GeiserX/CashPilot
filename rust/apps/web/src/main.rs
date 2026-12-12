fn main() -> std::process::ExitCode {
    let mut args = std::env::args().skip(1);
    let hydrate = match args.next().as_deref() {
        None => false,
        Some("--hydrate") if args.next().is_none() => true,
        _ => {
            eprintln!("usage: cashpilot-web [--hydrate]");
            return std::process::ExitCode::FAILURE;
        }
    };
    println!("{}", cashpilot_web::render_document(hydrate));
    std::process::ExitCode::SUCCESS
}
