use super::{Heat, Value, json, money, round};
use cashpilot_i18n::decimal;

pub(super) struct Machine {
    pub name: String,
    pub gross: Option<f64>,
    pub measured: bool,
    pub watts: Option<f64>,
    pub metered: bool,
    pub dedicated: bool,
    pub rent: Option<f64>,
    pub rent_unpriced: bool,
}

fn describe(
    row: &mut Value,
    key: &str,
    mut params: Value,
    translate: bool,
    locale: &str,
    tr: &dyn Fn(&str, &Value) -> String,
) {
    let key = format!("machine_economics.{key}");
    let mut formatted = params.clone();
    let mut amounts = Vec::new();
    for (k, value) in params.as_object_mut().into_iter().flatten() {
        if k != "n"
            && let Some(n) = value.as_f64()
        {
            formatted[k.as_str()] = json!(decimal(locale, n, 2));
            *value = json!(money(n));
            amounts.push(k.clone());
        }
    }
    row["summary"] = json!(tr(&key, &formatted));
    if translate {
        amounts.sort();
        row["summary_i18n"] = json!({"key":key,"params":params,"money":amounts});
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}
fn amount(value: f64) -> Value {
    if value > 0.0 {
        json!(value)
    } else {
        json!("none")
    }
}

impl Machine {
    pub fn assess(
        &self,
        price: Option<f64>,
        price_unpriced: bool,
        heat: &Heat,
        locale: &str,
        tr: &dyn Fn(&str, &Value) -> String,
    ) -> Value {
        let name = &self.name;
        let mut row = json!({"machine":name,"verdict":"unknown","monthly_gross":self.gross.map(money),
            "monthly_cost":null,"monthly_net":null,"break_even_watts":null,"watts":self.watts});
        let Some(gross) = self.gross else {
            describe(
                &mut row,
                "not_reporting_cashpilot_cannot_see",
                json!({"name":name}),
                false,
                locale,
                tr,
            );
            return row;
        };
        let rent = self.rent.filter(|r| r.is_finite() && *r > 0.0);
        if self.rent_unpriced {
            row["gross_unread"] = json!(!self.measured);
            describe(
                &mut row,
                "rent_no_rate",
                json!({"name":name}),
                false,
                locale,
                tr,
            );
            return row;
        }
        let heating = !heat.parsed.is_null();
        if heating {
            row["heat"] = heat.parsed.clone();
            row["heat_credit"] = Value::Null;
        }
        let draw = self.watts.filter(|w| *w > 0.0);
        let missing = if price_unpriced {
            if draw.is_some() { "rate" } else { "power_draw" }
        } else if price.is_none() {
            "price"
        } else {
            "power_draw"
        };
        let power = draw.zip(price).filter(|_| self.metered);
        if rent.is_none() && !self.metered {
            row["verdict"] = json!("not_metered");
            row.as_object_mut().unwrap().remove("break_even_watts");
            if heating {
                row["heat_credit"] = json!(0.0)
            }
            describe(
                &mut row,
                "not_billed_kilowatt_hour_electricity",
                json!({"name":name}),
                false,
                locale,
                tr,
            );
            return row;
        }
        if rent.is_none()
            && self.measured
            && let Some(watts) = draw
        {
            let base = gross / (watts / 1000.0 * 730.0);
            row["break_even_price_per_kwh"] = json!(money(base));
            row["quality"] = json!("estimated");
            heat.break_even(&mut row, base);
        }
        if rent.is_none() && power.is_none() {
            if self.measured && draw.is_some() && gross <= 0.0 {
                describe(
                    &mut row,
                    "earned_nothing_measurable",
                    json!({"name":name}),
                    false,
                    locale,
                    tr,
                );
            } else {
                describe(
                    &mut row,
                    "earned_last_month_without_cashpilot",
                    json!({"name":name,"gross":gross,"missing":missing}),
                    true,
                    locale,
                    tr,
                );
            }
            return row;
        }

        let mut electricity = 0.0;
        let mut credit = 0.0;
        row["dedicated"] = json!(self.dedicated);
        if let Some((watts, price)) = power {
            let kwh = watts / 1000.0 * 730.0;
            electricity = kwh * price;
            credit = heat.credit(kwh, price);
            row["price_per_kwh"] = json!(price);
            row["watts"] = json!(round(watts, 1));
            row["quality"] = json!("estimated");
            if heating {
                row["heat_credit"] = json!(money(credit))
            }
            if rent.is_none() {
                row["break_even_watts"] = json!(round(gross * 1000.0 / (730.0 * price), 1));
                if !self.measured {
                    row["break_even_price_per_kwh"] = Value::Null
                }
            }
        } else {
            row["billed_per_kwh"] = json!(self.metered);
            if self.metered {
                row["electricity_unknown"] = json!(true)
            }
        }
        let cost = electricity + rent.unwrap_or_default();
        let net = gross - cost + credit;
        let verdict = if net < 0.0 {
            "losing_money"
        } else if net < cost * 0.25 {
            "marginal"
        } else {
            "profitable"
        };
        let key = if verdict == "profitable" {
            "earns_against"
        } else {
            verdict
        };
        row["monthly_cost"] = json!(money(cost));
        row["monthly_net"] = json!(money(net));
        row["verdict"] = json!(verdict);
        if let Some(rent) = rent {
            row["monthly_rent"] = json!(money(rent));
            row["break_even_price_per_kwh"] = Value::Null;
            let incomplete = self.metered && power.is_none();
            if !self.measured {
                row["monthly_net"] = Value::Null;
                row["gross_unread"] = json!(true);
                row["verdict"] = json!("unknown");
                describe(
                    &mut row,
                    "rent_no_earnings_read",
                    json!({"name":name,"rent":rent,
                    "power":if incomplete{json!("unknown")}else{amount(electricity)}}),
                    true,
                    locale,
                    tr,
                );
            } else if incomplete {
                if net >= 0.0 {
                    row["verdict"] = json!("unknown")
                }
                describe(
                    &mut row,
                    "rent_power_unknown",
                    json!({"name":name,"gross":gross,"rent":rent,"net":net.abs(),
                    "missing":missing,"losing":yes_no(net<0.0)}),
                    true,
                    locale,
                    tr,
                );
            } else {
                let mut params = json!({"name":name,"gross":gross,"rent":rent,"power":amount(electricity),"heat":amount(credit)});
                if net < 0.0 {
                    params["net"] = json!(net.abs());
                    params["dedicated"] = json!(yes_no(self.dedicated));
                }
                describe(&mut row, &format!("rent_{key}"), params, true, locale, tr);
            }
        } else {
            let mut params = json!({"name":name,"gross":gross,"cost":cost,"heat":amount(credit)});
            if net < 0.0 {
                params["net"] = json!(net.abs());
                params["dedicated"] = json!(yes_no(self.dedicated));
            }
            describe(&mut row, key, params, true, locale, tr);
        }
        if heating && power.is_some() {
            row["summary"] = json!(format!(
                "{} {}",
                row["summary"].as_str().unwrap_or_default(),
                tr("machine_economics.heat_assumption", &Value::Null)
            ));
            if row["summary_i18n"].is_object() {
                row["summary_i18n"]["heat_assumption"] = json!(true)
            }
        }
        row
    }
}

pub(super) fn totals(rows: Vec<Value>, locale: &str, tr: &dyn Fn(&str, &Value) -> String) -> Value {
    let mut known = 0usize;
    let mut unmetered = 0usize;
    let mut unread = 0usize;
    let mut netted = 0usize;
    let (mut gross, mut cost, mut heat, mut rent) = (0.0, 0.0, 0.0, 0.0);
    let (mut net_gross, mut net_cost, mut net_heat) = (0.0, 0.0, 0.0);
    let mut losing = Vec::new();
    for row in &rows {
        let n = |key: &str| row[key].as_f64().unwrap_or_default();
        let missing = row["monthly_gross"].is_null() || row["gross_unread"] == true;
        unread += usize::from(missing);
        gross += n("monthly_gross");
        unmetered += usize::from(row["verdict"] == "not_metered");
        if row["verdict"] == "losing_money" {
            losing.push(row["machine"].clone())
        }
        // A partial rent gives a lower bound, not a complete cost. A known
        // cost can still lack a corresponding earnings observation.
        if row["monthly_cost"].is_null() || row["electricity_unknown"] == true {
            continue;
        }
        known += 1;
        cost += n("monthly_cost");
        heat += n("heat_credit");
        rent += n("monthly_rent");
        if !missing {
            netted += 1;
            net_gross += n("monthly_gross");
            net_cost += n("monthly_cost");
            net_heat += n("heat_credit");
        }
    }
    let count = rows.len();
    let unknown = count - known - unmetered;
    let mut result = json!({"monthly_gross":money(gross),"monthly_cost":(known>0).then(||money(cost)),
        "monthly_heat_credit":(known>0).then(||money(heat)),"monthly_rent":(rent>0.0).then(||money(rent)),
        "monthly_net":(netted>0).then(||money(net_gross-net_cost+net_heat)),
        "cost_known_for":known,"cost_unknown_for":unknown,"gross_unknown_for":unread,
        "losing_money":losing,"quality":"estimated","summary_i18n":null});
    result["machines"] = Value::Array(rows);
    if unknown + unread + unmetered == 0 {
        let key = if rent > 0.0 {
            "fleet_total_rent"
        } else {
            "fleet_total"
        };
        describe(
            &mut result,
            key,
            json!({"n":count,"gross":gross,"cost":cost,"rent":rent,"heat":amount(heat)}),
            true,
            locale,
            tr,
        );
    } else {
        let mut notes = Vec::new();
        if known + unknown > 0 {
            notes.push(tr(
                "machine_economics.fleet_costs_known",
                &json!({"known":known,"n":known+unknown}),
            ))
        }
        if unmetered > 0 {
            notes.push(tr(
                "machine_economics.fleet_not_metered",
                &json!({"n":unmetered}),
            ))
        }
        if unread > 0 {
            notes.push(tr(
                "machine_economics.fleet_not_reporting",
                &json!({"n":unread}),
            ))
        }
        result["summary"] = json!(notes.join(" "));
    }
    result
}
