//! Shared page policy. A Desktop host can disable default features to avoid
//! linking Axum, Leptos SSR and the server's static catalog adapters.
#![recursion_limit = "256"]

pub mod navigation;

#[cfg(feature = "ssr")]
pub mod browsers;
#[cfg(feature = "ssr")]
mod http;
#[cfg(feature = "ssr")]
pub mod layout;
#[cfg(feature = "ssr")]
mod providers;
#[cfg(feature = "ssr")]
mod render;

#[cfg(feature = "ssr")]
pub use http::{Caller, Fixture, routes, routes_protected};
#[cfg(feature = "ssr")]
pub use render::use_page_resources;
