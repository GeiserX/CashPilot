use cashpilot_pages_api::navigation::{Decision, Page, Role};

#[test]
fn every_desktop_destination_is_allowed_and_only_one_link_targets_setup() {
    for role in [
        Role::Owner,
        Role::Writer,
        Role::Viewer,
        Role::Reader,
        Role::Other,
    ] {
        let nav = role.navigation();
        let links: Vec<_> = nav.tabs.iter().copied().chain(nav.add_service).collect();
        for page in Page::ALL {
            let expected = matches!(page.decide(role, true), Decision::Render(_));
            assert_eq!(
                links.iter().filter(|&&p| p == page).count(),
                usize::from(expected)
            );
        }
        assert_eq!(nav.add_service.is_some(), role == Role::Owner);
        assert_eq!(
            Page::Onboarding.decide(role, false),
            Decision::Render(Page::Onboarding)
        );
    }
}
