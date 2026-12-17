//! Compare two plans for the same query.

use serde::Serialize;

use crate::{
    findings::{count, ms},
    Node, Plan,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Worse,
    Better,
    /// Different shape, no clear winner.
    Changed,
    Same,
}

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub worse: bool,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Diff {
    pub verdict: Verdict,
    pub same_shape: bool,
    pub cost: (f64, f64),
    pub ms: Option<(f64, f64)>,
    pub blocks: Option<(f64, f64)>,
    pub changes: Vec<Change>,
}

fn scans(p: &Plan) -> Vec<(&str, &Node)> {
    p.nodes
        .iter()
        .filter(|n| n.label.contains("Scan") && !n.label.ends_with("Bitmap Index Scan"))
        .filter_map(|n| n.relation.as_deref().map(|r| (r, n)))
        .collect()
}

fn access(n: &Node) -> String {
    let base = n
        .label
        .trim_start_matches("Parallel ")
        .trim_end_matches(" Backward");
    match &n.index {
        Some(i) => format!("{base} using {i}"),
        None => base.to_string(),
    }
}

/// `limit` is how many times dearer the new plan may get before it counts as worse.
pub fn diff(old: &Plan, new: &Plan, limit: f64) -> Diff {
    let limit = limit.max(1.0);
    let mut changes = Vec::new();
    let same_shape = old.fingerprint == new.fingerprint;
    let cost = (old.total_cost(), new.total_cost());
    let time = old.run_ms().zip(new.run_ms());
    let blocks = old.blocks().zip(new.blocks());

    let (a, mut b) = (scans(old), scans(new));
    for (rel, o) in &a {
        let Some(i) = b.iter().position(|(r, _)| r == rel) else {
            continue;
        };
        let (_, n) = b.remove(i);
        let (was, now) = (access(o), access(n));
        if was != now {
            let worse = now.contains("Seq Scan") && !was.contains("Seq Scan");
            changes.push(Change {
                worse,
                text: format!("{rel}: {was} became {now}"),
            });
        }
    }
    let spills = |p: &Plan| {
        p.nodes
            .iter()
            .filter(|n| n.sort_disk_kb.unwrap_or(0.0) > 0.0 || n.hash_batches.unwrap_or(1.0) > 1.0)
            .count()
    };
    match (spills(old), spills(new)) {
        (x, y) if y > x => changes.push(Change {
            worse: true,
            text: format!(
                "{y} node{} now spill to disk, up from {x}",
                if y == 1 { "" } else { "s" }
            ),
        }),
        (x, y) if y < x => changes.push(Change {
            worse: false,
            text: format!("{y} nodes spill to disk, down from {x}"),
        }),
        _ => {}
    }

    // Small absolute moves are noise whatever the ratio says.
    let mut up = changes.iter().any(|c| c.worse);
    let mut down = false;
    let mut weigh = |what: &str, (x, y): (f64, f64), floor: f64, show: &dyn Fn(f64) -> String| {
        if (x - y).abs() < floor {
            return;
        }
        if y > x * limit {
            up = true;
            changes.push(Change {
                worse: true,
                text: format!("{what} went from {} to {}", show(x), show(y)),
            });
        } else if y * limit < x {
            down = true;
            changes.push(Change {
                worse: false,
                text: format!("{what} went from {} to {}", show(x), show(y)),
            });
        }
    };
    // Reality beats estimates: cost only decides when nothing was measured.
    if let Some(t) = time {
        weigh("Run time", t, 10.0, &ms);
        if let Some(b) = blocks {
            weigh("Pages read", b, 100.0, &count);
        }
    } else {
        weigh("Planner cost", cost, 100.0, &|v| format!("{v:.0}"));
    }
    if down
        && changes
            .iter()
            .all(|c| !c.worse || c.text.contains(" became "))
    {
        up = false;
    }
    let verdict = match (up, down) {
        (true, _) => Verdict::Worse,
        (false, true) => Verdict::Better,
        _ if same_shape => Verdict::Same,
        _ => Verdict::Changed,
    };
    Diff {
        verdict,
        same_shape,
        cost,
        ms: time,
        blocks,
        changes,
    }
}
