mod api;
mod check;
mod mcp;
mod render;
mod sql;

use std::io::{IsTerminal, Read};
use std::process::ExitCode;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
Reads Postgres query plans and points at the node that costs the time.

Works offline, no account:
  querk plan [FILE]             Read an EXPLAIN plan (text or JSON)
  querk diff OLD NEW            Compare two plans for the same query
  querk check [PATH...]         EXPLAIN every .sql file and compare with its saved plan
  querk mcp                     Run as an MCP server for your editor

Needs an API key (querk.io/app):
  querk login                   Save an API key on this machine
  querk review [FILE]           Written review with index DDL and rollback
  querk push NAME [FILE]        Send a plan to a saved query and check it for drift

FILE is read from standard input when it is missing or '-'.

Options:
  --json                        Machine-readable output (plan, diff, review, push)

Options for check:
  --database URL                Connection string. Default: $DATABASE_URL, then psql's own settings
  --analyze                     Run each query to measure it, in a read-only transaction
  --update                      Save current plans as the new baseline
  --max-ratio N                 How much slower or dearer counts as worse (default 1.5)
  --strict                      Also fail on high-severity findings
  --markdown FILE               Write a summary for a pull request
  --push                        Also send each plan to your saved queries

Exit codes: 0 fine, 1 a plan got worse, 2 something went wrong.
";

pub type Res<T> = Result<T, String>;

pub struct Args {
    pub flags: Vec<(String, Option<String>)>,
    pub rest: Vec<String>,
}

impl Args {
    /// `valued` flags take the next argument.
    fn parse(argv: Vec<String>, known: &[&str], valued: &[&str]) -> Res<Args> {
        let (mut flags, mut rest) = (Vec::new(), Vec::new());
        let mut it = argv.into_iter();
        while let Some(a) = it.next() {
            if a == "--" {
                rest.extend(it.by_ref());
            } else if let Some(f) = a.strip_prefix("--") {
                let (name, inline) = match f.split_once('=') {
                    Some((n, v)) => (n.to_string(), Some(v.to_string())),
                    None => (f.to_string(), None),
                };
                if valued.contains(&name.as_str()) {
                    let v = inline
                        .or_else(|| it.next())
                        .ok_or(format!("--{name} needs a value"))?;
                    flags.push((name, Some(v)));
                } else if known.contains(&name.as_str()) {
                    flags.push((name, None));
                } else {
                    return Err(format!("Unknown option --{name}. Run 'querk help'."));
                }
            } else {
                rest.push(a);
            }
        }
        Ok(Args { flags, rest })
    }
    pub fn has(&self, n: &str) -> bool {
        self.flags.iter().any(|(f, _)| f == n)
    }
    pub fn get(&self, n: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|(f, _)| f == n)
            .and_then(|(_, v)| v.as_deref())
    }
}

pub fn read_input(path: Option<&str>) -> Res<String> {
    let mut bytes = Vec::new();
    let cap = querk_core::MAX_INPUT as u64 + 1;
    match path {
        None | Some("-") => {
            if std::io::stdin().is_terminal() {
                eprintln!("Paste the plan, then press Ctrl-D.");
            }
            std::io::stdin()
                .take(cap)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("Can't read standard input: {e}"))?;
        }
        Some(p) => {
            let f = std::fs::File::open(p).map_err(|e| format!("Can't open {p}: {e}"))?;
            f.take(cap)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("Can't read {p}: {e}"))?;
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn run(mut argv: Vec<String>) -> Res<u8> {
    let asks_help = argv.iter().any(|a| a == "--help" || a == "-h");
    let cmd = if argv.is_empty() || asks_help {
        "help".into()
    } else {
        argv.remove(0)
    };
    match cmd.as_str() {
        "plan" => {
            let a = Args::parse(argv, &["json"], &[])?;
            let r = querk_core::analyze(&read_input(a.rest.first().map(String::as_str))?)
                .map_err(|e| e.0)?;
            if a.has("json") {
                println!("{}", serde_json::to_string(&r).map_err(|e| e.to_string())?);
            } else {
                print!("{}", render::report(&r, render::color()));
            }
            Ok(0)
        }
        "diff" => {
            let a = Args::parse(argv, &["json"], &["max-ratio"])?;
            let [old, new] = a.rest.as_slice() else {
                return Err("Usage: querk diff OLD NEW".into());
            };
            let p =
                |f: &str| querk_core::parse(&read_input(Some(f))?).map_err(|e| format!("{f}: {e}"));
            let d = querk_core::diff(&p(old)?, &p(new)?, check::ratio(&a)?);
            if a.has("json") {
                println!("{}", serde_json::to_string(&d).map_err(|e| e.to_string())?);
            } else {
                print!("{}", render::diff(&d, render::color()));
            }
            Ok((d.verdict == querk_core::Verdict::Worse) as u8)
        }
        "check" => check::run(Args::parse(
            argv,
            &["analyze", "update", "strict", "push"],
            &["database", "max-ratio", "markdown"],
        )?),
        "review" => {
            let a = Args::parse(argv, &["json"], &[])?;
            let v = api::review(&read_input(a.rest.first().map(String::as_str))?)?;
            if a.has("json") {
                println!("{v}");
            } else {
                println!(
                    "{}\n",
                    render::plain(v["review_md"].as_str().unwrap_or_default().trim())
                );
                if let Some(u) = v["review_url"].as_str() {
                    println!("{u}");
                }
            }
            Ok(0)
        }
        "push" => {
            let a = Args::parse(argv, &["json"], &[])?;
            let Some(name) = a.rest.first() else {
                return Err("Usage: querk push NAME [FILE]".into());
            };
            let v = api::push(name, &read_input(a.rest.get(1).map(String::as_str))?)?;
            if a.has("json") {
                println!("{v}");
            } else {
                println!("{}", render::plain(&api::push_line(name, &v)));
            }
            Ok((v["verdict"] == "worse") as u8)
        }
        "login" => api::login().map(|_| 0),
        "mcp" => mcp::serve().map(|_| 0),
        "version" | "--version" | "-V" => {
            println!("querk {VERSION}");
            Ok(0)
        }
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(0)
        }
        other => Err(format!("No command called '{other}'. Run 'querk help'.")),
    }
}

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(c) => ExitCode::from(c),
        Err(e) => {
            eprintln!("querk: {}", render::plain(&e));
            ExitCode::from(2)
        }
    }
}
