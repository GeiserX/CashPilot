//! Each module holds the checks of one subject, and runs each check on broken text too.
#[cfg(unix)]
mod backup;
mod backup_page;
mod brand;
mod changelog;
mod claims;
mod compose;
mod credentials;
mod earnings;
#[cfg(unix)]
mod entrypoint;
mod guides;
mod images;
#[cfg(unix)]
mod install;
mod pages;
#[cfg(unix)]
mod restore;
mod settings_page;
#[cfg(unix)]
mod shell;
mod site;
mod telemetry;
#[cfg(unix)]
mod tunnel;
#[cfg(unix)]
mod tunnel_proxy;
mod unraid;
mod upgrading;
mod upgrading_links;
