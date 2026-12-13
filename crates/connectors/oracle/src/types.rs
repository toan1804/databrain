//! Column type mapping and value conversion.

use databrain_connector_core::ColType;
use databrain_connector_core::Value;
use databrain_connector_core::value::MICROS_PER_DAY;
use databrain_connector_core::value::days_from_civil;
use oracle::SqlValue;
use oracle::sql_type::OracleType;
use oracle::sql_type::Timestamp;

pub(crate) fn col_type(t: &OracleType) -> ColType {
    match t {
        OracleType::Number(p, s) if *s == 0 && *p > 0 && *p <= 18 => ColType::Int64,
        OracleType::Int64 => ColType::Int64,
        OracleType::UInt64 => ColType::UInt64,
        OracleType::BinaryFloat | OracleType::BinaryDouble | OracleType::Float(_) => ColType::Float64,
        OracleType::Date | OracleType::Timestamp(_) => ColType::Timestamp,
        OracleType::TimestampTZ(_) | OracleType::TimestampLTZ(_) => ColType::TimestampTz,
        OracleType::Raw(_) | OracleType::BLOB | OracleType::LongRaw | OracleType::BFILE => ColType::Binary,
        OracleType::Boolean => ColType::Bool,
        _ => ColType::Utf8,
    }
}

pub(crate) fn db_type(t: &OracleType) -> String {
    match t {
        OracleType::Number(0, -127) => "NUMBER".into(),
        OracleType::Number(p, s) => format!("NUMBER({p},{s})"),
        other => other.to_string(),
    }
}

/// Microseconds since 1970 of the wall-clock time `t` shows (its own zone
/// left out): Oracle's year, month and day as Oracle writes them.
pub(crate) fn ts_micros(t: &Timestamp) -> i64 {
    let days = days_from_civil(t.year() as i64, t.month(), t.day());
    let secs = t.hour() as i64 * 3600 + t.minute() as i64 * 60 + t.second() as i64;
    days * MICROS_PER_DAY + secs * 1_000_000 + (t.nanosecond() / 1000) as i64
}

/// The UTC instant of a `TIMESTAMP WITH TIME ZONE`: its wall time less its offset.
pub(crate) fn tz_micros(t: &Timestamp) -> i64 {
    ts_micros(t) - t.tz_offset() as i64 * 1_000_000
}

/// A fetched value, read as the column's type asks ([`SqlValue`] in the
/// driver; tests give their own). `None`: not readable as that type.
pub(crate) trait Cell {
    fn is_null(&self) -> bool;
    fn int(&self) -> Option<i64>;
    fn uint(&self) -> Option<u64>;
    fn float(&self) -> Option<f64>;
    fn boolean(&self) -> Option<bool>;
    fn bytes(&self) -> Option<Vec<u8>>;
    fn timestamp(&self) -> Option<Timestamp>;
    fn string(&self) -> Option<String>;
    /// The driver's own text of the value, when it isn't a string.
    fn display(&self) -> String;
}

impl Cell for SqlValue<'_> {
    fn is_null(&self) -> bool {
        SqlValue::is_null(self).unwrap_or(true)
    }
    fn int(&self) -> Option<i64> {
        self.get().ok()
    }
    fn uint(&self) -> Option<u64> {
        self.get().ok()
    }
    fn float(&self) -> Option<f64> {
        self.get().ok()
    }
    fn boolean(&self) -> Option<bool> {
        self.get().ok()
    }
    fn bytes(&self) -> Option<Vec<u8>> {
        self.get().ok()
    }
    fn timestamp(&self) -> Option<Timestamp> {
        self.get().ok()
    }
    fn string(&self) -> Option<String> {
        self.get().ok()
    }
    fn display(&self) -> String {
        self.to_string()
    }
}

/// A value of a column of type `t`; one the type can't read (a NUMBER past
/// `i64`, a time out of range) is kept as its text rather than lost.
pub(crate) fn convert(t: ColType, v: &impl Cell) -> Value {
    if v.is_null() {
        return Value::Null;
    }
    let text = || Value::Text(v.string().unwrap_or_else(|| v.display()));
    let typed = match t {
        ColType::Int64 => v.int().map(Value::Int),
        ColType::UInt64 => v.uint().map(Value::UInt),
        ColType::Float64 => v.float().map(Value::Float),
        ColType::Bool => v.boolean().map(Value::Bool),
        ColType::Binary => v.bytes().map(Value::Bytes),
        ColType::Timestamp => v.timestamp().map(|ts| Value::Timestamp(ts_micros(&ts))),
        ColType::TimestampTz => v.timestamp().map(|ts| Value::TimestampTz(tz_micros(&ts))),
        _ => None,
    };
    typed.unwrap_or_else(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_types() {
        assert_eq!(col_type(&OracleType::Number(10, 0)), ColType::Int64);
        assert_eq!(col_type(&OracleType::Number(18, 0)), ColType::Int64);
        // Past 18 digits a NUMBER may not fit in i64: kept as its exact text.
        assert_eq!(col_type(&OracleType::Number(19, 0)), ColType::Utf8);
        assert_eq!(col_type(&OracleType::Number(38, 0)), ColType::Utf8);
        assert_eq!(col_type(&OracleType::Number(0, -127)), ColType::Utf8);
        assert_eq!(col_type(&OracleType::Number(10, 2)), ColType::Utf8);
        assert_eq!(col_type(&OracleType::Int64), ColType::Int64);
        assert_eq!(col_type(&OracleType::UInt64), ColType::UInt64);
        assert_eq!(col_type(&OracleType::Float(126)), ColType::Float64);
        assert_eq!(col_type(&OracleType::BinaryDouble), ColType::Float64);
        assert_eq!(col_type(&OracleType::Date), ColType::Timestamp);
        assert_eq!(col_type(&OracleType::Timestamp(6)), ColType::Timestamp);
        assert_eq!(col_type(&OracleType::TimestampTZ(6)), ColType::TimestampTz);
        assert_eq!(col_type(&OracleType::TimestampLTZ(6)), ColType::TimestampTz);
        for t in [OracleType::Raw(16), OracleType::BLOB, OracleType::LongRaw, OracleType::BFILE] {
            assert_eq!(col_type(&t), ColType::Binary, "{t}");
        }
        assert_eq!(col_type(&OracleType::Boolean), ColType::Bool);
        for t in [OracleType::Varchar2(10), OracleType::CLOB, OracleType::NCLOB, OracleType::Rowid, OracleType::Xml] {
            assert_eq!(col_type(&t), ColType::Utf8, "{t}");
        }
        assert_eq!(db_type(&OracleType::Number(10, 2)), "NUMBER(10,2)");
        assert_eq!(db_type(&OracleType::Number(0, -127)), "NUMBER");
        assert_eq!(db_type(&OracleType::Varchar2(10)), "VARCHAR2(10)");
    }

    /// A fetched value: what each typed read gives (`None`: not readable so).
    #[derive(Default)]
    struct Fake {
        null: bool,
        int: Option<i64>,
        uint: Option<u64>,
        float: Option<f64>,
        boolean: Option<bool>,
        bytes: Option<Vec<u8>>,
        timestamp: Option<Timestamp>,
        string: Option<String>,
        display: String,
    }

    impl Cell for Fake {
        fn is_null(&self) -> bool {
            self.null
        }
        fn int(&self) -> Option<i64> {
            self.int
        }
        fn uint(&self) -> Option<u64> {
            self.uint
        }
        fn float(&self) -> Option<f64> {
            self.float
        }
        fn boolean(&self) -> Option<bool> {
            self.boolean
        }
        fn bytes(&self) -> Option<Vec<u8>> {
            self.bytes.clone()
        }
        fn timestamp(&self) -> Option<Timestamp> {
            self.timestamp
        }
        fn string(&self) -> Option<String> {
            self.string.clone()
        }
        fn display(&self) -> String {
            self.display.clone()
        }
    }

    fn ts(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32, ns: u32) -> Timestamp {
        Timestamp::new(y, mo, d, h, mi, s, ns).unwrap()
    }

    /// Wall-clock times: the epoch, before it (negative, with a fraction:
    /// 23:59:59.25 is a quarter second before midnight, not after), and years
    /// before 1: Oracle's year label is kept as it is (it has no year 0, so
    /// -44 is 44 BC; the label is what Oracle shows and takes back).
    #[test]
    fn wall_times_before_and_after_1970() {
        assert_eq!(ts_micros(&ts(1970, 1, 1, 0, 0, 0, 0)), 0);
        assert_eq!(ts_micros(&ts(1970, 1, 1, 0, 0, 1, 500_000_000)), 1_500_000);
        assert_eq!(ts_micros(&ts(1969, 12, 31, 23, 59, 59, 250_000_000)), -750_000);
        assert_eq!(ts_micros(&ts(1900, 2, 28, 0, 0, 0, 0)), -2_203_977_600_000_000);
        // Nanoseconds past the microsecond are cut, not rounded.
        assert_eq!(ts_micros(&ts(2024, 1, 2, 3, 4, 5, 123_456_789)), 1_704_164_645_123_456);
        // The Go helper's wallMicros gives the same day (its test).
        assert_eq!(ts_micros(&ts(-44, 3, 15, 0, 0, 0, 0)), -735_525 * MICROS_PER_DAY);
        for (y, m, d) in [(-44, 3, 15), (-4712, 1, 1), (1, 1, 1), (9999, 12, 31)] {
            let us = ts_micros(&ts(y, m, d, 12, 0, 0, 0));
            let days = us.div_euclid(MICROS_PER_DAY);
            assert_eq!(databrain_connector_core::value::civil_from_days(days), (y as i64, m, d));
            assert_eq!(us.rem_euclid(MICROS_PER_DAY), 12 * 3_600_000_000);
        }
    }

    /// A zoned time is its UTC instant: the offset is taken off (east of
    /// UTC earlier, west later), minutes of the offset too.
    #[test]
    fn zoned_times_lose_their_offset() {
        let wall = ts(2024, 1, 2, 3, 4, 5, 0);
        let utc = ts_micros(&wall);
        assert_eq!(tz_micros(&wall), utc, "no offset");
        assert_eq!(tz_micros(&wall.and_tz_hm_offset(2, 0).unwrap()), utc - 2 * 3_600_000_000);
        assert_eq!(tz_micros(&wall.and_tz_hm_offset(-5, -30).unwrap()), utc + 5 * 3_600_000_000 + 30 * 60_000_000);
        assert_eq!(tz_micros(&wall.and_tz_hm_offset(5, 45).unwrap()), utc - (5 * 60 + 45) * 60_000_000);
        // Across midnight and before 1970.
        let early = ts(1969, 12, 31, 23, 30, 0, 0).and_tz_hm_offset(-1, 0).unwrap();
        assert_eq!(tz_micros(&early), 30 * 60_000_000);
        let v = convert(ColType::TimestampTz, &Fake { timestamp: Some(early), ..Default::default() });
        assert_eq!(v, Value::TimestampTz(30 * 60_000_000));
        let v = convert(ColType::Timestamp, &Fake { timestamp: Some(early), ..Default::default() });
        assert_eq!(v, Value::Timestamp(-30 * 60_000_000), "a plain TIMESTAMP keeps its wall time");
    }

    #[test]
    fn converts_each_type_and_keeps_what_it_cant_read_as_text() {
        assert_eq!(convert(ColType::Int64, &Fake { null: true, int: Some(1), ..Default::default() }), Value::Null);
        assert_eq!(convert(ColType::Utf8, &Fake { null: true, ..Default::default() }), Value::Null);
        assert_eq!(convert(ColType::Int64, &Fake { int: Some(-42), ..Default::default() }), Value::Int(-42));
        assert_eq!(convert(ColType::UInt64, &Fake { uint: Some(u64::MAX), ..Default::default() }), Value::UInt(u64::MAX));
        assert_eq!(convert(ColType::Float64, &Fake { float: Some(2.5), ..Default::default() }), Value::Float(2.5));
        // BOOLEAN (23ai).
        assert_eq!(convert(ColType::Bool, &Fake { boolean: Some(true), ..Default::default() }), Value::Bool(true));
        assert_eq!(convert(ColType::Bool, &Fake { boolean: Some(false), ..Default::default() }), Value::Bool(false));
        // RAW / BLOB bytes, empty ones too.
        assert_eq!(convert(ColType::Binary, &Fake { bytes: Some(vec![0xff, 0, 0x41]), ..Default::default() }), Value::Bytes(vec![0xff, 0, 0x41]));
        assert_eq!(convert(ColType::Binary, &Fake { bytes: Some(vec![]), ..Default::default() }), Value::Bytes(vec![]));
        // A NUMBER(18) value past i64 (only by a bad declared size) or a
        // value the type can't read: its text, never lost or zeroed.
        let big = "123456789012345678901234567890";
        assert_eq!(convert(ColType::Int64, &Fake { string: Some(big.into()), ..Default::default() }), Value::Text(big.into()));
        assert_eq!(convert(ColType::Utf8, &Fake { int: Some(1), string: Some(big.into()), ..Default::default() }), Value::Text(big.into()));
        assert_eq!(convert(ColType::Bool, &Fake { string: Some("1".into()), ..Default::default() }), Value::Text("1".into()));
        assert_eq!(
            convert(ColType::Timestamp, &Fake { display: "garbled".into(), ..Default::default() }),
            Value::Text("garbled".into()),
            "no string: the driver's text"
        );
        assert_eq!(
            convert(ColType::Binary, &Fake { string: Some("BFILENAME('D', 'f')".into()), ..Default::default() }),
            Value::Text("BFILENAME('D', 'f')".into())
        );
    }
}
