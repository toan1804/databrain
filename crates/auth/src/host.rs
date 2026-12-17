//! Where credentials may be sent: host names from what the user typed.

pub fn normalize_host(h: &str) -> String {
    h.trim().trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_string()
}

/// A host credentials may be sent to: a host name (letters, digits, `-`,
/// `_` and `.`), optionally with `:port`, once `https://` and a trailing `/`
/// are dropped. Anything else changes where a URL built from it goes
/// (`evil.com/a`, `host@evil.com`, `host?x`, `host#x`, a space), so it is
/// refused instead of sending the sign-in or token there.
pub fn checked_host(h: &str) -> std::result::Result<String, String> {
    let n = normalize_host(h);
    let (name, port) = match n.rsplit_once(':') {
        Some((a, p)) => (a, Some(p)),
        None => (n.as_str(), None),
    };
    let port_ok = port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0));
    let name_ok = !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|l| {
            !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    if name_ok && port_ok {
        Ok(n)
    } else {
        Err(format!("\"{}\" is not a host name: use only letters, digits, '-', '_' and '.' (and :port), with nothing after it", h.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_host_allows_host_names_only() {
        for (h, want) in [
            ("adb-1.azuredatabricks.net", "adb-1.azuredatabricks.net"),
            (" https://dbc-1.cloud.databricks.com/ ", "dbc-1.cloud.databricks.com"),
            ("my_org-acct.snowflakecomputing.com", "my_org-acct.snowflakecomputing.com"),
            ("localhost:8443", "localhost:8443"),
        ] {
            assert_eq!(checked_host(h).unwrap(), want);
        }
        for h in
            ["", "evil.com/a", "host@evil.com", "host?x", "host#x", "a b", "a..b", "-a.com", "a.com:", "a.com:0", "a.com:70000", "a.com:1@evil.com", "a.com/x/"]
        {
            assert!(checked_host(h).is_err(), "{h}");
        }
    }
}
