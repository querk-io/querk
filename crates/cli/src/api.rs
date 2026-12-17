//! Calls to querk.io. Nothing here runs unless you ask for a review, a push or a login.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use crate::{Res, VERSION};

const NO_KEY: &str = "This needs an API key. Create one at https://querk.io/app/#keys, then run 'querk login' or set QUERK_API_KEY.";

fn base() -> Res<String> {
    let b = std::env::var("QUERK_API").unwrap_or_else(|_| "https://querk.io/api/v1".into());
    let local = b.starts_with("http://127.0.0.1") || b.starts_with("http://localhost");
    if !b.starts_with("https://") && !local {
        return Err(
            "QUERK_API must be an https address, or your key would travel in the clear.".into(),
        );
    }
    Ok(b.trim_end_matches('/').to_string())
}

fn key_path() -> Res<PathBuf> {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or("Can't find your home directory. Set QUERK_API_KEY instead.")?;
    Ok(dir.join("querk").join("key"))
}

fn key() -> Res<String> {
    if let Some(k) = std::env::var("QUERK_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
    {
        return Ok(k.trim().to_string());
    }
    let k = key_path()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    if k.trim().is_empty() {
        Err(NO_KEY.into())
    } else {
        Ok(k.trim().to_string())
    }
}

fn call(method: &str, path: &str, key: &str, body: Option<Value>) -> Res<Value> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(200))
        .redirects(0)
        .user_agent(&format!("querk-cli/{VERSION}"))
        .build();
    let req = agent
        .request(method, &format!("{}{path}", base()?))
        .set("Authorization", &format!("Bearer {key}"))
        .set("Accept", "application/json");
    let res = match body {
        Some(b) => req
            .set("Content-Type", "application/json")
            .send_string(&b.to_string()),
        None => req.call(),
    };
    let parse = |r: ureq::Response| {
        r.into_string()
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    };
    match res {
        Ok(r) if r.status() < 300 => {
            parse(r).ok_or("querk.io sent something unreadable. Try again in a minute.".into())
        }
        Ok(r) => Err(format!(
            "querk.io answered with an unexpected redirect ({}).",
            r.status()
        )),
        Err(ureq::Error::Status(401, _)) => {
            Err("That API key isn't valid. Create a new one at https://querk.io/app/#keys.".into())
        }
        Err(ureq::Error::Status(code, r)) => Err(parse(r)
            .and_then(|v| v["error"].as_str().map(str::to_string))
            .unwrap_or_else(|| {
                format!("querk.io answered with an error ({code}). Try again in a minute.")
            })),
        Err(e) => Err(format!("Can't reach querk.io: {e}")),
    }
}

pub fn review(input: &str) -> Res<Value> {
    call("POST", "/reviews", &key()?, Some(json!({ "input": input })))
}

pub fn push(name: &str, plan: &str) -> Res<Value> {
    // Check it here first, so a typo doesn't leave the machine.
    querk_core::parse(plan).map_err(|e| e.0)?;
    call(
        "POST",
        "/plans",
        &key()?,
        Some(json!({ "name": name, "plan": plan })),
    )
}

pub fn push_line(name: &str, v: &Value) -> String {
    match v["verdict"].as_str() {
        Some("baseline") => format!("{name}: saved as the baseline"),
        Some("worse") => {
            let why: Vec<&str> = v["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| c["worse"] == true)
                .filter_map(|c| c["text"].as_str())
                .collect();
            format!("{name}: worse than the baseline. {}", why.join("; "))
        }
        Some(x) => format!("{name}: {x}"),
        None => format!("{name}: saved"),
    }
}

pub fn login() -> Res<()> {
    print!("API key from https://querk.io/app/#keys: ");
    std::io::stdout().flush().ok();
    let mut k = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut k)
        .map_err(|e| e.to_string())?;
    let k = k.trim();
    if !k.starts_with("qk_") || k.len() > 200 {
        return Err("That doesn't look like a Querk key. They start with qk_.".into());
    }
    let me = call("GET", "/me", k, None)?;
    let p = key_path()?;
    write_private(&p, k).map_err(|e| format!("Can't save {}: {e}", p.display()))?;
    println!(
        "Signed in as {}. Key saved in {}.",
        me["email"].as_str().unwrap_or("you"),
        p.display()
    );
    Ok(())
}

fn write_private(p: &std::path::Path, s: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(p.parent().expect("key path has a parent"))?;
    let _ = std::fs::remove_file(p);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    writeln!(o.open(p)?, "{s}")
}
