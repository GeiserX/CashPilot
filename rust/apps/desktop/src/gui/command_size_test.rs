//! How large the commands of the page are.

use super::*;

/// The most that the future of a command may take. Larger work goes in a `Box::pin` inside the
/// command.
///
/// Windows gives the main thread 1 MB. In a release build the future of a command is on that stack
/// 33 times before it is on the heap: Tauri has it 3 times in its own future, and that one is 11
/// times in the frames from the handler down to the task (4 + 3 + 2 in the handler and in the two
/// `spawn`, 1 + 1 where tokio makes the task). The window needs about 51 KB below them. So this
/// limit takes 51 + 33 * 8 = 315 KB, and more than half of the stack stays free.
const LIMIT: usize = 8 * 1024;

/// The commands that answer at once have no future.
const AT_ONCE: [&str; 3] = ["desktop_info", "take_setup_resume", "takeover_status"];

/// An async function, with the types of its parameters in `Args`.
trait Command<Args> {
    const SIZE: usize;
}

macro_rules! command {
    ($($arg:ident)*) => {
        impl<F, R, $($arg),*> Command<($($arg,)*)> for F
        where
            F: Fn($($arg),*) -> R,
            R: Future,
        {
            const SIZE: usize = size_of::<R>();
        }
    };
}
command!(A);
command!(A B);
command!(A B C);
command!(A B C D);
command!(A B C D E);
command!(A B C D E G);
command!(A B C D E G H);

fn size<Args, C: Command<Args>>(_: C) -> usize {
    C::SIZE
}

macro_rules! sizes {
    ($($command:path),* $(,)?) => {
        [$((stringify!($command), size($command))),*]
    };
}

/// It counts the type and does not start the window, so it fails on every system.
#[test]
fn every_command_fits_on_the_stack_of_the_main_thread() {
    let sizes = sizes![
        start_note_shown,
        get_app_state,
        crate::money::get_credentials,
        crate::money::save_credentials,
        crate::money::test_service_credentials,
        crate::money::collect_service,
        crate::money::get_earnings_summary,
        crate::money::list_payouts,
        crate::money::record_payout,
        crate::money::remove_payout,
        crate::money::export_income_csv,
        crate::money::reminder_action,
        crate::money::preview_import,
        crate::money::apply_import,
        crate::deploy::preflight_service,
        crate::deploy::deploy_admin_step,
        crate::deploy::deploy_service,
        crate::deploy::deploy_service_leaving_route,
        crate::deploy::deploy_service_with_admin_approval,
        crate::deploy::deploy_service_wallet,
        crate::deploy::reveal_wallet_seed,
        crate::deploy::wallet_words_written,
        crate::deploy::accept_session_risk,
        crate::deploy::revoke_session_risk,
        crate::deploy::list_custom_services,
        crate::deploy::save_custom_service,
        crate::deploy::delete_custom_service,
        crate::deploy::export_compose,
        crate::fleet::get_fleet_state,
        crate::fleet::add_fleet_device,
        crate::fleet::remove_fleet_device,
        crate::fleet::get_mode_state,
        crate::fleet::start_as_lead,
        crate::fleet::switch_to_lead,
        crate::fleet::retry_server_commands_firewall_removal,
        crate::fleet::join_cash_pilot,
        crate::fleet::deploy_to_worker,
        crate::fleet::command_worker_copy,
        crate::services::start_service,
        crate::services::stop_service,
        crate::services::start_service_copy,
        crate::services::stop_service_copy,
        crate::services::get_logs,
        crate::services::get_copy_logs,
        crate::services::container_cli,
        crate::services::refresh_deployments,
        crate::services::enable_isolation,
        crate::services::plan_service_removal,
        crate::services::remove_service_report,
        crate::services::get_image_updates,
        crate::services::save_image_updates,
        crate::services::run_image_updates,
        crate::services::ignore_drift,
        crate::activity::get_activity,
        crate::activity::get_activity_detail,
        crate::activity::set_activity_enabled,
        crate::activity::delete_activity_data,
        crate::activity::refresh_activity_networks,
        crate::usage::get_usage,
        get_language_state,
        set_language,
        get_settings_state,
        save_settings,
        complete_onboarding,
        crate::shell::install_background_helper,
        crate::shell::remove_background_helper,
        crate::shell::background_helper_status,
        crate::shell::dismiss_release_notice,
        host_check,
        run_setup_step,
        restart_now,
        sign_out_now,
        start_docker_desktop,
        docker_desktop_engine_ready,
        open_windows_update,
        restart_to_firmware,
        setup_resume,
        cancel_setup,
        crate::system::copy_secret,
        crate::system::open_my_server,
        crate::system::open_link,
    ];

    let source = include_str!("../gui.rs");
    let (_, list) = source.split_once("tauri::generate_handler![").unwrap();
    let (list, _) = list.split_once(']').unwrap();
    let registered = list.split(',').map(str::trim);
    let registered: Vec<_> = registered
        .filter(|name| !name.is_empty() && !AT_ONCE.contains(name))
        .collect();
    let named: Vec<_> = sizes.iter().map(|(name, _)| *name).collect();
    assert_eq!(named, registered, "the commands here and in gui.rs");

    let large: Vec<_> = sizes.iter().filter(|(_, size)| *size > LIMIT).collect();
    assert!(large.is_empty(), "more than {LIMIT} bytes: {large:?}");
}
