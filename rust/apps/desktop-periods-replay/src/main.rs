//! Forward one synthetic Desktop history from stdin to the period projection.
#![forbid(unsafe_code)]

use cashpilot_desktop_periods::project;
use cashpilot_earnings::{Amounts, Day, Reading, Stream};
use cashpilot_pricing::Rates;
use cashpilot_readings::PoolRow;
use serde::Deserialize;
use std::{error::Error, io};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    today: Day,
    display: String,
    fiat: Amounts,
    crypto_usd: Amounts,
    rows: Vec<Observation>,
    pools: Vec<Observation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    id: i64,
    platform: String,
    account: Option<String>,
    pool_hash: String,
    day: Day,
    balance: f64,
    currency: String,
    earned: Option<f64>,
    fx_rate_usd: Option<f64>,
}

impl Observation {
    fn into_row(self) -> Result<PoolRow, &'static str> {
        let stream = Stream::new(&self.platform, "desktop", self.account.as_deref())
            .map_err(|_| "invalid fixture stream")?;
        Ok(PoolRow {
            id: self.id,
            stream,
            pool_hash: self.pool_hash,
            reading: Reading {
                day: self.day,
                balance: self.balance,
                currency: self.currency,
                earned: self.earned,
                fx_rate_usd: self.fx_rate_usd,
            },
        })
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let fixture: Fixture = serde_json::from_reader(io::stdin().lock())?;
    let rates = Rates {
        fiat: fixture.fiat,
        crypto_usd: fixture.crypto_usd,
    };
    let mut rows = Vec::new();
    for close in fixture.rows {
        let row = close.into_row()?;
        if !row.pool_hash.is_empty() {
            return Err("unexpected pool label on an ordinary close".into());
        }
        rows.push((row.stream, row.reading));
    }
    let pools = fixture
        .pools
        .into_iter()
        .map(Observation::into_row)
        .collect::<Result<Vec<_>, _>>()?;
    let periods = project(&rows, &pools, fixture.today, &rates, &fixture.display)?;
    serde_json::to_writer(io::stdout().lock(), &periods)?;
    Ok(())
}
