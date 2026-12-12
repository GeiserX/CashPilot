use cashpilot_access_pages_api::{Decision, Operation, Outcome, Role};

#[test]
fn desktop_can_select_destinations_without_a_renderer() {
    use Decision::{Redirect, Unavailable};
    use Operation::{Login, Logout, Register, ShowLogin};

    assert_eq!(
        ShowLogin.decide(Role::Owner, false, false, None),
        Redirect("/onboarding")
    );
    for operation in [Login, Register, Logout] {
        assert_eq!(
            operation.decide(Role::Owner, true, false, None),
            Unavailable
        );
    }
    assert_eq!(
        Register.decide(Role::Owner, true, false, Some(Outcome::ViewerAdded)),
        Redirect("/settings")
    );
    assert_eq!(
        Register.decide(Role::Other, false, true, Some(Outcome::OwnerCreated)),
        Redirect("/setup")
    );
}
