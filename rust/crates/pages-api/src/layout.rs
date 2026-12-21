//! The live dashboard and API reference use the same Jinja templates as 3.x.
//! The other signed-in views supply their own Leptos main landmark.
use crate::render::{self, THEMES};
use axum::{
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cashpilot_i18n::{COOKIE, LANGUAGES, direction, resolve_available};
use minijinja::{Environment, Value as TemplateValue, context, value::Kwargs};
use serde_json::{Value, json};
use std::sync::LazyLock;

#[derive(Clone)]
pub struct ScriptNonce(pub String);

static TEMPLATES: LazyLock<Environment<'static>> = LazyLock::new(|| {
    let mut env = Environment::new();
    for (name, source) in cashpilot_bundled_assets::page_templates() {
        env.add_template(name, std::str::from_utf8(source).expect("UTF-8 template"))
            .expect("valid page template");
    }
    env.add_template(
        "panel.html",
        r#"{% extends "base.html" %}
{% block title %}{{ title }}{% endblock %}
{% block page %}{{ page_id }}{% endblock %}
{% block head %}<style>{{ css }}</style>{% endblock %}
{% block main %}{{ panel }}{% endblock %}"#,
    )
    .unwrap();

    // MarkupSafe escapes quotes numerically and leaves slashes in URLs alone.
    env.set_formatter(|out, state, value| {
        if let Some(text) = value.as_str().filter(|_| !value.is_safe()) {
            out.write_str(
                &text
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
                    .replace('"', "&#34;")
                    .replace('\'', "&#39;"),
            )?;
            Ok(())
        } else {
            minijinja::escape_formatter(out, state, value)
        }
    });
    env.add_function("languages", || {
        LANGUAGES
            .into_iter()
            .filter(|(code, _)| render::installed(code))
            .map(|(code, name)| context!(code, name))
            .collect::<TemplateValue>()
    });
    env
});

pub(crate) fn base_path(raw: &str) -> &str {
    let path = raw.trim().trim_end_matches('/');
    if path.len() <= 200
        && path.strip_prefix('/').is_some_and(|tail| {
            tail.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
            })
        })
    {
        path
    } else {
        ""
    }
}

pub struct Layout<'a> {
    pub(crate) base: &'a str,
    pub(crate) locale: &'static str,
    role: &'a str,
    fixture: &'a Value,
    cookie: Option<&'a str>,
    saved: Option<&'a str>,
}

pub(crate) fn request_language<'a>(
    headers: &'a HeaderMap,
    saved: Option<&str>,
) -> (&'static str, Option<&'a str>) {
    let cookie = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter_map(|(key, value)| (key == COOKIE).then_some(value))
        .next_back();
    let language = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|h| h.to_str().ok());
    (
        resolve_available(saved, cookie, language, render::installed),
        cookie,
    )
}

impl<'a> Layout<'a> {
    pub fn new(headers: &'a HeaderMap, fixture: &'a Value, role: &'a str) -> Self {
        let saved = fixture["preferences"]["language"].as_str();
        let (locale, cookie) = request_language(headers, saved);
        Self {
            base: base_path(fixture["base_path"].as_str().unwrap_or_default()),
            role,
            fixture,
            cookie,
            locale,
            saved: saved.filter(|&s| s == locale),
        }
    }

    pub fn docs(&self, groups: Value, count: usize) -> Response {
        let base_url = self.fixture["base_url"].as_str().unwrap_or(self.base);
        self.document(
            "api_docs.html",
            context!(groups, op_count => count, base_url),
        )
    }

    pub(crate) fn dashboard(&self) -> Response {
        self.document("dashboard.html", context!())
    }

    pub(crate) fn panel(
        &self,
        page_id: &str,
        title: String,
        css: &'static str,
        panel: String,
    ) -> Response {
        // Only the rendered component and its compile-time CSS are trusted HTML.
        let css = TemplateValue::from_safe_string(css.into());
        let panel = TemplateValue::from_safe_string(panel);
        self.document("panel.html", context!(page_id, title, css, panel))
    }

    fn document(&self, template: &str, extra: TemplateValue) -> Response {
        let mut random = [0u8; 16];
        if getrandom::fill(&mut random).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let nonce = URL_SAFE_NO_PAD.encode(random);
        let script_nonce = nonce.clone();
        let locale = self.locale;
        let messages = render::messages(locale);
        let translate = TemplateValue::from_function(
            move |key: &str, kwargs: Kwargs| -> Result<String, minijinja::Error> {
                let count: Option<usize> = kwargs.get("count")?;
                kwargs.assert_all_used()?;
                Ok(messages.t(
                    key,
                    &count.map_or(Value::Null, |count| json!({"count": count})),
                ))
            },
        );
        let version = self.fixture["version"].as_str().unwrap_or("dev").to_owned();
        let ids: Vec<_> = THEMES["themes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|theme| &theme["id"])
            .collect();
        let ctx = context!(
            base => self.base,
            user => context!(u => self.fixture["username"].as_str().unwrap_or_default(), r => self.role),
            themes => &THEMES["themes"], theme_default => &THEMES["default"],
            theme_config => context!(ids, default => &THEMES["default"]),
            saved_theme => render::theme(self.fixture["preferences"]["theme"].as_str()),
            saved_language => self.saved.or(self.cookie).filter(|s| !s.is_empty()).unwrap_or("auto"),
            lang => TemplateValue::from_function(move || locale),
            lang_dir => TemplateValue::from_function(move |code: Option<&str>| direction(code.unwrap_or(locale))),
            app_version => TemplateValue::from_function(move || version.clone()),
            csp_nonce => TemplateValue::from_function(move |_: TemplateValue| script_nonce.clone()),
            t => translate,
            ..extra
        );
        let html = match TEMPLATES.get_template(template).and_then(|t| t.render(ctx)) {
            Ok(html) => html,
            Err(err) => {
                eprintln!("page render failed: {err}");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        };
        let mut response = Html(html).into_response();
        response.extensions_mut().insert(ScriptNonce(nonce));
        if self.saved.is_some() && self.cookie != self.saved {
            let headers = response.headers_mut();
            let path = if self.base.is_empty() {
                "/"
            } else {
                headers.append(
                    header::SET_COOKIE,
                    "cp-lang=\"\"; Max-Age=0; Path=/; SameSite=lax"
                        .parse()
                        .unwrap(),
                );
                self.base
            };
            let value = format!("{COOKIE}={locale}; Max-Age=31536000; Path={path}; SameSite=lax");
            headers.append(header::SET_COOKIE, value.parse().unwrap());
        }
        response
    }
}
