use std::io::Cursor;
use std::sync::Arc;

use databrain_connector_core::external::{ExternalTablesSlot, OutputMasks, RESULTS_SCHEMA, referenced_results};
use databrain_connector_core::{ColumnInfo, ConnectorError, ConnectorKind, DbObject, ObjectKind, Result, TableColumns, quote_ident, quote_literal};

use crate::error::map_err;
use crate::session::DuckSession;

/// Explorer schema id for DataBrain outputs (`results.<name>` in SQL).
pub const RESULTS_SCHEMA_ID: &str = "results.main";

impl DuckSession {
    /// Outputs as explorer objects (no data loaded).
    pub(crate) fn output_catalog(&self) -> Vec<databrain_connector_core::external::ExternalInfo> {
        self.outputs.as_ref().and_then(|s| s.get()).map(|t| t.catalog()).unwrap_or_default()
    }

    pub(crate) fn output_objects(&self) -> Vec<DbObject> {
        self.output_catalog()
            .into_iter()
            .map(|i| DbObject { schema: RESULTS_SCHEMA_ID.into(), name: i.name, kind: ObjectKind::Table, comment: i.comment, row_estimate: i.rows })
            .collect()
    }

    pub(crate) fn output_columns(&self) -> Vec<TableColumns> {
        self.output_catalog()
            .into_iter()
            .map(|i| TableColumns {
                table: i.name,
                columns: i
                    .columns
                    .into_iter()
                    .map(|(name, data_type)| ColumnInfo { name, data_type, nullable: true, is_primary_key: false, default: None, comment: None })
                    .collect(),
                foreign_keys: vec![],
            })
            .collect()
    }
}

/// Load (or refresh) the outputs `sql` references into the in-memory
/// `results` catalog of this session. Returns notices to show the user.
///
/// With `masks` (the assistant's runs), each output is loaded with its
/// sensitive columns masked. A database file's instance is shared with the
/// user's sessions (`shared`), whose `results` tables a masked load would
/// replace, so masked outputs are refused there.
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_outputs(
    conn: &duckdb::Connection,
    sql: &str,
    slot: Option<&ExternalTablesSlot>,
    masks: Option<&OutputMasks>,
    shared: bool,
    sandboxed: bool,
) -> Result<Vec<String>> {
    // The assistant's runs see an output only as `results.<name>`, where
    // it is checked and masked. With `results` as the default catalog (or
    // on the search path) a bare `sales` would be the output as it was last
    // loaded, by anyone: refused, as is switching to it.
    let names = referenced_results(sql);
    if masks.is_some() {
        refuse_results_as_default(conn, sql)?;
        refuse_built_queries(sql)?;
    }
    // Only what this statement names, checked and masked for it, is in
    // `results`: an output an earlier statement loaded (another part, a
    // result it may no longer read) would be readable without being named,
    // through DuckDB's catalog and storage functions, a view kept in the
    // file, or a temporary view or macro over it. So the assistant's
    // sessions clear it before each statement. A sealed (sandboxed) file
    // instance is shared only by sessions of `Origin::Ai` and `Origin::Mcp`
    // (chats, MCP clients, the assistant's job steps, which have no masks),
    // so every session there clears it: with `refuse_shared_views`, which
    // lets only a read name an output there, no statement can copy one's
    // rows into the file. In a database file the user's tabs share, what
    // is loaded may be theirs and is kept (docs/TODO.md).
    if (masks.is_some() && !shared) || (shared && sandboxed) {
        evict_unnamed(conn, &names)?;
    }
    if names.is_empty() {
        return Ok(vec![]);
    }
    let Some(tables) = slot.and_then(|s| s.get()) else {
        return Err(ConnectorError::query("results.* refers to DataBrain outputs, which are not available in this session"));
    };
    let mut notices = Vec::new();
    for name in names {
        let t = match tables.resolve(&name) {
            Ok(t) => t,
            Err(e) => {
                let known = tables.names();
                let hint = if known.is_empty() {
                    "No outputs yet — run a query first.".to_string()
                } else {
                    format!("Available: {}", known.iter().take(15).map(|n| format!("results.{n}")).collect::<Vec<_>>().join(", "))
                };
                return Err(ConnectorError::query(format!("results.{name}: {e}. {hint}")));
            }
        };
        let t = match masks {
            None => t,
            Some(m) => {
                if shared && m.0.get(&t.version_key).is_some_and(|c| !c.is_empty()) {
                    return Err(ConnectorError::query(format!(
                        "results.{name} has sensitive columns, which can't be masked in a database file other sessions use; query it with query_outputs (the Results connection) instead"
                    )));
                }
                m.apply(t).map_err(ConnectorError::query)?
            }
        };
        if let Some(n) = &t.notice {
            notices.push(n.clone());
        }
        // What `results.<name>` holds is the version in its comment: written
        // with the load, so a load rolled back (inside BEGIN … ROLLBACK)
        // takes its version with it, and the next statement loads again.
        if loaded_version(conn, &name)?.as_deref() == Some(t.version_key.as_str()) {
            continue;
        }
        let attached: bool =
            conn.query_row("SELECT count(*) > 0 FROM duckdb_databases() WHERE database_name = 'results'", [], |r| r.get(0)).map_err(map_err)?;
        if !attached {
            conn.execute_batch(&format!("ATTACH ':memory:' AS {RESULTS_SCHEMA} (READ_WRITE)")).map_err(map_err)?;
        }
        let table = quote_ident(ConnectorKind::Duckdb, &name);
        // Rows on disk: a view over the files where the session may read
        // them and nothing is masked; otherwise streamed in (masked).
        if !t.files.is_empty() {
            let drop = drop_existing(conn, &name)?;
            if !sandboxed && !t.hide.iter().any(|h| *h) {
                let list = t.files.iter().map(|f| quote_literal(&f.to_string_lossy())).collect::<Vec<_>>().join(", ");
                // The types an output in memory has: exact decimals (text in
                // the files) as DECIMAL, types the appender can't take as text.
                let normal = normalize_schema(&t.schema);
                let cols = normal
                    .fields()
                    .iter()
                    .zip(t.schema.fields())
                    .map(|(f, orig)| {
                        let c = quote_ident(ConnectorKind::Duckdb, f.name());
                        if matches!(f.data_type(), Dt::Decimal128(..) | Dt::Float64) || f.data_type() != orig.data_type() {
                            format!("CAST({c} AS {}) AS {c}", duck_type(f.data_type()))
                        } else {
                            c
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                conn.execute_batch(&format!("{drop} CREATE VIEW {RESULTS_SCHEMA}.main.{table} AS SELECT {cols} FROM read_parquet([{list}])"))
                    .map_err(map_err)?;
            } else {
                let schema = normalize_schema(&t.schema);
                let cols = schema
                    .fields()
                    .iter()
                    .map(|f| format!("{} {}", quote_ident(ConnectorKind::Duckdb, f.name()), duck_type(f.data_type())))
                    .collect::<Vec<_>>()
                    .join(", ");
                conn.execute_batch(&format!("{drop} CREATE TABLE {RESULTS_SCHEMA}.main.{table} ({cols})")).map_err(map_err)?;
                let mut app = conn.appender_to_catalog_and_db(&name, RESULTS_SCHEMA, "main").map_err(map_err)?;
                tables
                    .for_each_batch(&name, &mut |b| {
                        let b = databrain_connector_core::external::mask_batch(&b, &t.hide)?;
                        let b = normalize_for_duckdb(&b).map_err(|e| e.to_string())?;
                        if b.num_rows() > 0 {
                            app.append_record_batch(to_arrow58(&b).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
                        }
                        Ok(())
                    })
                    .map_err(ConnectorError::query)?;
                app.flush().map_err(map_err)?;
            }
            mark_loaded(conn, &name, &t.version_key)?;
            continue;
        }
        let batches: Vec<_> = t.batches.iter().map(normalize_for_duckdb).collect::<Result<_>>()?;
        let schema = batches.first().map(|b| b.schema()).unwrap_or_else(|| normalize_schema(&t.schema));
        let cols = schema
            .fields()
            .iter()
            .map(|f| format!("{} {}", quote_ident(ConnectorKind::Duckdb, f.name()), duck_type(f.data_type())))
            .collect::<Vec<_>>()
            .join(", ");
        let drop = drop_existing(conn, &name)?;
        conn.execute_batch(&format!("{drop} CREATE TABLE {RESULTS_SCHEMA}.main.{table} ({cols})")).map_err(map_err)?;
        {
            let mut app = conn.appender_to_catalog_and_db(&name, RESULTS_SCHEMA, "main").map_err(map_err)?;
            for b in &batches {
                if b.num_rows() > 0 {
                    app.append_record_batch(to_arrow58(b)?).map_err(map_err)?;
                }
            }
            app.flush().map_err(map_err)?;
        }
        mark_loaded(conn, &name, &t.version_key)?;
    }
    Ok(notices)
}

/// See [`load_outputs`]: for the assistant's runs, `results` is never the
/// default catalog and never on the search path.
/// The assistant's SQL may not build SQL from text (`query('…')`,
/// `query_table('…')`): what it reads would be hidden in a string, past the
/// check of the outputs it names and their masks (an output loaded earlier
/// in the session is still there to read).
fn refuse_built_queries(sql: &str) -> Result<()> {
    // Read as code (comments and strings blanked: `query /* x */ (`), and as
    // written without quotes (`"query"('…')`): either finds the call. Text
    // that only mentions one in a string is refused too, erring on the safe side.
    let code = databrain_connector_core::sql::code_text(sql, ConnectorKind::Duckdb).to_ascii_lowercase();
    find_built_query(&code)?;
    find_built_query(&sql.replace(['"', '`'], "").to_ascii_lowercase())
}

fn find_built_query(code: &str) -> Result<()> {
    let b = code.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut i = 0;
    while i < b.len() {
        if !word(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && word(b[i]) {
            i += 1;
        }
        let w = &code[start..i];
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if matches!(w, "query" | "query_table" | "json_execute_serialized_sql") && b.get(j) == Some(&b'(') {
            return Err(ConnectorError {
                code: Some(databrain_connector_core::REFUSED_FOR_AI.into()),
                ..ConnectorError::query(format!(
                    "{w}() isn't run for the assistant: it builds SQL from text, which DataBrain can't check; read outputs as results.<name>"
                ))
            });
        }
    }
    Ok(())
}

fn refuse_results_as_default(conn: &duckdb::Connection, sql: &str) -> Result<()> {
    let names_results = |text: &str| text.to_ascii_lowercase().split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == RESULTS_SCHEMA);
    let keyword = databrain_connector_core::sql::leading_keyword(sql);
    let switches = matches!(keyword.as_str(), "USE" | "SET" | "RESET" | "PRAGMA");
    if switches && names_results(sql) {
        return Err(ConnectorError::query(
            "outputs are read as results.<name>; making `results` the default catalog or schema isn't allowed for the assistant",
        ));
    }
    // A statement that changes the default is how to get out of it.
    if switches {
        return Ok(());
    }
    let (db, path): (String, String) =
        conn.query_row("SELECT current_database(), coalesce(current_setting('search_path'), '')", [], |r| Ok((r.get(0)?, r.get(1)?))).map_err(map_err)?;
    let on_path =
        path.split(',').any(|p| p.trim().trim_matches('"').split('.').next().is_some_and(|c| c.trim_matches('"').eq_ignore_ascii_case(RESULTS_SCHEMA)));
    if db.eq_ignore_ascii_case(RESULTS_SCHEMA) || on_path {
        return Err(ConnectorError::query(
            "`results` is this session's default catalog or on its search path, so a table name without `results.` in front would read an output unchecked. Run `USE memory` (or the database's name) first, and read outputs as results.<name>",
        ));
    }
    Ok(())
}

/// What `results.<name>` is now: `VIEW` (over an output's files), `TABLE`, or None.
fn object_kind(conn: &duckdb::Connection, name: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT CASE WHEN EXISTS (SELECT 1 FROM duckdb_views() WHERE database_name = 'results' AND lower(view_name) = lower(?1)) THEN 'VIEW' \
         WHEN EXISTS (SELECT 1 FROM duckdb_tables() WHERE database_name = 'results' AND lower(table_name) = lower(?1)) THEN 'TABLE' END",
        [name],
        |r| r.get(0),
    )
    .map_err(map_err)
}

/// Drop every table and view of `results` that `names` doesn't name.
fn evict_unnamed(conn: &duckdb::Connection, names: &[String]) -> Result<()> {
    let attached: bool = conn.query_row("SELECT count(*) > 0 FROM duckdb_databases() WHERE database_name = 'results'", [], |r| r.get(0)).map_err(map_err)?;
    if !attached {
        return Ok(());
    }
    let mut stmt = conn
        .prepare("SELECT view_name, 'VIEW' FROM duckdb_views() WHERE database_name = 'results' AND NOT internal UNION ALL SELECT table_name, 'TABLE' FROM duckdb_tables() WHERE database_name = 'results'")
        .map_err(map_err)?;
    let loaded: Vec<(String, String)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(map_err)?.collect::<std::result::Result<_, _>>().map_err(map_err)?;
    let drops: String = loaded
        .iter()
        .filter(|(n, _)| !names.iter().any(|k| k.eq_ignore_ascii_case(n)))
        .map(|(n, k)| format!("DROP {k} IF EXISTS {RESULTS_SCHEMA}.main.{};", quote_ident(ConnectorKind::Duckdb, n)))
        .collect();
    if drops.is_empty() {
        return Ok(());
    }
    conn.execute_batch(&drops).map_err(map_err)
}

/// SQL that drops what `results.<name>` is now (a table, or a view over an
/// output's files): DuckDB refuses `DROP VIEW` of a table, even `IF EXISTS`.
fn drop_existing(conn: &duckdb::Connection, name: &str) -> Result<String> {
    Ok(object_kind(conn, name)?.map_or_else(String::new, |k| format!("DROP {k} {RESULTS_SCHEMA}.main.{};", quote_ident(ConnectorKind::Duckdb, name))))
}

/// The output version `results.<name>` holds (its comment), if loaded.
fn loaded_version(conn: &duckdb::Connection, name: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT comment FROM (SELECT view_name n, comment FROM duckdb_views() WHERE database_name = 'results' \
         UNION ALL SELECT table_name, comment FROM duckdb_tables() WHERE database_name = 'results') WHERE lower(n) = lower(?1) LIMIT 1",
        [name],
        |r| r.get(0),
    )
    .or_else(|e| if matches!(e, duckdb::Error::QueryReturnedNoRows) { Ok(None) } else { Err(e) })
    .map_err(map_err)
}

/// Record the output version `results.<name>` now holds, in its comment
/// (in the same transaction as the load).
fn mark_loaded(conn: &duckdb::Connection, name: &str, version: &str) -> Result<()> {
    let Some(kind) = object_kind(conn, name)? else { return Ok(()) };
    conn.execute_batch(&format!("COMMENT ON {kind} {RESULTS_SCHEMA}.main.{} IS {}", quote_ident(ConnectorKind::Duckdb, name), quote_literal(version)))
        .map_err(map_err)
}

use databrain_connector_core::arrow::array::RecordBatch as Batch59;
use databrain_connector_core::arrow::datatypes::{DataType as Dt, Field as Field59, Schema as Schema59, SchemaRef as SchemaRef59, TimeUnit};

/// Column type DuckDB's appender handles natively, or `None` → cast to text.
pub(crate) fn native(dt: &Dt) -> Option<Dt> {
    Some(match dt {
        Dt::Boolean
        | Dt::Int8
        | Dt::Int16
        | Dt::Int32
        | Dt::Int64
        | Dt::UInt8
        | Dt::UInt16
        | Dt::UInt32
        | Dt::UInt64
        | Dt::Float32
        | Dt::Float64
        | Dt::Utf8
        | Dt::Binary
        | Dt::Date32 => dt.clone(),
        Dt::Float16 => Dt::Float32,
        Dt::LargeUtf8 | Dt::Utf8View => Dt::Utf8,
        Dt::LargeBinary | Dt::BinaryView | Dt::FixedSizeBinary(_) => Dt::Binary,
        Dt::Date64 => Dt::Date32,
        Dt::Timestamp(u, None) => Dt::Timestamp(*u, None),
        Dt::Timestamp(_, Some(tz)) => Dt::Timestamp(TimeUnit::Microsecond, Some(tz.clone())),
        Dt::Time32(_) | Dt::Time64(_) => Dt::Time64(TimeUnit::Microsecond),
        Dt::Decimal128(p, _) if *p <= 38 => dt.clone(),
        Dt::Decimal32(p, s) | Dt::Decimal64(p, s) => Dt::Decimal128(*p, *s),
        // Exact, never DOUBLE: DuckDB's DECIMAL holds 38 digits; wider
        // values stay exact as text (as a wider Decimal128 does).
        Dt::Decimal256(p, s) if *p <= 38 => Dt::Decimal128(*p, *s),
        _ => return None,
    })
}

pub(crate) fn normalize_schema(s: &SchemaRef59) -> SchemaRef59 {
    Arc::new(Schema59::new(s.fields().iter().map(|f| Field59::new(f.name(), native(f.data_type()).unwrap_or(Dt::Utf8), true)).collect::<Vec<_>>()))
}

pub(crate) fn normalize_for_duckdb(b: &Batch59) -> Result<Batch59> {
    use databrain_connector_core::arrow::compute::cast;
    let schema = normalize_schema(&b.schema());
    let cols = b
        .columns()
        .iter()
        .zip(schema.fields())
        .map(|(c, f)| if c.data_type() == f.data_type() { Ok(c.clone()) } else { cast(c, f.data_type()) })
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| ConnectorError::internal(e.to_string()))?;
    Batch59::try_new(schema, cols).map_err(|e| ConnectorError::internal(e.to_string()))
}

pub(crate) fn duck_type(dt: &Dt) -> String {
    match dt {
        Dt::Boolean => "BOOLEAN".into(),
        Dt::Int8 => "TINYINT".into(),
        Dt::Int16 => "SMALLINT".into(),
        Dt::Int32 => "INTEGER".into(),
        Dt::Int64 => "BIGINT".into(),
        Dt::UInt8 => "UTINYINT".into(),
        Dt::UInt16 => "USMALLINT".into(),
        Dt::UInt32 => "UINTEGER".into(),
        Dt::UInt64 => "UBIGINT".into(),
        Dt::Float32 => "FLOAT".into(),
        Dt::Float64 => "DOUBLE".into(),
        Dt::Binary => "BLOB".into(),
        Dt::Date32 => "DATE".into(),
        Dt::Timestamp(TimeUnit::Second, None) => "TIMESTAMP_S".into(),
        Dt::Timestamp(TimeUnit::Millisecond, None) => "TIMESTAMP_MS".into(),
        Dt::Timestamp(TimeUnit::Nanosecond, None) => "TIMESTAMP_NS".into(),
        Dt::Timestamp(_, None) => "TIMESTAMP".into(),
        Dt::Timestamp(_, Some(_)) => "TIMESTAMPTZ".into(),
        Dt::Time64(_) => "TIME".into(),
        Dt::Decimal128(p, s) => format!("DECIMAL({p},{s})"),
        _ => "VARCHAR".into(),
    }
}

/// Workspace Arrow (59) → DuckDB's Arrow (58), via IPC.
pub(crate) fn to_arrow58(b: &Batch59) -> Result<arrow58::record_batch::RecordBatch> {
    let mut buf = Vec::new();
    {
        let mut w =
            databrain_connector_core::arrow::ipc::writer::StreamWriter::try_new(&mut buf, &b.schema()).map_err(|e| ConnectorError::internal(e.to_string()))?;
        w.write(b).map_err(|e| ConnectorError::internal(e.to_string()))?;
        w.finish().map_err(|e| ConnectorError::internal(e.to_string()))?;
    }
    let mut r = arrow58::ipc::reader::StreamReader::try_new(Cursor::new(buf), None).map_err(|e| ConnectorError::internal(e.to_string()))?;
    r.next().ok_or_else(|| ConnectorError::internal("empty IPC stream"))?.map_err(|e| ConnectorError::internal(e.to_string()))
}

#[cfg(test)]
mod tests {
    /// The assistant's SQL may not build SQL from text, however the call is
    /// written; a CTE, a column or a word in a comment named `query` is fine.
    #[test]
    fn sql_built_from_text_is_refused() {
        for bad in [
            "select * from query('select * from results.x')",
            "select * from QUERY_TABLE('results.x')",
            "select * from query /* hidden */ ('select 1')",
            "select * from \"query\"('select 1')",
            "select json_execute_serialized_sql('x')",
            // Only mentioned, in a comment or a string: refused too (the safe side).
            "select 1 -- query('x')",
            "select 'query(' as s",
        ] {
            let e = refuse_built_queries(bad).unwrap_err();
            assert_eq!(e.code.as_deref(), Some(databrain_connector_core::REFUSED_FOR_AI), "{bad}");
        }
        for ok in ["with query as (select 1 as x) select x from query", "select query from t", "select * from results.sales"] {
            assert!(refuse_built_queries(ok).is_ok(), "{ok}");
        }
    }

    use super::*;
    use crate::DuckdbConnector;
    use crate::test_util::*;
    use databrain_auth::{AuthMethod, InlineCredentialSource};
    use databrain_connector_core::arrow::array::AsArray;
    use databrain_connector_core::arrow::datatypes::Int64Type;
    use databrain_connector_core::external::ExternalTablesSlot;
    use databrain_connector_core::{ConnectionConfig, Connector, ConnectorKind, ExecOptions};
    use std::sync::Arc;

    struct FakeOutputs(std::sync::Mutex<(String, i64)>);
    impl databrain_connector_core::external::ExternalTables for FakeOutputs {
        fn resolve(&self, name: &str) -> std::result::Result<databrain_connector_core::external::ExternalTable, String> {
            use databrain_connector_core::arrow::array::{Int64Array, StringArray};
            use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
            if name != "sales" {
                return Err("unknown output".into());
            }
            let (version, n) = self.0.lock().unwrap().clone();
            let schema = Arc::new(Schema::new(vec![Field::new("region", DataType::Utf8, true), Field::new("amount", DataType::Int64, true)]));
            let regions: Vec<Option<&str>> = (0..n).map(|i| Some(if i % 2 == 0 { "EU" } else { "US" })).collect();
            let batch = databrain_connector_core::arrow::array::RecordBatch::try_new(
                schema.clone(),
                vec![Arc::new(StringArray::from(regions)), Arc::new(Int64Array::from((0..n).collect::<Vec<_>>()))],
            )
            .unwrap();
            Ok(databrain_connector_core::external::ExternalTable {
                name: name.into(),
                version_key: version,
                schema,
                batches: vec![batch],
                notice: Some("capped".into()),
                files: vec![],
                hide: vec![],
            })
        }
        fn names(&self) -> Vec<String> {
            vec!["sales".into()]
        }
        fn catalog(&self) -> Vec<databrain_connector_core::external::ExternalInfo> {
            vec![databrain_connector_core::external::ExternalInfo {
                name: "sales".into(),
                columns: vec![("region".into(), "VARCHAR".into()), ("amount".into(), "BIGINT".into())],
                rows: Some(4),
                comment: Some("output r1".into()),
            }]
        }
    }

    /// For the assistant, `results` holds only what its statement names: an
    /// output loaded before (by the user, or an earlier statement) is gone
    /// from the catalog and storage functions; the user's runs keep theirs.
    #[tokio::test]
    async fn the_assistant_sees_only_the_outputs_it_names() {
        use databrain_connector_core::external::OutputMasks;
        let slot = ExternalTablesSlot::new();
        slot.set(Arc::new(FakeOutputs(std::sync::Mutex::new(("v1".into(), 4)))));
        let conn = DuckdbConnector::with_outputs(slot);
        let creds = || Arc::new(InlineCredentialSource::new(AuthMethod::None, None));
        let mem = conn.connect(&ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None), creds()).await.unwrap();
        // The user's run loads it; a later run of theirs still finds it by name.
        let _ = q(mem.as_ref(), "select count(*) from results.sales").await;
        let tables = "select count(*) from duckdb_tables() where database_name = 'results'";
        let n = |r: &databrain_connector_core::arrow::array::RecordBatch| r.column(0).as_primitive::<Int64Type>().value(0);
        assert_eq!(n(&q(mem.as_ref(), tables).await.batches[0]), 1);
        // The assistant's statement naming no output: nothing of it is left to read.
        let masked = ExecOptions { output_masks: Some(Arc::new(OutputMasks::default())), ..Default::default() };
        let r = mem.execute(databrain_connector_core::Statement::internal(tables), masked).await.unwrap().collect().await.unwrap();
        assert_eq!(n(&r.batches[0]), 0);
        let storage = ExecOptions { output_masks: Some(Arc::new(OutputMasks::default())), ..Default::default() };
        let e = mem
            .execute(databrain_connector_core::Statement::internal("select * from pragma_storage_info('results.sales')"), storage)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(e.is_err() || e.unwrap().batches.iter().all(|b| b.num_rows() == 0));
        // Named (and checked): loaded for it, masked.
        let named = ExecOptions { output_masks: Some(Arc::new(OutputMasks([("v1".to_string(), vec!["region".to_string()])].into()))), ..Default::default() };
        let r = mem
            .execute(databrain_connector_core::Statement::internal("select string_agg(distinct region, ',') from results.sales"), named)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(r.batches[0].column(0).as_string::<i32>().value(0), "***");

        // A database file other sessions use: what is loaded there may be the
        // user's (the instance is shared): never dropped, and the assistant's
        // statements there still run, one after another.
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
        cfg.file_path = Some(dir.path().join("shared.duckdb").to_string_lossy().into_owned());
        let user = conn.connect(&cfg, creds()).await.unwrap();
        let ai = conn.connect(&cfg, creds()).await.unwrap();
        let _ = q(user.as_ref(), "select count(*) from results.sales").await;
        for sql in ["select 1", "select 42"] {
            let none = ExecOptions { output_masks: Some(Arc::new(OutputMasks::default())), ..Default::default() };
            assert!(ai.execute(databrain_connector_core::Statement::internal(sql), none).await.unwrap().collect().await.is_ok(), "{sql}");
        }
        assert_eq!(n(&q(user.as_ref(), tables).await.batches[0]), 1, "the user's output stays");
    }

    /// A sealed (sandboxed) file instance is shared only by the assistant's
    /// and MCP's sessions: what one of them loaded is gone for the next
    /// statement of another that doesn't name it, through a view kept in the
    /// file, the catalog or the storage functions; the first one's next
    /// statements still run and reload what they name.
    #[tokio::test]
    async fn chats_sharing_a_sealed_file_see_only_the_outputs_they_name() {
        use databrain_connector_core::external::OutputMasks;
        let slot = ExternalTablesSlot::new();
        slot.set(Arc::new(FakeOutputs(std::sync::Mutex::new(("v1".into(), 4)))));
        let conn = DuckdbConnector::with_outputs(slot);
        let creds = || Arc::new(InlineCredentialSource::new(AuthMethod::None, None));
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
        cfg.file_path = Some(dir.path().join("sealed.duckdb").to_string_lossy().into_owned());
        // The user once kept a view over an output in the file, then closed it.
        {
            let user = conn.connect(&cfg, creds()).await.unwrap();
            let _ = q(user.as_ref(), "select count(*) from results.sales").await;
            q(user.as_ref(), "create view v as select * from results.sales").await;
        }
        cfg.options.insert(databrain_connector_core::SANDBOX_OPTION.into(), "1".into());
        let a = conn.connect(&cfg, creds()).await.unwrap();
        let b = conn.connect(&cfg, creds()).await.unwrap();
        let checked = || ExecOptions { output_masks: Some(Arc::new(OutputMasks([("v1".to_string(), vec![])].into()))), ..Default::default() };
        let none = || ExecOptions { output_masks: Some(Arc::new(OutputMasks::default())), ..Default::default() };
        async fn run(s: &dyn databrain_connector_core::Session, sql: &str, o: ExecOptions) -> Result<databrain_connector_core::Collected> {
            s.execute(databrain_connector_core::Statement::internal(sql), o).await?.collect().await
        }
        let rows = |r: &databrain_connector_core::Collected| r.batches.iter().map(|b| b.num_rows()).sum::<usize>();
        let (a, b) = (a.as_ref(), b.as_ref());
        // Chat A reads the output it was checked for.
        assert_eq!(rows(&run(a, "select * from results.sales", checked()).await.unwrap()), 4);
        // Chat B (or an MCP client) names none: nothing of A's load to read.
        for sql in [
            "select * from v",
            "select * from pragma_storage_info('results.sales')",
            "select column_name from duckdb_columns() where database_name = 'results'",
            "select count(*) filter (where database_name = 'results') from duckdb_tables()",
        ] {
            match run(b, sql, none()).await {
                Ok(r) if sql.starts_with("select count") => {
                    assert_eq!(r.batches[0].column(0).as_primitive::<Int64Type>().value(0), 0, "{sql}")
                }
                Ok(r) => assert_eq!(rows(&r), 0, "{sql}"),
                Err(e) => assert!(!e.message.contains("EU") && !e.message.contains("US"), "{sql}: {}", e.message),
            }
        }
        // A's next statements still run, and it reloads what it names.
        assert!(run(a, "select 1", checked()).await.is_ok());
        assert_eq!(rows(&run(a, "select * from results.sales", checked()).await.unwrap()), 4);
        // A temporary view over an output reads it only in a statement that
        // also names it (the output is dropped by one that doesn't: an
        // error, never other rows); a copy of its rows, kept in the file or
        // in a temporary table, is refused.
        run(a, "create temp view tv as select * from results.sales", checked()).await.unwrap();
        assert!(run(a, "select * from tv", none()).await.is_err());
        let both = "select count(*) from tv, (select 1 from results.sales limit 1)";
        assert_eq!(run(a, both, checked()).await.unwrap().batches[0].column(0).as_primitive::<Int64Type>().value(0), 4);
        for sql in ["create temp table tc as select * from results.sales", "create table pc as select * from results.sales"] {
            let e = run(a, sql, checked()).await.unwrap_err();
            assert!(e.message.contains("copied from one"), "{sql}: {}", e.message);
        }
        let kept = "select count(*) from duckdb_tables() where table_name in ('tc', 'pc')";
        for s in [a, b] {
            assert_eq!(run(s, kept, none()).await.unwrap().batches[0].column(0).as_primitive::<Int64Type>().value(0), 0);
        }
        // A job step the assistant wrote shares the instance without masks:
        // it loads what it names, and a chat's statement doesn't break its
        // next one that names it again.
        assert_eq!(rows(&run(b, "select * from results.sales", ExecOptions::default()).await.unwrap()), 4);
        run(a, "select 1", none()).await.unwrap();
        assert_eq!(rows(&run(b, "select * from results.sales", ExecOptions::default()).await.unwrap()), 4);
        // It clears `results` too, so a temporary macro or view over an
        // output can't carry the rows into a statement that doesn't name it
        // (and so isn't refused as a copy), masked session or not.
        run(b, "create table leaked2 (region varchar, amount bigint)", ExecOptions::default()).await.unwrap();
        for (s, o) in [(b, ExecOptions::default as fn() -> ExecOptions), (a, checked)] {
            run(s, "create or replace temp macro m() as table select * from results.sales", o()).await.unwrap();
            run(s, "create or replace temp view w as select * from results.sales", o()).await.unwrap();
            for sql in ["create table leaked as from m()", "create table leaked as select * from w", "insert into leaked2 select * from m()"] {
                let e = run(s, sql, o()).await.unwrap_err();
                assert!(e.message.contains("does not exist"), "{sql}: {}", e.message);
            }
        }
        let leaked = "select (select count(*) from duckdb_tables() where table_name = 'leaked'), (select count(*) from leaked2)";
        let r = run(a, leaked, none()).await.unwrap();
        assert_eq!((r.batches[0].column(0).as_primitive::<Int64Type>().value(0), r.batches[0].column(1).as_primitive::<Int64Type>().value(0)), (0, 0));
    }

    /// The assistant's runs load outputs with their sensitive columns masked,
    /// refuse outputs that weren't checked, and refuse masking in a database
    /// file shared with other sessions.
    #[tokio::test]
    async fn masks_output_columns_for_the_assistant() {
        use databrain_connector_core::external::OutputMasks;
        let slot = ExternalTablesSlot::new();
        slot.set(Arc::new(FakeOutputs(std::sync::Mutex::new(("v1".into(), 4)))));
        let conn = DuckdbConnector::with_outputs(slot);
        let creds = || Arc::new(InlineCredentialSource::new(AuthMethod::None, None));
        let opts = |m: OutputMasks| ExecOptions { output_masks: Some(Arc::new(m)), ..Default::default() };
        let masked = || OutputMasks([("v1".to_string(), vec!["region".to_string()])].into());
        let mem = conn.connect(&ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None), creds()).await.unwrap();
        // Renamed through a CTE column list: still the mask.
        let sql = "with c(a, b) as (select * from results.sales) select string_agg(distinct a, ',') from c";
        let r = mem.execute(databrain_connector_core::Statement::internal(sql), opts(masked())).await.unwrap().collect().await.unwrap();
        assert_eq!(r.batches[0].column(0).as_string::<i32>().value(0), "***");
        // The same session without masks (the user's run) gets the values back.
        let r = q(mem.as_ref(), "select string_agg(distinct region, ',' order by region) from results.sales").await;
        assert_eq!(r.batches[0].column(0).as_string::<i32>().value(0), "EU,US");
        // After the user's (unmasked) load, the assistant's run still gets the
        // mask, also when comments sit between `results`, the dot and the name.
        for sql in [
            "select string_agg(distinct region, ',') from results/**/.sales",
            "select string_agg(distinct region, ',') from results -- x\n . /* y */ sales",
            "select string_agg(distinct region, ',') from results/* a /* b */ */.sales",
        ] {
            let _ = q(mem.as_ref(), "select count(*) from results.sales").await;
            let r = mem.execute(databrain_connector_core::Statement::internal(sql), opts(masked())).await.unwrap().collect().await;
            match r {
                Ok(r) => assert_eq!(r.batches[0].column(0).as_string::<i32>().value(0), "***", "{sql}"),
                // Refused is fine too (a comment DuckDB reads otherwise); the values are not.
                Err(e) => assert!(!e.message.contains("EU"), "{sql}: {}", e.message),
            }
        }
        // `results` can't become the default catalog for the assistant, and
        // where it already is (the user switched), a bare name is refused.
        let run = |sql: &'static str, o: ExecOptions| {
            let mem = &mem;
            async move {
                match mem.execute(databrain_connector_core::Statement::internal(sql), o).await {
                    Ok(s) => s.collect().await,
                    Err(e) => Err(e),
                }
            }
        };
        let e = run("use results", opts(masked())).await.unwrap_err();
        assert!(e.message.contains("default catalog"), "{}", e.message);
        let _ = q(mem.as_ref(), "select count(*) from results.sales").await;
        run("use results", ExecOptions::default()).await.unwrap();
        let e = run("select string_agg(distinct region, ',') from sales", opts(masked())).await.unwrap_err();
        assert!(e.message.contains("default catalog") && !e.message.contains("EU"), "{}", e.message);
        run("use memory", opts(masked())).await.unwrap();
        let r = run("select string_agg(distinct region, ',') from results.sales", opts(masked())).await.unwrap();
        assert_eq!(r.batches[0].column(0).as_string::<i32>().value(0), "***");
        // An output the caller didn't check is refused.
        let e = mem
            .execute(databrain_connector_core::Statement::internal("select * from results.sales"), opts(OutputMasks::default()))
            .await
            .unwrap()
            .collect()
            .await
            .unwrap_err();
        assert!(e.message.contains("not checked"), "{}", e.message);
        // A database file is shared with other sessions: no masked loads there.
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
        cfg.file_path = Some(dir.path().join("m.duckdb").to_string_lossy().into_owned());
        let file = conn.connect(&cfg, creds()).await.unwrap();
        let e = file
            .execute(databrain_connector_core::Statement::internal("select * from results.sales"), opts(masked()))
            .await
            .unwrap()
            .collect()
            .await
            .unwrap_err();
        assert!(e.message.contains("sensitive columns"), "{}", e.message);
        // Nothing to mask: fine there too.
        let none = OutputMasks([("v1".to_string(), vec![])].into());
        assert_eq!(
            file.execute(databrain_connector_core::Statement::internal("select * from results.sales"), opts(none))
                .await
                .unwrap()
                .collect()
                .await
                .unwrap()
                .batches[0]
                .num_rows(),
            4
        );
    }

    /// An output on disk: its file holds 5 rows, the stream gives 3, so a
    /// count tells which way a session read it.
    struct DiskOutput(std::path::PathBuf);
    impl databrain_connector_core::external::ExternalTables for DiskOutput {
        fn resolve(&self, name: &str) -> std::result::Result<databrain_connector_core::external::ExternalTable, String> {
            use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
            let schema = Arc::new(Schema::new(vec![Field::new("n", DataType::Int64, true)]));
            Ok(databrain_connector_core::external::ExternalTable {
                name: name.into(),
                version_key: "disk".into(),
                schema,
                batches: vec![],
                notice: None,
                files: vec![self.0.clone()],
                hide: vec![],
            })
        }
        fn names(&self) -> Vec<String> {
            vec!["big".into()]
        }
        fn for_each_batch(
            &self,
            _name: &str,
            f: &mut dyn FnMut(databrain_connector_core::arrow::array::RecordBatch) -> std::result::Result<(), String>,
        ) -> std::result::Result<(), String> {
            use databrain_connector_core::arrow::array::Int64Array;
            use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema};
            let schema = Arc::new(Schema::new(vec![Field::new("n", DataType::Int64, true)]));
            f(databrain_connector_core::arrow::array::RecordBatch::try_new(schema, vec![Arc::new(Int64Array::from(vec![1, 2, 3]))]).unwrap())
        }
    }

    async fn count(s: &dyn databrain_connector_core::Session, sql: &str) -> databrain_connector_core::Result<i64> {
        s.execute(databrain_connector_core::Statement::internal(sql), ExecOptions::default())
            .await?
            .collect()
            .await
            .map(|r| r.batches[0].column(0).as_primitive::<Int64Type>().value(0))
    }

    /// A sandboxed (AI) session gets an output on disk streamed in and can't
    /// read the result's files itself; a plain session reads the files.
    #[tokio::test]
    async fn outputs_on_disk_reach_sandboxed_sessions_only_as_rows() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("000000.parquet");
        let path = file.to_string_lossy().into_owned();
        session(ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None))
            .await
            .execute(
                databrain_connector_core::Statement::internal(&format!("COPY (SELECT range AS n FROM range(5)) TO {} (FORMAT parquet)", quote_literal(&path))),
                ExecOptions::default(),
            )
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let open = |sandbox: bool| {
            let slot = ExternalTablesSlot::new();
            slot.set(Arc::new(DiskOutput(file.clone())));
            let mut cfg = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
            if sandbox {
                cfg.options.insert(databrain_connector_core::SANDBOX_OPTION.into(), "1".into());
            }
            async move { DuckdbConnector::with_outputs(slot).connect(&cfg, Arc::new(InlineCredentialSource::new(AuthMethod::None, None))).await.unwrap() }
        };
        let plain = open(false).await;
        assert_eq!(count(plain.as_ref(), "select count(*) from results.big").await.unwrap(), 5, "the files");
        let sandboxed = open(true).await;
        assert_eq!(count(sandboxed.as_ref(), "select count(*) from results.big").await.unwrap(), 3, "streamed in");
        let direct = count(sandboxed.as_ref(), &format!("select count(*) from read_parquet({})", quote_literal(&path))).await;
        assert!(direct.is_err(), "a sandboxed session can't read the result's files");
    }

    /// An output loaded inside a transaction that is rolled back is gone
    /// with it: the next statement loads it again (also when the rollback
    /// brings back an older version), instead of reading a missing or stale table.
    #[tokio::test]
    async fn an_output_loaded_in_a_rolled_back_transaction_is_loaded_again() {
        let slot = ExternalTablesSlot::new();
        let fake = Arc::new(FakeOutputs(std::sync::Mutex::new(("v1".into(), 4))));
        slot.set(fake.clone());
        let s = DuckdbConnector::with_outputs(slot)
            .connect(&ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None), Arc::new(InlineCredentialSource::new(AuthMethod::None, None)))
            .await
            .unwrap();
        let n = |r: databrain_connector_core::Collected| r.batches[0].column(0).as_primitive::<Int64Type>().value(0);
        q(s.as_ref(), "begin").await;
        assert_eq!(n(q(s.as_ref(), "select count(*) from results.sales").await), 4);
        q(s.as_ref(), "rollback").await;
        assert_eq!(n(q(s.as_ref(), "select count(*) from results.sales").await), 4, "loaded again after the rollback");
        // v1 stays; v2 is loaded in a transaction that is rolled back (v1 comes back): v2 again.
        *fake.0.lock().unwrap() = ("v2".into(), 10);
        q(s.as_ref(), "begin").await;
        assert_eq!(n(q(s.as_ref(), "select count(*) from results.sales").await), 10);
        q(s.as_ref(), "rollback").await;
        assert_eq!(n(q(s.as_ref(), "select count(*) from results.sales").await), 10, "not the older version the rollback restored");
    }

    /// A read-only database file still reads outputs: `results` is an
    /// in-memory catalog of its own, attached read-write.
    #[tokio::test]
    async fn outputs_load_on_a_read_only_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ro.duckdb");
        duckdb::Connection::open(&path).unwrap().execute_batch("CREATE TABLE t AS SELECT 1 AS a").unwrap();
        let slot = ExternalTablesSlot::new();
        slot.set(Arc::new(FakeOutputs(std::sync::Mutex::new(("v1".into(), 4)))));
        let mut cfg = ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None);
        cfg.file_path = Some(path.to_string_lossy().into_owned());
        cfg.read_only = true;
        let s = DuckdbConnector::with_outputs(slot).connect(&cfg, Arc::new(InlineCredentialSource::new(AuthMethod::None, None))).await.unwrap();
        let r = q(s.as_ref(), "select count(*) from results.sales join t on true").await;
        assert_eq!(r.batches[0].column(0).as_primitive::<Int64Type>().value(0), 4);
        let e = s.execute(databrain_connector_core::Statement::internal("create table u (x int)"), ExecOptions::default()).await.unwrap().collect().await;
        assert!(e.is_err(), "the file itself stays read-only");
    }

    /// Decimal256 outputs stay exact: up to 38 digits as DECIMAL, wider as text.
    #[test]
    fn wide_decimals_stay_exact() {
        use databrain_connector_core::arrow::array::{Array, Decimal256Array};
        use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema, i256};
        assert_eq!(native(&DataType::Decimal256(20, 2)), Some(DataType::Decimal128(20, 2)));
        assert_eq!(native(&DataType::Decimal256(60, 2)), None, "text");
        for (p, v) in [(20u8, "123456789012345678.91"), (60, "1234567890123456789012345678901234567890123456.78")] {
            let raw = i256::from_string(&v.replace('.', "")).unwrap();
            let col = Decimal256Array::from(vec![raw]).with_precision_and_scale(p, 2).unwrap();
            let b = Batch59::try_new(Arc::new(Schema::new(vec![Field::new("d", col.data_type().clone(), true)])), vec![Arc::new(col)]).unwrap();
            let out = normalize_for_duckdb(&b).unwrap();
            let shown = databrain_connector_core::arrow::util::display::array_value_to_string(out.column(0), 0).unwrap();
            assert_eq!(shown, v, "precision {p}");
        }
    }

    #[tokio::test]
    async fn queries_outputs_as_results_tables() {
        let slot = ExternalTablesSlot::new();
        let fake = Arc::new(FakeOutputs(std::sync::Mutex::new(("v1".into(), 4))));
        slot.set(fake.clone());
        let s = DuckdbConnector::with_outputs(slot)
            .connect(&ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None), Arc::new(InlineCredentialSource::new(AuthMethod::None, None)))
            .await
            .unwrap();
        let r = q(s.as_ref(), "select region, sum(amount) from results.sales group by 1 order by 1").await;
        assert_eq!(r.num_rows(), 2);
        assert_eq!(r.notices, vec!["capped".to_string()]);
        // New version is reloaded; joins between outputs work.
        *fake.0.lock().unwrap() = ("v2".into(), 10);
        let r = q(s.as_ref(), "select count(*) from results.sales a join results.sales b using (amount)").await;
        assert_eq!(r.batches[0].column(0).as_primitive::<Int64Type>().value(0), 10);
        let e = s
            .execute(databrain_connector_core::Statement::internal("select * from results.nope"), ExecOptions::default())
            .await
            .unwrap()
            .collect()
            .await
            .unwrap_err();
        assert!(e.message.contains("results.nope") && e.message.contains("results.sales"), "{}", e.message);
        // Explorer: outputs are listed (with columns) under results.main,
        // also after `results` was attached by the queries above.
        let schemas = s.list_schemas().await.unwrap();
        assert_eq!(schemas.iter().filter(|x| x.catalog.as_deref() == Some("results")).map(|x| x.name.as_str()).collect::<Vec<_>>(), vec![RESULTS_SCHEMA_ID]);
        let objs = s.list_objects(RESULTS_SCHEMA_ID).await.unwrap();
        assert_eq!(objs.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), vec!["sales"]);
        let d = s.describe(RESULTS_SCHEMA_ID, "sales").await.unwrap();
        assert_eq!(d.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["region", "amount"]);
        assert_eq!(s.search_objects("sal", 5).await.unwrap()[0].schema, RESULTS_SCHEMA_ID);
        assert_eq!(s.schema_object_counts().await.unwrap().unwrap().get(RESULTS_SCHEMA_ID), Some(&1));
        // Without a provider, results.* is a clear error.
        let plain = session(ConnectionConfig::new(ConnectorKind::Duckdb, AuthMethod::None)).await;
        let e = plain
            .execute(databrain_connector_core::Statement::internal("select * from results.sales"), ExecOptions::default())
            .await
            .unwrap()
            .collect()
            .await
            .unwrap_err();
        assert!(e.message.contains("not available"), "{}", e.message);
    }
}
