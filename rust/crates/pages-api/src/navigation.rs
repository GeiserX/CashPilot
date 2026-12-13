//! Decisions over trusted observations. No transport or rendering dependencies.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Owner,
    Writer,
    Viewer,
    Reader,
    Other,
}

impl From<&str> for Role {
    fn from(value: &str) -> Self {
        match value {
            "owner" => Self::Owner,
            "writer" => Self::Writer,
            "viewer" => Self::Viewer,
            "reader" => Self::Reader,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Page {
    Onboarding,
    Dashboard,
    Setup,
    Catalog,
    Settings,
    Import,
    Payouts,
    Activity,
    Fleet,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Render(Page),
    Login,
    SettingsImport,
    OwnerRequired,
}

impl Page {
    pub const ALL: [Self; 9] = [
        Self::Onboarding,
        Self::Dashboard,
        Self::Setup,
        Self::Catalog,
        Self::Settings,
        Self::Import,
        Self::Payouts,
        Self::Activity,
        Self::Fleet,
    ];

    pub const fn path(self) -> &'static str {
        match self {
            Self::Onboarding => "/onboarding",
            Self::Dashboard => "/",
            Self::Setup => "/setup",
            Self::Catalog => "/catalog",
            Self::Settings => "/settings",
            Self::Import => "/import",
            Self::Payouts => "/payouts",
            Self::Activity => "/activity",
            Self::Fleet => "/fleet",
        }
    }

    pub fn decide(self, role: Role, has_any_users: bool) -> Decision {
        match self {
            Self::Onboarding if has_any_users => Decision::Login,
            Self::Settings | Self::Import | Self::Payouts | Self::Activity
                if role != Role::Owner =>
            {
                Decision::OwnerRequired
            }
            Self::Import => Decision::SettingsImport,
            page => Decision::Render(page),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Navigation {
    pub tabs: &'static [Page],
    pub add_service: Option<Page>,
}

impl Role {
    /// Onboarding is standalone. Every other rendered page uses this order.
    pub fn navigation(self) -> Navigation {
        use Page::*;
        match self {
            Self::Owner => Navigation {
                tabs: &[Dashboard, Fleet, Catalog, Payouts, Activity, Settings],
                add_service: Some(Setup),
            },
            _ => Navigation {
                tabs: &[Dashboard, Fleet, Catalog, Setup],
                add_service: None,
            },
        }
    }
}
