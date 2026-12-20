//! `cpbackup decrypt FILE --out DIR | cpbackup keygen` (B14). See
//! [`cashpilot_desktop_backup::cpbackup`].

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = cashpilot_desktop_backup::cpbackup::run(
        &args,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
        &mut cashpilot_desktop_backup::cpbackup::read_secret,
        &mut cashpilot_desktop_backup::cpbackup::create_archive,
    );
    std::process::exit(code);
}
