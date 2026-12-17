//! Real plans captured from real servers, then the same plans damaged at random.

use querk_core::{analyze, classify, diff, parse, InputKind, Verdict};

const FIXTURES: &[(&str, &str, Option<&str>)] = &[
    (
        "pg11_join.txt",
        include_str!("fixtures/pg11_join.txt"),
        None,
    ),
    (
        "pg17_before.txt",
        include_str!("fixtures/pg17_before.txt"),
        Some("join-reads-table"),
    ),
    (
        "pg17_before.json",
        include_str!("fixtures/pg17_before.json"),
        Some("join-reads-table"),
    ),
    (
        "pg17_after.txt",
        include_str!("fixtures/pg17_after.txt"),
        None,
    ),
    ("pg18_cte.txt", include_str!("fixtures/pg18_cte.txt"), None),
    (
        "pg18_costs_off.txt",
        include_str!("fixtures/pg18_costs_off.txt"),
        None,
    ),
    (
        "pg17_spill.txt",
        include_str!("fixtures/pg17_spill.txt"),
        Some("sort-spill"),
    ),
];

fn get(name: &str) -> &'static str {
    FIXTURES.iter().find(|f| f.0 == name).unwrap().1
}

#[test]
fn fixtures_read_and_shares_add_up() {
    for (name, body, rule) in FIXTURES {
        let r = analyze(body).unwrap_or_else(|e| panic!("{name}: {e}"));
        let sum: f64 = r.plan.nodes.iter().map(|n| n.share).sum();
        assert!(
            sum == 0.0 || (sum - 1.0).abs() < 1e-6,
            "{name}: shares add up to {sum}"
        );
        for (i, n) in r.plan.nodes.iter().enumerate() {
            assert_eq!(n.id, i);
            assert!(n.parent.is_none_or(|p| p < i), "{name}: parents come first");
        }
        if let Some(rule) = rule {
            assert!(
                r.findings.iter().any(|f| f.rule == *rule),
                "{name}: no {rule}"
            );
        }
    }
}

#[test]
fn does_not_suggest_indexing_a_primary_key() {
    let r = analyze(get("pg17_after.txt")).unwrap();
    assert!(
        r.findings
            .iter()
            .all(|f| !f.fix.as_deref().unwrap_or("").contains("customers")),
        "{:?}",
        r.findings
    );
}

#[test]
fn text_and_json_agree() {
    let (a, b) = (
        parse(get("pg17_before.txt")).unwrap(),
        parse(get("pg17_before.json")).unwrap(),
    );
    assert_eq!(a.fingerprint, b.fingerprint);
}

#[test]
fn the_fix_reads_as_better_and_its_loss_as_worse() {
    let (a, b) = (
        parse(get("pg17_before.txt")).unwrap(),
        parse(get("pg17_after.txt")).unwrap(),
    );
    assert_eq!(diff(&a, &b, 1.5).verdict, Verdict::Better);
    assert_eq!(diff(&b, &a, 1.5).verdict, Verdict::Worse);
    assert_eq!(diff(&a, &a, 1.5).verdict, Verdict::Same);
}

#[test]
fn says_what_is_wrong_with_other_input() {
    assert_eq!(classify("select 1"), InputKind::Sql);
    assert_eq!(classify("  \n"), InputKind::Empty);
    assert_eq!(
        classify("2026-01-01 LOG:  duration: 12.1 ms  statement: select 1"),
        InputKind::Log
    );
    for bad in [
        "",
        "select * from t",
        "[{\"Plan\": {\"Node Type\": \"Seq",
        "{}",
        "->",
        "-> \n->",
    ] {
        let _ = parse(bad);
    }
    assert!(parse("select 1").unwrap_err().0.contains("EXPLAIN"));
    assert!(parse("[{\"Plan\": {\"Node Type\": \"Seq")
        .unwrap_err()
        .0
        .contains("cut off"));
}

#[test]
fn hostile_nesting_is_refused() {
    let deep = format!(
        "{}{}{}",
        "[{\"Plan\":",
        "{\"Node Type\":\"X\",\"Plans\":[".repeat(5000),
        "]}".repeat(5000)
    );
    assert!(parse(&deep).is_err());
    let text: String = (0..5000)
        .map(|i| {
            format!(
                "{}->  Result  (cost=0.00..1.00 rows=1 width=1)\n",
                " ".repeat(i)
            )
        })
        .collect();
    assert!(parse(&format!("Result  (cost=0.00..1.00 rows=1 width=1)\n{text}")).is_err());
}

#[test]
fn damaged_plans_never_panic() {
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut rnd = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n.max(1) as u64) as usize
    };
    for (_, body, _) in FIXTURES {
        for _ in 0..1500 {
            let mut b = body.as_bytes().to_vec();
            for _ in 0..1 + rnd(8) {
                let (i, j) = (rnd(b.len()), rnd(60));
                match rnd(4) {
                    0 => b[i] = b"()'\"->:., \n$0\xc3"[rnd(14)],
                    1 => {
                        b.drain(i..(i + j).min(b.len()));
                    }
                    2 => {
                        let c = b[i..(i + j).min(b.len())].to_vec();
                        b.splice(i..i, c);
                    }
                    _ => b.truncate(i.max(1)),
                }
                if b.is_empty() {
                    b.push(b' ')
                }
            }
            let s = String::from_utf8_lossy(&b);
            if let Ok(r) = analyze(&s) {
                let _ = diff(&r.plan, &r.plan, 1.5);
                assert!(r.plan.nodes.iter().all(|n| n.share.is_finite()));
            }
        }
    }
}
