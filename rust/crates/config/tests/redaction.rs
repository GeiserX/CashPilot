//! No message, `check` line or debug output shows a credential from the
//! environment, whatever key it sits in and whatever shape it has.
use cashpilot_config::{
    Env,
    check::{self, Role},
    schema,
};
use std::fs;
use syn::spanned::Spanned;

const TRICKY: &[&str] = &[
    "http://user:hunter2@proxy",
    "socks5:user:hunter2@proxy:1080",
    "socks_5:user:hunter2@://proxy.example",
    // One slash: no host, the credential sits in the path (CR 4909564458).
    "tcp:/user:hunter2@nas.lan:2376",
    "ssh:/admin:hunter2@nas.lan",
    "unix:/user:hunter2@sock",
    "axeos://user:hunter2@192.168.1.50",
    // A list with one bad entry among good ones (CR 4909564441).
    "axeos://192.168.1.50,cgminer://u:hunter2@192.168.1.51:4028",
    "http://proxy/?key=hunter2",
    "http://proxy/#hunter2",
    "user:hunter2@host",
    "/data/user:hunter2@x",
    // A comma inside a password or a query, so a list split at commas
    // would show the tail (Gemini fix-diff check of afd0af5e, item 1).
    "http://proxy/?key=a,hunter2",
    "axeos://user:a,hunter2,b@192.168.1.50",
    "socks5://user:a,hunter2@proxy:1080",
    "http://user:a,hunter2@proxy",
    // The same with a colon, the separator of the colon lists.
    "http://proxy/?key=a:hunter2",
    "http://user:hunter2:more@proxy",
    "http://proxy/#a:hunter2",
    "/mnt/a:http://u:hunter2@x",
];

fn outputs(role: Role, env: &Env) -> String {
    let report = match role {
        Role::Server => check::server(env).0,
        Role::Worker => check::worker(env, "n").0,
    };
    let lines: Vec<_> = report.startup_lines().map(|f| f.to_string()).collect();
    let (text, _) = check::run(role, &[], env, "n");
    let (json, _) = check::run(role, &["--json".into()], env, "n");
    // Debug prints every field of every finding, refusal, read and secret
    // source, so a field added later is scanned too. SWEPT names each type
    // this prints; every_debug_type_is_swept_or_holds_no_environment_data
    // keeps that list complete.
    let parsed = match role {
        Role::Server => {
            let l = cashpilot_config::ServerSettings::read(env);
            format!(
                "{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
                l.findings, l.refusals, l.reads, l.resolved, l.settings
            )
        }
        Role::Worker => {
            let l = cashpilot_config::WorkerSettings::read(env, "n");
            format!(
                "{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
                l.findings, l.refusals, l.reads, l.resolved, l.settings
            )
        }
    };
    format!(
        "{}\n{text}\n{json}\n{:?}\n{:?}\n{parsed}\n{env:?}",
        lines.join("\n"),
        report.findings,
        report.entries
    )
}

/// Every type with a Debug impl that `outputs` or the sweeps print, directly
/// or inside another, by module path.
const SWEPT: &[&str] = &[
    "env::Env",
    "env::Source",
    "grammar::Finding",
    "grammar::InvalidSetting",
    "grammar::Shown",
    "grammar::Read",
    "grammar::Reads",
    "grammar::Level",
    // Its Debug is printed for every TRICKY value in no_key_shows_a_credential.
    "grammar::Redacted",
    "check::Entry",
    "secrets::Resolved",
    "secrets::Secret",
];

/// Types with a Debug impl that hold no text from the environment, and why.
const NO_ENV_DATA: &[(&str, &str)] = &[
    ("miners::MinerError", "an entry number"),
    ("check::Role", "server or worker"),
    ("worker::NetworkType", "a fixed variant"),
    ("worker::Isolation", "a fixed variant"),
    ("worker::FenceBackend", "a fixed variant"),
    ("server::CaptchaProvider", "a fixed variant"),
    ("server::IpChecks", "a fixed variant"),
    ("secrets::FileError", "an I/O error kind or a fixed variant"),
    ("schema::Role", "schema data"),
    ("schema::Kind", "schema data"),
    ("schema::Type", "schema data"),
    ("schema::Default", "schema data"),
    ("schema::Invalid", "schema data"),
    ("schema::Status", "schema data"),
];

/// What a parse of the crate's source says about Debug.
#[derive(Debug, Default)]
struct Debugs {
    /// Types with a derived or written Debug impl, by module path.
    types: std::collections::BTreeSet<String>,
    /// Type names listed in `opaque_debug!` calls, with the module of the call.
    opaque: Vec<(String, String)>,
    /// `macro_rules!` whose body names Debug.
    macros: Vec<String>,
    /// Debug impls for a target that is not a named type (a blanket impl).
    blanket: Vec<String>,
    /// `use` items that rename `Debug` or `fmt`, with file and line.
    renames: Vec<String>,
    /// `#[path = ...]` modules and `include!` calls the walk cannot follow.
    unwalked: Vec<String>,
    /// Every type defined, by module path.
    defined: std::collections::BTreeSet<String>,
}

struct Walker<'a> {
    file: &'a str,
    module: Vec<String>,
    out: &'a mut Debugs,
}

impl Walker<'_> {
    fn path(&self, name: &str) -> String {
        self.module
            .iter()
            .map(String::as_str)
            .chain([name])
            .collect::<Vec<_>>()
            .join("::")
    }

    fn derives_debug(&mut self, attrs: &[syn::Attribute]) -> bool {
        let mut found = false;
        for a in attrs {
            if self.meta_derives_debug(&a.meta) {
                found = true;
            }
        }
        found
    }

    fn item(&mut self, attrs: &[syn::Attribute], ident: &syn::Ident) {
        let name = self.path(&unraw(ident));
        self.out.defined.insert(name.clone());
        if self.derives_debug(attrs) {
            self.out.types.insert(name);
        }
    }

    fn check_use_tree(&mut self, prefix: &mut Vec<String>, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(p) => {
                prefix.push(unraw(&p.ident));
                self.check_use_tree(prefix, &p.tree);
                prefix.pop();
            }
            syn::UseTree::Group(g) => {
                for item in &g.items {
                    self.check_use_tree(prefix, item);
                }
            }
            syn::UseTree::Rename(r) => {
                let ident = unraw(&r.ident);
                let target = if ident == "self" {
                    prefix.last().map(String::as_str).unwrap_or("")
                } else {
                    ident.as_str()
                };
                if matches!(target, "Debug" | "fmt") {
                    let line = r.span().start().line;
                    let orig = if ident == "self" {
                        prefix.join("::")
                    } else if prefix.is_empty() {
                        ident
                    } else {
                        format!("{}::{ident}", prefix.join("::"))
                    };
                    self.out.renames.push(format!(
                        "{}:{line}: renames `{orig}` as `{}`",
                        self.file,
                        unraw(&r.rename)
                    ));
                }
            }
            syn::UseTree::Name(_) | syn::UseTree::Glob(_) => {}
        }
    }

    fn meta_derives_debug(&mut self, meta: &syn::Meta) -> bool {
        let syn::Meta::List(list) = meta else {
            return false;
        };
        if path_is_ident(&list.path, "derive") {
            match list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
            ) {
                Ok(paths) => paths.iter().any(|p| last(p) == "Debug"),
                Err(err) => {
                    let line = list.span().start().line;
                    self.out
                        .unwalked
                        .push(format!("{}:{line}: unparseable `derive`: {err}", self.file));
                    false
                }
            }
        } else if path_is_ident(&list.path, "cfg_attr") {
            match parse_cfg_attr_metas(list) {
                Ok(metas) => {
                    let mut found = false;
                    for m in &metas {
                        if self.meta_derives_debug(m) {
                            found = true;
                        }
                    }
                    found
                }
                Err(err) => {
                    let line = list.span().start().line;
                    self.out.unwalked.push(format!(
                        "{}:{line}: unparseable `cfg_attr`: {err}",
                        self.file
                    ));
                    false
                }
            }
        } else {
            false
        }
    }

    fn meta_has_path_attr(&mut self, meta: &syn::Meta) -> bool {
        if path_is_ident(meta.path(), "path") {
            return true;
        }
        if let syn::Meta::List(list) = meta
            && path_is_ident(&list.path, "cfg_attr")
        {
            return match parse_cfg_attr_metas(list) {
                Ok(metas) => {
                    let mut found = false;
                    for m in &metas {
                        if self.meta_has_path_attr(m) {
                            found = true;
                        }
                    }
                    found
                }
                Err(err) => {
                    let line = list.span().start().line;
                    self.out.unwalked.push(format!(
                        "{}:{line}: unparseable `cfg_attr` on `mod`: {err}",
                        self.file
                    ));
                    false
                }
            };
        }
        false
    }

    fn scan_macro_tokens(&mut self, tokens: proc_macro2::TokenStream) {
        let trees: Vec<proc_macro2::TokenTree> = tokens.into_iter().collect();
        for (idx, tree) in trees.iter().enumerate() {
            match tree {
                proc_macro2::TokenTree::Ident(id) => {
                    let name = unraw(id);
                    if name == "include" {
                        let line = id.span().start().line;
                        self.out.unwalked.push(format!(
                            "{}:{line}: macro body contains `include`",
                            self.file
                        ));
                    } else if name == "use" {
                        let mut end = trees.len();
                        for (j, t) in trees.iter().enumerate().skip(idx + 1) {
                            if matches!(t, proc_macro2::TokenTree::Punct(p) if p.as_char() == ';') {
                                end = j;
                                break;
                            }
                        }
                        let use_stream: proc_macro2::TokenStream =
                            trees[idx + 1..end].iter().cloned().collect();
                        if let Some(line) = find_ident_line(use_stream, &["Debug", "fmt"]) {
                            self.out.renames.push(format!(
                                "{}:{line}: macro body has `use` naming `Debug` or `fmt`",
                                self.file
                            ));
                        }
                    }
                }
                proc_macro2::TokenTree::Punct(p) if p.as_char() == '#' => {
                    let bracket_idx = if matches!(
                        trees.get(idx + 1),
                        Some(proc_macro2::TokenTree::Punct(bang)) if bang.as_char() == '!'
                    ) {
                        idx + 2
                    } else {
                        idx + 1
                    };
                    if let Some(proc_macro2::TokenTree::Group(g)) = trees.get(bracket_idx)
                        && g.delimiter() == proc_macro2::Delimiter::Bracket
                        && let Some(line) = find_ident_line(g.stream(), &["path"])
                    {
                        self.out.unwalked.push(format!(
                            "{}:{line}: macro body contains `#[path = ...]`",
                            self.file
                        ));
                    }
                }
                proc_macro2::TokenTree::Group(g) => {
                    self.scan_macro_tokens(g.stream());
                }
                proc_macro2::TokenTree::Punct(_) | proc_macro2::TokenTree::Literal(_) => {}
            }
        }
    }
}

fn unraw(ident: &syn::Ident) -> String {
    let name = ident.to_string();
    name.strip_prefix("r#").unwrap_or(&name).to_owned()
}

fn path_is_ident(path: &syn::Path, want: &str) -> bool {
    path.leading_colon.is_none()
        && path.segments.len() == 1
        && path.segments[0].arguments.is_none()
        && unraw(&path.segments[0].ident) == want
}

fn parse_cfg_attr_metas(list: &syn::MetaList) -> syn::Result<Vec<syn::Meta>> {
    list.parse_args_with(|input: syn::parse::ParseStream<'_>| {
        while !input.is_empty() && !input.peek(syn::Token![,]) {
            let _: proc_macro2::TokenTree = input.parse()?;
        }
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let _: syn::Token![,] = input.parse()?;
        let metas =
            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated(input)?;
        Ok(metas.into_iter().collect())
    })
}

fn find_ident_line(tokens: proc_macro2::TokenStream, names: &[&str]) -> Option<usize> {
    for tree in tokens {
        match tree {
            proc_macro2::TokenTree::Ident(id) => {
                let name = unraw(&id);
                if names.contains(&name.as_str()) {
                    return Some(id.span().start().line);
                }
            }
            proc_macro2::TokenTree::Group(g) => {
                if let Some(line) = find_ident_line(g.stream(), names) {
                    return Some(line);
                }
            }
            proc_macro2::TokenTree::Punct(_) | proc_macro2::TokenTree::Literal(_) => {}
        }
    }
    None
}

fn last(path: &syn::Path) -> String {
    path.segments
        .last()
        .map(|s| unraw(&s.ident))
        .unwrap_or_default()
}

impl<'ast> syn::visit::Visit<'ast> for Walker<'_> {
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        for attr in &m.attrs {
            if self.meta_has_path_attr(&attr.meta) {
                let line = attr.span().start().line;
                self.out.unwalked.push(format!(
                    "{}:{line}: `#[path = ...]` on `mod {}`",
                    self.file,
                    unraw(&m.ident)
                ));
            }
        }
        self.module.push(unraw(&m.ident));
        syn::visit::visit_item_mod(self, m);
        self.module.pop();
    }

    fn visit_item_use(&mut self, i: &'ast syn::ItemUse) {
        self.check_use_tree(&mut Vec::new(), &i.tree);
        syn::visit::visit_item_use(self, i);
    }

    fn visit_item_struct(&mut self, i: &'ast syn::ItemStruct) {
        self.item(&i.attrs, &i.ident);
        syn::visit::visit_item_struct(self, i);
    }

    fn visit_item_enum(&mut self, i: &'ast syn::ItemEnum) {
        self.item(&i.attrs, &i.ident);
        syn::visit::visit_item_enum(self, i);
    }

    fn visit_item_union(&mut self, i: &'ast syn::ItemUnion) {
        self.item(&i.attrs, &i.ident);
        syn::visit::visit_item_union(self, i);
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if let Some((_, trait_path, _)) = &i.trait_
            && last(trait_path) == "Debug"
        {
            let generic = |name: &str| i.generics.type_params().any(|p| unraw(&p.ident) == name);
            match &*i.self_ty {
                syn::Type::Path(t) if t.qself.is_none() && !generic(&last(&t.path)) => {
                    let segments: Vec<_> =
                        t.path.segments.iter().map(|s| unraw(&s.ident)).collect();
                    let name = match segments.first().map(String::as_str) {
                        Some("crate") => segments[1..].join("::"),
                        Some("self") => self.path(&segments[1..].join("::")),
                        _ if segments.len() == 1 => self.path(&segments[0]),
                        _ => segments.join("::"),
                    };
                    self.out.types.insert(name);
                }
                other => {
                    let what = match other {
                        syn::Type::Reference(_) => "a reference".to_owned(),
                        syn::Type::Path(t) => format!("the type parameter {}", last(&t.path)),
                        _ => "a type that is not a named path".to_owned(),
                    };
                    self.out
                        .blanket
                        .push(format!("{what} in {}", self.path("")));
                }
            }
        }
        syn::visit::visit_item_impl(self, i);
    }

    fn visit_item_macro(&mut self, i: &'ast syn::ItemMacro) {
        if path_is_ident(&i.mac.path, "macro_rules")
            && let Some(name) = &i.ident
            && find_ident_line(i.mac.tokens.clone(), &["Debug"]).is_some()
        {
            self.out.macros.push(unraw(name));
        }
        syn::visit::visit_item_macro(self, i);
    }

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if last(&m.path) == "include" {
            let line = m.path.span().start().line;
            self.out.unwalked.push(format!(
                "{}:{line}: `include!` pulls in source outside the walk",
                self.file
            ));
        }
        self.scan_macro_tokens(m.tokens.clone());
        if last(&m.path) == "opaque_debug" {
            let types = m
                .parse_body_with(
                    syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
                )
                .expect("opaque_debug! lists type paths");
            for path in types {
                self.out.opaque.push((
                    self.module.join("::"),
                    path.segments
                        .iter()
                        .map(|s| unraw(&s.ident))
                        .collect::<Vec<_>>()
                        .join("::"),
                ));
            }
        }
        syn::visit::visit_macro(self, m);
    }
}

/// Parses one file as the module `module` and adds what it finds.
fn discover(file: &str, module: &[String], text: &str, out: &mut Debugs) {
    let parsed = syn::parse_file(text).expect("the source parses");
    let mut walker = Walker {
        file,
        module: module.to_vec(),
        out,
    };
    syn::visit::Visit::visit_file(&mut walker, &parsed);
}

/// Every `.rs` file under `dir`, with its relative path and module path (lib.rs is the root).
fn sources(
    root: &std::path::Path,
    dir: &std::path::Path,
    module: &[String],
    out: &mut Vec<(String, Vec<String>, String)>,
) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            let mut inner = module.to_vec();
            inner.push(stem);
            sources(root, &path, &inner, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let mut inner = module.to_vec();
            if !matches!(stem.as_str(), "lib" | "main" | "mod") {
                inner.push(stem);
            }
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, inner, fs::read_to_string(&path).unwrap()));
        }
    }
}

/// The type an `opaque_debug!` call in `module` names: a path from the
/// crate root, a type of that module, or the one type of that name.
fn resolve(debugs: &Debugs, module: &str, name: &str) -> Result<String, String> {
    let local = if module.is_empty() {
        name.to_owned()
    } else {
        format!("{module}::{name}")
    };
    if debugs.defined.contains(&local) {
        return Ok(local);
    }
    let name = name.strip_prefix("crate::").unwrap_or(name);
    if debugs.defined.contains(name) {
        return Ok(name.to_owned());
    }
    let tail = format!("::{name}");
    let found: Vec<_> = debugs
        .defined
        .iter()
        .filter(|d| d.ends_with(&tail) || *d == name)
        .collect();
    match found.as_slice() {
        [one] => Ok((*one).clone()),
        _ => Err(format!("{name} in {module}: {found:?}")),
    }
}

// Every type in src/ with a Debug impl is printed by the sweep, opaque, or
// listed as holding no environment text, so a new one cannot be missed.
// The source is parsed, not matched by pattern, so every way to write the
// impl counts.
#[test]
fn every_debug_type_is_swept_or_holds_no_environment_data() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &root, &[], &mut files);
    let mut debugs = Debugs::default();
    for (file, module, text) in &files {
        discover(file, module, text, &mut debugs);
    }
    assert!(
        debugs.renames.is_empty(),
        "Debug or fmt renames cannot be followed:\n{}",
        debugs.renames.join("\n")
    );
    assert!(
        debugs.unwalked.is_empty(),
        "code outside the directory walk:\n{}",
        debugs.unwalked.join("\n")
    );
    assert!(
        debugs.blanket.is_empty(),
        "blanket Debug impls: {:?}",
        debugs.blanket
    );
    assert_eq!(
        debugs.macros,
        ["opaque_debug"],
        "a macro writes Debug impls"
    );
    let opaque: std::collections::BTreeSet<_> = debugs
        .opaque
        .iter()
        .map(|(module, name)| resolve(&debugs, module, name).unwrap())
        .collect();
    assert!(opaque.len() >= 8, "{opaque:?}");
    let listed =
        |t: &String| SWEPT.contains(&t.as_str()) || NO_ENV_DATA.iter().any(|(n, _)| n == t);
    let unknown: Vec<_> = debugs
        .types
        .iter()
        .filter(|t| !opaque.contains(*t) && !listed(t))
        .collect();
    assert!(unknown.is_empty(), "sweep these or list them: {unknown:?}");
    let stale: Vec<_> = SWEPT
        .iter()
        .copied()
        .chain(NO_ENV_DATA.iter().map(|(n, _)| *n))
        .filter(|n| !debugs.types.contains(*n))
        .collect();
    assert!(stale.is_empty(), "listed but gone: {stale:?}");
}

// Each shape the pattern-matching version missed is found by the parser.
#[test]
fn the_debug_discovery_sees_every_shape() {
    let planted = r#"
        use std::fmt::Debug;
        struct A;
        impl Debug for A { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }
        struct B;
        impl core::fmt::Debug for B { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }
        struct C;
        impl ::std::fmt::Debug for C { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }
        struct D<T>(T);
        impl<T: Into<String>> fmt::Debug for D<T> { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }
        struct E<F>(F);
        impl<F: Fn(&str) -> bool> fmt::Debug for E<F> { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }
        impl fmt::Debug for crate::other::G { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }
        #[derive(Debug)]
        struct Private;
        #[derive(Clone, Debug)]
        /// A doc comment between the derive and the item.
        pub(crate) enum Documented { One }
        #[derive(std::fmt::Debug)]
        union U { a: u8 }
        mod inner {
            #[derive(Debug)]
            struct Nested;
            opaque_debug!(Hidden);
        }
        macro_rules! other_debug {
            ($t:ty) => { impl fmt::Debug for $t { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } } };
        }
        fn f() { crate::opaque_debug!(Later, crate::m::Deep); }
    "#;
    let mut debugs = Debugs::default();
    discover("planted.rs", &["planted".to_owned()], planted, &mut debugs);
    for name in [
        "planted::A",
        "planted::B",
        "planted::C",
        "planted::D",
        "planted::E",
        "other::G",
        "planted::Private",
        "planted::Documented",
        "planted::U",
        "planted::inner::Nested",
    ] {
        assert!(debugs.types.contains(name), "missed {name}: {debugs:?}");
    }
    assert_eq!(debugs.macros, ["other_debug"]);
    let opaque: Vec<_> = debugs.opaque.iter().map(|(_, n)| n.as_str()).collect();
    assert_eq!(opaque, ["Hidden", "Later", "crate::m::Deep"]);
    for blanket in [
        "impl<T> fmt::Debug for &T { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }",
        "impl<T: Send> fmt::Debug for T { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }",
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], blanket, &mut debugs);
        assert_eq!(debugs.blanket.len(), 1, "{blanket}");
    }
}

#[test]
fn the_debug_discovery_sees_cfg_attr_derives() {
    let planted = r#"
        #[cfg_attr(test, derive(Debug))]
        struct Plain;
        #[cfg_attr(feature = "extra", derive(Clone, Debug, PartialEq))]
        struct WithOthers;
        #[cfg_attr(unix, derive(std::fmt::Debug))]
        enum Qualified { A }
        #[cfg_attr(a, cfg_attr(b, derive(Debug)))]
        struct Nested;
        #[cfg_attr(a, allow(dead_code), cfg_attr(b, allow(unused), derive(Clone, core::fmt::Debug)))]
        union DeepNested { a: u8 }
        #[cfg_attr(derive(Debug), allow(dead_code))]
        struct PredicateOnly;
        #[cfg_attr(unix, derive(Clone))]
        struct NoDebug;
    "#;
    let mut debugs = Debugs::default();
    discover("planted.rs", &["planted".to_owned()], planted, &mut debugs);
    for name in [
        "planted::Plain",
        "planted::WithOthers",
        "planted::Qualified",
        "planted::Nested",
        "planted::DeepNested",
    ] {
        assert!(debugs.types.contains(name), "missed {name}: {debugs:?}");
    }
    for name in ["planted::PredicateOnly", "planted::NoDebug"] {
        assert!(
            !debugs.types.contains(name),
            "false positive {name}: {debugs:?}"
        );
    }
}

#[test]
fn the_debug_discovery_refuses_debug_renames() {
    for (planted, expected_loc) in [
        (
            "use std::fmt::Debug as D;\nstruct T;\nimpl D for T {}",
            "planted.rs:1",
        ),
        (
            "struct T;\nuse std::fmt::Debug as D;\n#[derive(D)]\nstruct U;",
            "planted.rs:2",
        ),
        (
            "use core::fmt::{self as f};\nstruct T;\nimpl f::Debug for T {}",
            "planted.rs:1",
        ),
        ("use std::fmt as f;", "planted.rs:1"),
        ("use core::fmt::{Display, Debug as D};", "planted.rs:1"),
        ("mod m {\n    use std::fmt::Debug as D;\n}", "planted.rs:2"),
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], planted, &mut debugs);
        assert!(
            debugs.renames.len() == 1 && debugs.renames[0].contains(expected_loc),
            "expected rename at {expected_loc} for `{planted}`, got {:?}",
            debugs.renames
        );
    }
    for clean in [
        "use std::fmt;",
        "use std::fmt::Debug;",
        "use std::io::Read as _;",
        "use std::io::{self as io};",
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], clean, &mut debugs);
        assert!(
            debugs.renames.is_empty(),
            "false positive for `{clean}`: {:?}",
            debugs.renames
        );
    }
}

#[test]
fn the_debug_discovery_refuses_path_mods_and_include() {
    for (planted, expected_loc, expected_kind) in [
        (
            "#[path = \"other.rs\"]\nmod hidden;",
            "planted.rs:1",
            "path",
        ),
        (
            "#[cfg_attr(unix, path = \"unix.rs\")]\nmod platform;",
            "planted.rs:1",
            "path",
        ),
        (
            "#[cfg_attr(a, cfg_attr(b, path = \"deep.rs\"))]\nmod deep;",
            "planted.rs:1",
            "path",
        ),
        ("include!(\"extra.rs\");", "planted.rs:1", "include!"),
        (
            "std::include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));",
            "planted.rs:1",
            "include!",
        ),
        (
            "fn f() {\n    core::include!(\"body.rs\");\n}",
            "planted.rs:2",
            "include!",
        ),
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], planted, &mut debugs);
        assert!(
            debugs.unwalked.len() == 1
                && debugs.unwalked[0].contains(expected_loc)
                && debugs.unwalked[0].contains(expected_kind),
            "expected {expected_kind} at {expected_loc} for `{planted}`, got {:?}",
            debugs.unwalked
        );
    }
    for clean in [
        "const S: &str = include_str!(\"a.txt\");",
        "const B: &[u8] = include_bytes!(\"a.bin\");",
        "mod normal { struct A; }",
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], clean, &mut debugs);
        assert!(
            debugs.unwalked.is_empty(),
            "false positive for `{clean}`: {:?}",
            debugs.unwalked
        );
    }
}

#[test]
fn the_debug_discovery_normalizes_raw_identifiers() {
    let mut debugs = Debugs::default();
    discover(
        "planted.rs",
        &["planted".to_owned()],
        "#[r#cfg_attr(all(), derive(Debug))]\nstruct RawCfgAttr;\n#[r#derive(r#Debug)]\nstruct RawDerive;\n#[derive(Clone)]\nstruct NormalControl;",
        &mut debugs,
    );
    assert!(
        debugs.types.contains("planted::RawCfgAttr"),
        "missed RawCfgAttr: {debugs:?}"
    );
    assert!(
        debugs.types.contains("planted::RawDerive"),
        "missed RawDerive: {debugs:?}"
    );
    assert!(
        !debugs.types.contains("planted::NormalControl"),
        "false positive NormalControl: {debugs:?}"
    );

    let mut debugs = Debugs::default();
    discover(
        "planted.rs",
        &[],
        "use std::fmt::r#Debug as D;\nstruct T;\nimpl D for T {}",
        &mut debugs,
    );
    assert!(
        debugs.renames.len() == 1 && debugs.renames[0].contains("planted.rs:1"),
        "expected raw Debug rename at planted.rs:1, got {:?}",
        debugs.renames
    );

    for (planted, expected_kind) in [
        ("#[r#path = \"hidden.rs\"]\nmod hidden;", "path"),
        ("r#include!(\"hidden.rs\");", "include!"),
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], planted, &mut debugs);
        assert!(
            debugs.unwalked.len() == 1
                && debugs.unwalked[0].contains("planted.rs:1")
                && debugs.unwalked[0].contains(expected_kind),
            "expected {expected_kind} at planted.rs:1 for `{planted}`, got {:?}",
            debugs.unwalked
        );
    }
}

#[test]
fn the_debug_discovery_refuses_self_rename_of_debug_and_fmt() {
    for (planted, expected_loc) in [
        (
            "use std::fmt::Debug::{self as D};\nstruct X;\nimpl D for X {}",
            "planted.rs:1",
        ),
        (
            "use std::fmt::r#Debug::{self as D};\nstruct X;\nimpl D for X {}",
            "planted.rs:1",
        ),
        (
            "use core::fmt::{self as f};\nstruct X;\nimpl f::Debug for X {}",
            "planted.rs:1",
        ),
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], planted, &mut debugs);
        assert!(
            debugs.renames.len() == 1 && debugs.renames[0].contains(expected_loc),
            "expected rename at {expected_loc} for `{planted}`, got {:?}",
            debugs.renames
        );
    }
    let mut debugs = Debugs::default();
    discover("planted.rs", &[], "use std::io::{self as io};", &mut debugs);
    assert!(
        debugs.renames.is_empty(),
        "false positive for io self-rename: {:?}",
        debugs.renames
    );
}

#[test]
fn the_debug_discovery_handles_bool_cfg_attr_predicates_and_fails_closed() {
    let mut debugs = Debugs::default();
    discover(
        "planted.rs",
        &["planted".to_owned()],
        "#[cfg_attr(true, derive(Debug))]\nstruct BoolPred;\n#[cfg_attr(derive(Debug), allow(dead_code))]\nstruct PredicateOnly;",
        &mut debugs,
    );
    assert!(
        debugs.types.contains("planted::BoolPred"),
        "missed BoolPred: {debugs:?}"
    );
    assert!(
        !debugs.types.contains("planted::PredicateOnly"),
        "false positive PredicateOnly: {debugs:?}"
    );
    assert!(debugs.unwalked.is_empty(), "{:?}", debugs.unwalked);

    let mut debugs = Debugs::default();
    discover(
        "planted.rs",
        &[],
        "#[cfg_attr(true, path = \"../hidden.rs\")]\nmod hidden;",
        &mut debugs,
    );
    assert!(
        debugs.unwalked.len() == 1
            && debugs.unwalked[0].contains("planted.rs:1")
            && debugs.unwalked[0].contains("path"),
        "expected path at planted.rs:1, got {:?}",
        debugs.unwalked
    );

    let mut debugs = Debugs::default();
    discover(
        "planted.rs",
        &["planted".to_owned()],
        "#[cfg_attr(true, 123)]\nstruct Unparseable;",
        &mut debugs,
    );
    assert!(
        debugs.unwalked.len() == 1 && debugs.unwalked[0].contains("planted.rs:1"),
        "expected fail-closed error at planted.rs:1, got {:?}",
        debugs.unwalked
    );
}

#[test]
fn the_debug_discovery_fails_closed_on_unparseable_derive() {
    let mut debugs = Debugs::default();
    discover("planted.rs", &[], "#[derive(123)]\nstruct X;", &mut debugs);
    assert!(
        debugs.unwalked.len() == 1 && debugs.unwalked[0].contains("planted.rs:1"),
        "expected fail-closed error at planted.rs:1 for `#[derive(123)]`, got {:?}",
        debugs.unwalked
    );
}

#[test]
fn the_debug_discovery_fails_closed_on_unparseable_mod_cfg_attr() {
    let mut debugs = Debugs::default();
    discover(
        "planted.rs",
        &[],
        "#[cfg_attr(true, 123)]\nmod x {}",
        &mut debugs,
    );
    assert!(
        debugs.unwalked.len() == 1 && debugs.unwalked[0].contains("planted.rs:1"),
        "expected fail-closed error at planted.rs:1 for `#[cfg_attr(true, 123)] mod`, got {:?}",
        debugs.unwalked
    );
}

#[test]
fn the_debug_discovery_refuses_hidden_shapes_in_macro_bodies() {
    for (planted, expected_loc) in [
        (
            "macro_rules! load {\n    () => { include!(\"../hidden.rs\"); };\n}\nload!();",
            "planted.rs:2",
        ),
        (
            "macro_rules! load_mod {\n    () => { #[path = \"../hidden.rs\"] mod hidden; };\n}",
            "planted.rs:2",
        ),
        (
            "some_macro!(\n    r#include!(\"../hidden.rs\")\n);",
            "planted.rs:2",
        ),
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], planted, &mut debugs);
        assert!(
            !debugs.unwalked.is_empty() && debugs.unwalked.iter().any(|u| u.contains(expected_loc)),
            "expected unwalked failure at {expected_loc} for `{planted}`, got {:?}",
            debugs.unwalked
        );
    }

    for (planted, expected_loc) in [
        (
            "macro_rules! alias_debug {\n    () => { use std::fmt::Debug as D; };\n}",
            "planted.rs:2",
        ),
        (
            "macro_rules! alias_fmt {\n    () => { use core::fmt::{self as f}; };\n}",
            "planted.rs:2",
        ),
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], planted, &mut debugs);
        assert!(
            !debugs.renames.is_empty() && debugs.renames.iter().any(|r| r.contains(expected_loc)),
            "expected rename failure at {expected_loc} for `{planted}`, got {:?}",
            debugs.renames
        );
    }

    for clean in [
        "macro_rules! ok { () => { const S: &str = include_str!(\"a.txt\"); const B: &[u8] = include_bytes!(\"a.bin\"); }; }",
        "format!(\"{}\", shown_path(path));",
        "macro_rules! delegate_debug { ($t:ty) => { impl fmt::Debug for Wrap<$t> { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { <$t as fmt::Debug>::fmt(&self.0, f) } } }; }",
    ] {
        let mut debugs = Debugs::default();
        discover("planted.rs", &[], clean, &mut debugs);
        assert!(
            debugs.unwalked.is_empty() && debugs.renames.is_empty(),
            "false positive for `{clean}`: unwalked={:?}, renames={:?}",
            debugs.unwalked,
            debugs.renames
        );
    }
}

// Every key either role reads, the `_FILE` names included.
#[test]
fn no_key_shows_a_credential() {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["data", "fleet"] {
        fs::create_dir(dir.path().join(sub)).unwrap();
    }
    let base = |name: &str| dir.path().join(name).display().to_string();
    let mut seen = 0;
    for role in [Role::Server, Role::Worker] {
        let mut names: Vec<String> = Vec::new();
        for key in schema::keys().iter().filter(|k| role.reads(k)) {
            names.push(key.name.to_owned());
            if let Some(file) = key.file_name() {
                names.push(file);
            }
        }
        for name in &names {
            for raw in TRICKY {
                let mut pairs = vec![
                    ("CASHPILOT_DATA_DIR".to_owned(), base("data")),
                    ("CASHPILOT_FLEET_DIR".to_owned(), base("fleet")),
                ];
                pairs.retain(|(k, _)| k != name);
                pairs.push((name.clone(), (*raw).to_owned()));
                let out = format!(
                    "{}\n{:?}",
                    outputs(role, &Env::from_pairs(pairs)),
                    cashpilot_config::Redacted(raw)
                );
                assert!(!out.contains("hunter2"), "{name}={raw:?}:\n{out}");
                seen += 1;
            }
        }
    }
    assert!(seen > 100 * TRICKY.len(), "{seen}");
}

// Gemini round 4, item 2: the name of a variable that is not a setting
// reaches a finding's key, so it goes through the gate too.
#[test]
fn no_variable_name_shows_a_credential() {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["data", "fleet"] {
        fs::create_dir(dir.path().join(sub)).unwrap();
    }
    let base = |name: &str| dir.path().join(name).display().to_string();
    for role in [Role::Server, Role::Worker] {
        for raw in TRICKY {
            let name = format!("CASHPILOT_{raw}");
            let env = Env::from_pairs([
                ("CASHPILOT_DATA_DIR".to_owned(), base("data")),
                ("CASHPILOT_FLEET_DIR".to_owned(), base("fleet")),
                (name.clone(), "x".to_owned()),
            ]);
            let out = outputs(role, &env);
            assert!(out.contains("<name hidden>"), "{name}:\n{out}");
            assert!(!out.contains("hunter2"), "{name}:\n{out}");
        }
    }
}

// A valid local socket still shows, so the owner can read their own setting.
#[test]
fn a_plain_socket_or_url_still_shows() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("data")).unwrap();
    fs::create_dir(dir.path().join("fleet")).unwrap();
    for (key, raw) in [
        ("DOCKER_HOST", "unix:///var/run/docker.sock"),
        ("DOCKER_HOST", "npipe:////./pipe/docker_engine"),
        ("DOCKER_HOST", "tcp://nas.lan:2376"),
        ("CASHPILOT_UI_URL", "http://ui.lan:8080"),
    ] {
        let env = Env::from_pairs([
            (
                "CASHPILOT_DATA_DIR",
                dir.path().join("data").display().to_string(),
            ),
            (
                "CASHPILOT_FLEET_DIR",
                dir.path().join("fleet").display().to_string(),
            ),
            (key, raw.to_owned()),
        ]);
        let (report, _) = check::worker(&env, "n");
        assert_eq!(
            report.entry(key).unwrap().value.as_deref(),
            Some(raw),
            "{key}"
        );
    }
}

fn worker_out(key: &str, raw: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("data")).unwrap();
    fs::create_dir(dir.path().join("fleet")).unwrap();
    let env = Env::from_pairs([
        (
            "CASHPILOT_DATA_DIR",
            dir.path().join("data").display().to_string(),
        ),
        (
            "CASHPILOT_FLEET_DIR",
            dir.path().join("fleet").display().to_string(),
        ),
        (key, raw.to_owned()),
    ]);
    outputs(Role::Worker, &env)
}

// CR 4909564441: a rejected miner address keeps its credentials hidden. A
// comma can sit inside a password, so one hidden entry hides the whole list;
// a list without credentials still shows as it is.
#[test]
fn a_miner_list_hides_credentials() {
    for raw in [
        "axeos://192.168.1.50,cgminer://u:hunter2@192.168.1.51:4028",
        "axeos://user:a,hunter2,b@192.168.1.50",
    ] {
        let out = worker_out("CASHPILOT_MINERS", raw);
        assert!(!out.contains("hunter2"), "{out}");
    }
    let clean = "axeos://192.168.1.50,cgminer://192.168.1.51:4028";
    assert!(worker_out("CASHPILOT_MINERS", clean).contains(clean));
}

// A comma in a query of a list key: the startup warning, check and the
// deferred error all hide the whole value.
#[test]
fn a_comma_in_a_list_value_hides_the_tail() {
    let out = worker_out("CASHPILOT_CONTAINER_DNS", "http://proxy/?token=a,hunter2");
    assert!(!out.contains("hunter2"), "{out}");
    let settings = cashpilot_config::WorkerSettings::parse("n", |k| {
        (k == "CASHPILOT_CONTAINER_DNS").then_some("http://proxy/?token=a,hunter2")
    })
    .unwrap();
    let error = settings.containers.dns(Some("bridge")).unwrap_err();
    assert!(!format!("{error} {error:?}").contains("hunter2"), "{error}");
}

// CR 4909564458: one slash after the scheme puts the credential in a path.
#[test]
fn a_malformed_docker_host_hides_credentials() {
    for raw in [
        "tcp:/user:hunter2@nas.lan:2376",
        "ssh:/admin:hunter2@nas.lan",
    ] {
        let out = worker_out("DOCKER_HOST", raw);
        assert!(!out.contains("hunter2"), "{raw}: {out}");
    }
}

// A deferred error (shown when the setting is used, not at start) hides
// credentials the same way the start's own message does.
#[test]
fn a_deferred_error_hides_credentials() {
    use cashpilot_config::{ServerSettings, WorkerSettings};
    let raw = "user:hunter2@registry.lan/tunnel:latest";
    let worker = |key: &str, value: &str| {
        WorkerSettings::parse("n", |k| (k == key).then_some(value)).unwrap()
    };
    let mut errors = vec![
        worker("CASHPILOT_TUNNEL_IMAGE", raw)
            .containers
            .tunnel_image
            .unwrap_err(),
        worker("CASHPILOT_CONTAINER_DNS", "http://u:hunter2@dns")
            .containers
            .dns(Some("bridge"))
            .unwrap_err(),
        worker(
            "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES",
            "http://u:hunter2@x",
        )
        .containers
        .runtime_overrides
        .unwrap_err(),
    ];
    let server =
        ServerSettings::parse(|k| (k == "CASHPILOT_FLEET_PORT").then_some("http://u:hunter2@x"))
            .unwrap();
    errors.push(server.fleet_port.unwrap_err());
    for error in errors {
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
    }
}
