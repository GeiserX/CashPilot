//! The firewall of this computer. Only Windows needs a rule for a program.

#[cfg(not(windows))]
use cashpilot_desktop_native::firewall::NoWindowsFirewall;
use cashpilot_desktop_native::firewall::{ElevatedError, FirewallHost, FirewallState};

pub struct ThisFirewall;

#[cfg(not(windows))]
impl FirewallHost for ThisFirewall {
    fn is_windows(&self) -> bool {
        NoWindowsFirewall.is_windows()
    }

    fn read_rule(&self, name: &str) -> Result<FirewallState, String> {
        NoWindowsFirewall.read_rule(name)
    }

    fn run_elevated(&self, script: &str) -> Result<(), ElevatedError> {
        NoWindowsFirewall.run_elevated(script)
    }
}

#[cfg(windows)]
impl FirewallHost for ThisFirewall {
    fn is_windows(&self) -> bool {
        true
    }

    fn read_rule(&self, name: &str) -> Result<FirewallState, String> {
        use cashpilot_desktop_native::firewall::{firewall_check_script, parse_firewall_state};
        let out = cashpilot_desktop_firewall::windows::run_script(&firewall_check_script(name));
        parse_firewall_state(out.map_err(|e| e.to_string())?.as_bytes())
    }

    /// Windows asks the user. A no comes back as [`EXIT_CANCELLED`].
    fn run_elevated(&self, script: &str) -> Result<(), ElevatedError> {
        use cashpilot_desktop_app::FirewallError;
        use cashpilot_desktop_native::firewall::EXIT_CANCELLED;
        let done = cashpilot_desktop_firewall::windows::run_script_as_admin(script);
        done.map(drop).map_err(|e| ElevatedError {
            exit_code: matches!(e, FirewallError::ElevationCancelled(_)).then_some(EXIT_CANCELLED),
            message: e.to_string(),
        })
    }
}
