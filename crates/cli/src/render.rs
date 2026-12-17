//! Terminal and Markdown output.

use std::fmt::Write;
use std::io::IsTerminal;

use querk_core::{Diff, Finding, Node, Report, Severity, Verdict};

pub fn color() -> bool {
    std::env::var_os("NO_COLOR").is_none() && std::io::stdout().is_terminal()
}

fn paint(on: bool, code: &str, s: &str) -> String {
    if on {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

pub fn ms(v: f64) -> String {
    match v {
        v if v >= 1_000.0 => format!("{:.2} s", v / 1_000.0),
        v if v >= 10.0 => format!("{v:.0} ms"),
        v => format!("{v:.2} ms"),
    }
}

fn rows(v: f64) -> String {
    match v {
        v if v >= 1e6 => format!("{:.1}M rows", v / 1e6),
        v if v >= 1e4 => format!("{:.0}k rows", v / 1e3),
        1.0 => "1 row".into(),
        v => format!("{v:.0} rows"),
    }
}

pub fn node_name(n: &Node) -> String {
    let mut s = n
        .subplan
        .as_ref()
        .map(|p| format!("{p}: "))
        .unwrap_or_default();
    s.push_str(&n.label);
    if let Some(i) = &n.index {
        let _ = write!(s, " using {i}");
    }
    if let Some(r) = &n.relation {
        let _ = write!(s, " on {r}");
    }
    s
}

/// Text from elsewhere, without the control codes a terminal would act on.
pub fn plain(s: &str) -> String {
    s.replace(|c: char| c.is_control() && !matches!(c, '\n' | '\t'), "")
}

pub fn word(s: Severity) -> &'static str {
    match s {
        Severity::High => "High",
        Severity::Medium => "Medium",
        Severity::Low => "Low",
        Severity::Info => "Note",
    }
}

pub fn report(r: &Report, on: bool) -> String {
    let p = &r.plan;
    let mut o = String::new();
    let hot = p.hottest();
    match p.run_ms() {
        Some(t) if p.analyzed => {
            let _ = writeln!(
                o,
                "{} total. {} is {:.0}% of it.\n",
                ms(t),
                node_name(hot),
                hot.share * 100.0
            );
        }
        _ if p.nodes[0].total_cost.is_none() => {
            o.push_str("This plan has no costs or timings, so only its shape can be read.\n\n")
        }
        _ => {
            let _ = writeln!(
                o,
                "Estimated cost {:.0}. {} is {:.0}% of it.\n",
                p.total_cost(),
                node_name(hot),
                hot.share * 100.0
            );
        }
    }
    for n in &p.nodes {
        let pct = format!("{:>3.0}%", n.share * 100.0);
        let pct = match n.share {
            s if s >= 0.4 => paint(on, "1;35", &pct),
            s if s >= 0.1 => paint(on, "36", &pct),
            _ => paint(on, "2", &pct),
        };
        let size = match (n.self_ms, n.rows_out) {
            _ if n.never_executed => "never ran".into(),
            (Some(t), Some(r)) => format!("{}, {}", ms(t), rows(r)),
            (None, Some(r)) => rows(r),
            _ => n
                .plan_rows
                .map(|r| format!("~{}", rows(r)))
                .unwrap_or_default(),
        };
        let _ = writeln!(
            o,
            "{pct}  {}{}  {}",
            "  ".repeat(n.depth),
            node_name(n),
            paint(on, "2", &size)
        );
    }
    if r.findings.is_empty() {
        let _ = writeln!(o, "\nNothing in this plan stands out.");
    }
    for f in &r.findings {
        o.push('\n');
        o.push_str(&finding(f, on));
    }
    o
}

fn finding(f: &Finding, on: bool) -> String {
    let code = match f.severity {
        Severity::High => "1;35",
        Severity::Medium => "1;36",
        _ => "1",
    };
    let mut o = format!(
        "{}  {}\n{}\n",
        paint(on, code, word(f.severity)),
        paint(on, "1", &f.title),
        wrap(&f.detail, 80)
    );
    if let Some(s) = &f.fix {
        let _ = writeln!(o, "{}", indent(s));
    }
    if let Some(s) = &f.rollback {
        let _ = writeln!(o, "{}", paint(on, "2", &indent(&format!("-- undo\n{s}"))));
    }
    o
}

fn indent(s: &str) -> String {
    s.lines()
        .map(|l| format!("    {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn wrap(s: &str, width: usize) -> String {
    let (mut out, mut col) = (String::new(), 0);
    for w in s.split_whitespace() {
        let len = w.chars().count();
        if col > 0 && col + 1 + len > width {
            out.push('\n');
            col = 0;
        } else if col > 0 {
            out.push(' ');
            col += 1;
        }
        out.push_str(w);
        col += len;
    }
    out
}

pub fn verdict(v: Verdict) -> &'static str {
    match v {
        Verdict::Worse => "Worse",
        Verdict::Better => "Better",
        Verdict::Changed => "Changed",
        Verdict::Same => "Same",
    }
}

pub fn diff(d: &Diff, on: bool) -> String {
    let head = verdict(d.verdict);
    let head = match d.verdict {
        Verdict::Worse => paint(on, "1;35", head),
        Verdict::Better => paint(on, "1;36", head),
        _ => paint(on, "1", head),
    };
    let mut o = match d.ms {
        Some((a, b)) => format!("{head}: {} before, {} after\n", ms(a), ms(b)),
        None => format!(
            "{head}: planner cost {:.0} before, {:.0} after\n",
            d.cost.0, d.cost.1
        ),
    };
    for c in &d.changes {
        let _ = writeln!(o, "  {} {}", if c.worse { "-" } else { "+" }, c.text);
    }
    if d.changes.is_empty() {
        let _ = writeln!(
            o,
            "  {}",
            if d.same_shape {
                "Same plan shape."
            } else {
                "The shape changed, with no clear win or loss."
            }
        );
    }
    o
}

/// Make untrusted text safe inside a Markdown table or line.
pub fn md(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '\n' | '\r' => o.push(' '),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '@' => o.push_str("&#64;"),
            '|' | '`' | '*' | '_' | '[' | ']' | '\\' | '#' | '!' => {
                o.push('\\');
                o.push(c);
            }
            c => o.push(c),
        }
    }
    o
}

/// A fence longer than any run of backticks inside.
pub fn fence(s: &str) -> String {
    let longest = s.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let f = "`".repeat(longest.max(2) + 1);
    format!("{f}sql\n{s}\n{f}\n")
}
