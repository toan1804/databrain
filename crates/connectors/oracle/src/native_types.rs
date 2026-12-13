//! The thin driver's (`oracledb`) column types and values: the same Arrow
//! types as the Instant Client driver ([`crate::types`]), and every other
//! value as text.

use databrain_connector_core::ColType;
use databrain_connector_core::Value;
use databrain_connector_core::value::Column;
use databrain_connector_core::value::MICROS_PER_DAY;
use databrain_connector_core::value::days_from_civil;
use oracledb::DbValue;
use oracledb::Metadata;
use oracledb::OracleIntervalDS;
use oracledb::OracleIntervalYM;
use oracledb::OracleTimestamp;
use oracledb::VectorData;
use std::fmt::Write;

/// The Arrow type of a column of `type_name` (`DB_TYPE_…`, as described:
/// a CLOB fetched as LONG is a CLOB) with `precision` and `scale`. As the
/// Instant Client driver: exact NUMBERs that may not fit in `i64` stay
/// text, FLOAT(p) is a double.
pub(crate) fn col_type(type_name: &str, precision: u8, scale: i8) -> ColType {
    match type_name {
        "DB_TYPE_NUMBER" if scale == 0 && precision > 0 && precision <= 18 => ColType::Int64,
        "DB_TYPE_NUMBER" if scale == -127 && precision > 0 => ColType::Float64,
        "DB_TYPE_BINARY_INTEGER" => ColType::Int64,
        "DB_TYPE_BINARY_FLOAT" | "DB_TYPE_BINARY_DOUBLE" => ColType::Float64,
        "DB_TYPE_DATE" | "DB_TYPE_TIMESTAMP" => ColType::Timestamp,
        "DB_TYPE_TIMESTAMP_TZ" | "DB_TYPE_TIMESTAMP_LTZ" => ColType::TimestampTz,
        "DB_TYPE_RAW" | "DB_TYPE_LONG_RAW" | "DB_TYPE_BLOB" => ColType::Binary,
        "DB_TYPE_BOOLEAN" => ColType::Bool,
        _ => ColType::Utf8,
    }
}

/// The type shown for a column, as the other drivers name it: `NUMBER(p,s)`,
/// `VARCHAR2(n)`, `CLOB` for a CLOB read inline.
pub(crate) fn db_type_label(type_name: &str, data_type: String, precision: u8, scale: i8) -> String {
    match type_name {
        "DB_TYPE_NUMBER" if precision == 0 => "NUMBER".into(),
        "DB_TYPE_NUMBER" if scale == -127 => format!("FLOAT({precision})"),
        "DB_TYPE_NUMBER" => format!("NUMBER({precision},{scale})"),
        "DB_TYPE_CLOB" | "DB_TYPE_NCLOB" | "DB_TYPE_BLOB" | "DB_TYPE_BFILE" | "DB_TYPE_XMLTYPE" | "DB_TYPE_JSON" => {
            type_name.trim_start_matches("DB_TYPE_").to_string()
        }
        _ => data_type,
    }
}

/// A result column.
pub(crate) fn column(m: &Metadata) -> Column {
    let t = m.described_db_type().name();
    Column::new(m.name(), col_type(t, m.precision(), m.scale()), db_type_label(t, m.data_type(), m.precision(), m.scale()))
}

/// Microseconds since 1970 of the wall-clock time `t` shows (a zone's
/// value comes in UTC: its instant).
pub(crate) fn micros(t: &OracleTimestamp) -> i64 {
    let days = days_from_civil(t.year() as i64, t.month() as u32, t.day() as u32);
    let secs = t.hour() as i64 * 3600 + t.minute() as i64 * 60 + t.second() as i64;
    days * MICROS_PER_DAY + secs * 1_000_000 + (t.nanoseconds() / 1000) as i64
}

/// A value of a column of type `t`; one the type can't hold (a NUMBER past
/// `i64`) is kept as its text rather than lost.
pub(crate) fn value(t: ColType, v: Option<DbValue>) -> Value {
    let Some(v) = v else { return Value::Null };
    match (t, v) {
        (ColType::Int64, DbValue::Number(n)) => {
            let s = n.to_string();
            s.parse().map(Value::Int).unwrap_or(Value::Text(s))
        }
        (ColType::Float64, DbValue::BinaryDouble(f)) => Value::Float(f),
        (ColType::Float64, DbValue::BinaryFloat(f)) => Value::Float(f as f64),
        (ColType::Float64, DbValue::Number(n)) => {
            let s = n.to_string();
            s.parse().map(Value::Float).unwrap_or(Value::Text(s))
        }
        (ColType::Timestamp, DbValue::Timestamp(ts)) => Value::Timestamp(micros(&ts)),
        (ColType::TimestampTz, DbValue::Timestamp(ts)) => Value::TimestampTz(micros(&ts)),
        (ColType::Binary, DbValue::Bytes(b)) => Value::Bytes(b),
        (ColType::Bool, DbValue::Boolean(b)) => Value::Bool(b),
        (_, v) => Value::Text(render(v)),
    }
}

/// A value as text, for catalog queries (dates as `YYYY-MM-DD HH24:MI:SS`).
pub(crate) fn text(v: Option<DbValue>) -> Option<String> {
    Some(match v? {
        DbValue::String(s) => s,
        DbValue::Timestamp(t) => {
            format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.year(), t.month(), t.day(), t.hour(), t.minute(), t.second())
        }
        v => render(v),
    })
}

/// A value as text: a string as it is, a number in full, binary as hex,
/// an object as its constructor (`MDSYS.SDO_POINT_TYPE(1, 2, NULL)`), JSON
/// as JSON text.
pub(crate) fn render(v: DbValue) -> String {
    let mut out = String::new();
    write_value(&mut out, v, false);
    out
}

/// `quoted`: strings as SQL literals (inside an object's constructor).
fn write_value(out: &mut String, v: DbValue, quoted: bool) {
    match v {
        DbValue::String(s) if quoted => {
            out.push('\'');
            out.push_str(&s.replace('\'', "''"));
            out.push('\'');
        }
        DbValue::String(s) => out.push_str(&s),
        DbValue::Number(n) => {
            let _ = write!(out, "{n}");
        }
        DbValue::BinaryDouble(f) => {
            let _ = write!(out, "{f}");
        }
        DbValue::BinaryFloat(f) => {
            let _ = write!(out, "{f}");
        }
        DbValue::Boolean(b) => out.push_str(if b { "TRUE" } else { "FALSE" }),
        DbValue::Bytes(b) => write_hex(out, &b),
        DbValue::Timestamp(t) => write_timestamp(out, &t),
        DbValue::IntervalDS(i) => write_interval_ds(out, &i),
        DbValue::IntervalYM(i) => write_interval_ym(out, &i),
        DbValue::Rowid(r) => {
            let _ = write!(out, "{r}");
        }
        DbValue::Json(j) => write_json(out, &j),
        DbValue::Vector(v) => write_vector(out, &v),
        DbValue::DbObject(mut o) => {
            let t = o.object_type().clone();
            out.push_str(&t.fqn());
            out.push('(');
            for i in 0..t.attributes().len() {
                if i > 0 {
                    out.push_str(", ");
                }
                match o.take_value(i) {
                    Ok(Some(v)) => write_value(out, v, true),
                    _ => out.push_str("NULL"),
                }
            }
            out.push(')');
        }
        DbValue::DbCollection(c) => {
            out.push_str(&c.object_type().fqn());
            out.push('(');
            for (i, v) in c.into_values().into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                match v {
                    Some(v) => write_value(out, v, true),
                    None => out.push_str("NULL"),
                }
            }
            out.push(')');
        }
        DbValue::Lob(l) => match l.bfile_name() {
            Some((dir, file)) => {
                let _ = write!(out, "BFILENAME('{}', '{}')", dir.replace('\'', "''"), file.replace('\'', "''"));
            }
            None => out.push_str("(LOB)"),
        },
        DbValue::Cursor(_) => out.push_str("(CURSOR)"),
        DbValue::Array(_) => out.push_str("(ARRAY)"),
    }
}

fn write_hex(out: &mut String, b: &[u8]) {
    for x in b {
        let _ = write!(out, "{x:02x}");
    }
}

fn write_timestamp(out: &mut String, t: &OracleTimestamp) {
    let _ = write!(out, "{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.year(), t.month(), t.day(), t.hour(), t.minute(), t.second());
    if t.nanoseconds() != 0 {
        let f = format!("{:09}", t.nanoseconds());
        out.push('.');
        out.push_str(f.trim_end_matches('0'));
    }
    if t.is_utc() {
        out.push_str(" UTC");
    }
}

/// As Oracle writes it: `+12 03:04:05.123456`.
fn write_interval_ds(out: &mut String, i: &OracleIntervalDS) {
    let negative = i.days() < 0 || i.hours() < 0 || i.minutes() < 0 || i.seconds() < 0 || i.nanoseconds() < 0;
    let _ = write!(
        out,
        "{}{} {:02}:{:02}:{:02}",
        if negative { '-' } else { '+' },
        i.days().unsigned_abs(),
        i.hours().unsigned_abs(),
        i.minutes().unsigned_abs(),
        i.seconds().unsigned_abs()
    );
    if i.nanoseconds() != 0 {
        let f = format!("{:09}", i.nanoseconds().unsigned_abs());
        out.push('.');
        out.push_str(f.trim_end_matches('0'));
    }
}

/// As Oracle writes it: `+05-07`.
fn write_interval_ym(out: &mut String, i: &OracleIntervalYM) {
    let negative = i.years() < 0 || i.months() < 0;
    let _ = write!(out, "{}{:02}-{:02}", if negative { '-' } else { '+' }, i.years().unsigned_abs(), i.months().unsigned_abs());
}

fn write_vector_data(out: &mut String, d: &VectorData) {
    out.push('[');
    let mut sep = "";
    let mut item = |out: &mut String, x: &dyn std::fmt::Display| {
        out.push_str(sep);
        let _ = write!(out, "{x}");
        sep = ",";
    };
    match d {
        VectorData::Float32(v) => v.iter().for_each(|x| item(out, x)),
        VectorData::Float64(v) => v.iter().for_each(|x| item(out, x)),
        VectorData::Int8(v) => v.iter().for_each(|x| item(out, x)),
        VectorData::Binary(v) => v.iter().for_each(|x| item(out, x)),
    }
    out.push(']');
}

/// As `FROM_VECTOR` writes it: dense `[1.5,2]`, sparse `[dims,[indices],[values]]`.
fn write_vector(out: &mut String, v: &oracledb::Vector) {
    match v {
        oracledb::Vector::Dense(d) => write_vector_data(out, d),
        oracledb::Vector::Sparse(s) => {
            let _ = write!(out, "[{},[", s.num_dimensions());
            for (i, x) in s.indices().iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{x}");
            }
            out.push_str("],");
            write_vector_data(out, s.values());
            out.push(']');
        }
    }
}

fn write_json_string(out: &mut String, s: &str) {
    out.push_str(&serde_json::Value::String(s.to_string()).to_string());
}

fn write_json(out: &mut String, j: &oracledb::JsonValue) {
    use oracledb::JsonValue as J;
    match j {
        J::Null => out.push_str("null"),
        J::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Number(n) => {
            let _ = write!(out, "{n}");
        }
        J::BinaryDouble(f) => {
            let _ = write!(out, "{f}");
        }
        J::BinaryFloat(f) => {
            let _ = write!(out, "{f}");
        }
        J::String(s) => write_json_string(out, s),
        J::Timestamp(t) => {
            let mut s = String::new();
            let _ = write!(s, "{t}");
            write_json_string(out, &s);
        }
        J::IntervalDS(i) => {
            let mut s = String::new();
            write_interval_ds(&mut s, i);
            write_json_string(out, &s);
        }
        J::IntervalYM(i) => {
            let mut s = String::new();
            write_interval_ym(&mut s, i);
            write_json_string(out, &s);
        }
        J::Raw(b) | J::JsonId(b) => {
            let mut s = String::new();
            write_hex(&mut s, b);
            write_json_string(out, &s);
        }
        J::Vector(v) => write_vector(out, v),
        J::JsonArray(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(out, x);
            }
            out.push(']');
        }
        J::JsonObject(m) => {
            out.push('{');
            for (i, (k, v)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_string(out, k);
                out.push(':');
                write_json(out, v);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oracledb::JsonValue;
    use oracledb::OracleNumber;

    fn num(s: &str) -> DbValue {
        DbValue::Number(s.parse::<OracleNumber>().unwrap())
    }

    /// The same Arrow types as the Instant Client driver (`types::col_type`).
    #[test]
    fn maps_types() {
        assert_eq!(col_type("DB_TYPE_NUMBER", 10, 0), ColType::Int64);
        assert_eq!(col_type("DB_TYPE_NUMBER", 18, 0), ColType::Int64);
        // Past 18 digits a NUMBER may not fit in i64: kept as its exact text.
        assert_eq!(col_type("DB_TYPE_NUMBER", 19, 0), ColType::Utf8);
        assert_eq!(col_type("DB_TYPE_NUMBER", 0, -127), ColType::Utf8, "NUMBER without precision");
        assert_eq!(col_type("DB_TYPE_NUMBER", 10, 2), ColType::Utf8);
        assert_eq!(col_type("DB_TYPE_NUMBER", 126, -127), ColType::Float64, "FLOAT(126)");
        assert_eq!(col_type("DB_TYPE_BINARY_INTEGER", 0, 0), ColType::Int64);
        assert_eq!(col_type("DB_TYPE_BINARY_DOUBLE", 0, 0), ColType::Float64);
        assert_eq!(col_type("DB_TYPE_BINARY_FLOAT", 0, 0), ColType::Float64);
        assert_eq!(col_type("DB_TYPE_DATE", 0, 0), ColType::Timestamp);
        assert_eq!(col_type("DB_TYPE_TIMESTAMP", 0, 6), ColType::Timestamp);
        assert_eq!(col_type("DB_TYPE_TIMESTAMP_TZ", 0, 6), ColType::TimestampTz);
        assert_eq!(col_type("DB_TYPE_TIMESTAMP_LTZ", 0, 6), ColType::TimestampTz);
        for t in ["DB_TYPE_RAW", "DB_TYPE_LONG_RAW", "DB_TYPE_BLOB"] {
            assert_eq!(col_type(t, 0, 0), ColType::Binary, "{t}");
        }
        assert_eq!(col_type("DB_TYPE_BOOLEAN", 0, 0), ColType::Bool);
        for t in ["DB_TYPE_VARCHAR", "DB_TYPE_CLOB", "DB_TYPE_NCLOB", "DB_TYPE_ROWID", "DB_TYPE_JSON", "DB_TYPE_OBJECT", "DB_TYPE_BFILE", "DB_TYPE_VECTOR"] {
            assert_eq!(col_type(t, 0, 0), ColType::Utf8, "{t}");
        }
        assert_eq!(db_type_label("DB_TYPE_NUMBER", "NUMBER(10,2)".into(), 10, 2), "NUMBER(10,2)");
        assert_eq!(db_type_label("DB_TYPE_NUMBER", "NUMBER(10)".into(), 10, 0), "NUMBER(10,0)", "as the other drivers write it");
        assert_eq!(db_type_label("DB_TYPE_NUMBER", "NUMBER".into(), 0, -127), "NUMBER");
        assert_eq!(db_type_label("DB_TYPE_NUMBER", "FLOAT(126)".into(), 126, -127), "FLOAT(126)");
        assert_eq!(db_type_label("DB_TYPE_CLOB", "LONG".into(), 0, 0), "CLOB", "a CLOB read inline");
        assert_eq!(db_type_label("DB_TYPE_VARCHAR", "VARCHAR2(40)".into(), 0, 0), "VARCHAR2(40)");
    }

    /// Values go in as their column's type; what the type can't hold is
    /// kept as text, never lost.
    #[test]
    fn converts_values() {
        assert_eq!(value(ColType::Int64, Some(num("42"))), Value::Int(42));
        assert_eq!(value(ColType::Int64, Some(num("123456789012345678901"))), Value::Text("123456789012345678901".into()));
        assert_eq!(value(ColType::Utf8, Some(num("12345678901234567890.125"))), Value::Text("12345678901234567890.125".into()));
        assert_eq!(value(ColType::Utf8, Some(num("0.5"))), Value::Text("0.5".into()));
        assert_eq!(value(ColType::Utf8, Some(num("-1.5"))), Value::Text("-1.5".into()));
        assert_eq!(value(ColType::Float64, Some(DbValue::BinaryDouble(2.5))), Value::Float(2.5));
        assert_eq!(value(ColType::Float64, Some(num("0.25"))), Value::Float(0.25));
        assert_eq!(value(ColType::Bool, Some(DbValue::Boolean(true))), Value::Bool(true));
        assert_eq!(value(ColType::Binary, Some(DbValue::Bytes(vec![0xff, 0]))), Value::Bytes(vec![0xff, 0]));
        assert_eq!(value(ColType::Utf8, None), Value::Null);
        let ts = OracleTimestamp::new_timestamp(1969, 12, 31, 23, 59, 59, 250_000_000);
        assert_eq!(value(ColType::Timestamp, Some(DbValue::Timestamp(ts))), Value::Timestamp(-750_000));
        // Before year 1 (Oracle's -44 is 44 BC): the proleptic calendar's day.
        let bc = OracleTimestamp::new_date(-44, 3, 15);
        assert_eq!(value(ColType::Timestamp, Some(DbValue::Timestamp(bc))), Value::Timestamp(days_from_civil(-44, 3, 15) * MICROS_PER_DAY));
        // A zone's value comes in UTC: its instant.
        let utc = OracleTimestamp::new_utc_timestamp(2024, 1, 2, 1, 4, 5, 123_456_000);
        let Value::TimestampTz(us) = value(ColType::TimestampTz, Some(DbValue::Timestamp(utc))) else { panic!() };
        assert_eq!(us, (days_from_civil(2024, 1, 2) * 86_400 + 3_845) * 1_000_000 + 123_456);
        // Text in a column of another type: as text.
        assert_eq!(value(ColType::Int64, Some(DbValue::String("x".into()))), Value::Text("x".into()));
    }

    /// Values without an Arrow type of their own, as text.
    #[test]
    fn renders_other_values() {
        assert_eq!(render(DbValue::IntervalDS(OracleIntervalDS::new(12, 3, 4, 5, 123_456_000))), "+12 03:04:05.123456");
        assert_eq!(render(DbValue::IntervalDS(OracleIntervalDS::new(-1, -2, 0, 0, 0))), "-1 02:00:00");
        assert_eq!(render(DbValue::IntervalYM(OracleIntervalYM::new(5, 7))), "+05-07");
        assert_eq!(render(DbValue::Bytes(vec![0xab, 0x01])), "ab01");
        assert_eq!(render(DbValue::Vector(oracledb::Vector::Dense(VectorData::Float32(vec![1.5, 2.0, -3.0])))), "[1.5,2,-3]");
        let j = JsonValue::JsonObject(vec![
            ("z".into(), JsonValue::Number("1".parse().unwrap())),
            ("a".into(), JsonValue::JsonArray(vec![JsonValue::Boolean(true), JsonValue::Null, JsonValue::String("q\"x".into())])),
        ]);
        assert_eq!(render(DbValue::Json(j)), r#"{"z":1,"a":[true,null,"q\"x"]}"#, "members in the value's order");
        assert_eq!(text(Some(DbValue::Timestamp(OracleTimestamp::new_timestamp(2024, 5, 6, 7, 8, 9, 0)))).as_deref(), Some("2024-05-06 07:08:09"));
        assert_eq!(text(Some(num("15"))).as_deref(), Some("15"));
        assert_eq!(text(None), None);
    }
}
