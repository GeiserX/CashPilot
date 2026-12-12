use crate::schema::{Endpoint, Field, Group};
use cashpilot_i18n::{Catalog, direction};
use html_escape::{encode_double_quoted_attribute as attr, encode_text as escape};
use serde_json::{Value, json};
use std::fmt::Write;

fn label(catalog: &Catalog<'_>, key: &str) -> String {
    escape(&catalog.t(key, &Value::Null)).into_owned()
}

pub fn page(groups: &[Group<'_>], base: &str, catalog: &Catalog<'_>) -> String {
    let count: usize = groups.iter().map(|g| g.ops.len()).sum();
    let t = |key| label(catalog, key);
    let mut out = format!(
        r#"<!doctype html>
<html lang="{}" dir="{}"><head><meta charset="utf-8"><title>{}</title></head>
<body data-page="api-docs"><nav><a href="{base}/settings" class="sidebar-link active">{}</a></nav>
<main><h1>{}</h1><a class="btn btn-secondary btn-sm" href="{base}/api/openapi.json" download="cashpilot-openapi.json">{}</a>
<p class="page-lede">{} {}</p>
<nav class="api-index" aria-label="{}">"#,
        catalog.locale(),
        direction(catalog.locale()),
        t("apidocs.title"),
        t("base.nav.settings"),
        t("apidocs.heading"),
        t("apidocs.download"),
        t("apidocs.lede"),
        escape(&catalog.t("apidocs.count", &json!({"count":count}))),
        attr(&catalog.t("apidocs.index_aria", &Value::Null)),
    );
    let pages = catalog.t("apidocs.group.pages", &Value::Null);
    for group in groups {
        let (id, name) = if group.key.is_empty() {
            ("pages", pages.as_str())
        } else {
            (group.key, group.key)
        };
        write!(
            out,
            r##"<a href="#api-{}">{} <span class="muted">{}</span></a>"##,
            attr(id),
            escape(name),
            group.ops.len()
        )
        .unwrap();
    }
    out.push_str("</nav>");
    for group in groups {
        let (id, title) = if group.key.is_empty() {
            ("pages".into(), escape(&pages).into_owned())
        } else {
            (attr(group.key), format!("/api/{}", escape(group.key)))
        };
        write!(out, r#"<section class="s-card api-group" id="api-{id}" aria-labelledby="h-api-{id}"><h2 class="s-title" id="h-api-{id}">{title}</h2><div class="api-ops">"#).unwrap();
        for op in &group.ops {
            operation(&mut out, op, catalog);
        }
        out.push_str("</div></section>");
    }
    out.push_str("</main></body></html>");
    out
}

fn operation(out: &mut String, op: &Endpoint<'_>, catalog: &Catalog<'_>) {
    let details = !op.description.is_empty() || !op.params.is_empty() || op.body.is_some();
    out.push_str(if details {
        r#"<details class="api-op"><summary>"#
    } else {
        r#"<div class="api-op api-op-plain">"#
    });
    write!(out, r#"<span class="api-method api-m-{}">{}</span><code class="api-path">{}</code><span class="api-sum">{}</span>"#,
        op.method, op.method.to_ascii_uppercase(), escape(op.path), escape(&op.summary)).unwrap();
    if !details {
        out.push_str("</div>");
        return;
    }
    out.push_str(r#"</summary><div class="api-op-body">"#);
    if !op.description.is_empty() {
        write!(
            out,
            r#"<p class="api-desc">{}</p>"#,
            escape(&op.description)
        )
        .unwrap();
    }
    if !op.params.is_empty() {
        write!(
            out,
            r#"<p class="sub-h">{}</p>"#,
            label(catalog, "apidocs.params")
        )
        .unwrap();
        fields(out, &op.params, catalog);
    }
    if let Some(body) = &op.body {
        let name = if body.name.is_empty() {
            &body.media
        } else {
            &body.name
        };
        write!(out, r#"<p class="sub-h">{}</p><p class="api-body-name"><code>{}</code> <span class="muted">{}</span></p>"#,
            label(catalog, "apidocs.body"), escape(name), escape(&body.media)).unwrap();
        if !body.fields.is_empty() {
            fields(out, &body.fields, catalog);
        }
    }
    out.push_str("</div></details>");
}

fn fields(out: &mut String, fields: &[Field], catalog: &Catalog<'_>) {
    out.push_str(r#"<ul class="api-fields">"#);
    for field in fields {
        write!(out, "<li><code>{}</code>", escape(&field.name)).unwrap();
        if field.location.is_some() || !field.kind.is_empty() {
            out.push_str(r#" <span class="muted">"#);
            if let Some(location) = &field.location {
                out.push_str(&escape(location));
                if !field.kind.is_empty() {
                    out.push_str(" · ");
                }
            }
            out.push_str(&escape(&field.kind));
            out.push_str("</span>");
        }
        if field.required {
            write!(
                out,
                r#" <span class="api-req">{}</span>"#,
                label(catalog, "apidocs.required")
            )
            .unwrap();
        }
        out.push_str("</li>");
    }
    out.push_str("</ul>");
}
