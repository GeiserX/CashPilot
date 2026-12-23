mod common;

use cashpilot_net_earnings::{Container, Earning, Service, Worker, energy_cost, estimate_watts};
use common::{base, devices, fleet, measured, running};

#[test]
fn active_and_idle_draw_are_nonnegative_and_allow_multicore() {
    assert_eq!(estimate_watts(-10.0, 100.0, 0), 40.0);
    assert_eq!(estimate_watts(50.0, -1.0, 2), 0.0);
    assert_eq!(estimate_watts(200.0, 100.0, 2), 140.0);
    assert_eq!(energy_cost(1000.0, 5.0, 0.2), 1.0);
    assert_eq!(energy_cost(100.0, -1.0, 2.0), 0.0);
}

#[test]
fn caps_apply_before_aggregation_and_unmetered_copies_are_free() {
    let mut data = fleet();
    let report = data.summarise(30);
    let rows = &report.services;
    // Worker 1 splits a 100 W ceiling. Worker 3 adds its own 20 W idle.
    assert_eq!(rows[0].watts, Some(70.0));
    assert_eq!(rows[0].break_even_price_per_kwh, Some(0.0595));
    assert!(!rows[0].unmetered);
    assert_eq!(rows[1].watts, Some(50.0));
    assert_eq!(rows[1].break_even_price_per_kwh, Some(0.0));
    assert_eq!(rows[2].watts, Some(0.0));
    assert_eq!(rows[2].watts_source, None);
    assert_eq!(report.negative_services, ["a", "b"]);
    assert_eq!(report.total_cost, Some(17.28));
    assert_eq!(report.total_net, Some(-12.28));
    data.config.remove("worker_home_watts");
    assert_eq!(data.summarise(1).services[1].watts, Some(15.0));
}

#[test]
fn stopped_copies_do_not_share_idle_but_unreported_running_services_do() {
    let mut data = base();
    data.earned.insert("a".into(), measured(1.0));
    data.config
        .insert("power_host_tdp_watts".into(), "20".into());
    data.inventory.as_mut().unwrap().containers = vec![
        running(1, "a", Some(0.0)),
        running(1, "other", None),
        Container {
            status: "exited".into(),
            ..running(1, "a", Some(100.0))
        },
        running(1, "", Some(100.0)),
    ];
    let report = data.summarise(1);
    assert_eq!(report.services.len(), 1);
    let row = &report.services[0];
    assert_eq!(row.watts, Some(4.0));
    assert_eq!(row.watts_source, Some("cpu_share"));
    assert!(!row.cost_attributable);
    assert_eq!(row.break_even_price_per_kwh, None);
    assert_eq!(report.total_cost, Some(0.0192));
}

#[test]
fn unknown_inventory_empty_inventory_and_no_tariff_have_different_totals() {
    let mut data = base();
    assert_eq!(data.summarise(30).total_net, Some(0.0));
    data.earned.insert("a".into(), measured(7.0));
    assert_eq!(data.summarise(30).total_net, Some(7.0));
    data.inventory = None;
    let report = data.summarise(30);
    assert!(report.watts_unavailable);
    assert_eq!(report.price_per_kwh, None);
    assert_eq!(report.total_gross, Some(7.0));
    assert_eq!(report.total_net, None);
    assert_eq!(report.total_cost, None);
    data.inventory = Some(Default::default());
    data.config
        .insert("power_price_per_kwh".into(), "oops".into());
    let report = data.summarise(30);
    assert!(!report.watts_unavailable);
    assert!(!report.cost_known);
    assert_eq!(report.services[0].watts, Some(0.0));
    assert_eq!(report.services[0].cost_quality, "unknown");
    assert_eq!(report.cost_unknown_for, ["a"]);
}

#[test]
fn priced_device_and_unpaid_miner_do_not_invent_a_net() {
    let mut data = devices();
    let report = data.summarise(30);
    assert_eq!(report.gross_unknown_for, ["device", "cpu"]);
    assert_eq!(report.cost_unknown_for, ["history", "cpu"]);
    assert_eq!(report.total_gross, Some(10.0));
    assert_eq!(report.total_cost, Some(21.888));
    assert_eq!(report.total_net, Some(-0.288));
    assert_eq!(report.negative_services, ["pool"]);
    assert_eq!(report.services[0].watts_source, Some("entered"));
    assert_eq!(report.services[2].break_even_price_per_kwh, Some(0.0));
    assert_eq!(report.services[2].gross_basis, "accrued");
    assert!(report.cost_unavailable_reason.unwrap().contains("CPU"));
    data.inventory.as_mut().unwrap().containers[1].cpu_percent = Some(100.0);
    let report = data.summarise(30);
    assert_eq!(report.services[3].watts, Some(52.0));
    assert_eq!(report.services[3].net, None);
    assert_eq!(report.total_net, Some(-0.288));
    assert_eq!(report.cost_unavailable_reason, None);
    data.inventory = None;
    let report = data.summarise(30);
    assert!(report.watts_unavailable && report.cost_known);
    assert_eq!(report.total_cost, Some(21.888));
    assert_eq!(report.services.len(), 3);
}

#[test]
fn mixed_metering_cannot_allocate_device_or_missing_cpu() {
    let mut data = devices();
    let inventory = data.inventory.as_mut().unwrap();
    inventory.workers.push(Worker {
        id: 2,
        metered: Some(false),
        ..Worker::default()
    });
    inventory
        .containers
        .extend([running(2, "device", None), running(2, "cpu", None)]);
    let report = data.summarise(30);
    assert_eq!(report.cost_unknown_for, ["device", "history", "cpu"]);
    data.inventory.as_mut().unwrap().containers.drain(..2);
    let report = data.summarise(30);
    for index in [0, 3] {
        assert!(report.services[index].unmetered);
        assert_eq!(report.services[index].cost, Some(0.0));
    }
    assert_eq!(report.cost_unavailable_reason, None);
}

#[test]
fn historical_stopped_container_supersedes_external_pool_and_baseline_is_unknown() {
    let mut data = devices();
    data.inventory.as_mut().unwrap().containers.push(Container {
        status: "stopped".into(),
        ..running(1, "pool", None)
    });
    data.earned.get_mut("pool").unwrap().measured = false;
    let report = data.summarise(1);
    assert_eq!(report.services[2].watts, Some(0.0));
    assert_eq!(report.services[2].gross, None);
    assert_eq!(report.total_net, None);
}

#[test]
fn legacy_tariff_converts_to_usd_and_fx_error_has_priority() {
    let mut data = base();
    data.earned.insert("a".into(), measured(2.0));
    data.config = [("electricity_price_per_kwh".into(), "0.2".into())].into();
    data.inventory
        .as_mut()
        .unwrap()
        .containers
        .push(running(1, "a", Some(100.0)));
    data.rates.fiat.insert("EUR".into(), 0.8);
    let report = data.summarise(-2);
    assert_eq!(report.price_per_kwh, Some(0.25));
    assert_eq!(report.total_net, Some(1.61));
    assert_eq!(report.window_days, 1);
    data.rates.fiat.clear();
    data.inventory = None;
    let report = data.summarise(30);
    assert!(report.fx_unavailable && report.watts_unavailable);
    assert_eq!(report.tariff_currency.as_deref(), Some("EUR"));
    assert!(
        report
            .cost_unavailable_reason
            .unwrap()
            .contains("EUR-to-USD")
    );
}

#[test]
fn unpaid_miner_alone_has_known_cost_and_no_gross_or_net() {
    let mut data = base();
    data.services.insert(
        "miner".into(),
        Service {
            miner: true,
            ..Service::default()
        },
    );
    data.inventory
        .as_mut()
        .unwrap()
        .containers
        .push(running(1, "miner", Some(0.0)));
    let report = data.summarise(1);
    assert_eq!(report.total_gross, None);
    assert_eq!(report.total_cost, Some(0.1248));
    assert_eq!(report.total_net, None);
    data.earned.insert(
        "miner".into(),
        Earning {
            usd: Some(0.0),
            measured: false,
        },
    );
    let report = data.summarise(1);
    assert_eq!(report.total_net, Some(-0.1248));
    assert_eq!(report.services[0].break_even_price_per_kwh, None);
}

#[test]
fn negative_and_totals_use_unrounded_amounts() {
    let mut data = base();
    data.config
        .insert("power_price_per_kwh".into(), "0.00001".into());
    for name in ["a", "b"] {
        data.earned.insert(name.into(), measured(0.0));
        data.inventory
            .as_mut()
            .unwrap()
            .containers
            .push(running(1, name, Some(300.0)));
    }
    let report = data.summarise(1);
    assert_eq!(report.services[0].net, Some(0.0));
    assert_eq!(report.total_net, Some(-0.0001));
    assert_eq!(report.negative_services, ["a", "b"]);
}

#[test]
fn ordinary_unread_copy_has_no_share_but_mixed_metering_is_unknown() {
    let mut data = base();
    data.earned.insert("app".into(), Earning::default());
    data.inventory
        .as_mut()
        .unwrap()
        .containers
        .push(running(1, "app", None));
    let report = data.summarise(1);
    assert_eq!(report.gross_unknown_for, ["app"]);
    assert_eq!(report.total_cost, Some(0.0));
    assert_eq!(report.total_net, None);

    let inventory = data.inventory.as_mut().unwrap();
    inventory.workers.push(Worker {
        id: 2,
        client_id: "remote".into(),
        metered: Some(false),
        ..Worker::default()
    });
    inventory.containers.push(running(2, "app", Some(100.0)));
    let report = data.summarise(1);
    assert_eq!(report.cost_unknown_for, ["app"]);
    assert_eq!(report.cost_unavailable_reason, None);
    data.config
        .insert("worker_remote_unmetered".into(), "false".into());
    assert_eq!(data.summarise(1).services[0].watts, Some(65.0));
}

#[test]
fn watts_unavailable_reason_uses_cashpilotclub_brand() {
    let mut data = fleet();
    data.config
        .insert("power_price_per_kwh".into(), "0.20".into());
    data.config.insert("power_currency".into(), "USD".into());
    data.inventory = None;
    let report = data.summarise(30);
    assert_eq!(
        report.cost_unavailable_reason.as_deref(),
        Some(
            "CashPilotClub could not reach its workers. Costs that need worker readings are unknown, not zero."
        )
    );
}
