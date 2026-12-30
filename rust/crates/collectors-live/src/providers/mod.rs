//! Dispatch table for all 23 live server collectors.

pub mod anyone;
pub mod bitping;
pub mod bytelixir;
pub mod earnapp;
pub mod earnfm;
pub mod grass;
pub mod herominers;
pub mod honeygain;
pub mod idlepay;
pub mod iproyal;
pub mod mysterium;
pub mod ocean;
pub mod packetstream;
pub mod proxyrack;
pub mod repocket;
pub mod salad;
pub mod storj;
pub mod supportxmr;
pub mod traffmonetizer;
pub mod twominers;
pub mod unmineable;
pub mod vast;

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, Output};

use crate::transport::{EndpointOverrides, HttpClient};

/// Claim capability is independent of whether the owner has configured a login.
pub fn has_claim_adapter(slug: &str) -> bool {
    matches!(slug, "mysterium")
}

pub fn claim_adapter(
    slug: &str,
    config: &BTreeMap<String, String>,
) -> Option<mysterium::MysteriumClaimAdapter> {
    if !has_claim_adapter(slug) {
        return None;
    }
    let (mut args, _) = crate::collector_kwargs(slug, config);
    Some(mysterium::MysteriumClaimAdapter::new(
        args.remove("email")?,
        args.remove("password")?,
    ))
}

/// A catalog declaration can precede its collector implementation.
pub enum NodeProvider {
    Mysterium,
}

pub fn node_provider(slug: &str) -> Option<NodeProvider> {
    match slug {
        "mysterium" => Some(NodeProvider::Mysterium),
        _ => None,
    }
}

/// Resolve the catalog's per-node capability through the requested collector.
/// None indicates a missing implementation or login. A configured collector
/// can legitimately report an empty breakdown.
pub async fn per_node(
    slug: &str,
    config: &BTreeMap<String, String>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Option<Vec<serde_json::Value>> {
    let (args, _) = crate::collector_kwargs(slug, config);
    match node_provider(slug)? {
        NodeProvider::Mysterium => Some(
            mysterium::per_node(args.get("email")?, args.get("password")?, client, overrides).await,
        ),
    }
}

/// Execute one live provider collector by slug.
pub async fn collect(
    slug: &str,
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    match slug {
        "anyone-protocol" => anyone::collect(kwargs, context, now_unix, client, overrides).await,
        "bitping" => bitping::collect(kwargs, context, now_unix, client, overrides).await,
        "bytelixir" => bytelixir::collect(kwargs, context, now_unix, client, overrides).await,
        "earnapp" => earnapp::collect(kwargs, context, now_unix, client, overrides).await,
        "earnfm" => earnfm::collect(kwargs, context, now_unix, client, overrides).await,
        "grass" => grass::collect(kwargs, context, now_unix, client, overrides).await,
        "herominers-kas" => {
            herominers::collect(
                &herominers::KASPA,
                kwargs,
                context,
                now_unix,
                client,
                overrides,
            )
            .await
        }
        "herominers-prl" => {
            herominers::collect(
                &herominers::PEARL,
                kwargs,
                context,
                now_unix,
                client,
                overrides,
            )
            .await
        }
        "herominers-quantus" => {
            herominers::collect(
                &herominers::QUANTUS,
                kwargs,
                context,
                now_unix,
                client,
                overrides,
            )
            .await
        }
        "honeygain" => honeygain::collect(kwargs, context, now_unix, client, overrides).await,
        "idlepay" => idlepay::collect(kwargs, context, now_unix, client, overrides).await,
        "iproyal" => iproyal::collect(kwargs, context, now_unix, client, overrides).await,
        "mysterium" => mysterium::collect(kwargs, context, now_unix, client, overrides).await,
        "ocean" => ocean::collect(kwargs, context, now_unix, client, overrides).await,
        "packetstream" => packetstream::collect(kwargs, context, now_unix, client, overrides).await,
        "proxyrack" => proxyrack::collect(kwargs, context, now_unix, client, overrides).await,
        "repocket" => repocket::collect(kwargs, context, now_unix, client, overrides).await,
        "salad" => salad::collect(kwargs, context, now_unix, client, overrides).await,
        "storj" => storj::collect(kwargs, context, now_unix, client, overrides).await,
        "supportxmr" => supportxmr::collect(kwargs, context, now_unix, client, overrides).await,
        "traffmonetizer" => {
            traffmonetizer::collect(kwargs, context, now_unix, client, overrides).await
        }
        "2miners-etc" => twominers::collect(kwargs, context, now_unix, client, overrides).await,
        "unmineable" => unmineable::collect(kwargs, context, now_unix, client, overrides).await,
        other => Output::unclassified(format!("unknown live collector {other}")),
    }
}
