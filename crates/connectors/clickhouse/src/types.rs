//! TabSeparated parsing and ClickHouse type / value conversion.

use databrain_connector_core::ColType;
use databrain_connector_core::Value;
use databrain_connector_core::value::parse_date;
use databrain_connector_core::value::parse_datetime;

/// The type inside `Nullable(…)` / `LowCardinality(…)`.
pub(crate) fn base_type(t: &str) -> &str {
    let mut t = t.trim();
    loop {
        let inner = ["Nullable(", "LowCardinality("].iter().find_map(|w| t.strip_prefix(w).and_then(|r| r.strip_suffix(')')));
        match inner {
            Some(i) => t = i.trim(),
            None => return t,
        }
    }
}

pub(crate) fn col_type(t: &str) -> ColType {
    let b = base_type(t);
    match b.split('(').next().unwrap_or(b) {
        "Bool" => ColType::Bool,
        "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32" => ColType::Int64,
        "UInt64" => ColType::UInt64,
        "Float32" | "Float64" | "BFloat16" => ColType::Float64,
        "Date" | "Date32" => ColType::Date,
        "DateTime" | "DateTime64" => ColType::Timestamp,
        // Decimals and 128/256-bit integers stay text to keep every digit.
        _ => ColType::Utf8,
    }
}

pub(crate) fn cell(t: ColType, s: Option<String>) -> Value {
    let Some(s) = s else { return Value::Null };
    match t {
        ColType::Bool => match s.as_str() {
            "true" | "1" => Value::Bool(true),
            "false" | "0" => Value::Bool(false),
            _ => Value::Text(s),
        },
        ColType::Int64 => s.parse().map(Value::Int).unwrap_or(Value::Text(s)),
        ColType::UInt64 => s.parse().map(Value::UInt).unwrap_or(Value::Text(s)),
        ColType::Float64 => s.parse().map(Value::Float).unwrap_or(Value::Text(s)),
        ColType::Date => parse_date(&s).map(Value::Date).unwrap_or(Value::Text(s)),
        ColType::Timestamp => parse_datetime(&s).map(Value::Timestamp).unwrap_or(Value::Text(s)),
        _ => Value::Text(s),
    }
}

/// A row's field as ClickHouse sent it: text unless its bytes aren't UTF-8
/// (a `String` or `FixedString` holding binary, an MD5 from `unhex`), which
/// are kept as bytes (shown as hex) rather than replaced by `�`.
pub(crate) fn cell_bytes(t: ColType, b: Option<Vec<u8>>) -> Value {
    match b.map(String::from_utf8) {
        None => Value::Null,
        Some(Ok(s)) => cell(t, Some(s)),
        Some(Err(e)) => Value::Bytes(e.into_bytes()),
    }
}

/// Fields of a TabSeparated line (`\N` = NULL, backslash escapes), as text.
pub(crate) fn split_tsv(line: &[u8]) -> Vec<Option<String>> {
    split_tsv_bytes(line).into_iter().map(|f| f.map(|b| String::from_utf8_lossy(&b).into_owned())).collect()
}

/// [`split_tsv`]'s fields as their bytes: `\b \f \n \r \t \0 \\ \'`
/// and `\xHH` (ClickHouse reads it; a backslash in a value is always sent
/// as `\\`, so `\x` is never a value's own text).
pub(crate) fn split_tsv_bytes(line: &[u8]) -> Vec<Option<Vec<u8>>> {
    line.split(|b| *b == b'\t')
        .map(|f| {
            if f == b"\\N" {
                return None;
            }
            let mut out = Vec::with_capacity(f.len());
            let mut i = 0;
            while i < f.len() {
                let b = f[i];
                i += 1;
                if b != b'\\' {
                    out.push(b);
                    continue;
                }
                let Some(&c) = f.get(i) else {
                    out.push(b'\\');
                    break;
                };
                i += 1;
                match c {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'0' => out.push(0),
                    b'x' => match f.get(i..i + 2).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                        Some(v) => {
                            out.push(v);
                            i += 2;
                        }
                        None => out.push(b'x'),
                    },
                    c => out.push(c),
                }
            }
            Some(out)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::column_info;

    #[test]
    fn tsv_and_types() {
        assert_eq!(split_tsv(b"a\\tb\t\\N\tx\\\\y\t\\'q"), vec![Some("a\tb".into()), None, Some("x\\y".into()), Some("'q".into())]);
        assert_eq!(col_type("Nullable(UInt64)"), ColType::UInt64);
        assert_eq!(col_type("LowCardinality(Nullable(String))"), ColType::Utf8);
        assert_eq!(col_type("DateTime64(3, 'UTC')"), ColType::Timestamp);
        assert_eq!(col_type("Decimal(18, 4)"), ColType::Utf8);
        assert_eq!(cell(ColType::UInt64, Some("18446744073709551615".into())), Value::UInt(u64::MAX));
        assert_eq!(cell(ColType::Int64, None), Value::Null);
        let c = column_info(&[
            Some("a".into()),
            Some("Nullable(Int32)".into()),
            Some("MATERIALIZED".into()),
            Some("b + 1".into()),
            Some("".into()),
            Some("0".into()),
        ]);
        assert!(c.nullable);
        assert_eq!(c.default.as_deref(), Some("MATERIALIZED b + 1"));
        assert!(!column_info(&[Some("a".into()), Some("Int32".into())]).nullable);
    }

    /// Escapes as ClickHouse writes them (and `\xHH`, as it reads them),
    /// multi-byte UTF-8 kept, an empty field and an escaped `\N` that isn't NULL.
    #[test]
    fn tsv_escapes_and_unicode() {
        let f = |l: &[u8]| split_tsv_bytes(l);
        assert_eq!(f(b"\\x41\\x7a\\xff\\x4"), vec![Some(vec![0x41, 0x7a, 0xff, b'x', b'4'])]);
        assert_eq!(f(b"\\b\\f\\r\\n\\0\\\\"), vec![Some(vec![8, 12, b'\r', b'\n', 0, b'\\'])]);
        assert_eq!(f(b"\t\\\\N\ttrail\\"), vec![Some(vec![]), Some(b"\\N".to_vec()), Some(b"trail\\".to_vec())]);
        assert_eq!(split_tsv("ünï\t😀 Việt\t\\N".as_bytes()), vec![Some("ünï".into()), Some("😀 Việt".into()), None]);
    }

    /// Types: decimals (every digit), Bool, UUID, Array / Map / Tuple text,
    /// wide integers, enums; DateTime64 at each precision, with a zone.
    #[test]
    fn values_by_type() {
        for (t, want) in [
            ("Decimal(38, 10)", ColType::Utf8),
            ("Nullable(Decimal(76, 2))", ColType::Utf8),
            ("Bool", ColType::Bool),
            ("UUID", ColType::Utf8),
            ("FixedString(16)", ColType::Utf8),
            ("Array(Nullable(String))", ColType::Utf8),
            ("Map(String, UInt64)", ColType::Utf8),
            ("Tuple(a Int8, b String)", ColType::Utf8),
            ("Int128", ColType::Utf8),
            ("UInt256", ColType::Utf8),
            ("Enum8('a' = 1, 'b' = 2)", ColType::Utf8),
            ("UInt32", ColType::Int64),
            ("Int64", ColType::Int64),
            ("Date32", ColType::Date),
            ("DateTime('Asia/Ho_Chi_Minh')", ColType::Timestamp),
            ("DateTime64(9, 'Europe/Berlin')", ColType::Timestamp),
            ("LowCardinality(Nullable(DateTime64(3, 'UTC')))", ColType::Timestamp),
        ] {
            assert_eq!(col_type(t), want, "{t}");
        }
        let big = "12345678901234567890123456.0123456789";
        assert_eq!(cell(ColType::Utf8, Some(big.into())), Value::Text(big.into()));
        assert_eq!(cell(ColType::Bool, Some("true".into())), Value::Bool(true));
        assert_eq!(cell(ColType::Bool, Some("false".into())), Value::Bool(false));
        let uuid = "61f0c404-5cb3-11e7-907b-a6006ad3dba0";
        assert_eq!(cell(ColType::Utf8, Some(uuid.into())), Value::Text(uuid.into()));
        // Arrays and maps as ClickHouse writes them in TSV (quotes escaped in the field).
        let row = split_tsv(b"['a',NULL,'it\\'s']\t{'k':1,'\\xc3\\xbc':2}");
        assert_eq!(row, vec![Some("['a',NULL,'it's']".into()), Some("{'k':1,'ü':2}".into())]);
        // A DateTime64's wall time, in the column's zone (as ClickHouse shows it), to the microsecond.
        let base = 1_704_164_645_000_000;
        for (text, us) in [
            ("2024-01-02 03:04:05", base),
            ("2024-01-02 03:04:05.123", base + 123_000),
            ("2024-01-02 03:04:05.123456", base + 123_456),
            ("2024-01-02 03:04:05.123456789", base + 123_456),
            ("1969-12-31 23:59:59.5", -500_000),
        ] {
            assert_eq!(cell(col_type("DateTime64(9, 'Europe/Berlin')"), Some(text.into())), Value::Timestamp(us), "{text}");
        }
    }

    /// A FixedString or String holding binary (an MD5 from `unhex`) keeps
    /// its bytes; text stays text, zero padding included.
    #[test]
    fn binary_strings_keep_their_bytes() {
        let md5 = [0x9e, 0x10, 0x7d, 0x9d, 0x37, 0x2b, 0xb6, 0x82, 0x6b, 0xd8, 0x1d, 0x35, 0x42, 0xa4, 0x19, 0xd6];
        let mut line = Vec::new();
        for b in md5 {
            match b {
                b'\t' => line.extend_from_slice(b"\\t"),
                b'\\' => line.extend_from_slice(b"\\\\"),
                b => line.push(b),
            }
        }
        line.extend_from_slice(b"\tUS\\0\t\\N");
        let cells = split_tsv_bytes(&line);
        let t = col_type("FixedString(16)");
        assert_eq!(cell_bytes(t, cells[0].clone()), Value::Bytes(md5.to_vec()));
        assert_eq!(cell_bytes(t, cells[1].clone()), Value::Text("US\0".into()));
        assert_eq!(cell_bytes(t, cells[2].clone()), Value::Null);
        assert_eq!(cell_bytes(ColType::Int64, Some(b"42".to_vec())), Value::Int(42));
        // In a text column the bytes show as hex, not as replacement characters.
        let mut b = databrain_connector_core::BatchBuilder::new(&[databrain_connector_core::Column::new("h", t, "FixedString(16)")], 4);
        b.push_row([cell_bytes(t, cells[0].clone())]);
        let batch = b.finish().unwrap();
        let shown = databrain_connector_core::arrow::util::display::ArrayFormatter::try_new(batch.column(0).as_ref(), &Default::default())
            .unwrap()
            .value(0)
            .to_string();
        assert_eq!(shown, "\\x9e107d9d372bb6826bd81d3542a419d6");
    }
}
