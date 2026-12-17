//! JSON-format EXPLAIN, normalised to the names the text format uses.

use serde_json::Value;

use crate::{
    bare, err,
    text::{result_refs, subplan_name},
    Node, ParseError, Plan, Trigger, MAX_DEPTH, MAX_NODES, TOO_MANY,
};

pub(crate) fn parse(input: &str) -> Result<Plan, ParseError> {
    let s = unwrap_psql(input);
    let from = s.find(['[', '{']).unwrap_or(0);
    let mut stream = serde_json::Deserializer::from_str(&s[from..]).into_iter::<Value>();
    let v = match stream.next() {
        Some(Ok(v)) => v,
        Some(Err(e)) if e.is_eof() => {
            return err("The JSON plan is cut off. Copy all of it, including the last bracket.")
        }
        _ => return err("That looks like a JSON plan, but the JSON doesn't parse."),
    };
    let top = match &v {
        Value::Array(a) => a.first().unwrap_or(&Value::Null),
        other => other,
    };
    let Some(root) = top.get("Plan") else {
        return err("The JSON has no \"Plan\" key.");
    };

    let mut plan = Plan {
        format: "json",
        planning_ms: f(top, "Planning Time"),
        execution_ms: f(top, "Execution Time"),
        jit_ms: top.pointer("/JIT/Timing/Total").and_then(Value::as_f64),
        ..Plan::default()
    };
    if let Some(Value::Array(ts)) = top.get("Triggers") {
        for t in ts {
            let name = match (st(t, "Constraint Name"), st(t, "Trigger Name")) {
                (Some(c), _) => format!("for constraint {c}"),
                (None, Some(n)) => n,
                _ => continue,
            };
            plan.triggers.push(Trigger {
                name,
                ms: f(t, "Time").unwrap_or(0.0),
                calls: f(t, "Calls").unwrap_or(0.0),
            });
        }
    }
    walk(root, None, 0, &mut plan)?;
    Ok(plan)
}

/// psql prints multi-line values with a trailing `+` on each line.
fn unwrap_psql(input: &str) -> String {
    let plus = input
        .lines()
        .filter(|l| l.trim_end().ends_with('+'))
        .count();
    if plus < 3 {
        return input.to_string();
    }
    input
        .lines()
        .map(|l| l.trim_end().trim_end_matches('+'))
        .collect::<Vec<_>>()
        .join("\n")
}

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}
fn st(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}
fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn label(v: &Value) -> String {
    let ty = st(v, "Node Type").unwrap_or_else(|| "Unknown".into());
    let mut name = match ty.as_str() {
        "Aggregate" => {
            let base = match v.get("Strategy").and_then(Value::as_str) {
                Some("Sorted") => "GroupAggregate",
                Some("Hashed") => "HashAggregate",
                Some("Mixed") => "MixedAggregate",
                _ => "Aggregate",
            };
            match v.get("Partial Mode").and_then(Value::as_str) {
                Some(m @ ("Partial" | "Finalize")) => format!("{m} {base}"),
                _ => base.to_string(),
            }
        }
        "SetOp" => {
            let base = if st(v, "Strategy").as_deref() == Some("Hashed") {
                "HashSetOp"
            } else {
                "SetOp"
            };
            match st(v, "Command") {
                Some(c) => format!("{base} {c}"),
                None => base.into(),
            }
        }
        "ModifyTable" => st(v, "Operation").unwrap_or(ty),
        "Custom Scan" => match st(v, "Custom Plan Provider") {
            Some(p) => format!("Custom Scan ({p})"),
            None => ty,
        },
        "Foreign Scan" => match st(v, "Operation").as_deref() {
            Some(op) if op != "Select" => format!("Foreign {op}"),
            _ => ty,
        },
        _ => ty,
    };
    if let Some(j) = st(v, "Join Type") {
        if j != "Inner" {
            name = match name.as_str() {
                "Nested Loop" => format!("Nested Loop {j} Join"),
                other => format!("{} {j} Join", other.trim_end_matches(" Join")),
            };
        }
    }
    if st(v, "Scan Direction").as_deref() == Some("Backward") {
        name.push_str(" Backward");
    }
    if flag(v, "Parallel Aware") {
        name = format!("Parallel {name}");
    }
    if flag(v, "Async Capable") {
        name = format!("Async {name}");
    }
    name
}

fn walk(v: &Value, parent: Option<usize>, depth: usize, plan: &mut Plan) -> Result<(), ParseError> {
    if depth > MAX_DEPTH {
        return err("That plan is nested too deeply to read.");
    }
    let id = plan.nodes.len();
    if id >= MAX_NODES {
        return err(TOO_MANY);
    }
    let loops = f(v, "Actual Loops");
    let never = loops == Some(0.0);
    let name = label(v);
    let relation = [
        "Relation Name",
        "CTE Name",
        "Function Name",
        "Tuplestore Name",
    ]
    .iter()
    .find_map(|k| st(v, k));
    let alias = st(v, "Alias");
    // Text prints `Subquery Scan on x` and `Values Scan on "*VALUES*"` from the alias alone.
    let (relation, alias) = match (relation, alias) {
        (Some(r), Some(a)) if bare(&a) == bare(&r) => (Some(bare(&r)), None),
        (Some(r), a) => (Some(bare(&r)), a.map(|a| bare(&a))),
        (None, Some(a)) => (Some(bare(&a)), None),
        (None, None) => (None, None),
    };
    let space_disk = st(v, "Sort Space Type").as_deref() == Some("Disk");
    let mut disk = if space_disk {
        f(v, "Sort Space Used")
    } else {
        None
    };
    let mut method = st(v, "Sort Method");
    if let Some(Value::Array(ws)) = v.get("Workers") {
        for w in ws {
            if st(w, "Sort Space Type").as_deref() == Some("Disk") {
                disk = Some(disk.unwrap_or(0.0) + f(w, "Sort Space Used").unwrap_or(0.0));
                method = st(w, "Sort Method").or(method);
            }
        }
    }
    let header = st(v, "Subplan Name");
    let subplan = header.as_deref().map(subplan_name);
    plan.nodes.push(Node {
        id,
        parent,
        depth,
        label: name,
        result_refs: header.as_deref().map(result_refs).unwrap_or_default(),
        subplan,
        relation,
        alias,
        index: st(v, "Index Name").map(|s| bare(&s)),
        startup_cost: f(v, "Startup Cost"),
        total_cost: f(v, "Total Cost"),
        plan_rows: f(v, "Plan Rows"),
        actual_ms: if never {
            None
        } else {
            f(v, "Actual Total Time")
        },
        actual_rows: if never { None } else { f(v, "Actual Rows") },
        loops: if never { None } else { loops },
        never_executed: never,
        filter: st(v, "Filter"),
        index_cond: st(v, "Index Cond")
            .or_else(|| st(v, "Recheck Cond"))
            .or_else(|| st(v, "TID Cond")),
        join_cond: st(v, "Hash Cond").or_else(|| st(v, "Merge Cond")),
        join_filter: st(v, "Join Filter"),
        sort_key: v
            .get("Sort Key")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        sort_method: method,
        sort_disk_kb: disk,
        hash_batches: f(v, "Hash Batches").or_else(|| f(v, "HashAgg Batches")),
        rows_removed_filter: f(v, "Rows Removed by Filter").filter(|r| *r > 0.0),
        rows_removed_join: f(v, "Rows Removed by Join Filter").filter(|r| *r > 0.0),
        heap_fetches: f(v, "Heap Fetches"),
        lossy_blocks: f(v, "Lossy Heap Blocks").filter(|r| *r > 0.0),
        workers_planned: f(v, "Workers Planned"),
        workers_launched: f(v, "Workers Launched"),
        shared_hit: f(v, "Shared Hit Blocks"),
        shared_read: f(v, "Shared Read Blocks"),
        temp_written: f(v, "Temp Written Blocks").filter(|r| *r > 0.0),
        ..Node::default()
    });
    if let Some(Value::Array(kids)) = v.get("Plans") {
        for k in kids {
            walk(k, Some(id), depth + 1, plan)?;
        }
    }
    Ok(())
}
