use cashpilot_net_earnings::{Container, Earning, Inventory, Service, Snapshot, Worker};

pub fn base() -> Snapshot {
    Snapshot {
        config: [
            ("power_price_per_kwh".into(), "0.2".into()),
            ("power_currency".into(), "USD".into()),
        ]
        .into(),
        inventory: Some(Inventory::default()),
        ..Snapshot::default()
    }
}

pub fn measured(usd: f64) -> Earning {
    Earning {
        usd: Some(usd),
        measured: true,
    }
}

pub fn running(worker: i64, slug: &str, cpu: Option<f64>) -> Container {
    Container {
        worker_id: Some(worker),
        slug: slug.into(),
        status: "RUNNING".into(),
        cpu_percent: cpu,
        ..Container::default()
    }
}

pub fn fleet() -> Snapshot {
    let mut data = base();
    data.earned = [
        ("a".into(), measured(3.0)),
        ("b".into(), measured(0.0)),
        ("off".into(), measured(2.0)),
    ]
    .into();
    data.config.extend([
        ("worker_home_watts".to_owned(), "100".to_owned()),
        ("worker_1_watts".to_owned(), "30".to_owned()),
        ("worker_1_unmetered".to_owned(), "true".to_owned()),
        ("worker_vps_unmetered".to_owned(), " YES ".to_owned()),
    ]);
    data.inventory = Some(Inventory {
        workers: vec![
            Worker {
                id: 1,
                client_id: "home".into(),
                host_tdp_watts: Some(35.0),
                metered: None,
            },
            Worker {
                id: 2,
                client_id: "vps".into(),
                ..Worker::default()
            },
            Worker {
                id: 3,
                host_tdp_watts: Some(50.0),
                ..Worker::default()
            },
        ],
        containers: vec![
            Container {
                service: "b".into(),
                ..running(1, "a", Some(100.0))
            },
            Container {
                service: "b".into(),
                ..running(1, "", Some(100.0))
            },
            Container {
                status: "stopped".into(),
                ..running(1, "off", Some(500.0))
            },
            running(2, "a", Some(200.0)),
            running(3, "a", Some(0.0)),
        ],
    });
    data
}

pub fn devices() -> Snapshot {
    let mut data = base();
    let pool = Service {
        accrued: true,
        mining_category: true,
        external: true,
        ..Service::default()
    };
    data.earned = [
        (
            "device".into(),
            Earning {
                usd: Some(0.0),
                measured: false,
            },
        ),
        ("history".into(), measured(10.0)),
        ("pool".into(), measured(0.0)),
    ]
    .into();
    data.services = [
        (
            "device".into(),
            Service {
                gpu: true,
                miner: true,
                ..Service::default()
            },
        ),
        (
            "history".into(),
            Service {
                external: false,
                ..pool
            },
        ),
        ("pool".into(), pool),
        (
            "cpu".into(),
            Service {
                miner: true,
                mining_category: true,
                ..Service::default()
            },
        ),
    ]
    .into();
    for (name, watts) in [
        ("pool", "2"),
        ("history", "80"),
        ("device", "150"),
        ("cpu", "500"),
    ] {
        data.config
            .insert(format!("power_device_{name}_watts"), watts.into());
    }
    data.inventory.as_mut().unwrap().containers = vec![
        running(1, "device", None),
        running(1, "cpu", None),
        running(2, "other", Some(100.0)),
    ];
    data
}
