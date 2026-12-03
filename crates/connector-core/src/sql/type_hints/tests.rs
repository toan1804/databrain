use super::*;
use ConnectorKind::*;

fn cols(list: &[(&str, &str)]) -> Vec<TypedColumn> {
    list.iter().map(|(n, t)| TypedColumn { name: n.to_string(), data_type: t.to_string() }).collect()
}

/// Tables of the tests: `orders` and `scott.docs` (Oracle-style names).
fn tables() -> HashMap<String, Vec<TypedColumn>> {
    let mut m = HashMap::new();
    let orders = cols(&[("RECID", "VARCHAR2(20)"), ("AMOUNT", "NUMBER(10,2)"), ("CREATED", "DATE"), ("AT", "TIMESTAMP(6)"), ("CODE", "CHAR(3)")]);
    m.insert("orders".to_string(), orders.clone());
    m.insert("scott.orders".to_string(), orders);
    let docs = cols(&[("ID", "NUMBER"), ("DOC", "XMLTYPE"), ("BODY", "CLOB"), ("SHAPE", "SDO_GEOMETRY"), ("Mixed", "VARCHAR2(10)")]);
    m.insert("docs".to_string(), docs.clone());
    m.insert("scott.docs".to_string(), docs);
    m.insert("blobs".to_string(), cols(&[("ID", "NUMBER"), ("B", "BLOB"), ("L", "LONG"), ("J", "JSON"), ("A", "ANYDATA"), ("P", "ADDRESS_T"), ("F", "BFILE")]));
    m
}

fn hints(sql: &str, kind: ConnectorKind) -> TypeHints {
    type_hints(sql, None, kind, &tables(), &[])
}

fn at<'a>(sql: &'a str, h: &TypeHint) -> &'a str {
    // ASCII test statements: UTF-16 offsets are byte offsets.
    &sql[h.from..h.to]
}

#[test]
fn text_column_against_a_number_is_quoted() {
    let sql = "select * from orders where recid = 123";
    let h = hints(sql, Oracle);
    assert_eq!(h.hints.len(), 1, "{h:?}");
    let x = &h.hints[0];
    assert_eq!(x.kind, TypeHintKind::Conversion);
    assert_eq!(at(sql, x), "recid");
    assert!(x.message.contains("TO_NUMBER(recid)") && x.message.contains("ORA-01722"), "{}", x.message);
    assert_eq!(x.fix.as_deref(), Some("recid = '123'"));
    assert_eq!(h.rewrite.as_deref(), Some("select * from orders where recid = '123'"));
    // The literal on the left, <>, a negative number.
    let h = hints("select 1 from orders where 123 <> recid and recid = -5", Oracle);
    assert_eq!(h.rewrite.as_deref(), Some("select 1 from orders where '123' <> recid and recid = '-5'"));
}

#[test]
fn number_column_against_text_gets_no_hint() {
    // Oracle (and MySQL, SQL Server) convert the literal, not the column.
    for kind in [Oracle, Mysql, Mssql] {
        let h = hints("select * from orders where amount = '123'", kind);
        assert!(h.hints.is_empty() && h.rewrite.is_none(), "{kind:?}: {h:?}");
        // Text column against text: fine too.
        assert!(hints("select * from orders where recid = '123'", kind).hints.is_empty());
    }
}

#[test]
fn unknown_types_get_no_hint() {
    // A table not in the cache, a column it doesn't list, a subquery's column.
    assert!(hints("select * from nowhere where recid = 1", Oracle).hints.is_empty());
    assert!(hints("select * from orders where other = 1", Oracle).hints.is_empty());
    assert!(hints("select * from (select recid r from orders) x where x.r = 1", Oracle).hints.is_empty());
    // A bare column in a subquery over a table of unknown columns may be
    // that table's: not placed.
    assert!(hints("select * from orders where exists (select 1 from nowhere where recid = 1)", Oracle).hints.is_empty());
    // Beside a known table that has it, it is that table's (else the
    // statement would be ambiguous and fail).
    assert_eq!(hints("select 1 from orders, nowhere where recid = 1", Oracle).hints.len(), 1);
    // Unparsable SQL, other engines.
    assert!(hints("selec * fro orders where recid = 1", Oracle).hints.is_empty());
    for kind in [Postgres, Sqlite, Duckdb, Snowflake, Bigquery] {
        assert!(hints("select * from orders where recid = 1", kind).hints.is_empty(), "{kind:?}");
    }
}

#[test]
fn aliases_schemas_quotes_and_joins() {
    let sql = r#"SELECT o.amount FROM scott.orders o JOIN orders p ON p.RECID = 7 WHERE o."RECID" = 1 AND "o".recid = 2"#;
    let h = hints(sql, Oracle);
    let got: Vec<&str> = h.hints.iter().map(|x| at(sql, x)).collect();
    assert_eq!(got, ["p.RECID", "o.\"RECID\"", "\"o\".recid"], "{h:?}");
    assert_eq!(h.rewrite.as_deref(), Some(r#"SELECT o.amount FROM scott.orders o JOIN orders p ON p.RECID = '7' WHERE o."RECID" = '1' AND "o".recid = '2'"#));
    // A quoted column must match exactly: "recid" isn't RECID.
    assert!(hints(r#"select 1 from orders where "recid" = 1"#, Oracle).hints.is_empty());
    // Quoted mixed-case column.
    assert_eq!(hints(r#"select 1 from docs where "Mixed" = 1"#, Oracle).hints.len(), 1);
    // A table name as qualifier.
    assert_eq!(hints("select 1 from scott.orders where orders.recid = 1", Oracle).hints.len(), 1);
}

#[test]
fn or_in_between_and_subqueries() {
    let sql = "select * from orders where (recid = 1 or code = 2) and recid in (3, 4) and recid between 5 and 9";
    let h = hints(sql, Oracle);
    assert_eq!(h.hints.len(), 4, "{h:?}");
    assert_eq!(h.hints[2].fix.as_deref(), Some("recid IN ('3', '4')"));
    // BETWEEN orders text differently: a hint, no fix.
    assert!(h.hints[3].fix.is_none() && h.hints[3].message.contains("sorts differently"));
    assert_eq!(h.rewrite.as_deref(), Some("select * from orders where (recid = '1' or code = '2') and recid in ('3', '4') and recid between 5 and 9"));
    // A range: hint without a fix.
    let r = hints("select * from orders where recid > 10", Oracle);
    assert_eq!(r.hints.len(), 1);
    assert!(r.rewrite.is_none());
    // Subqueries (IN, EXISTS, correlated) and CTEs.
    let sql = "with x as (select * from orders where recid = 1) select * from docs d where exists (select 1 from orders o where o.recid = 2) and d.id in (select amount from orders where recid = 3)";
    assert_eq!(hints(sql, Oracle).hints.iter().filter(|h| h.kind == TypeHintKind::Conversion).count(), 3);
    // A CTE named like a table is not that table.
    assert!(hints("with orders as (select 1 recid from dual) select * from orders where recid = 1", Oracle).hints.is_empty());
    // UPDATE and DELETE filters.
    assert_eq!(hints("update orders set amount = 1 where recid = 5", Oracle).rewrite.as_deref(), Some("update orders set amount = 1 where recid = '5'"));
    assert_eq!(hints("delete from orders where recid = 5", Oracle).hints.len(), 1);
}

#[test]
fn mysql_and_sql_server() {
    let mut t = HashMap::new();
    t.insert("users".to_string(), cols(&[("code", "varchar(20)"), ("id", "int"), ("name", "nvarchar(50)")]));
    let my = type_hints("select * from users where code = 42", None, Mysql, &t, &[]);
    assert_eq!(my.hints.len(), 1);
    assert!(my.hints[0].message.contains("MySQL"));
    assert_eq!(my.rewrite.as_deref(), Some("select * from users where code = '42'"));
    assert_eq!(
        type_hints("delete from users where code in (1, 2)", None, Mysql, &t, &[]).rewrite.as_deref(),
        Some("delete from users where code in ('1', '2')")
    );
    let ms = type_hints("select * from users where code = 42 and id = '7'", None, Mssql, &t, &[]);
    assert_eq!(ms.hints.len(), 1, "{ms:?}");
    assert!(ms.hints[0].message.contains("CONVERT_IMPLICIT"));
    // varchar column = N'…': the column is converted; nvarchar = N'…' is fine.
    let n = type_hints("select * from users where code = N'abc' and name = N'abc'", None, Mssql, &t, &[]);
    assert_eq!(n.hints.len(), 1, "{n:?}");
    assert_eq!(n.rewrite.as_deref(), Some("select * from users where code = 'abc' and name = N'abc'"));
    // Slow-type hints are Oracle's only.
    t.insert("t".to_string(), cols(&[("x", "longtext"), ("doc", "xml")]));
    assert!(type_hints("select * from t", None, Mysql, &t, &[]).hints.is_empty());
    assert!(type_hints("select * from t", None, Mssql, &t, &[]).hints.is_empty());
}

#[test]
fn oracle_dates_compared_with_text() {
    let sql = "select * from orders where created = '2024-01-31' and at > '2024-01-31 10:30' and created < '31-JAN-24' and created >= '2024-02-01 08:00:00'";
    let h = hints(sql, Oracle);
    assert_eq!(h.hints.len(), 4, "{h:?}");
    assert!(h.hints.iter().all(|x| x.kind == TypeHintKind::DateText));
    assert_eq!(h.hints[0].fix.as_deref(), Some("DATE '2024-01-31'"));
    assert_eq!(h.hints[1].fix.as_deref(), Some("TIMESTAMP '2024-01-31 10:30:00'"));
    assert!(h.hints[2].fix.is_none() && h.hints[2].message.contains("NLS_DATE_FORMAT"));
    assert_eq!(h.hints[3].fix.as_deref(), Some("TO_DATE('2024-02-01 08:00:00', 'YYYY-MM-DD HH24:MI:SS')"));
    // MySQL and SQL Server read date text the same way in any session.
    let mut t = HashMap::new();
    t.insert("orders".to_string(), cols(&[("created", "date")]));
    assert!(type_hints("select * from orders where created = '2024-01-31'", None, Mysql, &t, &[]).hints.is_empty());
}

#[test]
fn parameters_given_as_numbers() {
    let written = "select * from orders where recid = :id and amount = :amt";
    let bound = "select * from orders where recid = 123 and amount = 5";
    let h = type_hints(written, Some(bound), Oracle, &tables(), &[]);
    assert_eq!(h.hints.len(), 1, "{h:?}");
    assert_eq!(at(written, &h.hints[0]), ":id");
    assert!(h.hints[0].message.contains("given as a number (123)"));
    assert!(h.rewrite.is_none());
    // Given as text: nothing to say.
    let h = type_hints(written, Some("select * from orders where recid = '123' and amount = 5"), Oracle, &tables(), &[]);
    assert!(h.hints.is_empty());
}

#[test]
fn slow_types_in_the_select_list() {
    // Named columns: wrapped, keeping their names.
    let sql = "select d.id, d.doc, body b, d.shape from scott.docs d";
    let h = hints(sql, Oracle);
    assert_eq!(h.hints.iter().map(|x| at(sql, x)).collect::<Vec<_>>(), ["d.doc", "body", "d.shape"]);
    assert!(h.hints.iter().all(|x| x.kind == TypeHintKind::SlowType));
    assert!(h.hints[0].message.contains("VARCHAR2(4000)") && h.hints[0].message.contains("round trips"));
    assert_eq!(
        h.rewrite.as_deref(),
        Some(
            "select d.id, XMLSERIALIZE(CONTENT d.doc AS CLOB) AS doc, DBMS_LOB.SUBSTR(body, 1000, 1) b, SDO_UTIL.TO_WKTGEOMETRY(d.shape) AS shape from scott.docs d"
        )
    );
    // `*`: expanded into the columns, the slow ones converted.
    let sql = "select * from docs where id = 1";
    let h = hints(sql, Oracle);
    assert_eq!(h.hints.len(), 3);
    assert!(h.hints.iter().all(|x| at(sql, x) == "*"));
    assert_eq!(
        h.rewrite.as_deref(),
        Some(
            r#"select ID, XMLSERIALIZE(CONTENT DOC AS CLOB) AS DOC, DBMS_LOB.SUBSTR(BODY, 1000, 1) AS BODY, SDO_UTIL.TO_WKTGEOMETRY(SHAPE) AS SHAPE, "Mixed" from docs where id = 1"#
        )
    );
    // `t.*` and `*` over a join are qualified.
    let h = hints("select o.amount, d.* from orders o join docs d on d.id = o.amount", Oracle);
    assert!(h.rewrite.as_deref().unwrap().contains("XMLSERIALIZE(CONTENT d.DOC AS CLOB) AS DOC"), "{h:?}");
    let h = hints("select * from orders o, docs", Oracle);
    let r = h.rewrite.unwrap();
    assert!(r.starts_with("select o.RECID, o.AMOUNT,") && r.contains("XMLSERIALIZE(CONTENT docs.DOC AS CLOB) AS DOC"), "{r}");
    // A `*` with a table of unknown columns: hints, no rewrite.
    let h = hints("select * from docs, nowhere", Oracle);
    assert_eq!(h.hints.len(), 3);
    assert!(h.rewrite.is_none());
    // No slow column: nothing.
    assert!(hints("select * from orders", Oracle).hints.is_empty());
}

#[test]
fn types_without_a_conversion_are_explained() {
    let h = hints("select * from blobs", Oracle);
    let by: HashMap<&str, &TypeHint> = h.hints.iter().map(|x| (x.column.as_str(), x)).collect();
    assert_eq!(by.len(), 6, "{h:?}");
    assert_eq!(by["B"].fix.as_deref(), Some("DBMS_LOB.SUBSTR(B, 2000, 1)"));
    assert_eq!(by["J"].fix.as_deref(), Some("JSON_SERIALIZE(J RETURNING CLOB)"));
    assert!(by["L"].fix.is_none() && by["L"].message.contains("can't be converted"));
    assert!(by["A"].fix.is_none() && by["P"].fix.is_none() && by["F"].fix.is_none());
    assert!(by["P"].message.contains("object"));
    // The convertible ones are converted, the rest kept as they are.
    assert_eq!(h.rewrite.as_deref(), Some("select ID, DBMS_LOB.SUBSTR(B, 2000, 1) AS B, L, JSON_SERIALIZE(J RETURNING CLOB) AS J, A, P, F from blobs"));
}

#[test]
fn slow_types_from_the_result_columns() {
    // The table isn't cached: the result's columns (first rows) tell.
    let result = cols(&[("ID", "NUMBER"), ("DOC", "XML"), ("NOTE", "VARCHAR2(10)")]);
    let h = type_hints("select * from uncached", None, Oracle, &HashMap::new(), &result);
    assert_eq!(h.rewrite.as_deref(), Some("select ID, XMLSERIALIZE(CONTENT DOC AS CLOB) AS DOC, NOTE from uncached"));
    let h = type_hints("select id, doc from uncached u", None, Oracle, &HashMap::new(), &result[..2]);
    assert_eq!(h.rewrite.as_deref(), Some("select id, XMLSERIALIZE(CONTENT doc AS CLOB) AS doc from uncached u"));
    // A driver's type name it doesn't know isn't taken for an object.
    let odd = cols(&[("X", "IBFLOAT"), ("G", "MDSYS.SDO_GEOMETRY")]);
    let h = type_hints("select * from uncached", None, Oracle, &HashMap::new(), &odd);
    assert_eq!(h.hints.len(), 1);
    assert_eq!(h.hints[0].column, "G");
}

#[test]
fn positions_count_utf16_and_lines() {
    let sql = "select 'ñ😀' x,\n  d.doc\nfrom docs d where d.\"Mixed\" = 1";
    let h = hints(sql, Oracle);
    assert_eq!(h.hints.len(), 2);
    let utf16: Vec<u16> = sql.encode_utf16().collect();
    let text = |x: &TypeHint| String::from_utf16(&utf16[x.from..x.to]).unwrap();
    assert_eq!(text(&h.hints[0]), "d.doc");
    assert_eq!(text(&h.hints[1]), "d.\"Mixed\"");
    assert_eq!(h.rewrite.as_deref(), Some("select 'ñ😀' x,\n  XMLSERIALIZE(CONTENT d.doc AS CLOB) AS doc\nfrom docs d where d.\"Mixed\" = '1'"));
}

#[test]
fn tables_read_lists_the_from_tables() {
    let t = tables_read("select * from scott.orders o join docs d on 1=1 where exists (select 1 from blobs)", Oracle);
    let keys: Vec<String> = t.iter().map(|p| table_key(p)).collect();
    assert_eq!(keys, ["scott.orders", "docs", "blobs"]);
}
