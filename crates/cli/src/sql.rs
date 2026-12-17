//! Guards around handing a .sql file to EXPLAIN.

/// Returns the statement without its trailing semicolon, or why it can't be used.
/// More than one statement is refused: `EXPLAIN a; b` would run b for real. This is
/// for the error message; `check::explain` also has the server refuse a second one.
pub fn single_statement(src: &str) -> Result<&str, String> {
    let b = src.as_bytes();
    let (mut i, mut end, mut code, mut escapes) = (0usize, None::<usize>, false, false);
    while i < b.len() {
        let rest = &b[i..];
        if rest.starts_with(b"--") {
            i += rest
                .iter()
                .position(|c| matches!(c, b'\n' | b'\r'))
                .unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with(b"/*") {
            let (mut depth, mut j) = (0, 0);
            loop {
                if j >= rest.len() {
                    return Err("a comment is never closed".into());
                }
                if rest[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if rest[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    j += 1;
                }
            }
            i += j;
            continue;
        }
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if end.is_some() {
            if b[i] == b';' {
                i += 1;
                continue;
            }
            return Err("it holds more than one statement; put each query in its own file".into());
        }
        match b[i] {
            b';' => {
                end = Some(i);
                i += 1;
                continue;
            }
            // A name runs on through digits and `$`, so `a$$` opens no quote.
            // A lone e before a quote makes it an escape string.
            c if word(c) && !c.is_ascii_digit() => {
                let len = rest
                    .iter()
                    .position(|c| !word(*c) && *c != b'$')
                    .unwrap_or(rest.len());
                i += len;
                escapes = len == 1 && matches!(c, b'e' | b'E') && b.get(i) == Some(&b'\'');
            }
            q @ (b'\'' | b'"') => {
                let escapes = std::mem::take(&mut escapes);
                let mut j = i + 1;
                loop {
                    match b.get(j) {
                        None => return Err("a quote is never closed".into()),
                        Some(b'\\') if escapes => j += 2,
                        Some(c) if *c == q => {
                            if b.get(j + 1) == Some(&q) {
                                j += 2;
                            } else {
                                break;
                            }
                        }
                        _ => j += 1,
                    }
                }
                i = j + 1;
            }
            b'$' => {
                // $tag$ ... $tag$, but not $1
                let mut j = i + 1;
                while j < b.len() && word(b[j]) {
                    j += 1;
                }
                let first = b.get(i + 1).copied().unwrap_or(0);
                if b.get(j) == Some(&b'$') && !first.is_ascii_digit() {
                    let tag = &b[i..=j];
                    match b[j + 1..].windows(tag.len()).position(|w| w == tag) {
                        Some(p) => i = j + 1 + p + tag.len(),
                        None => return Err("a dollar quote is never closed".into()),
                    }
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
        code = true;
    }
    if !code {
        return Err("it has no SQL in it".into());
    }
    let body = src[..end.unwrap_or(src.len())].trim();
    let first = first_word(body);
    if ![
        "select", "with", "insert", "update", "delete", "merge", "values", "table",
    ]
    .contains(&first.as_str())
        && !body.starts_with('(')
    {
        return Err(format!(
            "EXPLAIN can't plan a statement that starts with {}",
            if first.is_empty() {
                "that".into()
            } else {
                first.to_uppercase()
            }
        ));
    }
    Ok(body)
}

/// An `E''` literal, which means the same whatever the server's settings are.
pub fn literal(s: &str) -> String {
    format!("E'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

fn word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

fn first_word(mut s: &str) -> String {
    loop {
        s = s.trim_start();
        if let Some(r) = s.strip_prefix("--") {
            s = r.split_once(['\n', '\r']).map_or("", |x| x.1);
        } else if s.starts_with("/*") {
            let mut depth = 0;
            let mut j = 0;
            while j < s.len() {
                if s[j..].starts_with("/*") {
                    depth += 1;
                    j += 2;
                } else if s[j..].starts_with("*/") {
                    depth -= 1;
                    j += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    j += s[j..].chars().next().map_or(1, char::len_utf8);
                }
            }
            s = &s[j..];
        } else {
            return s
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect::<String>()
                .to_lowercase();
        }
    }
}

/// `$1`-style parameters, outside quotes closely enough for choosing GENERIC_PLAN.
pub fn has_params(s: &str) -> bool {
    s.as_bytes()
        .windows(2)
        .any(|w| w[0] == b'$' && w[1].is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_statement() {
        for ok in [
            "select 1",
            "select 1;",
            "-- hi; there\nselect ';' ; -- done\n",
            "/* a; /* b; */ */ with x as (select $$;$$) select * from x;;",
            "select E'it\\'s; fine', \"odd;name\" from t where id = $1;",
            "select $f$ a ; b $f$",
            "(select 1) union (select 2)",
            "select $$a$$$$;'$$ from t",
            "select a$1, b$$ from t",
            "select 'x' as e, 'it''s; ok'",
        ] {
            assert!(
                single_statement(ok).is_ok(),
                "{ok}: {:?}",
                single_statement(ok)
            );
        }
        assert_eq!(single_statement("select 1 ; ").unwrap(), "select 1");
    }

    #[test]
    fn literals_cannot_be_closed_early() {
        assert_eq!(literal("a'b\\'; drop"), "E'a''b\\\\''; drop'");
    }

    #[test]
    fn refuses_the_rest() {
        for bad in [
            "",
            "-- only a comment",
            "select 1; drop table t",
            "select 1; commit; drop table t;",
            "select '; drop table t",
            "select $$ oops",
            "/* open",
            "drop table t",
            "\\! rm -rf /",
            "analyze t",
            "select 'a\\'; drop table t; --'",
            "execute x",
            "create table x as select 1",
            "select 1 as a$$x$ ; commit; drop table victim; --$x$",
            "select 1 as a$x$ ; commit; drop table victim; --$x$",
            "select 1 -- note\r; commit; drop table victim; --",
            "select $$a$$$$'$$; drop table victim; --'",
            "select 1 as \u{e9}$$; drop table victim; --$$",
        ] {
            assert!(single_statement(bad).is_err(), "{bad}");
        }
    }
}
