//! Shared Jinja layout for the live UI pages and API reference.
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RegisterHeading {
    First,
    Add,
    AddShort,
}

pub const SETUP_TOKEN_MARKER: &str = "Setup token to create the owner account";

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
    // Jinja uses a space after each JSON separator. Keep MiniJinja's HTML-safe
    // escaping, replacing only structural newlines (strings contain escaped ones).
    env.add_filter("tojson", |value: &TemplateValue, args: Kwargs| {
        let json = minijinja::filters::tojson(value, Some(TemplateValue::from(0)), args)?;
        Ok::<_, minijinja::Error>(TemplateValue::from_safe_string(
            json.to_string().replace(",\n", ", ").replace('\n', ""),
        ))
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
    cookie: Option<String>,
    saved: Option<&'a str>,
}

fn decode_latin1(value: &header::HeaderValue) -> std::borrow::Cow<'_, str> {
    match value.to_str() {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_) => {
            std::borrow::Cow::Owned(value.as_bytes().iter().copied().map(char::from).collect())
        }
    }
}

// Before _page runs, app/i18n LocaleMiddleware builds a dictionary of
// Latin-1 decoded headers. Only the final Cookie field participates in a
// refusal, and `partition("=")` lets a final bare `cp-lang` clear an earlier
// value.
pub(crate) fn request_language(
    headers: &HeaderMap,
    saved: Option<&str>,
) -> (&'static str, Option<String>) {
    let last = |name| headers.get_all(name).iter().next_back().map(decode_latin1);
    let cookie = last(header::COOKIE)
        .as_deref()
        .and_then(middleware_language_cookie)
        .map(str::to_owned);
    (
        resolve_available(
            saved,
            cookie.as_deref(),
            last(header::ACCEPT_LANGUAGE).as_deref(),
            render::installed,
        ),
        cookie,
    )
}

fn middleware_language_cookie(raw: &str) -> Option<&str> {
    raw.split(';').rev().find_map(|part| {
        let part = part.trim();
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        (name == COOKIE).then(|| value.trim())
    })
}

fn starlette_language_cookie(raw: &str) -> Option<&str> {
    raw.split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .filter_map(|(key, value)| (key.trim() == COOKIE).then_some(value.trim()))
        .next_back()
}

impl<'a> Layout<'a> {
    pub fn new(headers: &'a HeaderMap, fixture: &'a Value, role: &'a str) -> Self {
        let saved = fixture["preferences"]["language"].as_str();
        // The rendered page calls i18n.from_request, which reads Starlette's
        // merged request.cookies (Latin-1 decoded, ignoring bare names, and
        // unquoting quoted values), unlike the pre-render middleware.
        let cookie = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|h| {
                let decoded = decode_latin1(h);
                starlette_language_cookie(&decoded).map(|raw| {
                    raw.strip_prefix('"')
                        .and_then(|v| v.strip_suffix('"'))
                        .unwrap_or(raw)
                        .to_owned()
                })
            })
            .next_back();
        let language = headers.get(header::ACCEPT_LANGUAGE).map(decode_latin1);
        let locale = resolve_available(
            saved,
            cookie.as_deref(),
            language.as_deref(),
            render::installed,
        );
        Self {
            base: base_path(fixture["base_path"].as_str().unwrap_or_default()),
            role,
            fixture,
            cookie,
            locale,
            saved: saved.filter(|&s| s == locale),
        }
    }

    /// Render the same sign-in form for a first visit and a rejected submission.
    pub fn login(
        &self,
        error: &str,
        username: &str,
        next_path: Option<&str>,
        captcha: Value,
    ) -> Response {
        let messages = render::messages(self.locale);
        let title = messages.t("auth.login.title", &Value::Null);
        self.document(
            "auth.html",
            context!(
                mode => "login", action => "/login", is_first => false,
                title => &title, button_text => &title,
                subtitle => messages.t("auth.login.subtitle", &Value::Null),
                error, username, next_path, captcha,
            ),
        )
    }

    /// Render the registration form for first-run setup or owner user creation.
    pub fn register(
        &self,
        is_first: bool,
        heading: RegisterHeading,
        error: &str,
        setup_token: &str,
    ) -> Response {
        let messages = render::messages(self.locale);
        let (title_key, subtitle_key) = match heading {
            RegisterHeading::First => ("auth.register.first.title", "auth.register.first.subtitle"),
            RegisterHeading::Add => ("auth.register.add.title", "auth.register.add.subtitle"),
            RegisterHeading::AddShort => (
                "auth.register.add.title",
                "auth.register.add.subtitle_short",
            ),
        };
        let title = messages.t(title_key, &Value::Null);
        let subtitle = messages.t(subtitle_key, &Value::Null);
        let button_text = messages.t("auth.register.button", &Value::Null);
        self.document(
            "auth.html",
            context!(
                mode => "register",
                action => "/register",
                is_first,
                title,
                subtitle,
                button_text,
                error,
                setup_token,
            ),
        )
    }

    /// Render the guided first-run onboarding page with sign-up providers.
    pub fn onboarding(&self) -> Response {
        let Ok(rows) = crate::providers::providers(self.locale) else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let providers: Vec<Value> = rows
            .into_iter()
            .map(|p| {
                json!({
                    "slug": p.slug,
                    "name": p.name,
                    "category": p.category,
                    "grade": p.grade,
                    "signup_url": p.signup_url,
                    "referee_bonus": p.bonus,
                    "code_entry": p.code_entry,
                })
            })
            .collect();
        self.document(
            "onboarding.html",
            context!(
                providers,
                setup_token_marker => SETUP_TOKEN_MARKER,
            ),
        )
    }

    pub fn docs(&self, groups: Value, count: usize) -> Response {
        let base_url = self.fixture["base_url"].as_str().unwrap_or(self.base);
        self.document(
            "api_docs.html",
            context!(groups, op_count => count, base_url),
        )
    }

    pub(crate) fn page(&self, name: &str) -> Response {
        self.document(name, context!())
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

    pub(crate) fn document(&self, template: &str, extra: TemplateValue) -> Response {
        let mut random = [0u8; 16];
        if getrandom::fill(&mut random).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let nonce = URL_SAFE_NO_PAD.encode(random);
        let script_nonce = nonce.clone();
        let locale = self.locale;
        let messages = render::messages(locale);
        let translate = TemplateValue::from_function(
            move |key: &str, kwargs: Kwargs| -> Result<TemplateValue, minijinja::Error> {
                let mut params = json!({});
                for name in kwargs.args() {
                    params[name] = json!(kwargs.get::<TemplateValue>(name)?);
                }
                let text = messages.t(key, &params);
                // Catalog::web escapes interpolated values in trusted HTML messages.
                Ok(
                    if key.ends_with("_html") && messages.lookup(key).is_some() {
                        TemplateValue::from_safe_string(text)
                    } else {
                        TemplateValue::from(text)
                    },
                )
            },
        );
        let version = self.fixture["version"].as_str().unwrap_or("dev").to_owned();
        let worker_image = self.fixture["version_series"]
            .as_str()
            .map(|series| format!("drumsergio/cashpilot-worker:{series}"));
        let fleet = self.fixture["fleet_identity"].clone();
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
            theme_config => json!({"default": &THEMES["default"], "ids": ids}),
            earnings_retention_days => 400, // app.database.RETENTION_DAYS
            worker_image => TemplateValue::from_function(move || worker_image.clone()),
            fleet_identity => TemplateValue::from_function(move || TemplateValue::from_serialize(&fleet)),
            saved_theme => render::theme(self.fixture["preferences"]["theme"].as_str()),
            saved_language => self.saved.or(self.cookie.as_deref()).filter(|s| !s.is_empty()).unwrap_or("auto"),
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
        if self.saved.is_some() && self.cookie.as_deref() != self.saved {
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

#[test]
fn review_language_uses_last_cookie_field() {
    let mut headers = HeaderMap::new();
    headers.append(header::COOKIE, "cp-lang=es".parse().unwrap());
    headers.append(header::COOKIE, "other=value".parse().unwrap());
    headers.insert(header::ACCEPT_LANGUAGE, "fr".parse().unwrap());
    assert_eq!(request_language(&headers, None), ("fr", None));
}
