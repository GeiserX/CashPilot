//! Go's `flag.FlagSet` with `ContinueOnError`, for the root and guard roles
//! whose exit codes and stderr text depend on it: the same syntax
//! (`-x v`, `--x=v`, `--` ends flags, the first non-flag ends flags), the
//! same error lines and the same usage text.

use std::collections::BTreeMap;

#[derive(Clone, Debug)]
struct Def {
    usage: String,
    default: String,
    boolean: bool,
}

/// A Go flag set.
#[derive(Clone, Debug)]
pub struct FlagSet {
    name: String,
    defs: BTreeMap<String, Def>,
}

/// What `Parse` found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Parsed {
    pub values: BTreeMap<String, String>,
    /// `fs.Args()`.
    pub rest: Vec<String>,
}

impl Parsed {
    /// The flag's value, or its default when it was not given.
    pub fn get<'a>(&'a self, fs: &'a FlagSet, name: &str) -> &'a str {
        self.values
            .get(name)
            .map(String::as_str)
            .or_else(|| fs.defs.get(name).map(|d| d.default.as_str()))
            .unwrap_or("")
    }

    pub fn flag(&self, name: &str) -> bool {
        self.values.get(name).is_some_and(|v| v == "true")
    }
}

/// A parse failure: `output` is what Go wrote to stderr (the error line, if
/// any, and the usage). `help` is `flag.ErrHelp`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FlagError {
    pub message: String,
    pub output: String,
    pub help: bool,
}

/// Go's `strconv.Quote` for the plain text a default holds.
pub fn go_quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o += "\\\"",
            '\\' => o += "\\\\",
            '\n' => o += "\\n",
            '\t' => o += "\\t",
            '\r' => o += "\\r",
            c if (c as u32) < 0x20 || c as u32 == 0x7f => o += &format!("\\x{:02x}", c as u32),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

impl FlagSet {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            defs: BTreeMap::new(),
        }
    }

    /// `fs.String(name, default, usage)`.
    pub fn string(&mut self, name: &str, default: &str, usage: &str) -> &mut Self {
        self.defs.insert(
            name.into(),
            Def {
                usage: usage.into(),
                default: default.into(),
                boolean: false,
            },
        );
        self
    }

    /// `fs.Bool(name, false, usage)`.
    pub fn bool(&mut self, name: &str, usage: &str) -> &mut Self {
        self.defs.insert(
            name.into(),
            Def {
                usage: usage.into(),
                default: "false".into(),
                boolean: true,
            },
        );
        self
    }

    /// The default usage: `Usage of <name>:` and `PrintDefaults`.
    pub fn usage(&self) -> String {
        let mut o = format!("Usage of {}:\n", self.name);
        for (name, d) in &self.defs {
            let mut b = format!("  -{name}");
            if !d.boolean {
                b += " string";
            }
            if b.len() <= 4 {
                b += "\t";
            } else {
                b += "\n    \t";
            }
            b += &d.usage.replace('\n', "\n    \t");
            let zero = if d.boolean {
                d.default == "false"
            } else {
                d.default.is_empty()
            };
            if !zero {
                if d.boolean {
                    b += &format!(" (default {})", d.default);
                } else {
                    b += &format!(" (default {})", go_quote(&d.default));
                }
            }
            o += &b;
            o += "\n";
        }
        o
    }

    fn fail(&self, msg: String) -> FlagError {
        FlagError {
            output: format!("{msg}\n{}", self.usage()),
            message: msg,
            help: false,
        }
    }

    /// `fs.Parse(args)`.
    pub fn parse(&self, args: &[String]) -> Result<Parsed, FlagError> {
        let mut p = Parsed::default();
        let mut i = 0;
        while i < args.len() {
            let s = &args[i];
            if s.len() < 2 || !s.starts_with('-') {
                break;
            }
            let mut minuses = 1;
            if s.as_bytes()[1] == b'-' {
                minuses = 2;
                if s.len() == 2 {
                    i += 1;
                    break;
                }
            }
            let name = &s[minuses..];
            if name.is_empty() || name.starts_with('-') || name.starts_with('=') {
                return Err(self.fail(format!("bad flag syntax: {s}")));
            }
            i += 1;
            let (name, value) = match name.split_once('=') {
                Some((n, v)) => (n, Some(v.to_owned())),
                None => (name, None),
            };
            let Some(d) = self.defs.get(name) else {
                if name == "help" || name == "h" {
                    return Err(FlagError {
                        message: "flag: help requested".into(),
                        output: self.usage(),
                        help: true,
                    });
                }
                return Err(self.fail(format!("flag provided but not defined: -{name}")));
            };
            if d.boolean {
                let v = match value {
                    None => "true".to_owned(),
                    Some(v) => match v.as_str() {
                        "1" | "t" | "T" | "TRUE" | "true" | "True" => "true".to_owned(),
                        "0" | "f" | "F" | "FALSE" | "false" | "False" => "false".to_owned(),
                        _ => {
                            return Err(self.fail(format!(
                                "invalid boolean value {} for -{name}: parse error",
                                go_quote(&v)
                            )));
                        }
                    },
                };
                p.values.insert(name.into(), v);
                continue;
            }
            let v = match value {
                Some(v) => v,
                None if i < args.len() => {
                    i += 1;
                    args[i - 1].clone()
                }
                None => return Err(self.fail(format!("flag needs an argument: -{name}"))),
            };
            p.values.insert(name.into(), v);
        }
        p.rest = args[i..].to_vec();
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set() -> FlagSet {
        let mut fs = FlagSet::new("macvm install");
        fs.string("owner", "", "the user the VM belongs to")
            .string("app-version", "4.0.0", "the app's version")
            .bool("once", "one pass");
        fs
    }

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_like_go() {
        let fs = set();
        let p = fs
            .parse(&a(&["--owner", "alice", "-once", "x", "--owner=bob"]))
            .unwrap();
        assert_eq!(p.get(&fs, "owner"), "alice");
        assert!(p.flag("once"));
        assert_eq!(p.rest, a(&["x", "--owner=bob"]));
        assert_eq!(p.get(&fs, "app-version"), "4.0.0");
        let p = fs.parse(&a(&["-owner=", "--", "-once"])).unwrap();
        assert_eq!(p.get(&fs, "owner"), "");
        assert_eq!(p.rest, a(&["-once"]));
    }

    #[test]
    fn errors_and_usage_like_go() {
        let fs = set();
        let usage = "Usage of macvm install:\n  -app-version string\n    \tthe app's version (default \"4.0.0\")\n  -once\n    \tone pass\n  -owner string\n    \tthe user the VM belongs to\n";
        assert_eq!(fs.usage(), usage);
        let e = fs.parse(&a(&["--nope"])).unwrap_err();
        assert_eq!(
            e.output,
            format!("flag provided but not defined: -nope\n{usage}")
        );
        for (arg, name) in [("--é", "é"), ("-é=1", "é"), ("--日本=x=y", "日本")] {
            let e = fs.parse(&a(&[arg])).unwrap_err();
            assert_eq!(e.message, format!("flag provided but not defined: -{name}"));
        }
        let e = fs.parse(&a(&["--owner"])).unwrap_err();
        assert_eq!(e.message, "flag needs an argument: -owner");
        let e = fs.parse(&a(&["---x"])).unwrap_err();
        assert_eq!(e.message, "bad flag syntax: ---x");
        let e = fs.parse(&a(&["-h"])).unwrap_err();
        assert!(e.help);
        assert_eq!(e.output, usage);
        let e = fs.parse(&a(&["-once=maybe"])).unwrap_err();
        assert_eq!(
            e.message,
            "invalid boolean value \"maybe\" for -once: parse error"
        );
    }
}
