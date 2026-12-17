//! Just enough of Postgres' deparsed expressions to suggest an index.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    Eq,
    Any,
    Range,
    Prefix,
    Contains,
    Json,
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Term {
    /// Column or expression, ready to go in CREATE INDEX.
    pub col: String,
    pub op: Op,
}

/// A condition longer than this is an IN list or an attack. Neither gets an index suggestion.
const MAX_COND: usize = 20_000;

const OPS: [(&str, Op); 11] = [
    (" = ANY ", Op::Any),
    (" ~~* ", Op::Contains),
    (" ~~ ", Op::Prefix),
    (" @> ", Op::Json),
    (" >= ", Op::Range),
    (" <= ", Op::Range),
    (" = ", Op::Eq),
    (" > ", Op::Range),
    (" < ", Op::Range),
    (" IS NOT NULL", Op::Range),
    (" IS NULL", Op::Null),
];

/// Visit bytes that sit outside quotes, with bracket depth.
fn scan(s: &str, mut f: impl FnMut(usize, i32) -> bool) {
    let b = s.as_bytes();
    let (mut depth, mut quote) = (0i32, 0u8);
    for (i, c) in b.iter().enumerate() {
        if quote != 0 {
            if *c == quote {
                quote = 0;
            }
            continue;
        }
        match c {
            b'\'' | b'"' => quote = *c,
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            _ => {}
        }
        if f(i, depth) {
            return;
        }
    }
}

fn find_top(s: &str, pat: &str) -> Option<usize> {
    let mut hit = None;
    scan(s, |i, d| {
        if d == 0 && s.as_bytes()[i..].starts_with(pat.as_bytes()) {
            hit = Some(i);
        }
        hit.is_some()
    });
    hit
}

/// Drop one or more pairs of brackets that wrap the whole expression.
pub(crate) fn strip_parens(mut s: &str) -> &str {
    // Postgres never nests more than a few; stopping keeps hostile input cheap.
    for _ in 0..32 {
        s = s.trim();
        if !s.starts_with('(') || !s.ends_with(')') {
            return s;
        }
        let mut close = None;
        scan(s, |i, d| {
            if d == 0 {
                close = Some(i);
            }
            close.is_some()
        });
        if close != Some(s.len() - 1) {
            return s;
        }
        s = &s[1..s.len() - 1];
    }
    s
}

fn split_and(s: &str) -> Vec<&str> {
    let (mut rest, mut out) = (strip_parens(s), Vec::new());
    while let Some(i) = find_top(rest, " AND ") {
        out.push(&rest[..i]);
        rest = &rest[i + 5..];
    }
    out.push(rest);
    out
}

/// `((o.status)::text` -> `status`, `lower((email)::text)` -> `lower(email)`.
fn column(s: &str) -> Option<String> {
    let mut s = strip_parens(s);
    while let Some(i) = find_top(s, "::") {
        s = strip_parens(&s[..i]);
    }
    if let Some(open) = s.find('(') {
        let func = &s[..open];
        if s.ends_with(')') && matches!(func, "lower" | "upper") {
            return column(&s[open + 1..s.len() - 1]).map(|c| format!("{func}({c})"));
        }
        return None;
    }
    let col = if let Some(open) = s.strip_suffix('"') {
        let start = open.rfind('"')?;
        &s[start..]
    } else {
        s.rsplit('.').next()?
    };
    let plain = col.trim_matches('"');
    let ok = !plain.is_empty()
        && !plain.starts_with(|c: char| c.is_ascii_digit() || c == '$')
        && (col.starts_with('"') || plain.chars().all(|c| c.is_alphanumeric() || c == '_'));
    ok.then(|| col.to_string())
}

/// True when the right-hand side doesn't depend on another row.
fn constant(s: &str) -> bool {
    let mut out = String::new();
    let mut quote = false;
    for c in s.chars() {
        if c == '\'' {
            quote = !quote;
        } else if !quote {
            out.push(c);
        }
    }
    let mut words = out
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | ':')))
        .peekable();
    const FINE: [&str; 18] = [
        "ANY",
        "ARRAY",
        "now",
        "true",
        "false",
        "NULL",
        "timestamp",
        "date",
        "interval",
        "with",
        "without",
        "time",
        "zone",
        "CURRENT_TIMESTAMP",
        "CURRENT_DATE",
        "varying",
        "precision",
        "statement_timestamp",
    ];
    words.all(|w| {
        w.is_empty()
            || w.starts_with(':')
            || w.contains("::")
            || w.starts_with(|c: char| c.is_ascii_digit())
            || FINE.contains(&w)
            || out.contains(&format!("::{w}"))
            || out.contains(&format!("${w}"))
    })
}

/// Terms joined by AND that compare a column with a constant.
/// `None` when an OR makes a single index the wrong answer.
pub(crate) fn terms(filter: &str) -> Option<Vec<Term>> {
    if filter.len() > MAX_COND {
        return None;
    }
    let mut out: Vec<Term> = Vec::new();
    for t in split_and(filter) {
        let t = strip_parens(t);
        if find_top(t, " OR ").is_some() {
            return None;
        }
        let Some((at, pat, op)) = OPS
            .iter()
            .find_map(|(p, op)| find_top(t, p).map(|i| (i, *p, *op)))
        else {
            continue;
        };
        let (Some(col), rhs) = (column(&t[..at]), &t[at + pat.len()..]) else {
            continue;
        };
        if !constant(rhs) {
            continue;
        }
        let op = match op {
            Op::Prefix if rhs.trim_start_matches(['(', ' ']).starts_with("'%") => Op::Contains,
            o => o,
        };
        if !out.iter().any(|x| x.col == col) {
            out.push(Term { col, op });
        }
    }
    Some(out)
}

/// In `(o.customer_id = c.id)`, the column that belongs to `table`.
pub(crate) fn join_column(cond: &str, names: &[&str]) -> Option<String> {
    if cond.len() > MAX_COND {
        return None;
    }
    split_and(cond).into_iter().find_map(|t| {
        let t = strip_parens(t);
        let at = find_top(t, " = ")?;
        [&t[..at], &t[at + 3..]].into_iter().find_map(|side| {
            let bare = strip_parens(side);
            let owner = bare
                .split_once('.')
                .map(|(o, _)| o.trim_matches(['(', '"']));
            owner
                .is_some_and(|o| names.contains(&o))
                .then(|| column(side))
                .flatten()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Vec<(String, Op)> {
        terms(s)
            .unwrap()
            .into_iter()
            .map(|t| (t.col, t.op))
            .collect()
    }

    #[test]
    fn reads_casts_and_constants() {
        assert_eq!(
            t("(((status)::text = 'paid'::text) AND (created_at > (now() - '7 days'::interval)))"),
            [("status".into(), Op::Eq), ("created_at".into(), Op::Range)]
        );
        assert_eq!(
            t("((o.status)::text = ANY ('{paid,\"x AND y\"}'::text[]))"),
            [("status".into(), Op::Any)]
        );
        assert_eq!(
            t("(lower((email)::text) = 'a@b.c'::text)"),
            [("lower(email)".into(), Op::Eq)]
        );
        assert_eq!(t("(name ~~ 'foo%'::text)"), [("name".into(), Op::Prefix)]);
        assert_eq!(t("(name ~~ '%foo'::text)"), [("name".into(), Op::Contains)]);
        assert_eq!(t("(\"userId\" = 42)"), [("\"userId\"".into(), Op::Eq)]);
        assert_eq!(t("(user_id = $1)"), [("user_id".into(), Op::Eq)]);
        assert_eq!(
            t("(created_at < '2026-01-01 00:00:00+00'::timestamp with time zone)"),
            [("created_at".into(), Op::Range)]
        );
    }

    #[test]
    fn refuses_what_it_cannot_index() {
        assert!(terms("((a = 1) OR (b = 2))").is_none());
        assert!(t("(o.customer_id = c.id)").is_empty());
        assert!(t("((a + b) = 3)").is_empty());
        assert!(t("(note = 'it''s OR not')").len() == 1);
    }

    #[test]
    fn picks_the_inner_side_of_a_join() {
        assert_eq!(
            join_column("(o.customer_id = c.id)", &["o"]),
            Some("customer_id".into())
        );
        assert_eq!(
            join_column("(o.customer_id = c.id)", &["c"]),
            Some("id".into())
        );
        assert_eq!(join_column("(o.customer_id = c.id)", &["x"]), None);
    }

    #[test]
    fn survives_junk() {
        for s in [
            "",
            "(",
            ")",
            "((",
            "'",
            "(a = ",
            "é = 'ü'",
            "a.b.c = 1",
            "\"",
            "() = ()",
            " = ",
            "(x)::",
        ] {
            let _ = terms(s);
            let _ = join_column(s, &["a"]);
        }
    }
}
