//! Reads Postgres `EXPLAIN` output (text or JSON), works out where the time goes,
//! and reports problems against the plan node they came from.

mod diff;
mod findings;
mod json;
mod predicate;
mod text;

pub use diff::{diff, Change, Diff, Verdict};
pub use findings::{Finding, Severity};

use serde::Serialize;

/// Largest input the engine will look at.
pub const MAX_INPUT: usize = 4 * 1024 * 1024;
/// Deepest plan the engine will follow. Real plans stay well under 100.
pub const MAX_DEPTH: usize = 400;
/// Most steps in one plan. The largest real ones, over hundreds of partitions, stay under it.
pub const MAX_NODES: usize = 5000;
const TOO_MANY: &str = "That plan has over 5,000 steps, which is more than Querk reads.";

#[derive(Debug, Clone, Default, Serialize)]
pub struct Node {
    pub id: usize,
    pub parent: Option<usize>,
    pub depth: usize,
    /// Display name, spelled the way text-format EXPLAIN spells it.
    pub label: String,
    /// How conditions elsewhere refer to this InitPlan's result.
    #[serde(skip)]
    pub(crate) result_refs: Vec<String>,
    /// "InitPlan 1", "SubPlan 2" or "CTE name" when this subtree is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subplan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<String>,
    pub startup_cost: Option<f64>,
    pub total_cost: Option<f64>,
    pub plan_rows: Option<f64>,
    pub actual_ms: Option<f64>,
    /// Rows per loop, as Postgres prints it.
    pub actual_rows: Option<f64>,
    pub loops: Option<f64>,
    pub never_executed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_cond: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub join_cond: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub join_filter: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sort_key: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_method: Option<String>,
    pub sort_disk_kb: Option<f64>,
    pub hash_batches: Option<f64>,
    pub rows_removed_filter: Option<f64>,
    pub rows_removed_join: Option<f64>,
    pub heap_fetches: Option<f64>,
    pub lossy_blocks: Option<f64>,
    pub workers_planned: Option<f64>,
    pub workers_launched: Option<f64>,
    pub shared_hit: Option<f64>,
    pub shared_read: Option<f64>,
    pub temp_written: Option<f64>,

    // Worked out, not read.
    /// Wall-clock ms including children.
    pub total_ms: Option<f64>,
    /// Wall-clock ms spent in this node alone.
    pub self_ms: Option<f64>,
    /// This node's share of the whole plan, 0..1. Time if analyzed, else cost.
    pub share: f64,
    /// Rows across all loops.
    pub rows_out: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Trigger {
    pub name: String,
    pub ms: f64,
    pub calls: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Plan {
    /// Nodes in the order EXPLAIN prints them. Index equals `Node::id`.
    pub nodes: Vec<Node>,
    pub format: &'static str,
    /// True when the plan came from EXPLAIN ANALYZE.
    pub analyzed: bool,
    /// True when ANALYZE ran with TIMING on.
    pub timed: bool,
    pub planning_ms: Option<f64>,
    pub execution_ms: Option<f64>,
    pub jit_ms: Option<f64>,
    pub triggers: Vec<Trigger>,
    /// Same shape, same relations, same indexes: same fingerprint.
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub plan: Plan,
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    PlanText,
    PlanJson,
    Log,
    Sql,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ParseError {}

pub(crate) fn err<T>(msg: impl Into<String>) -> Result<T, ParseError> {
    Err(ParseError(msg.into()))
}

/// What did someone paste?
pub fn classify(input: &str) -> InputKind {
    let t = input.trim();
    if t.is_empty() {
        return InputKind::Empty;
    }
    if t.contains("\"Plan\"") && t.contains("\"Node Type\"") {
        return InputKind::PlanJson;
    }
    if text::looks_like_plan(t) {
        return InputKind::PlanText;
    }
    if t.lines()
        .take(50)
        .any(|l| l.contains("duration: ") && l.contains(" ms"))
    {
        return InputKind::Log;
    }
    InputKind::Sql
}

/// Parse a plan in either format.
pub fn parse(input: &str) -> Result<Plan, ParseError> {
    if input.len() > MAX_INPUT {
        return err("That input is over 4 MB. Send one plan at a time.");
    }
    let mut plan = match classify(input) {
        InputKind::PlanJson => json::parse(input)?,
        InputKind::PlanText => text::parse(input)?,
        InputKind::Empty => return err("Nothing to read. Paste the output of EXPLAIN."),
        InputKind::Sql | InputKind::Log => {
            return err(
                "This isn't an EXPLAIN plan. Run EXPLAIN (ANALYZE, BUFFERS) on the query and paste the output.",
            )
        }
    };
    if plan.nodes.is_empty() {
        return err("No plan nodes found in that input.");
    }
    for n in &mut plan.nodes {
        tidy(n);
    }
    for t in &mut plan.triggers {
        printable(&mut t.name);
    }
    derive(&mut plan);
    Ok(plan)
}

/// Plans come from strangers and end up in terminals, so no escape codes.
fn printable(s: &mut String) {
    if s.contains(char::is_control) {
        *s = s.replace(char::is_control, " ");
    }
}

fn tidy(n: &mut Node) {
    printable(&mut n.label);
    n.sort_key.iter_mut().for_each(printable);
    [
        &mut n.subplan,
        &mut n.relation,
        &mut n.alias,
        &mut n.index,
        &mut n.filter,
        &mut n.index_cond,
        &mut n.join_cond,
        &mut n.join_filter,
        &mut n.sort_method,
    ]
    .into_iter()
    .flatten()
    .for_each(printable);
}

/// Parse and check a plan.
pub fn analyze(input: &str) -> Result<Report, ParseError> {
    let plan = parse(input)?;
    let findings = findings::find(&plan);
    Ok(Report { plan, findings })
}

impl Plan {
    pub fn children(&self, id: usize) -> impl Iterator<Item = &Node> {
        self.nodes.iter().filter(move |n| n.parent == Some(id))
    }
    pub fn ancestors(&self, id: usize) -> impl Iterator<Item = &Node> {
        std::iter::successors(self.nodes[id].parent, move |p| self.nodes[*p].parent)
            .map(move |p| &self.nodes[p])
    }
    /// Processes sharing this node's work: the leader plus workers, below a Gather.
    pub(crate) fn procs(&self, id: usize) -> f64 {
        self.ancestors(id)
            .find(|a| a.label.starts_with("Gather"))
            .map_or(1.0, |g| g.workers_launched.unwrap_or(0.0) + 1.0)
    }
    /// The node whose condition uses this InitPlan's result.
    fn user_of(&self, x: &Node) -> Option<usize> {
        if x.result_refs.is_empty() {
            return None;
        }
        let spends = x.total_ms.unwrap_or(0.0);
        self.nodes
            .iter()
            .filter(|n| n.total_ms.unwrap_or(0.0) >= spends * 0.95)
            .find(|n| {
                [&n.filter, &n.index_cond, &n.join_cond, &n.join_filter]
                    .into_iter()
                    .flatten()
                    .any(|c| {
                        x.result_refs.iter().any(|r| {
                            c.match_indices(r.as_str()).any(|(i, _)| {
                                !c[i + r.len()..].starts_with(|d: char| d.is_ascii_digit())
                            })
                        })
                    })
                    // Last, because it walks the tree.
                    && n.id != x.id
                    && !self.ancestors(n.id).any(|a| a.id == x.id)
            })
            .map(|n| n.id)
    }
    /// The node that costs the most on its own.
    pub fn hottest(&self) -> &Node {
        self.nodes
            .iter()
            .max_by(|a, b| a.share.total_cmp(&b.share))
            .expect("a parsed plan has nodes")
    }
    pub fn total_cost(&self) -> f64 {
        self.nodes[0].total_cost.unwrap_or(0.0)
    }
    /// Shared blocks touched by the whole plan.
    pub fn blocks(&self) -> Option<f64> {
        let n = &self.nodes[0];
        match (n.shared_hit, n.shared_read) {
            (None, None) => None,
            (h, r) => Some(h.unwrap_or(0.0) + r.unwrap_or(0.0)),
        }
    }
    pub fn run_ms(&self) -> Option<f64> {
        self.execution_ms.or(self.nodes[0].total_ms)
    }
}

fn derive(plan: &mut Plan) {
    let n = plan.nodes.len();
    plan.analyzed = plan
        .nodes
        .iter()
        .any(|x| x.loops.is_some() || x.never_executed);
    plan.timed = plan.nodes.iter().any(|x| x.actual_ms.is_some());

    let procs: Vec<f64> = (0..n).map(|i| plan.procs(i)).collect();
    for i in 0..n {
        let x = &mut plan.nodes[i];
        if x.never_executed {
            x.rows_out = Some(0.0);
            if plan.timed {
                x.total_ms = Some(0.0);
            }
            continue;
        }
        if let (Some(r), Some(l)) = (x.actual_rows, x.loops) {
            x.rows_out = Some(r * l);
        }
        if let (Some(ms), Some(l)) = (x.actual_ms, x.loops) {
            x.total_ms = Some(ms * l / procs[i].min(l.max(1.0)));
        }
    }

    // Inclusive minus children. A CTE's time is spent by the scans that read it,
    // not by the node it is printed under.
    let inclusive = |p: &Plan, i: usize| -> f64 {
        if p.timed {
            p.nodes[i].total_ms.unwrap_or(0.0)
        } else {
            p.nodes[i].total_cost.unwrap_or(0.0)
        }
    };
    let mut own: Vec<f64> = (0..n).map(|i| inclusive(plan, i)).collect();
    let mut ctes = Vec::new();
    for i in 0..n {
        let Some(p) = plan.nodes[i].parent else {
            continue;
        };
        let x = &plan.nodes[i];
        if plan.timed && x.subplan.as_deref().is_some_and(|s| s.starts_with("CTE ")) {
            ctes.push(i);
            continue;
        }
        // An InitPlan runs when a condition first needs it, inside that node's time.
        let user = if plan.timed { plan.user_of(x) } else { None };
        own[user.unwrap_or(p)] -= inclusive(plan, i);
    }
    // A CTE runs a bit at a time inside whichever scans read it.
    for i in ctes.into_iter().rev() {
        let cte = plan.nodes[i].subplan.as_deref().map(|s| &s[4..]);
        let mut readers: Vec<usize> = (0..n)
            .filter(|j| {
                plan.nodes[*j].label == "CTE Scan" && plan.nodes[*j].relation.as_deref() == cte
            })
            .collect();
        readers.sort_by(|a, b| own[*b].total_cmp(&own[*a]));
        let mut left = inclusive(plan, i);
        for r in readers {
            let take = left.min(own[r].max(0.0));
            own[r] -= take;
            left -= take;
        }
    }
    let total: f64 = own.iter().map(|v| v.max(0.0)).sum();
    for (i, v) in own.iter().enumerate() {
        let v = v.max(0.0);
        plan.nodes[i].share = if total > 0.0 { v / total } else { 0.0 };
        if plan.timed {
            plan.nodes[i].self_ms = Some(v);
        }
    }

    // FNV-1a over the shape.
    let mut h: u64 = 0xcbf29ce484222325;
    for x in &plan.nodes {
        for part in [
            x.depth.to_string().as_str(),
            &x.label,
            x.relation.as_deref().unwrap_or(""),
            x.index.as_deref().unwrap_or(""),
        ] {
            for b in part.bytes().chain(std::iter::once(0)) {
                h = (h ^ b as u64).wrapping_mul(0x100000001b3);
            }
        }
    }
    plan.fingerprint = format!("{h:016x}");
}

/// Strip schema and quotes for display: `public."Orders"` -> `Orders`.
pub(crate) fn bare(name: &str) -> String {
    let last = if name.ends_with('"') {
        name.trim_end_matches('"')
            .rsplit('"')
            .next()
            .unwrap_or(name)
    } else {
        name.rsplit('.').next().unwrap_or(name)
    };
    last.trim_matches('"').to_string()
}
