//! Rules. Each one names the plan node it fired on.

use serde::Serialize;

use crate::{
    predicate::{join_column, terms, Op, Term},
    Node, Plan,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    High,
    Medium,
    Low,
    Info,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub rule: &'static str,
    pub severity: Severity,
    /// `Node::id` this came from. None when it is about the plan as a whole.
    pub node: Option<usize>,
    pub title: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback: Option<String>,
}

pub(crate) fn count(v: f64) -> String {
    match v {
        v if v >= 1e9 => format!("{:.1} billion", v / 1e9),
        v if v >= 1e6 => format!("{:.1} million", v / 1e6),
        v if v >= 1e4 => format!("{:.0},{:03}", (v / 1e3).floor(), (v % 1e3).floor()),
        v if v >= 1e3 => format!("{:.0},{:03}", (v / 1e3).floor(), (v % 1e3).floor()),
        v => format!("{v:.0}"),
    }
}

pub(crate) fn ms(v: f64) -> String {
    match v {
        v if v >= 60_000.0 => format!("{:.1} min", v / 60_000.0),
        v if v >= 1_000.0 => format!("{:.2} s", v / 1_000.0),
        v if v >= 10.0 => format!("{v:.0} ms"),
        v => format!("{v:.2} ms"),
    }
}

fn kb(v: f64) -> String {
    if v >= 1024.0 {
        format!("{:.0} MB", v / 1024.0)
    } else {
        format!("{v:.0} kB")
    }
}

fn pct(v: f64) -> String {
    format!("{:.0}%", v * 100.0)
}

/// Never rounds up to 100%: something was kept.
fn discarded(v: f64) -> String {
    if v > 0.999 && v < 1.0 {
        "over 99.9%".into()
    } else {
        format!("{:.1}%", v * 100.0)
    }
}

fn name(n: &Node) -> String {
    match (&n.relation, &n.index) {
        (Some(r), _) => format!("{} on {r}", n.label),
        (None, Some(i)) => format!("{} on {i}", n.label),
        _ => n.label.clone(),
    }
}

fn ident(s: &str) -> String {
    let simple = s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if simple {
        s.into()
    } else {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
}

fn index_sql(table: &str, using: &str, cols: &[String]) -> (String, String) {
    let slug = |s: &str| {
        s.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| {
                !w.is_empty()
                    && !matches!(
                        *w,
                        "DESC" | "ASC" | "ops" | "text" | "pattern" | "gin" | "trgm"
                    )
            })
            .collect::<Vec<_>>()
            .join("_")
            .to_lowercase()
    };
    let mut ix = format!(
        "idx_{}_{}",
        slug(table),
        cols.iter().map(|c| slug(c)).collect::<Vec<_>>().join("_")
    );
    ix.truncate(60);
    (
        format!(
            "CREATE INDEX CONCURRENTLY {ix}\n  ON {}{using} ({});",
            ident(table),
            cols.join(", ")
        ),
        format!("DROP INDEX CONCURRENTLY {ix};"),
    )
}

/// The Sort feeding straight off this scan, if its keys are plain columns of it.
fn sort_above(plan: &Plan, n: &Node) -> Option<Vec<String>> {
    for a in plan.ancestors(n.id) {
        if matches!(a.label.as_str(), "Gather" | "Gather Merge") {
            continue;
        }
        if a.label != "Sort" && a.label != "Incremental Sort" {
            return None;
        }
        return a
            .sort_key
            .iter()
            .map(|k| {
                let (c, dir) = k.split_once(' ').map_or((k.as_str(), ""), |(c, d)| (c, d));
                let c = c.rsplit('.').next().unwrap_or(c);
                let plain = !c.is_empty() && c.chars().all(|x| x.is_alphanumeric() || x == '_');
                plain.then(|| {
                    if dir.is_empty() {
                        c.to_string()
                    } else {
                        format!("{c} {dir}")
                    }
                })
            })
            .collect();
    }
    None
}

/// Equality first, then whatever keeps the order useful, then one range.
fn columns(plan: &Plan, n: &Node, ts: &[Term]) -> Vec<String> {
    let pick = |op: Op| ts.iter().filter(move |t| t.op == op).map(|t| t.col.clone());
    let mut cols: Vec<String> = pick(Op::Eq).chain(pick(Op::Null)).collect();
    let any: Vec<String> = pick(Op::Any).collect();
    let range = pick(Op::Range).next();
    let sort = sort_above(plan, n).unwrap_or_default();
    let sort_col = sort
        .first()
        .map(|s| s.split(' ').next().unwrap_or(s).to_string());
    if any.is_empty() && !sort.is_empty() && (range.is_none() || range == sort_col) {
        cols.extend(sort.into_iter().filter(|s| {
            !ts.iter()
                .any(|t| t.op == Op::Eq && Some(t.col.as_str()) == s.split(' ').next())
        }));
    } else {
        cols.extend(any);
        cols.extend(range);
    }
    if cols.is_empty() {
        cols.extend(
            pick(Op::Prefix)
                .next()
                .map(|c| format!("{c} text_pattern_ops")),
        );
    }
    cols.truncate(4);
    cols
}

pub(crate) fn find(plan: &Plan) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    let run = plan.run_ms().unwrap_or(0.0);

    for n in &plan.nodes {
        if n.never_executed {
            continue;
        }
        scan_rules(plan, n, &mut out);
        memory_rules(n, &mut out);
        loop_rules(plan, n, &mut out);
        join_scan_rule(plan, n, &mut out);

        if n.label == "Limit" {
            if let (Some(c), Some(rows)) = (plan.children(n.id).next(), n.rows_out) {
                let read = c.rows_out.unwrap_or(0.0);
                if read >= 1_000.0 && read > rows.max(1.0) * 10.0 {
                    out.push(Finding {
                        rule: "deep-offset",
                        severity: if read > 50_000.0 { Severity::High } else { Severity::Medium },
                        node: Some(n.id),
                        title: format!("OFFSET reads {} rows to return {}", count(read), count(rows)),
                        detail: "Every page further in gets slower. Remember the last row you showed and ask for the rows after it instead.".into(),
                        fix: Some("-- instead of OFFSET\nWHERE (sort_col, id) < (:last_sort_col, :last_id)\nORDER BY sort_col DESC, id DESC\nLIMIT 50".into()),
                        rollback: None,
                    });
                }
            }
        }
        if let (Some(p), Some(l)) = (n.workers_planned, n.workers_launched) {
            if l < p {
                out.push(Finding {
                    rule: "missing-workers",
                    severity: Severity::Low,
                    node: Some(n.id),
                    title: format!("Got {l:.0} of {p:.0} parallel workers"),
                    detail: "The server was out of worker slots, so this run was slower than the plan assumed. Raise max_parallel_workers if this happens often.".into(),
                    fix: None,
                    rollback: None,
                });
            }
        }
    }
    estimate_rule(plan, &mut out);

    for t in &plan.triggers {
        if run > 0.0 && t.ms > 10.0 && t.ms / run > 0.2 {
            let fk = t.name.contains("constraint");
            out.push(Finding {
                rule: "slow-trigger",
                severity: if t.ms / run > 0.5 { Severity::High } else { Severity::Medium },
                node: Some(0),
                title: format!("Trigger {} takes {}", t.name, ms(t.ms)),
                detail: if fk {
                    format!("That is {} of the run, over {} calls. The usual cause is a foreign key whose referencing column has no index, so each row checked scans the other table. Index that column.", pct(t.ms / run), count(t.calls))
                } else {
                    format!("That is {} of the run, over {} calls. The time is inside the trigger function, not this plan.", pct(t.ms / run), count(t.calls))
                },
                fix: None,
                rollback: None,
            });
        }
    }
    if let Some(j) = plan.jit_ms {
        if run > 0.0 && j > 20.0 && j / run > 0.15 {
            out.push(Finding {
                rule: "jit-overhead",
                severity: if j / run > 0.4 { Severity::High } else { Severity::Medium },
                node: None,
                title: format!("JIT compiling takes {} of {}", ms(j), ms(run)),
                detail: "Compiling costs more than it saves on a query this short. Turn it off for this role, or raise jit_above_cost.".into(),
                fix: Some("ALTER ROLE app SET jit = off;".into()),
                rollback: Some("ALTER ROLE app RESET jit;".into()),
            });
        }
    }
    if let (Some(p), Some(e)) = (plan.planning_ms, plan.execution_ms) {
        if p > 20.0 && p > e * 2.0 {
            out.push(Finding {
                rule: "planning-time",
                severity: Severity::Medium,
                node: None,
                title: format!("Planning takes {}, running takes {}", ms(p), ms(e)),
                detail: "Usual causes are many partitions, many indexes or many joins. A prepared statement plans once and reuses it.".into(),
                fix: None,
                rollback: None,
            });
        }
    }
    if !plan.analyzed {
        out.push(Finding {
            rule: "not-analyzed",
            severity: Severity::Info,
            node: None,
            title: "These are estimates, not measurements".into(),
            detail: "Shares below are planner cost. Run EXPLAIN (ANALYZE, BUFFERS) to see real time and rows. ANALYZE runs the query, so wrap writes in BEGIN and ROLLBACK.".into(),
            fix: None,
            rollback: None,
        });
    }
    out.sort_by(|a, b| {
        let share = |f: &Finding| f.node.map_or(0.0, |i| plan.nodes[i].share);
        a.severity
            .cmp(&b.severity)
            .then(share(b).total_cmp(&share(a)))
    });
    out
}

fn scan_rules(plan: &Plan, n: &Node, out: &mut Vec<Finding>) {
    let loops = n.loops.unwrap_or(1.0);
    let removed = n.rows_removed_filter.unwrap_or(0.0) * loops;
    let kept = n.rows_out.unwrap_or(0.0);
    let table = n.relation.as_deref().unwrap_or("this table");
    let seq = n.label.ends_with("Seq Scan");

    // Handled by the join rule, which knows the column to index.
    let inner_seq = seq
        && loops > plan.procs(n.id)
        && plan
            .ancestors(n.id)
            .any(|a| a.label.starts_with("Nested Loop"));

    if seq && !inner_seq && removed >= 5_000.0 && removed > kept * 4.0 && n.share >= 0.1 {
        let read = removed + kept;
        let mut f = Finding {
            rule: "seq-scan-filter",
            severity: if n.share >= 0.4 {
                Severity::High
            } else {
                Severity::Medium
            },
            node: Some(n.id),
            title: format!(
                "{} reads {} rows to keep {}",
                name(n),
                count(read),
                count(kept)
            ),
            detail: format!(
                "It throws away {} of what it reads and takes {} of the {}.",
                discarded(removed / read),
                pct(n.share),
                if plan.timed { "time" } else { "cost" }
            ),
            fix: None,
            rollback: None,
        };
        match n.filter.as_deref().map(terms) {
            Some(Some(ts)) => {
                let cols = columns(plan, n, &ts);
                if !cols.is_empty() {
                    let (fix, undo) = index_sql(table, "", &cols);
                    f.fix = Some(fix);
                    f.rollback = Some(undo);
                } else if let Some(t) = ts.iter().find(|t| t.op == Op::Contains) {
                    let (fix, undo) = index_sql(table, " USING gin", &[format!("{} gin_trgm_ops", t.col)]);
                    f.detail.push_str(" A normal index can't serve a pattern that starts with a wildcard; a trigram index can.");
                    f.fix = Some(format!("CREATE EXTENSION IF NOT EXISTS pg_trgm;\n{fix}"));
                    f.rollback = Some(undo);
                } else if let Some(t) = ts.iter().find(|t| t.op == Op::Json) {
                    let (fix, undo) = index_sql(table, " USING gin", std::slice::from_ref(&t.col));
                    f.fix = Some(fix);
                    f.rollback = Some(undo);
                }
            }
            Some(None) => f.detail.push_str(" The filter uses OR, so one index won't cover it. Index each side, or split it with UNION ALL."),
            None => {}
        }
        out.push(f);
    }

    if n.label.contains("Index")
        && !n.label.contains("Bitmap")
        && removed >= 5_000.0
        && removed > kept * 10.0
        && n.share >= 0.1
    {
        out.push(Finding {
            rule: "index-filter",
            severity: if n.share >= 0.4 { Severity::High } else { Severity::Medium },
            node: Some(n.id),
            title: format!("Index {} finds {} rows, then {} are thrown away", n.index.as_deref().unwrap_or("scan"), count(removed + kept), count(removed)),
            detail: format!(
                "The index doesn't include the column in this filter: {}. Add it after the columns the index already matches on.",
                n.filter.as_deref().unwrap_or("unknown")
            ),
            fix: None,
            rollback: None,
        });
    }

    if let Some(h) = n.heap_fetches {
        if h >= 1_000.0 && h > kept.max(1.0) * 0.1 {
            out.push(Finding {
                rule: "heap-fetches",
                severity: if n.share >= 0.3 { Severity::Medium } else { Severity::Low },
                node: Some(n.id),
                title: format!("Index-only scan still visits the table {} times", count(h)),
                detail: "The visibility map is out of date, so Postgres has to check rows in the table. Vacuuming fixes it; if it comes back, make autovacuum run more often on this table.".into(),
                fix: Some(format!("VACUUM (ANALYZE) {};", ident(table))),
                rollback: None,
            });
        }
    }
    if let Some(l) = n.lossy_blocks {
        if l >= 100.0 {
            out.push(Finding {
                rule: "lossy-bitmap",
                severity: Severity::Low,
                node: Some(n.id),
                title: format!("Bitmap ran out of memory on {} pages", count(l)),
                detail: "Postgres kept only page numbers for those, so it rechecks every row on them. More work_mem avoids it.".into(),
                fix: Some("SET work_mem = '64MB';".into()),
                rollback: Some("RESET work_mem;".into()),
            });
        }
    }
}

/// Round up to something a person would type.
fn work_mem(need_kb: f64) -> String {
    let mb = (need_kb / 1024.0).max(8.0);
    let step = [8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0]
        .into_iter()
        .find(|s| *s >= mb)
        .unwrap_or(1024.0);
    format!("{step:.0}MB")
}

fn memory_rules(n: &Node, out: &mut Vec<Finding>) {
    if let Some(d) = n.sort_disk_kb.filter(|d| *d > 0.0) {
        // In-memory sorts need roughly three times their on-disk size.
        let want = work_mem(d * 3.0);
        out.push(Finding {
            rule: "sort-spill",
            severity: if n.share >= 0.25 { Severity::High } else if n.share >= 0.05 { Severity::Medium } else { Severity::Low },
            node: Some(n.id),
            title: format!("Sort spills {} to disk", kb(d)),
            detail: format!("It didn't fit in work_mem. Either read the rows already ordered by ({}) from an index, or give this query more memory. work_mem applies per sort, per connection, so set it for the session and not the server.", n.sort_key.join(", ")),
            fix: Some(format!("SET work_mem = '{want}';")),
            rollback: Some("RESET work_mem;".into()),
        });
    }
    if let Some(b) = n.hash_batches.filter(|b| *b > 1.0) {
        out.push(Finding {
            rule: "hash-spill",
            severity: if n.share >= 0.25 { Severity::Medium } else { Severity::Low },
            node: Some(n.id),
            title: format!("{} splits into {b:.0} batches on disk", n.label),
            detail: "The hash table didn't fit in memory, so part of both sides goes to temp files and back. More work_mem, or fewer rows or columns going in, fixes it.".into(),
            fix: Some("SET work_mem = '64MB';".into()),
            rollback: Some("RESET work_mem;".into()),
        });
    }
}

fn loop_rules(plan: &Plan, n: &Node, out: &mut Vec<Finding>) {
    if !n.label.starts_with("Nested Loop") {
        return;
    }
    let Some(inner) = plan.children(n.id).filter(|c| c.subplan.is_none()).nth(1) else {
        return;
    };
    // Look through Materialize and Memoize to the scan underneath.
    let mut scan = inner;
    while matches!(scan.label.as_str(), "Materialize" | "Memoize") {
        let Some(c) = plan.children(scan.id).next() else {
            return;
        };
        scan = c;
    }
    let seq = scan.label.ends_with("Seq Scan");
    let loops = inner.loops.unwrap_or(0.0);
    let wasted = n.rows_removed_join.unwrap_or(0.0) * n.loops.unwrap_or(1.0)
        + scan.rows_removed_filter.unwrap_or(0.0) * scan.loops.unwrap_or(1.0);
    let weight = n.share + inner.share + if scan.id == inner.id { 0.0 } else { scan.share };
    if !seq || loops < 2.0 || wasted < 10_000.0 || weight < 0.1 {
        return;
    }
    let table = scan.relation.as_deref().unwrap_or("the inner table");
    let names: Vec<&str> = [scan.alias.as_deref(), scan.relation.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    let col = [n.join_filter.as_deref(), scan.filter.as_deref()]
        .into_iter()
        .flatten()
        .find_map(|c| join_column(c, &names));
    let sql = col.map(|c| index_sql(table, "", &[c]));
    out.push(Finding {
        rule: "nested-seq-scan",
        severity: if weight >= 0.4 { Severity::High } else { Severity::Medium },
        node: Some(scan.id),
        title: format!("{table} is read {} times, once per outer row", count(loops)),
        detail: format!("The join compares and discards {} rows. With an index on the join column, each lookup goes straight to its match.", count(wasted)),
        fix: sql.as_ref().map(|s| s.0.clone()),
        rollback: sql.map(|s| s.1),
    });
}

/// A hash or merge join that reads a whole table to match a handful of rows.
fn join_scan_rule(plan: &Plan, n: &Node, out: &mut Vec<Finding>) {
    if !n.label.contains("Hash") && !n.label.contains("Merge") || n.join_cond.is_none() {
        return;
    }
    let sides: Vec<&Node> = plan
        .children(n.id)
        .filter(|c| c.subplan.is_none())
        .collect();
    let [a, b] = sides.as_slice() else { return };
    let matched = n.rows_out.unwrap_or(f64::MAX);
    for (big, small) in [(a, b), (b, a)] {
        let mut scan = *big;
        while matches!(
            scan.label.as_str(),
            "Hash" | "Sort" | "Gather" | "Gather Merge" | "Parallel Hash"
        ) {
            let Some(c) = plan.children(scan.id).next() else {
                return;
            };
            scan = c;
        }
        let read = scan.rows_out.unwrap_or(0.0);
        let few = read / 50.0;
        if !scan.label.ends_with("Seq Scan")
            || scan.filter.is_some()
            || read < 20_000.0
            || small.rows_out.unwrap_or(f64::MAX) > few
            || matched > few
        {
            continue;
        }
        // The join above the scan spends its time probing the same rows.
        let weight = scan.share + n.share;
        if weight < 0.1 {
            continue;
        }
        let table = scan.relation.as_deref().unwrap_or("this table");
        let names: Vec<&str> = [scan.alias.as_deref(), scan.relation.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        let Some(col) = n.join_cond.as_deref().and_then(|c| join_column(c, &names)) else {
            continue;
        };
        // Almost always the primary key, so the planner already had an index and passed on it.
        if col == "id" {
            continue;
        }
        let (fix, undo) = index_sql(table, "", std::slice::from_ref(&col));
        out.push(Finding {
            rule: "join-reads-table",
            severity: if weight >= 0.4 { Severity::High } else { Severity::Medium },
            node: Some(scan.id),
            title: format!("The join reads all {} rows of {table} to match {}", count(read), count(matched)),
            detail: format!("Reading and probing them takes {} of the {}. With an index on {col}, Postgres can look up just the matching rows.", pct(weight), if plan.timed { "time" } else { "cost" }),
            fix: Some(fix),
            rollback: Some(undo),
        });
    }
}

/// Report only the lowest node where the row estimate goes wrong; everything above inherits it.
fn estimate_rule(plan: &Plan, out: &mut Vec<Finding>) {
    let off = |n: &Node| -> Option<(f64, f64, f64)> {
        let (est, act) = (n.plan_rows?, n.actual_rows?);
        if n.never_executed || est.max(act) < 1_000.0 {
            return None;
        }
        let r = est.max(1.0) / act.max(1.0);
        Some((est, act, if r >= 1.0 { r } else { 1.0 / r }))
    };
    let under_limit = |n: &Node| plan.ancestors(n.id).any(|a| a.label == "Limit");
    let hit = plan
        .nodes
        .iter()
        .filter(|n| !under_limit(n))
        .filter_map(|n| off(n).map(|o| (n, o)))
        .filter(|(n, o)| {
            o.2 >= 10.0
                && !plan
                    .children(n.id)
                    .any(|c| off(c).is_some_and(|x| x.2 >= 10.0))
        })
        .max_by(|a, b| a.1 .2.total_cmp(&b.1 .2));
    let Some((n, (est, act, ratio))) = hit else {
        return;
    };
    let cols: Vec<String> = n
        .filter
        .as_deref()
        .or(n.index_cond.as_deref())
        .and_then(terms)
        .unwrap_or_default()
        .into_iter()
        .map(|t| t.col)
        .filter(|c| !c.contains('('))
        .collect();
    let fix = n.relation.as_deref().filter(|_| n.label.contains("Scan") && !n.label.starts_with("CTE") && !n.label.starts_with("Function")).map(|t| {
        let t = ident(t);
        if cols.len() >= 2 {
            format!("ANALYZE {t};\n-- if that isn't enough, tell Postgres the columns are related\nCREATE STATISTICS ON {} FROM {t};\nANALYZE {t};", cols.join(", "))
        } else {
            format!("ANALYZE {t};")
        }
    });
    out.push(Finding {
        rule: "row-estimate",
        severity: if ratio >= 100.0 {
            Severity::Medium
        } else {
            Severity::Low
        },
        node: Some(n.id),
        title: format!(
            "Planner expected {} rows here and got {}",
            count(est),
            count(act)
        ),
        detail: format!(
            "{} is off by {:.0}x, and every node above it is planned on that number.",
            name(n),
            ratio
        ),
        fix,
        rollback: None,
    });
}
