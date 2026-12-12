//! Access-page presentation policy. Desktop can disable the default SSR feature.
pub use cashpilot_pages_api::navigation::Role;

#[cfg(feature = "ssr")]
mod http;
#[cfg(feature = "ssr")]
mod render;
#[cfg(feature = "ssr")]
pub use http::{Caller, Fixture, routes};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    ShowLogin,
    ShowRegister,
    Login,
    Register,
    Logout,
}

/// A single final observation from the host, scoped to this operation.
/// No input fields or successful results are inferred from an HTTP request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "ssr",
    derive(serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum Outcome {
    LoginAccepted,
    LoginDenied,
    CaptchaMissing,
    CaptchaRejected,
    CaptchaUnavailable,
    RateLimited,
    SetupDenied,
    SetupRearmed,
    SetupConflict,
    InvalidUsername,
    Mismatch,
    TooShort,
    Taken,
    OwnerConflict,
    OwnerCreated,
    ViewerAdded,
    LogoutComplete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Page {
    Login,
    FirstOwner,
    AddUser,
    /// The first-run title remains, but the setup prompt disappears.
    OwnerConflict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Show(Page),
    Error(Page, u16, &'static str),
    Detail(u16, &'static str),
    Redirect(&'static str),
    RateLimited,
    Unavailable,
}

impl Operation {
    pub fn decide(
        self,
        role: Role,
        has_any_users: bool,
        private_network: bool,
        outcome: Option<Outcome>,
    ) -> Decision {
        use Decision::{Detail, Error, Redirect, Show, Unavailable};
        use Operation::*;
        use Outcome::*;
        match self {
            ShowLogin if !has_any_users => Redirect("/onboarding"),
            ShowLogin if role != Role::Other => Redirect("/"),
            ShowLogin => Show(Page::Login),
            Login => match outcome {
                Some(LoginAccepted) => Redirect("/"),
                Some(LoginDenied) => Error(Page::Login, 401, "auth.error.login"),
                Some(CaptchaMissing | CaptchaRejected) => {
                    Error(Page::Login, 400, "auth.captcha.retry")
                }
                Some(CaptchaUnavailable) => Error(Page::Login, 400, "auth.captcha.unavailable"),
                Some(RateLimited) => Decision::RateLimited,
                _ => Unavailable,
            },
            Logout => match outcome {
                Some(LogoutComplete) => Redirect("/login"),
                _ => Unavailable,
            },
            ShowRegister | Register if has_any_users && role != Role::Owner => {
                if self == ShowRegister {
                    Redirect("/login")
                } else {
                    Detail(403, "auth.error.owner_only")
                }
            }
            ShowRegister | Register if !has_any_users && !private_network => {
                Detail(403, "api.first_run_setup_only_allowed")
            }
            ShowRegister | Register => {
                let page = if has_any_users {
                    Page::AddUser
                } else {
                    Page::FirstOwner
                };
                if self == ShowRegister {
                    return Show(page);
                }
                match outcome {
                    Some(SetupDenied) if !has_any_users => {
                        Detail(403, "api.first_run_setup_requires_setup")
                    }
                    Some(SetupRearmed) if !has_any_users => Detail(403, "auth.setup_token.written"),
                    Some(SetupConflict) if !has_any_users => Detail(409, "auth.error.exists"),
                    Some(InvalidUsername) => Error(page, 400, "auth.error.username"),
                    Some(Mismatch) => Error(page, 400, "auth.error.mismatch"),
                    Some(TooShort) => Error(page, 400, "auth.error.short"),
                    Some(Taken) => Error(page, 400, "auth.error.taken"),
                    Some(OwnerConflict) if !has_any_users => {
                        Error(Page::OwnerConflict, 409, "auth.error.exists")
                    }
                    Some(OwnerCreated) if !has_any_users => Redirect("/setup"),
                    Some(ViewerAdded) if has_any_users => Redirect("/settings"),
                    _ => Unavailable,
                }
            }
        }
    }
}
