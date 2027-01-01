//! Each module holds the checks of one subject, and runs each check on broken text too.
#[cfg(unix)]
mod backup;
mod backup_page;
mod brand;
mod changelog;
mod claims;
mod compose;
mod credentials;
#[cfg(unix)]
mod entrypoint;
mod images;
#[cfg(unix)]
mod install;
mod pages;
#[cfg(unix)]
mod restore;
#[cfg(unix)]
mod shell;
mod site;
#[cfg(unix)]
mod tunnel;
mod upgrading;
mod upgrading_links;
