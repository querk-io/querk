//! Text-format EXPLAIN, including psql's table borders and auto_explain log entries.

use crate::{bare, err, Node, ParseError, Plan, Trigger, MAX_DEPTH, MAX_NODES, TOO_MANY};

pub(crate) fn looks_like_plan(t: &str) -> bool {
    t.lines().any(|l| {
        (l.contains("(cost=") && l.contains(" rows=") && l.contains(" width="))
            || (l.contains("(actual ") && l.contains("loops="))
            || l.trim_start().starts_with("->  ")
    })
}

struct Line<'a> {
    indent: usize,
    body: &'a str,
    arrow: bool,
}

fn split(raw: &str) -> Line<'_> {
    let indent = raw.len() - raw.trim_start().len();
    let body = raw.trim();
    match body.strip_prefix("->") {
        Some(rest) => Line {
            indent,
            body: rest.trim_start(),
            arrow: true,
        },
        None => Line {
            indent,
            body,
            arrow: false,
        },
    }
}

fn is_node(body: &str) -> bool {
    body.contains("(cost=") || body.contains("(actual ") || body.contains("(never executed)")
}

/// psql's aligned output, CSV quoting and log tabs.
fn clean(line: &str) -> String {
    let l = line.trim_end().replace('\t', "        ");
    let t = l.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') && !t.contains("\": ") {
        return t[1..t.len() - 1].replace("\"\"", "\"");
    }
    if t.len() >= 2 && t.starts_with('|') && t.ends_with('|') {
        return t[1..t.len() - 1].trim_end().to_string();
    }
    l
}

pub(crate) fn parse(input: &str) -> Result<Plan, ParseError> {
    let lines: Vec<String> = input.lines().map(clean).collect();
    let start = lines
        .iter()
        .position(|l| is_node(l.trim()) && !l.trim().starts_with("->"))
        .or_else(|| {
            // COSTS OFF: the root is the line right above the first detail or arrow.
            lines
                .iter()
                .position(|l| l.trim_start().starts_with("->"))
                .map(|a| {
                    (0..a)
                        .rev()
                        .take_while(|i| {
                            let t = lines[*i].trim();
                            !t.is_empty() && !t.starts_with("---") && t != "QUERY PLAN"
                        })
                        .last()
                        .unwrap_or(a)
                })
        });
    let Some(start) = start else {
        return err("Couldn't find the top line of the plan.");
    };

    let mut plan = Plan {
        format: "text",
        ..Plan::default()
    };
    // (indent, node id) of the open path.
    let mut open: Vec<(usize, usize)> = Vec::new();
    // "CTE x" / "SubPlan 1" headers waiting for their first node.
    let mut header: Option<(usize, String)> = None;
    let mut in_jit = false;
    let mut in_workers: Option<usize> = None;
    let mut in_planning: Option<usize> = None;

    for (i, raw) in lines.iter().enumerate().skip(start) {
        let l = split(raw);
        if l.body.is_empty() || l.body.starts_with("---") {
            continue;
        }
        if l.body.starts_with('(') && l.body.ends_with(" rows)") || l.body == "(1 row)" {
            break;
        }
        if i == start || l.arrow || (header.is_some() && is_node(l.body)) {
            if i != start && !l.arrow && !is_node(l.body) {
                continue;
            }
            // A subplan hangs off whatever its header line is printed under.
            let at = header
                .as_ref()
                .map_or(l.indent, |(h, _)| (*h).min(l.indent));
            while open.last().is_some_and(|(ind, _)| *ind >= at) {
                open.pop();
            }
            if i != start && open.is_empty() {
                break; // a second plan follows; read only the first
            }
            if plan.nodes.len() >= MAX_NODES {
                return err(TOO_MANY);
            }
            if open.len() > MAX_DEPTH {
                return err("That plan is nested too deeply to read.");
            }
            let mut n = node(l.body);
            n.id = plan.nodes.len();
            n.parent = open.last().map(|(_, id)| *id);
            n.depth = open.len();
            if let Some((_, h)) = header.take() {
                n.result_refs = result_refs(&h);
                n.subplan = Some(subplan_name(&h));
            }
            open.push((l.indent, n.id));
            plan.nodes.push(n);
            in_workers = None;
            continue;
        }

        if in_jit {
            if let Some(rest) = l.body.strip_prefix("Timing:") {
                plan.jit_ms = rest.split("Total ").nth(1).and_then(num);
                in_jit = false;
            }
            continue;
        }
        if l.body == "JIT:" {
            in_jit = true;
            continue;
        }
        let (key, val) = match l.body.split_once(':') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => {
                if ["CTE ", "InitPlan", "SubPlan"]
                    .iter()
                    .any(|k| l.body.starts_with(k))
                {
                    header = Some((l.indent, l.body.to_string()));
                }
                continue;
            }
        };
        match key {
            "Planning Time" | "Planning time" => {
                plan.planning_ms = num(val);
                continue;
            }
            "Execution Time" | "Execution time" | "Total runtime" => {
                plan.execution_ms = num(val);
                continue;
            }
            _ => {}
        }
        if let Some(name) = key.strip_prefix("Trigger ") {
            if let (Some(ms), Some(calls)) = (after(val, "time="), after(val, "calls=")) {
                plan.triggers.push(Trigger {
                    name: name.to_string(),
                    ms,
                    calls,
                });
            }
            continue;
        }
        // "Planning:" has its own Buffers line, which isn't the query's.
        if key == "Planning" && val.is_empty() {
            in_planning = Some(l.indent);
            continue;
        }
        if in_planning.is_some_and(|p| l.indent > p) {
            continue;
        }
        // Details belong to the innermost open node that is less indented.
        let Some((_, id)) = open
            .iter()
            .rev()
            .find(|(ind, _)| *ind < l.indent || *ind == 0)
        else {
            continue;
        };
        // Per-worker lines repeat sort and buffer numbers; the node line has the total.
        if key.starts_with("Worker ") {
            in_workers = Some(l.indent);
        }
        if in_workers.is_some_and(|w| l.indent > w) {
            if key.starts_with("Sort Method") {
                detail(&mut plan.nodes[*id], key, val, true);
            }
            continue;
        }
        if key.starts_with("Worker ") {
            if val.starts_with("Sort Method") {
                let (k, v) = val.split_once(':').unwrap_or((val, ""));
                detail(&mut plan.nodes[*id], k, v.trim(), true);
            }
            continue;
        }
        in_workers = None;
        detail(&mut plan.nodes[*id], key, val, false);
    }
    Ok(plan)
}

pub(crate) fn subplan_name(s: &str) -> String {
    s.split(" (returns").next().unwrap_or(s).trim().to_string()
}

/// `InitPlan 1 (returns $0,$1)` is used as `$0`; Postgres 17 and up write `(InitPlan 1)`.
pub(crate) fn result_refs(header: &str) -> Vec<String> {
    if !header.starts_with("InitPlan") {
        return Vec::new();
    }
    match header.split_once("(returns ") {
        Some((_, r)) => r
            .trim_end_matches(')')
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| x.len() > 1)
            .collect(),
        None => vec![format!("({})", header.trim())],
    }
}

fn num(s: &str) -> Option<f64> {
    let s = s.trim_start();
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | 'e' | 'E' | '+')))
        .unwrap_or(s.len());
    s[..end].parse().ok()
}

fn after(s: &str, key: &str) -> Option<f64> {
    s.find(key).and_then(|i| num(&s[i + key.len()..]))
}

fn detail(n: &mut Node, key: &str, val: &str, worker: bool) {
    match key {
        "Filter" => n.filter = Some(val.into()),
        "Index Cond" | "Recheck Cond" | "TID Cond" => {
            n.index_cond.get_or_insert_with(|| val.into());
        }
        "Hash Cond" | "Merge Cond" => n.join_cond = Some(val.into()),
        "Join Filter" => n.join_filter = Some(val.into()),
        "Sort Key" => n.sort_key = split_top(val),
        "Sort Method" => {
            let method = val.split("  ").next().unwrap_or(val).trim();
            let disk = after(val, "Disk: ");
            if worker {
                if disk.is_some() {
                    n.sort_disk_kb = Some(n.sort_disk_kb.unwrap_or(0.0) + disk.unwrap_or(0.0));
                    n.sort_method = Some(method.into());
                }
            } else {
                n.sort_method = Some(method.into());
                n.sort_disk_kb = disk;
            }
        }
        "Buckets" => n.hash_batches = after(val, "Batches: "),
        "Batches" => n.hash_batches = num(val),
        "Rows Removed by Filter" => n.rows_removed_filter = num(val),
        "Rows Removed by Join Filter" => n.rows_removed_join = num(val),
        "Heap Fetches" => n.heap_fetches = num(val),
        "Heap Blocks" => n.lossy_blocks = after(val, "lossy="),
        "Workers Planned" => n.workers_planned = num(val),
        "Workers Launched" => n.workers_launched = num(val),
        "Buffers" => {
            for part in val.split(", ") {
                if let Some(s) = part.trim().strip_prefix("shared") {
                    n.shared_hit = after(s, "hit=").or(Some(0.0));
                    n.shared_read = after(s, "read=").or(Some(0.0));
                } else if let Some(s) = part.trim().strip_prefix("temp") {
                    n.temp_written = after(s, "written=");
                }
            }
        }
        _ => {}
    }
}

fn node(body: &str) -> Node {
    let mut n = Node::default();
    let cut = ["(cost=", "(actual ", "(never executed)"]
        .iter()
        .filter_map(|k| body.find(k))
        .min()
        .unwrap_or(body.len());
    let name = body[..cut].trim();
    let tail = &body[cut..];
    if let Some(i) = tail.find("(cost=") {
        let c = &tail[i + 6..];
        n.startup_cost = num(c);
        n.total_cost = after(c, "..");
        n.plan_rows = after(c, "rows=");
    }
    if let Some(i) = tail.find("(actual ") {
        let a = &tail[i + 8..];
        if a.starts_with("time=") {
            n.actual_ms = after(a, "..");
        }
        n.actual_rows = after(a, "rows=");
        n.loops = after(a, "loops=");
    }
    n.never_executed = tail.contains("(never executed)");
    name_parts(&mut n, name);
    n
}

fn name_parts(n: &mut Node, name: &str) {
    let (head, on) = match name.find(" on ") {
        Some(i) => (&name[..i], Some(name[i + 4..].trim())),
        None => (name, None),
    };
    let (label, index) = match head.split_once(" using ") {
        Some((l, ix)) => (l, Some(ix)),
        None => (head, None),
    };
    n.label = label.trim().to_string();
    n.index = index.map(bare);
    if let Some(on) = on {
        if n.label.ends_with("Bitmap Index Scan") {
            n.index = Some(bare(on));
            return;
        }
        let (rel, alias) = split_name(on);
        n.relation = Some(bare(rel));
        n.alias = alias.map(bare);
    }
}

/// `public."My Table" t` -> (`public."My Table"`, Some("t"))
fn split_name(s: &str) -> (&str, Option<&str>) {
    let mut quoted = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ' ' if !quoted => return (&s[..i], Some(s[i + 1..].trim())),
            _ => {}
        }
    }
    (s, None)
}

/// Split on commas that aren't inside brackets or quotes.
pub(crate) fn split_top(s: &str) -> Vec<String> {
    let (mut depth, mut quoted, mut from, mut out) = (0i32, false, 0usize, Vec::new());
    for (i, c) in s.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            '(' | '[' if !quoted => depth += 1,
            ')' | ']' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                out.push(s[from..i].trim().to_string());
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(s[from..].trim().to_string());
    out.retain(|x| !x.is_empty());
    out
}
