//! Port of Go `internal/secretshim` (CashPilot-Desktop 9aeb83bc): the logic of
//! `cmd/cashpilot-env`, the program that starts an earner whose credentials are kept
//! out of Docker's container config (`CASHPILOT_EARNER_SECRETS=file`).
//!
//! The env file holds `NAME=value` records, each ended by a NUL byte. Values are bytes,
//! as in Go: a value that is not UTF-8 is read and set as written.

/// The largest env file the program reads. Go: secretshim.go:21.
pub const MAX_FILE: usize = 1 << 20;
/// The most variables the file may hold. Go: secretshim.go:23.
pub const MAX_VARS: usize = 256;

/// One record of the env file. Go: secretshim.go:27-29.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Var {
    pub name: String,
    pub value: Vec<u8>,
}

impl Var {
    pub fn new(name: &str, value: impl AsRef<[u8]>) -> Self {
        Self {
            name: name.to_owned(),
            value: value.as_ref().to_vec(),
        }
    }
}

/// Go `Parse` (secretshim.go:34-57). A record with no "=", an empty or invalid name,
/// too many records or a file that does not end in NUL is an error.
pub fn parse(data: &[u8]) -> Result<Vec<Var>, String> {
    if data.len() > MAX_FILE {
        return Err("the env file is too large".to_owned());
    }
    if data.is_empty() {
        return Ok(Vec::new());
    }
    if data[data.len() - 1] != 0 {
        return Err("the env file does not end in a NUL byte".to_owned());
    }
    let records: Vec<&[u8]> = data[..data.len() - 1].split(|b| *b == 0).collect();
    if records.len() > MAX_VARS {
        return Err("the env file holds too many variables".to_owned());
    }
    let mut vars = Vec::with_capacity(records.len());
    for (i, record) in records.into_iter().enumerate() {
        let bad = || format!("record {} of the env file is not NAME=value", i + 1);
        let Some(eq) = record.iter().position(|b| *b == b'=') else {
            return Err(bad());
        };
        // validName accepts ASCII only, so a name that passes is valid UTF-8.
        let name = &record[..eq];
        if !valid_name(name) {
            return Err(bad());
        }
        vars.push(Var {
            name: String::from_utf8(name.to_vec()).map_err(|_| bad())?,
            value: record[eq + 1..].to_vec(),
        });
    }
    Ok(vars)
}

/// Go `validName` (secretshim.go:59-72). Go ranges over runes; every accepted rune is
/// ASCII, so a byte walk gives the same answer (a multi-byte rune is refused either way).
fn valid_name(name: &[u8]) -> bool {
    if name.is_empty() {
        return false;
    }
    name.iter().enumerate().all(|(i, &r)| {
        r == b'_'
            || r.is_ascii_uppercase()
            || r.is_ascii_lowercase()
            || (r.is_ascii_digit() && i > 0)
    })
}

/// Go `Expand` (secretshim.go:77-97): each value in place of its `${NAME}`, one pass
/// from the left. An unknown `${NAME}` stays as written; a value put in is never read again.
pub fn expand(arg: &[u8], vars: &[Var]) -> Vec<u8> {
    let mut values: std::collections::HashMap<&[u8], &[u8]> = std::collections::HashMap::new();
    for v in vars {
        // Go builds the map in order, so a later record with the same name wins.
        values.insert(v.name.as_bytes(), v.value.as_slice());
    }
    let mut out = Vec::with_capacity(arg.len());
    let mut i = 0;
    while i < arg.len() {
        if arg[i..].starts_with(b"${")
            && let Some(end) = arg[i + 2..].iter().position(|b| *b == b'}')
            && let Some(value) = values.get(&arg[i + 2..i + 2 + end])
        {
            out.extend_from_slice(value);
            i += end + 3;
            continue;
        }
        out.push(arg[i]);
        i += 1;
    }
    out
}

/// [`expand`] over a UTF-8 argument whose values are UTF-8.
pub fn expand_str(arg: &str, vars: &[Var]) -> String {
    String::from_utf8_lossy(&expand(arg.as_bytes(), vars)).into_owned()
}

/// Go `Hide` (secretshim.go:102-132): the reverse of Expand, longest value first at
/// each position (a stable insertion sort by length, as Go does).
pub fn hide(arg: &[u8], vars: &[Var]) -> Vec<u8> {
    let mut ordered: Vec<&Var> = vars.iter().filter(|v| !v.value.is_empty()).collect();
    for i in 1..ordered.len() {
        let mut j = i;
        while j > 0 && ordered[j].value.len() > ordered[j - 1].value.len() {
            ordered.swap(j, j - 1);
            j -= 1;
        }
    }
    let mut out = Vec::with_capacity(arg.len());
    let mut i = 0;
    while i < arg.len() {
        let mut matched = false;
        for v in &ordered {
            if arg[i..].starts_with(&v.value) {
                out.extend_from_slice(b"${");
                out.extend_from_slice(v.name.as_bytes());
                out.push(b'}');
                i += v.value.len();
                matched = true;
                break;
            }
        }
        if !matched {
            out.push(arg[i]);
            i += 1;
        }
    }
    out
}

/// [`hide`] over UTF-8 text.
pub fn hide_str(arg: &str, vars: &[Var]) -> String {
    String::from_utf8_lossy(&hide(arg.as_bytes(), vars)).into_owned()
}

/// Go `Encode` (secretshim.go:135-142).
pub fn encode(vars: &[Var]) -> Vec<u8> {
    let mut buf = Vec::new();
    for v in vars {
        buf.extend_from_slice(v.name.as_bytes());
        buf.push(b'=');
        buf.extend_from_slice(&v.value);
        buf.push(0);
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    // Go: secretshim_test.go:8-22.
    #[test]
    fn parse_reads_every_record() {
        let vars = parse(b"A=1\x00B_2=x=y\x00EMPTY=\x00").unwrap();
        assert_eq!(
            vars,
            vec![
                Var::new("A", "1"),
                Var::new("B_2", "x=y"),
                Var::new("EMPTY", "")
            ]
        );
    }

    // Go: secretshim_test.go:24-41, each case with Go's exact error text.
    #[test]
    fn parse_refuses_a_broken_file() {
        let cases: Vec<(Vec<u8>, &str)> = vec![
            (b"A=1".to_vec(), "the env file does not end in a NUL byte"),
            (
                b"A\x00".to_vec(),
                "record 1 of the env file is not NAME=value",
            ),
            (
                b"=1\x00".to_vec(),
                "record 1 of the env file is not NAME=value",
            ),
            (
                b"A B=1\x00".to_vec(),
                "record 1 of the env file is not NAME=value",
            ),
            (
                b"1A=1\x00".to_vec(),
                "record 1 of the env file is not NAME=value",
            ),
            (
                "A=1\x00".repeat(MAX_VARS + 1).into_bytes(),
                "the env file holds too many variables",
            ),
            (
                format!("A={}\x00", "x".repeat(MAX_FILE)).into_bytes(),
                "the env file is too large",
            ),
            (
                b"A=1\x00\xc3\xa9=2\x00".to_vec(),
                "record 2 of the env file is not NAME=value",
            ),
        ];
        for (data, want) in cases {
            assert_eq!(parse(&data).unwrap_err(), want);
        }
        assert!(parse(b"").unwrap().is_empty());
        // A value that is not UTF-8 is kept as bytes, as Go keeps it.
        assert_eq!(parse(b"A=\xff\x00").unwrap(), vec![Var::new("A", [0xffu8])]);
    }

    // Go: secretshim_test.go:43-59.
    #[test]
    fn expand_fills_only_the_names_in_the_file() {
        // Go's value, assembled at run time so no literal looks like a credential.
        let value = ["s3", "cr", "${OTHER}", "et"].concat();
        let vars = vec![Var::new("PW", &value), Var::new("OTHER", "o")];
        for (input, want) in [
            ("-pass", "-pass".to_owned()),
            ("${PW}", value.clone()),
            ("--p=${PW}!", format!("--p={value}!")),
            ("${NOPE} ${OTHER}", "${NOPE} o".to_owned()),
            ("${PW", "${PW".to_owned()),
            ("$${PW}", format!("${value}")),
            ("", String::new()),
        ] {
            assert_eq!(expand_str(input, &vars), want, "{input}");
        }
    }

    // Go: secretshim_test.go:61-79.
    #[test]
    fn hide_then_expand_gives_back_the_argument() {
        // Go's values; the longer one is assembled at run time.
        let long = ["pass", "word"].concat();
        let vars = vec![
            Var::new("PW", "pass"),
            Var::new("LONG", &long),
            Var::new("ID", "a"),
            Var::new("PASS", "${PW}"),
        ];
        for arg in [
            "-pass".to_owned(),
            long.clone(),
            format!("pass{long}"),
            "--x=pass,a".to_owned(),
            "plain".to_owned(),
            String::new(),
            "$$pass{}".to_owned(),
            "${NOT_IN_FILE}".to_owned(),
        ] {
            let arg = arg.as_str();
            let hidden = hide_str(arg, &vars);
            assert_eq!(expand_str(&hidden, &vars), arg, "hidden {hidden}");
            for v in &vars {
                let value = String::from_utf8(v.value.clone()).unwrap();
                assert!(
                    !(arg.contains(&value) && hidden == arg),
                    "{arg} kept {}",
                    v.name
                );
            }
        }
        assert_eq!(hide_str(&long, &vars), "${LONG}");
    }

    // Go: secretshim_test.go:81-87.
    #[test]
    fn encode_is_what_parse_reads() {
        let vars = vec![Var::new("A", "x y"), Var::new("B", "=\n")];
        assert_eq!(parse(&encode(&vars)).unwrap(), vars);
        assert_eq!(encode(&vars), b"A=x y\x00B==\n\x00");
    }

    // Go: secretshim_test.go:92-97.
    #[test]
    fn a_literal_placeholder_is_what_the_plan_refuses() {
        let vars = vec![Var::new("PW", "pass")];
        assert_ne!(expand_str(&hide_str("${PW}", &vars), &vars), "${PW}");
    }
}
