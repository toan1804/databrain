//! Column type mapping and value conversion.

use databrain_connector_core::ColType;
use databrain_connector_core::Value;
use databrain_connector_core::value::parse_date;
use databrain_connector_core::value::parse_datetime;
use mysql_async::consts::ColumnFlags;
use mysql_async::consts::ColumnType;

/// Character set id MySQL uses for binary strings.
pub(crate) const BINARY_CHARSET: u16 = 63;

pub(crate) fn col_type(c: &mysql_async::Column) -> ColType {
    let unsigned = c.flags().contains(ColumnFlags::UNSIGNED_FLAG);
    let binary = c.character_set() == BINARY_CHARSET;
    use ColumnType::*;
    match c.column_type() {
        MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_INT24 | MYSQL_TYPE_YEAR => ColType::Int64,
        MYSQL_TYPE_LONGLONG if unsigned => ColType::UInt64,
        MYSQL_TYPE_LONGLONG => ColType::Int64,
        MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => ColType::Float64,
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => ColType::Date,
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_DATETIME2 | MYSQL_TYPE_TIMESTAMP2 => ColType::Timestamp,
        MYSQL_TYPE_BIT => ColType::Binary,
        MYSQL_TYPE_TINY_BLOB
        | MYSQL_TYPE_MEDIUM_BLOB
        | MYSQL_TYPE_LONG_BLOB
        | MYSQL_TYPE_BLOB
        | MYSQL_TYPE_VAR_STRING
        | MYSQL_TYPE_STRING
        | MYSQL_TYPE_VARCHAR
        | MYSQL_TYPE_GEOMETRY
            if binary =>
        {
            ColType::Binary
        }
        // DECIMAL stays text to keep exact precision; TIME can exceed 24h.
        _ => ColType::Utf8,
    }
}

/// The type as MySQL writes it (`varchar(255)`, `decimal(12,2)`,
/// `int unsigned`), from the result's column definition.
pub(crate) fn type_name(c: &mysql_async::Column) -> String {
    let binary = c.character_set() == BINARY_CHARSET;
    // Lengths are in bytes; utf8mb4 = 4 per character, utf8mb3 = 3.
    let per_char = match c.character_set() {
        45 | 46 | 224..=247 | 255 => 4,
        33 | 83 | 192..=215 => 3,
        _ => 1,
    };
    sql_type_name(c.column_type(), c.column_length(), c.decimals(), c.flags().contains(ColumnFlags::UNSIGNED_FLAG), binary, per_char)
}

pub(crate) fn sql_type_name(t: ColumnType, len: u32, decimals: u8, unsigned: bool, binary: bool, per_char: u32) -> String {
    use ColumnType::*;
    let chars = len / per_char.max(1);
    let fsp = if decimals > 0 && decimals <= 6 { format!("({decimals})") } else { String::new() };
    let name = match t {
        MYSQL_TYPE_TINY => "tinyint".to_string(),
        MYSQL_TYPE_SHORT => "smallint".into(),
        MYSQL_TYPE_INT24 => "mediumint".into(),
        MYSQL_TYPE_LONG => "int".into(),
        MYSQL_TYPE_LONGLONG => "bigint".into(),
        MYSQL_TYPE_FLOAT => "float".into(),
        MYSQL_TYPE_DOUBLE => "double".into(),
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => {
            // Display length counts the sign and the point.
            let p = len.saturating_sub(u32::from(decimals > 0) + u32::from(!unsigned));
            format!("decimal({p},{decimals})")
        }
        MYSQL_TYPE_YEAR => "year".into(),
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "date".into(),
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => format!("time{fsp}"),
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => format!("datetime{fsp}"),
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => format!("timestamp{fsp}"),
        MYSQL_TYPE_BIT => format!("bit({len})"),
        MYSQL_TYPE_JSON => "json".into(),
        MYSQL_TYPE_ENUM => "enum".into(),
        MYSQL_TYPE_SET => "set".into(),
        MYSQL_TYPE_GEOMETRY => "geometry".into(),
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING if binary => format!("varbinary({len})"),
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING => format!("varchar({chars})"),
        MYSQL_TYPE_STRING if binary => format!("binary({len})"),
        MYSQL_TYPE_STRING => format!("char({chars})"),
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB => {
            // The protocol says "blob" for all; the length (in characters for text) tells which.
            let size = match if binary { len } else { chars } {
                0..=255 => "tiny",
                256..=65_535 => "",
                65_536..=16_777_215 => "medium",
                _ => "long",
            };
            format!("{size}{}", if binary { "blob" } else { "text" })
        }
        other => format!("{other:?}").trim_start_matches("MYSQL_TYPE_").to_ascii_lowercase(),
    };
    let int = matches!(
        t,
        MYSQL_TYPE_TINY
            | MYSQL_TYPE_SHORT
            | MYSQL_TYPE_INT24
            | MYSQL_TYPE_LONG
            | MYSQL_TYPE_LONGLONG
            | MYSQL_TYPE_FLOAT
            | MYSQL_TYPE_DOUBLE
            | MYSQL_TYPE_DECIMAL
            | MYSQL_TYPE_NEWDECIMAL
    );
    if unsigned && int { format!("{name} unsigned") } else { name }
}

/// A value of a column of type `t`. Text-protocol values come as bytes;
/// the binary protocol's dates and times (prepared statements) are read as
/// the text the server would have sent for them, so both give the same
/// value: a DATETIME is a timestamp (not quoted text), a zero date stays
/// `0000-00-00`, a TIME (negative, or past 24 hours) its `[-]HHH:MM:SS`.
pub(crate) fn convert(t: ColType, v: mysql_async::Value) -> Value {
    use mysql_async::Value as M;
    match v {
        M::NULL => Value::Null,
        M::Int(i) => Value::Int(i),
        M::UInt(u) => Value::UInt(u),
        M::Float(f) => Value::Float(f as f64),
        M::Double(f) => Value::Float(f),
        M::Bytes(b) => match t {
            ColType::Binary => Value::Bytes(b),
            _ => {
                let s = String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                text_value(t, s)
            }
        },
        M::Date(y, mo, d, h, mi, s, us) => {
            let mut text = format!("{y:04}-{mo:02}-{d:02}");
            if t != ColType::Date || (h, mi, s, us) != (0, 0, 0, 0) {
                text.push_str(&format!(" {h:02}:{mi:02}:{s:02}"));
            }
            if us > 0 {
                text.push_str(&format!(".{us:06}"));
            }
            text_value(t, text)
        }
        M::Time(neg, days, h, mi, s, us) => {
            let hours = u64::from(days) * 24 + u64::from(h);
            let mut text = format!("{}{hours:02}:{mi:02}:{s:02}", if neg { "-" } else { "" });
            if us > 0 {
                text.push_str(&format!(".{us:06}"));
            }
            Value::Text(text)
        }
    }
}

/// Text a column of type `t` holds: a date or time when it reads as one.
fn text_value(t: ColType, s: String) -> Value {
    match t {
        ColType::Date => parse_date(&s).map(Value::Date).unwrap_or(Value::Text(s)),
        ColType::Timestamp => parse_datetime(&s).map(Value::Timestamp).unwrap_or(Value::Text(s)),
        _ => Value::Text(s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_text_values() {
        assert_eq!(convert(ColType::Date, mysql_async::Value::Bytes(b"2024-01-02".to_vec())), Value::Date(parse_date("2024-01-02").unwrap()));
        assert_eq!(convert(ColType::Date, mysql_async::Value::Bytes(b"0000-00-00".to_vec())), Value::Text("0000-00-00".into()));
        assert_eq!(convert(ColType::Utf8, mysql_async::Value::Bytes(b"12.50".to_vec())), Value::Text("12.50".into()));
    }

    use mysql_async::Value as M;

    /// Prepared statements' dates and times (binary protocol) give what the
    /// same value gives as text: a DATETIME / TIMESTAMP column a timestamp
    /// (it was quoted text), a DATE a date, zero dates their text.
    #[test]
    fn binary_dates_are_the_values_their_text_is() {
        let bytes = |s: &str| M::Bytes(s.as_bytes().to_vec());
        for (t, bin, text) in [
            (ColType::Timestamp, M::Date(2024, 1, 2, 3, 4, 5, 0), "2024-01-02 03:04:05"),
            (ColType::Timestamp, M::Date(2024, 1, 2, 3, 4, 5, 120), "2024-01-02 03:04:05.000120"),
            (ColType::Timestamp, M::Date(1969, 12, 31, 23, 59, 59, 500_000), "1969-12-31 23:59:59.500000"),
            (ColType::Timestamp, M::Date(2024, 1, 2, 0, 0, 0, 0), "2024-01-02 00:00:00"),
            (ColType::Timestamp, M::Date(0, 0, 0, 0, 0, 0, 0), "0000-00-00 00:00:00"),
            (ColType::Date, M::Date(2024, 2, 29, 0, 0, 0, 0), "2024-02-29"),
            (ColType::Date, M::Date(0, 0, 0, 0, 0, 0, 0), "0000-00-00"),
        ] {
            assert_eq!(convert(t, bin.clone()), convert(t, bytes(text)), "{bin:?}");
        }
        assert_eq!(convert(ColType::Timestamp, M::Date(2024, 1, 2, 3, 4, 5, 0)), Value::Timestamp(1_704_164_645_000_000));
        assert_eq!(convert(ColType::Timestamp, M::Date(1969, 12, 31, 23, 59, 59, 500_000)), Value::Timestamp(-500_000));
        assert_eq!(convert(ColType::Date, M::Date(1970, 1, 2, 0, 0, 0, 0)), Value::Date(1));
        assert_eq!(convert(ColType::Timestamp, M::Date(0, 0, 0, 0, 0, 0, 0)), Value::Text("0000-00-00 00:00:00".into()));
        assert_eq!(convert(ColType::Date, M::Date(0, 0, 0, 0, 0, 0, 0)), Value::Text("0000-00-00".into()));
    }

    /// TIME is text (it may be negative or past 24 hours), as MySQL writes
    /// it, from either protocol.
    #[test]
    fn times_keep_their_sign_and_hours() {
        for (bin, text) in [
            (M::Time(false, 0, 10, 20, 30, 0), "10:20:30"),
            (M::Time(true, 34, 22, 59, 59, 0), "-838:59:59"),
            (M::Time(false, 4, 4, 0, 0, 0), "100:00:00"),
            (M::Time(true, 0, 0, 0, 1, 500_000), "-00:00:01.500000"),
            (M::Time(false, 0, 0, 0, 0, 0), "00:00:00"),
        ] {
            assert_eq!(convert(ColType::Utf8, bin), Value::Text(text.into()));
            assert_eq!(convert(ColType::Utf8, M::Bytes(text.as_bytes().to_vec())), Value::Text(text.into()));
        }
    }

    /// BIT and binary strings stay bytes; text that isn't UTF-8 is kept
    /// (replacement characters), never dropped; unsigned values past i64.
    #[test]
    fn bits_bytes_invalid_text_and_unsigned() {
        assert_eq!(convert(ColType::Binary, M::Bytes(vec![0b101])), Value::Bytes(vec![5]));
        assert_eq!(convert(ColType::Binary, M::Bytes(vec![0xff, 0x00, 0xfe])), Value::Bytes(vec![0xff, 0, 0xfe]));
        assert_eq!(convert(ColType::Utf8, M::Bytes(b"caf\xe9 ok".to_vec())), Value::Text("caf\u{fffd} ok".into()));
        assert_eq!(convert(ColType::Date, M::Bytes(b"20\xff4-01-02".to_vec())), Value::Text("20\u{fffd}4-01-02".into()));
        assert_eq!(convert(ColType::Utf8, M::Bytes("ünï 😀".as_bytes().to_vec())), Value::Text("ünï 😀".into()));
        assert_eq!(convert(ColType::UInt64, M::UInt(u64::MAX)), Value::UInt(u64::MAX));
        assert_eq!(convert(ColType::Int64, M::Int(i64::MIN)), Value::Int(i64::MIN));
        assert_eq!(convert(ColType::Float64, M::Float(1.5)), Value::Float(1.5));
        assert_eq!(convert(ColType::Float64, M::Double(-0.25)), Value::Float(-0.25));
        assert_eq!(convert(ColType::Timestamp, M::NULL), Value::Null);
    }
}

#[cfg(test)]
mod type_name_tests {
    use super::*;
    use ColumnType::*;
    #[test]
    fn names_types_like_mysql() {
        assert_eq!(sql_type_name(MYSQL_TYPE_VAR_STRING, 1020, 0, false, false, 4), "varchar(255)");
        assert_eq!(sql_type_name(MYSQL_TYPE_NEWDECIMAL, 14, 2, false, false, 1), "decimal(12,2)");
        assert_eq!(sql_type_name(MYSQL_TYPE_NEWDECIMAL, 12, 2, true, false, 1), "decimal(11,2) unsigned");
        assert_eq!(sql_type_name(MYSQL_TYPE_LONGLONG, 20, 0, true, false, 1), "bigint unsigned");
        assert_eq!(sql_type_name(MYSQL_TYPE_DATETIME, 26, 6, false, false, 1), "datetime(6)");
        assert_eq!(sql_type_name(MYSQL_TYPE_BLOB, 262_140, 0, false, false, 4), "text");
        assert_eq!(sql_type_name(MYSQL_TYPE_BLOB, 4_294_967_295, 0, false, true, 1), "longblob");
        assert_eq!(sql_type_name(MYSQL_TYPE_STRING, 16, 0, false, true, 1), "binary(16)");
    }
}
