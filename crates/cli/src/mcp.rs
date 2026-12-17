//! MCP over stdio: one JSON-RPC message per line.

use std::io::{BufRead, Write};

use serde_json::{json, Value};

use crate::{api, render, Res, VERSION};

const PROTOCOLS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub fn serve() -> Res<()> {
    let (stdin, mut out) = (std::io::stdin().lock(), std::io::stdout());
    for line in stdin.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(m) => handle(&m),
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ),
        };
        if let Some(r) = reply {
            writeln!(out, "{r}")
                .and_then(|_| out.flush())
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn handle(m: &Value) -> Option<Value> {
    let id = m.get("id").filter(|i| !i.is_null())?; // notifications get no answer
    let method = m["method"].as_str()?;
    let body = match method {
        "initialize" => {
            let asked = m["params"]["protocolVersion"].as_str().unwrap_or_default();
            let v = PROTOCOLS
                .iter()
                .find(|p| **p == asked)
                .unwrap_or(&PROTOCOLS[0]);
            Ok(json!({
                "protocolVersion": v,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "querk", "version": VERSION},
                "instructions": "Use read_plan on any Postgres EXPLAIN output; it runs locally and is free. Use diff_plans to confirm a fix. review_query sends the text to querk.io and uses the person's quota, so only call it when they ask for a written review."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => Ok(call(&m["params"])),
        _ => Err(json!({"code": -32601, "message": "Method not found"})),
    };
    Some(match body {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

fn tools() -> Value {
    let s = |d: &str| json!({"type": "string", "description": d});
    json!([
        {
            "name": "read_plan",
            "title": "Read a query plan",
            "description": "Read Postgres EXPLAIN output (text or JSON). Returns each node's share of the time and the problems found, with index DDL and rollback where one applies. Runs on this machine; nothing is sent anywhere.",
            "inputSchema": {"type": "object", "properties": {"plan": s("Output of EXPLAIN, ideally EXPLAIN (ANALYZE, BUFFERS)")}, "required": ["plan"]},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "diff_plans",
            "title": "Compare two query plans",
            "description": "Compare two EXPLAIN outputs for the same query and say whether the second is better or worse, and why. Runs on this machine.",
            "inputSchema": {"type": "object", "properties": {"before": s("EXPLAIN output before the change"), "after": s("EXPLAIN output after the change")}, "required": ["before", "after"]},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "review_query",
            "title": "Get a written review",
            "description": "Send SQL, an EXPLAIN plan or a slow-query log excerpt to querk.io and get a written review. Needs an API key and uses the account's quota. Literal values in the text are sent too.",
            "inputSchema": {"type": "object", "properties": {"input": s("SQL, EXPLAIN output or slow-query log excerpt")}, "required": ["input"]},
            "annotations": {"readOnlyHint": false, "openWorldHint": true}
        }
    ])
}

fn call(p: &Value) -> Value {
    let a = &p["arguments"];
    let arg = |k: &str| {
        a[k].as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(format!("'{k}' is required"))
    };
    let r: Res<String> = match p["name"].as_str().unwrap_or_default() {
        "read_plan" => arg("plan").and_then(|s| {
            querk_core::analyze(s)
                .map(|r| render::report(&r, false))
                .map_err(|e| e.0)
        }),
        "diff_plans" => (|| {
            let p = |k: &str| querk_core::parse(arg(k)?).map_err(|e| format!("{k}: {e}"));
            Ok(render::diff(
                &querk_core::diff(&p("before")?, &p("after")?, 1.5),
                false,
            ))
        })(),
        "review_query" => arg("input").and_then(api::review).map(|v| {
            let url = v["review_url"]
                .as_str()
                .map(|u| format!("\n\n{u}"))
                .unwrap_or_default();
            format!("{}{url}", v["review_md"].as_str().unwrap_or_default())
        }),
        other => Err(format!("No tool called '{other}'")),
    };
    let (text, bad) = match r {
        Ok(t) => (t, false),
        Err(e) => (e, true),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": bad})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaks_the_protocol() {
        let r = handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}})).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
        assert!(handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        assert_eq!(
            handle(&json!({"jsonrpc":"2.0","id":"a","method":"nope"})).unwrap()["error"]["code"],
            -32601
        );
        let r = handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"read_plan","arguments":{"plan":"select 1"}}})).unwrap();
        assert_eq!(r["result"]["isError"], true);
        let plan =
            "Seq Scan on t  (cost=0.00..9.00 rows=1 width=4) (actual time=0.1..5.0 rows=1 loops=1)";
        let r = handle(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_plan","arguments":{"plan":plan}}})).unwrap();
        assert_eq!(r["result"]["isError"], false);
    }
}
