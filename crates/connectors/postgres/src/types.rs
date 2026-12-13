use databrain_connector_core::value::{parse_date, parse_datetime, parse_time};
use databrain_connector_core::{ColType, Value};
use tokio_postgres::types::Type;

/// The type as Postgres writes it (`format_type`): `character varying(255)`,
/// `numeric(12,2)`, `integer[]`, user types by name.
pub(crate) fn type_name(t: &Type, typmod: i32) -> String {
    let (base, array) = match t.kind() {
        tokio_postgres::types::Kind::Array(inner) => (inner.clone(), true),
        _ => (t.clone(), false),
    };
    let m = typmod - 4; // VARHDRSZ
    let name = match base.name() {
        "int2" => "smallint".into(),
        "int4" => "integer".into(),
        "int8" => "bigint".into(),
        "float4" => "real".into(),
        "float8" => "double precision".into(),
        "bool" => "boolean".into(),
        "varchar" if m >= 0 => format!("character varying({m})"),
        "varchar" => "character varying".into(),
        "bpchar" if m >= 0 => format!("character({m})"),
        "bpchar" => "character".into(),
        "numeric" if m >= 0 => format!("numeric({},{})", (m >> 16) & 0xffff, m & 0xffff),
        "timestamp" if typmod >= 0 => format!("timestamp({typmod}) without time zone"),
        "timestamp" => "timestamp without time zone".into(),
        "timestamptz" if typmod >= 0 => format!("timestamp({typmod}) with time zone"),
        "timestamptz" => "timestamp with time zone".into(),
        "time" => "time without time zone".into(),
        "timetz" => "time with time zone".into(),
        "bit" | "varbit" if typmod >= 0 => format!("{}({typmod})", if base.name() == "bit" { "bit" } else { "bit varying" }),
        other => other.to_string(),
    };
    if array { format!("{name}[]") } else { name }
}

pub(crate) fn col_type(t: &Type) -> ColType {
    match *t {
        Type::BOOL => ColType::Bool,
        Type::INT2 | Type::INT4 | Type::INT8 | Type::OID => ColType::Int64,
        Type::FLOAT4 | Type::FLOAT8 => ColType::Float64,
        Type::BYTEA => ColType::Binary,
        Type::DATE => ColType::Date,
        Type::TIMESTAMP => ColType::Timestamp,
        Type::TIMESTAMPTZ => ColType::TimestampTz,
        Type::TIME => ColType::Time,
        _ => ColType::Utf8,
    }
}

/// Parse a text-protocol value for the given column type.
pub(crate) fn parse_text(t: ColType, s: &str) -> Value {
    match t {
        ColType::Bool => Value::Bool(s == "t"),
        ColType::Int64 => s.parse().map(Value::Int).unwrap_or_else(|_| Value::Text(s.into())),
        ColType::Float64 => s.parse().map(Value::Float).unwrap_or_else(|_| Value::Text(s.into())),
        ColType::Binary => decode_bytea(s).map(Value::Bytes).unwrap_or_else(|| Value::Text(s.into())),
        ColType::Date => parse_date(s).map(Value::Date).unwrap_or_else(|| Value::Text(s.into())),
        ColType::Timestamp => parse_datetime(s).map(Value::Timestamp).unwrap_or_else(|| Value::Text(s.into())),
        ColType::TimestampTz => parse_timestamptz(s).map(Value::TimestampTz).unwrap_or_else(|| Value::Text(s.into())),
        ColType::Time => parse_time(s).map(Value::Time).unwrap_or_else(|| Value::Text(s.into())),
        _ => Value::Text(s.to_string()),
    }
}

/// A `bytea` in either output form: hex (`\\x00ff`, the default) or escape
/// (`bytea_output = 'escape'`, which a session may set: `a\\000\\\\`,
/// bytes outside printable ASCII as `\\ooo`, a backslash doubled). The
/// forms can't be confused: escape output never has `\\x`.
pub(crate) fn decode_bytea(s: &str) -> Option<Vec<u8>> {
    if let Some(hex) = s.strip_prefix("\\x") {
        if hex.len() % 2 != 0 {
            return None;
        }
        return (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
        } else if b.get(i + 1) == Some(&b'\\') {
            out.push(b'\\');
            i += 2;
        } else {
            let oct = b.get(i + 1..i + 4).filter(|o| o.iter().all(|c| (b'0'..=b'7').contains(c)))?;
            out.push(u8::try_from((oct[0] - b'0') as u32 * 64 + (oct[1] - b'0') as u32 * 8 + (oct[2] - b'0') as u32).ok()?);
            i += 4;
        }
    }
    Some(out)
}

/// Parse `YYYY-MM-DD HH:MM:SS[.f]+HH[:MM[:SS]][ BC]` into UTC microseconds
/// ([`parse_datetime`] reads the offset and the era).
pub(crate) fn parse_timestamptz(s: &str) -> Option<i64> {
    parse_datetime(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timestamptz_offsets() {
        let base = parse_datetime("2024-03-05 06:04:05").unwrap();
        assert_eq!(parse_timestamptz("2024-03-05 13:04:05+07"), Some(base));
        assert_eq!(parse_timestamptz("2024-03-05 00:34:05-05:30"), Some(base));
        assert_eq!(parse_timestamptz("infinity"), None);
        // Before year 1: read, not NULL.
        assert_eq!(parse_timestamptz("0044-03-15 12:00:00+00 BC"), parse_datetime("0044-03-15 12:00:00 BC"));
        assert!(parse_timestamptz("0044-03-15 12:00:00+00 BC").is_some());
    }
    #[test]
    fn parses_text_values() {
        assert_eq!(parse_text(ColType::Bool, "t"), Value::Bool(true));
        assert_eq!(parse_text(ColType::Int64, "42"), Value::Int(42));
        assert_eq!(parse_text(ColType::Binary, "\\x00ff"), Value::Bytes(vec![0, 255]));
        assert_eq!(parse_text(ColType::Date, "infinity"), Value::Text("infinity".into()));
        assert_eq!(
            parse_text(ColType::Date, "0044-03-15 BC"),
            Value::Date(i32::try_from(databrain_connector_core::value::days_from_civil(-43, 3, 15)).unwrap())
        );
        assert!(matches!(parse_text(ColType::Timestamp, "0044-03-15 12:00:00 BC"), Value::Timestamp(_)));
    }

    /// Floats as Postgres writes them, NaN and the infinities included.
    #[test]
    fn floats_with_nan_and_infinities() {
        assert!(matches!(parse_text(ColType::Float64, "NaN"), Value::Float(f) if f.is_nan()));
        assert_eq!(parse_text(ColType::Float64, "Infinity"), Value::Float(f64::INFINITY));
        assert_eq!(parse_text(ColType::Float64, "-Infinity"), Value::Float(f64::NEG_INFINITY));
        assert_eq!(parse_text(ColType::Float64, "-0"), Value::Float(-0.0));
        assert_eq!(parse_text(ColType::Float64, "1.5e-07"), Value::Float(1.5e-7));
        assert_eq!(parse_text(ColType::Float64, "3.4028235e+38"), Value::Float(3.4028235e38));
        assert_eq!(parse_text(ColType::Int64, "-9223372036854775808"), Value::Int(i64::MIN));
        assert_eq!(parse_text(ColType::Bool, "f"), Value::Bool(false));
    }

    /// Times and timestamps with fractions (to the microsecond), 24:00:00,
    /// and the infinities kept as text.
    #[test]
    fn times_and_fractional_timestamps() {
        assert_eq!(parse_text(ColType::Time, "12:34:56"), Value::Time(45_296_000_000));
        assert_eq!(parse_text(ColType::Time, "12:34:56.5"), Value::Time(45_296_500_000));
        assert_eq!(parse_text(ColType::Time, "00:00:00.000001"), Value::Time(1));
        assert_eq!(parse_text(ColType::Time, "24:00:00"), Value::Time(86_400_000_000));
        let base = parse_datetime("2024-01-02 03:04:05").unwrap();
        assert_eq!(parse_text(ColType::Timestamp, "2024-01-02 03:04:05.123456"), Value::Timestamp(base + 123_456));
        assert_eq!(parse_text(ColType::Timestamp, "2024-01-02 03:04:05.1"), Value::Timestamp(base + 100_000));
        assert_eq!(parse_text(ColType::Timestamp, "1969-12-31 23:59:59.75"), Value::Timestamp(-250_000));
        assert_eq!(parse_text(ColType::TimestampTz, "2024-01-02 05:04:05.25+02"), Value::TimestampTz(base + 250_000));
        assert_eq!(parse_text(ColType::TimestampTz, "2024-01-01 21:34:05.000001-05:30"), Value::TimestampTz(base + 1));
        assert_eq!(parse_text(ColType::Timestamp, "infinity"), Value::Text("infinity".into()));
        assert_eq!(parse_text(ColType::TimestampTz, "-infinity"), Value::Text("-infinity".into()));
    }

    /// `bytea` in both output forms (a session may `SET bytea_output = 'escape'`).
    #[test]
    fn bytea_in_hex_and_escape_form() {
        assert_eq!(parse_text(ColType::Binary, "\\x"), Value::Bytes(vec![]));
        assert_eq!(parse_text(ColType::Binary, "\\xDEADbeef"), Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef]));
        assert_eq!(parse_text(ColType::Binary, "\\x0"), Value::Text("\\x0".into()), "odd length: kept as text");
        assert_eq!(parse_text(ColType::Binary, "\\xzz"), Value::Text("\\xzz".into()));
        assert_eq!(parse_text(ColType::Binary, "abc\\000\\377\\\\ z"), Value::Bytes(vec![b'a', b'b', b'c', 0, 255, b'\\', b' ', b'z']));
        assert_eq!(parse_text(ColType::Binary, ""), Value::Bytes(vec![]));
        assert_eq!(parse_text(ColType::Binary, "\\12"), Value::Text("\\12".into()), "a cut-off escape: kept as text");
        assert_eq!(parse_text(ColType::Binary, "\\400"), Value::Text("\\400".into()), "past a byte");
    }

    #[test]
    fn names_types_like_postgres() {
        assert_eq!(type_name(&Type::INT4, -1), "integer");
        assert_eq!(type_name(&Type::VARCHAR, 259), "character varying(255)");
        assert_eq!(type_name(&Type::NUMERIC, ((12 << 16) | 2) + 4), "numeric(12,2)");
        assert_eq!(type_name(&Type::NUMERIC, -1), "numeric");
        assert_eq!(type_name(&Type::INT4_ARRAY, -1), "integer[]");
        assert_eq!(type_name(&Type::TIMESTAMPTZ, 3), "timestamp(3) with time zone");
        assert_eq!(type_name(&Type::TEXT, -1), "text");
    }
}
