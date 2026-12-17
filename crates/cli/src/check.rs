//! `querk check`: the CI command.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use querk_core::{Diff, Finding, Plan, Severity, Verdict};

use crate::{api, render, sql, Args, Res};

pub fn ratio(a: &Args) -> Res<f64> {
    match a.get("max-ratio") {
        None => Ok(1.5),
        Some(v) => v
            .parse::<f64>()
            .ok()
            .filter(|r| *r >= 1.0 && r.is_finite())
            .ok_or("--max-ratio must be a number of 1 or more".into()),
    }
}

enum Outcome {
    Compared { diff: Diff, findings: Vec<Finding> },
    New { findings: Vec<Finding>, saved: bool },
    Failed(String),
}

pub fn run(a: Args) -> Res<u8> {
    let ratio = ratio(&a)?;
    let files = collect(&a.rest)?;
    let db = a
        .get("database")
        .map(str::to_string)
        .or_else(|| std::env::var("DATABASE_URL").ok().filter(|s| !s.is_empty()));
    let on = render::color();
    let mut results = Vec::new();

    for f in &files {
        let out = one(f, db.as_deref(), &a, ratio).unwrap_or_else(Outcome::Failed);
        print(f, &out, on);
        results.push((f.clone(), out));
    }
    let worse = results
        .iter()
        .filter(
            |(_, o)| matches!(o, Outcome::Compared { diff, .. } if diff.verdict == Verdict::Worse),
        )
        .count();
    let failed = results
        .iter()
        .filter(|(_, o)| matches!(o, Outcome::Failed(_)))
        .count();
    let high = results.iter().filter(|(_, o)| has_high(o)).count();
    let strict = a.has("strict") && high > 0;

    if let Some(path) = a.get("markdown") {
        std::fs::write(path, markdown(&results, worse, failed))
            .map_err(|e| format!("Can't write {path}: {e}"))?;
    }
    println!("\n{}", summary(results.len(), worse, failed));
    if strict && worse == 0 && failed == 0 {
        println!("--strict: {high} with a high-severity finding.");
    }
    Ok(if failed > 0 {
        2
    } else {
        u8::from(worse > 0 || strict)
    })
}

fn has_high(o: &Outcome) -> bool {
    match o {
        Outcome::Compared { findings, .. } | Outcome::New { findings, .. } => {
            findings.iter().any(|f| f.severity == Severity::High)
        }
        Outcome::Failed(_) => false,
    }
}

fn summary(n: usize, worse: usize, failed: usize) -> String {
    let q = |n: usize| format!("{n} quer{}", if n == 1 { "y" } else { "ies" });
    match (worse, failed) {
        (0, 0) => format!("{} checked, none got worse.", q(n)),
        (w, 0) => format!("{} checked, {w} got worse.", q(n)),
        (0, f) => format!("{} checked, {f} couldn't be read.", q(n)),
        (w, f) => format!("{} checked, {w} got worse, {f} couldn't be read.", q(n)),
    }
}

fn collect(paths: &[String]) -> Res<Vec<PathBuf>> {
    let roots: Vec<PathBuf> = if paths.is_empty() {
        vec!["queries".into()]
    } else {
        paths.iter().map(PathBuf::from).collect()
    };
    let mut out = Vec::new();
    for r in &roots {
        let meta = std::fs::metadata(r).map_err(|e| format!("Can't open {}: {e}", r.display()))?;
        if meta.is_dir() {
            walk(r, 0, &mut out)?
        } else {
            out.push(r.clone())
        }
    }
    out.sort();
    out.dedup();
    if out.is_empty() {
        return Err(format!(
            "No .sql files in {}",
            roots
                .iter()
                .map(|r| r.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(out)
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Res<()> {
    if depth > 16 {
        return Ok(());
    }
    for e in std::fs::read_dir(dir)
        .map_err(|e| format!("Can't read {}: {e}", dir.display()))?
        .flatten()
    {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&p, depth + 1, out)?,
            Ok(t) if t.is_file() && p.extension().is_some_and(|x| x == "sql") => out.push(p),
            _ => {}
        }
    }
    Ok(())
}

fn one(file: &Path, db: Option<&str>, a: &Args, ratio: f64) -> Res<Outcome> {
    let src = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let stmt = sql::single_statement(&src)?;
    let json = explain(stmt, db, a.has("analyze"))?;
    let report = querk_core::analyze(&json).map_err(|e| e.0)?;
    if a.has("push") {
        // The dashboard is extra: not reaching it mustn't fail someone's build.
        let name = saved_name(file);
        match api::push(&name, &json) {
            Ok(v) => println!("{}", render::plain(&api::push_line(&name, &v))),
            Err(e) => eprintln!("{name}: not saved to querk.io. {}", render::plain(&e)),
        }
    }
    let base = file.with_extension("plan.json");
    let old: Option<Plan> = match std::fs::read_to_string(&base) {
        Ok(s) => Some(querk_core::parse(&s).map_err(|e| format!("{}: {e}", base.display()))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", base.display())),
    };
    let update = a.has("update");
    if update {
        std::fs::write(&base, format!("{}\n", json.trim()))
            .map_err(|e| format!("{}: {e}", base.display()))?;
    }
    Ok(match old {
        // After --update the new plan is the accepted one, so nothing is "worse".
        Some(_) if update => Outcome::New {
            findings: report.findings,
            saved: true,
        },
        Some(p) => Outcome::Compared {
            diff: querk_core::diff(&p, &report.plan, ratio),
            findings: report.findings,
        },
        None => Outcome::New {
            findings: report.findings,
            saved: update,
        },
    })
}

/// `./queries/orders/list.sql` -> `queries/orders/list`, so two list.sql files stay apart.
fn saved_name(file: &Path) -> String {
    file.with_extension("")
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// A cursor takes exactly one statement, so the server itself refuses a second one,
/// whatever `sql::single_statement` made of the text.
const RUN_ONE: &str = "DO $querk$ DECLARE r record; o text := ''; BEGIN \
    FOR r IN EXECUTE current_setting('querk.q') LOOP o := o || r.\"QUERY PLAN\"::text; END LOOP; \
    PERFORM set_config('querk.plan', o, true); END $querk$";

/// Ask psql, which already knows about TLS, .pgpass, service files and proxies.
fn explain(stmt: &str, db: Option<&str>, analyze: bool) -> Res<String> {
    let params = sql::has_params(stmt);
    if params && analyze {
        return Err(
            "it has $1 parameters, so --analyze can't run it; put a real value in the file".into(),
        );
    }
    let opts = match (analyze, params) {
        (true, _) => "ANALYZE, BUFFERS, FORMAT JSON",
        (_, true) => "GENERIC_PLAN, FORMAT JSON",
        _ => "FORMAT JSON",
    };
    let mut c = Command::new("psql");
    c.args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1"]);
    if let Some(url) = db {
        let (safe, password) = split_password(url);
        if let Some(p) = password {
            c.env("PGPASSWORD", p); // keeps it out of the process list
        }
        c.args(["-d", &safe]);
    }
    // -c never interprets backslash commands or :variables inside a statement.
    c.env("PGCLIENTENCODING", "UTF8");
    c.args([
        "-c",
        "BEGIN READ ONLY",
        "-c",
        "SET LOCAL statement_timeout = '60s'",
    ]);
    c.arg("-c").arg(format!(
        "SET LOCAL querk.q = {}",
        sql::literal(&format!("EXPLAIN ({opts})\n{stmt}\n"))
    ));
    c.args(["-c", RUN_ONE]);
    c.args([
        "-c",
        "SELECT current_setting('querk.plan')",
        "-c",
        "ROLLBACK",
    ]);
    let out = c.output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            "psql isn't installed; check needs it to reach your database".to_string()
        }
        _ => format!("couldn't run psql: {e}"),
    })?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        let line = e
            .lines()
            .find(|l| l.contains("ERROR") || l.contains("error") || l.contains("FATAL"))
            .or(e.lines().next())
            .unwrap_or("psql failed");
        let hint = if params && (line.contains("GENERIC_PLAN") || line.contains("no parameter")) {
            " ($1 parameters need Postgres 16 or newer)"
        } else {
            ""
        };
        if line.contains("multi-query") {
            return Err("it holds more than one statement; put each query in its own file".into());
        }
        return Err(format!("{}{hint}", line.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `postgres://user:pass@host/db` -> (`postgres://user@host/db`, decoded password)
fn split_password(url: &str) -> (String, Option<String>) {
    let Some(at) = url.find("://") else {
        return (url.into(), None);
    };
    let (scheme, rest) = url.split_at(at + 3);
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let Some(i) = rest[..end].rfind('@') else {
        return (url.into(), None);
    };
    let Some((user, pass)) = rest[..i].split_once(':') else {
        return (url.into(), None);
    };
    (
        format!("{scheme}{user}{}", &rest[i..]),
        Some(percent_decode(pass)),
    )
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| s.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn print(f: &Path, o: &Outcome, on: bool) {
    println!("\n{}", render::plain(&f.display().to_string()));
    let list = |fs: &[Finding]| {
        for x in fs.iter().filter(|x| x.severity <= Severity::Medium) {
            println!("  {}: {}", render::word(x.severity), x.title);
        }
    };
    match o {
        Outcome::Compared { diff, findings } => {
            print!("  {}", render::diff(diff, on));
            if diff.verdict != Verdict::Same {
                list(findings);
            }
        }
        Outcome::New { findings, saved } => {
            println!(
                "  {}",
                if *saved {
                    "Saved as the baseline."
                } else {
                    "No baseline yet. Run 'querk check --update' and commit the .plan.json file."
                }
            );
            list(findings);
        }
        Outcome::Failed(e) => println!("  Skipped: {}", render::plain(e)),
    }
}

/// The hidden first line lets the Action find and update its own comment.
fn markdown(rs: &[(PathBuf, Outcome)], worse: usize, failed: usize) -> String {
    let mut o = String::from("<!-- querk-check -->\n");
    let _ = writeln!(o, "**Query plans:** {}\n", summary(rs.len(), worse, failed));
    o.push_str("| Query | Result | Before | After |\n| --- | --- | --- | --- |\n");
    for (f, r) in rs {
        let name = render::md(&f.display().to_string());
        let _ = match r {
            Outcome::Compared { diff: d, .. } => {
                let (x, y) = match d.ms {
                    Some((x, y)) => (render::ms(x), render::ms(y)),
                    None => (
                        format!("cost {:.0}", d.cost.0),
                        format!("cost {:.0}", d.cost.1),
                    ),
                };
                writeln!(o, "| {name} | {} | {x} | {y} |", render::verdict(d.verdict))
            }
            Outcome::New { saved, .. } => writeln!(
                o,
                "| {name} | {} | | |",
                if *saved { "Saved" } else { "No baseline" }
            ),
            Outcome::Failed(e) => writeln!(o, "| {name} | Skipped: {} | | |", render::md(e)),
        };
    }
    for (f, r) in rs {
        let Outcome::Compared { diff, findings } = r else {
            continue;
        };
        if diff.verdict != Verdict::Worse {
            continue;
        }
        let _ = writeln!(o, "\n**{}**\n", render::md(&f.display().to_string()));
        for c in &diff.changes {
            let _ = writeln!(o, "- {}", render::md(&c.text));
        }
        for x in findings
            .iter()
            .filter(|x| x.severity == Severity::High)
            .take(3)
        {
            let _ = writeln!(o, "\n{}. {}\n", render::md(&x.title), render::md(&x.detail));
            if let Some(s) = &x.fix {
                o.push_str(&render::fence(s));
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_leaves_the_url() {
        assert_eq!(
            split_password("postgres://u:p%40ss@h:5432/d?sslmode=require"),
            (
                "postgres://u@h:5432/d?sslmode=require".into(),
                Some("p@ss".into())
            )
        );
        assert_eq!(
            split_password("postgres://u@h/d"),
            ("postgres://u@h/d".into(), None)
        );
        assert_eq!(
            split_password("host=x dbname=y"),
            ("host=x dbname=y".into(), None)
        );
        assert_eq!(
            split_password("postgres://u:a%zz%é@h/d").1,
            Some("a%zz%é".into())
        );
    }

    #[test]
    fn saved_names_keep_their_folder() {
        assert_eq!(
            saved_name(Path::new("./queries/a/list.sql")),
            "queries/a/list"
        );
        assert_eq!(saved_name(Path::new("../x.sql")), "x");
    }

    #[test]
    fn markdown_cannot_be_broken_out_of() {
        let s = render::md("x | <img src=y> @team [a](b) `c`\nnext");
        assert!(!s.contains('<') && !s.contains('\n') && !s.contains("@team"));
        assert!(render::fence("a ``` b").starts_with("````sql"));
    }
}
