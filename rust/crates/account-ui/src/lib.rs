//! Presentation only. The host supplies a sanitized snapshot and owns each proposal.
#![forbid(unsafe_code)]

mod model;

pub use model::{
    Account, Change, CommittedReport, Figures, Pending, Preview, Response, ReviewResult, Scope,
    Screen, Selection, Source,
};

#[cfg(feature = "render")]
mod render;
#[cfg(feature = "render")]
pub use render::{CSS, review_result as review, screen};
