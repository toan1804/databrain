//! Reading MongoDB shell text (`db.orders.find({status: "paid"})`) as the
//! MongoDB connector's parser reads it: one scanner for the connector
//! (`shell.rs`) and for a combined query's MongoDB parts, so the two can't
//! drift (docs/design/combined-phase3.md §8).
//!
//! Arguments are relaxed JSON (JSON5): `'…'`, `"…"` and `` `…` `` strings
//! with backslash escapes, and `//` and `/* */` comments. No regular
//! expression literals (the parser takes none).

/// Index of the bracket (`)`, `]` or `}`) closing the one at `open`,
/// skipping strings and comments.
pub fn matching(b: &[u8], open: usize) -> Option<usize> {
    matching_from(b, open, 0)
}

/// [`matching`] from `i`, `depth` brackets already open: where they close.
pub fn matching_from(b: &[u8], mut i: usize, mut depth: i32) -> Option<usize> {
    while i < b.len() {
        if let Some(end) = skip(b, i) {
            i = end;
            continue;
        }
        match b[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The end of a string or comment starting at `i` (past its last byte; the
/// end of the text when it isn't closed), or `None` when none starts there.
pub fn skip(b: &[u8], i: usize) -> Option<usize> {
    match (b[i], b.get(i + 1)) {
        (q @ (b'"' | b'\'' | b'`'), _) => {
            let mut j = i + 1;
            while j < b.len() && b[j] != q {
                if b[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            Some((j + 1).min(b.len()))
        }
        (b'/', Some(b'/')) => Some(b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |p| i + p)),
        (b'/', Some(b'*')) => Some(b[i + 2..].windows(2).position(|w| w == b"*/").map_or(b.len(), |p| i + 2 + p + 2)),
        _ => None,
    }
}

/// The first `:name` parameter outside strings and comments (its byte
/// offset and name): a `:` before a name, where a value goes (after `(`,
/// `[`, `{`, `,` or another `:`), never a key's `status: "x"`.
pub fn colon_parameter(text: &str) -> Option<(usize, String)> {
    let b = text.as_bytes();
    let mut i = 0;
    // The last byte before `i` that is code (not a space, string or comment).
    let mut last: Option<u8> = None;
    while i < b.len() {
        if let Some(end) = skip(b, i) {
            // A string is a value: what follows it isn't after a separator.
            if matches!(b[i], b'"' | b'\'' | b'`') {
                last = Some(b'"');
            }
            i = end;
            continue;
        }
        let c = b[i];
        if c == b':'
            && b.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic() || *n == b'_')
            && last.is_none_or(|p| matches!(p, b'(' | b'[' | b'{' | b',' | b':'))
        {
            let end = b[i + 1..].iter().position(|n| !(n.is_ascii_alphanumeric() || *n == b'_')).map_or(b.len(), |p| i + 1 + p);
            return Some((i, text[i + 1..end].to_string()));
        }
        if !c.is_ascii_whitespace() {
            last = Some(c);
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brackets_close_past_strings_and_comments() {
        fn m(t: &str) -> Option<&str> {
            matching(t.as_bytes(), 0).map(|i| &t[..=i])
        }
        assert_eq!(m("(a)b"), Some("(a)"));
        assert_eq!(m(r#"({a: ")", b: '}', c: `]`}) x"#), Some(r#"({a: ")", b: '}', c: `]`})"#));
        assert_eq!(m(r#"({a: "x\")"}) x"#), Some(r#"({a: "x\")"})"#));
        assert_eq!(m("({a: 1 // )\n}) x"), Some("({a: 1 // )\n})"));
        assert_eq!(m("({a: 1 /* ) */}) x"), Some("({a: 1 /* ) */})"));
        assert_eq!(m("([{(x)}]) x"), Some("([{(x)}])"));
        // Not closed: in a string, a comment, or not at all.
        assert_eq!(m("({a: \")}"), None);
        assert_eq!(m("({a: 1 /* )"), None);
        assert_eq!(m("({a: 1"), None);
        // From inside, one already open.
        assert_eq!(matching_from(b"@m db.o.find({})) x", 0, 1), Some(16));
    }

    #[test]
    fn parameters_are_values_not_keys() {
        let p = |t: &str| colon_parameter(t).map(|(_, n)| n);
        assert_eq!(p("db.o.find({at: {$gt: :since}})").as_deref(), Some("since"));
        assert_eq!(p("db.o.find({a: 1}, :proj)").as_deref(), Some("proj"));
        assert_eq!(p("db.o.aggregate([:stage])").as_deref(), Some("stage"));
        // Keys, strings, comments and times aren't parameters.
        assert_eq!(p(r#"db.o.find({status: "paid", "k":"v", at: "10:30"})"#), None);
        assert_eq!(p("db.o.find({a: 1}) // :x"), None);
        assert_eq!(p(r#"db.o.find({a: ':x'})"#), None);
        assert_eq!(p(r#"{"find": "o", "filter": {"a": {"$gt": 1}}}"#), None);
        assert_eq!(p("db.o.find({a:1,b:2})"), None);
    }
}
