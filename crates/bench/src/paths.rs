//! The critical paths, by the crate that owns them. Each entry says what
//! the user is doing when it runs. Its budget (ms) is about 15 to 20
//! times what it took on a 2023 laptop when it was added: slow CI
//! machines pass, a path that became quadratic or parses a statement many
//! times does not. Lower a budget when a path gets faster for good.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc;

use databrain_auth::{AuthMethod, MemoryStore};
use databrain_connector_core::arrow::array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
use databrain_connector_core::arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use databrain_connector_core::sql::{self, ParamValue};
use databrain_connector_core::{ConnectionConfig, ConnectorKind, ConnectorRegistry, DbObject, ObjectKind, tables};
use databrain_export::{ExportFormat, ExportOptions};
use databrain_query_engine::{EventSink, JobEvent, QueryEngine, RunRequest, RunResponse};
use databrain_result_store::{ColumnFilter, FilterOp, ResultSet, ResultStore, SortKey, ViewSpec};
use databrain_workspace::{ConnectionProfile, EnvTag, HistoryQuery, NewHistory, Origin, Workspace};

use crate::harness::Suite;

/// A query of the size people write: a CTE, joins, a window, a CASE.
const QUERY: &str = "\
with recent as (
    select o.id, o.customer_id, o.total, o.created_at
    from sales.orders o
    where o.created_at >= date '2026-01-01' and o.status in ('paid', 'shipped') -- this year's
)
select c.name, c.country, count(*) as orders, sum(r.total) as revenue,
       rank() over (partition by c.country order by sum(r.total) desc) as place,
       case when sum(r.total) > 10000 then 'key' else 'regular' end as tier
from recent r
join crm.customers c on c.id = r.customer_id
left join crm.segments s on s.customer_id = c.id and s.name = 'it''s vip'
where c.deleted_at is null and coalesce(s.weight, 1) > 0
group by c.name, c.country
order by revenue desc
limit 100";

/// A script of `n` statements: reads, writes, DDL, comments and strings.
fn script(n: usize) -> String {
    let pieces = [
        "select id, name from app.users where email like '%@example.com' and created_at > now() - interval '7 days'",
        "update app.users set last_seen = now(), note = 'it''s; fine' where id = 42",
        "insert into audit.log (who, what) values ('me', 'ran -- not a comment'), ('you', 'x')",
        "/* monthly */ create table if not exists tmp.report as select country, sum(total) from sales.orders group by 1",
        "delete from tmp.report where country is null -- cleanup",
    ];
    (0..n).map(|i| pieces[i % pieces.len()]).collect::<Vec<_>>().join(";\n")
}

/// `rows` rows in batches of 2000: id, name, city, amount, note (some null).
fn batches(rows: usize) -> (SchemaRef, Vec<RecordBatch>) {
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("name", DataType::Utf8, false),
        Field::new("city", DataType::Utf8, false),
        Field::new("amount", DataType::Float64, false),
        Field::new("note", DataType::Utf8, true),
    ]));
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < rows {
        let n = 2000.min(rows - at);
        // A fixed scramble, so sorting has work to do.
        let mix = |i: usize| (i.wrapping_mul(2_654_435_761)) % 1_000_003;
        let ids: Vec<i64> = (at..at + n).map(|i| i as i64).collect();
        let names: Vec<String> = (at..at + n).map(|i| format!("customer {:07}", mix(i))).collect();
        let cities: Vec<String> = (at..at + n).map(|i| format!("city {}", mix(i) % 50)).collect();
        let amounts: Vec<f64> = (at..at + n).map(|i| mix(i) as f64 / 7.0).collect();
        let notes: Vec<Option<String>> = (at..at + n).map(|i| (i % 3 != 0).then(|| format!("note about order {i}, \"quoted\", with a comma"))).collect();
        let cols: Vec<ArrayRef> = vec![
            Arc::new(Int64Array::from(ids)),
            Arc::new(StringArray::from(names)),
            Arc::new(StringArray::from(cities)),
            Arc::new(Float64Array::from(amounts)),
            Arc::new(StringArray::from(notes)),
        ];
        out.push(RecordBatch::try_new(schema.clone(), cols).expect("batch"));
        at += n;
    }
    (schema, out)
}

pub fn register(s: &mut Suite) {
    sql_text(s);
    redaction(s);
    ai_and_lineage(s);
    results(s);
    export_and_load(s);
    workspace(s);
    engine(s);
}

/// connector-core: read on every keystroke (splitting, the statement at
/// the cursor) and before every run (classification, parameters).
fn sql_text(s: &mut Suite) {
    use ConnectorKind::*;
    s.group("sql");
    let big = script(1000);
    let kb = big.len() as f64 / 1024.0;
    s.add("split_1000_statements", "the editor finds the statement at the cursor in a long script", 15, Some((kb, "KB")), {
        let big = big.clone();
        move || sql::split_statements(&big, Postgres)
    });
    // A script of combined queries (each statement's WITH list walked, its
    // parts read in their connections' dialects).
    let combined: String = (0..200)
        .map(|i| {
            format!("with a as (@pg select id, total from orders where id > {i}), b as (@my select id from customers) select * from a join b using (id);\n")
        })
        .collect();
    let ckb = combined.len() as f64 / 1024.0;
    // What the editor's part marks ask for a moment after typing stops
    // (`combined_parts`): the statements split, each one's parts read.
    let marks = combined.clone();
    s.add("parts_200_combined", "the editor's part marks for a script of combined queries", 15, Some((ckb, "KB")), move || {
        let kind = |r: &sql::ConnectionRef| match r {
            sql::ConnectionRef::Name(n) if n == "my" => Mysql,
            _ => Postgres,
        };
        sql::split_statements_with_parts(&marks, Postgres, &mut |r| Some(kind(r)))
            .into_iter()
            .filter(|st| !sql::part_ref_positions(&st.sql).is_empty())
            .map(|st| sql::parse_combined(&st.sql, &mut |r| Ok(kind(r))).ok().flatten().map_or(0, |c| c.parts.len()))
            .sum::<usize>()
    });
    s.add("split_200_combined", "the editor finds the statement at the cursor in a script of combined queries", 15, Some((ckb, "KB")), move || {
        sql::split_statements_with_parts(&combined, Postgres, &mut |r| match r {
            sql::ConnectionRef::Name(n) if n == "my" => Some(Mysql),
            _ => Some(Postgres),
        })
    });
    for (name, kind) in [("postgres", Postgres), ("mysql", Mysql), ("mssql", Mssql), ("snowflake", Snowflake)] {
        s.add(&format!("classify_query_{name}"), "a statement is classified before it runs", 1, None, move || sql::classify(QUERY, kind));
    }
    s.add("classify_unparsed", "a statement the parser can't read falls back to keywords", 1, None, || {
        sql::classify("selec * fro t where x = 'a' and y in (select 1 fro u)", Postgres)
    });
    let medium = script(100);
    s.add("plan_100_statements", "a 100-statement script is split and classified to run", 15, Some((100.0, "statements")), {
        let medium = medium.clone();
        move || sql::split_statements(&medium, Postgres).into_iter().map(|p| sql::Checked::new(p.sql, Postgres)).collect::<Vec<_>>()
    });
    s.add("parse_script_100", "the AI policy reads a 100-statement script once", 15, Some((100.0, "statements")), {
        let medium = medium.clone();
        move || sql::parse_script(&medium, Postgres)
    });
    // A session statement: the rule reads its text (a read passes at once).
    let set = "set statement_timeout = 5000";
    let c = sql::classify(set, Postgres);
    s.add("read_only_allows", "a read-only connection checks a SET statement", 1, None, move || sql::read_only_allows(std::hint::black_box(set), &c));
    s.add("unknown_functions", "the AI policy looks for functions that could write", 1, None, || sql::unknown_functions(QUERY, Postgres));
    s.add("table_refs", "table access rules read which tables a query touches", 1, None, || tables::table_refs(QUERY, Postgres));
    let with_params = format!("{QUERY} offset :skip /* :not_one */ -- and 'x' = :label");
    let params: HashMap<String, ParamValue> =
        [("skip", "20"), ("label", "o'brien")].into_iter().map(|(k, v)| (k.to_string(), ParamValue { value: v.into(), raw: false, typed: None })).collect();
    s.add("bind_parameters", "`:name` parameters are filled in before a run", 1, None, {
        let (q, p) = (with_params.clone(), params);
        move || sql::substitute_parameters(&q, Postgres, &p)
    });
    s.add("find_parameters", "the editor shows a box for each `:name` as the text changes", 1, None, move || sql::find_parameters(&with_params, Postgres));
    // Every statement is checked for parts before it runs: most aren't
    // combined (the cheap test), a combined one is read in each dialect.
    s.add("combined_not", "a statement that isn't a combined query is told apart", 1, None, || {
        sql::parse_combined(std::hint::black_box(QUERY), &mut |_| Ok(Postgres))
    });
    // The slower "not combined": a WITH list with `@` in it (Postgres `@>`).
    let at = format!("with a as (select * from t where tags @> '{{x}}'), b as ({QUERY}) select * from a join b using (id)");
    s.add("combined_not_with_at", "a WITH query with `@` in it that isn't combined", 1, None, move || {
        sql::parse_combined(std::hint::black_box(&at), &mut |_| Ok(Postgres))
    });
    let combined = format!(
        "with orders as (@\"Sales PG\" {QUERY}), customers as (@crm select id, name, country from customers where name <> ')'), \
         x as (select 1) select c.country, count(*) from orders o join customers c on c.id = o.id group by 1"
    );
    s.add("combined_parse", "a combined query's parts are found, each in its own dialect", 1, None, move || {
        sql::parse_combined(&combined, &mut |r| Ok(if r.to_string() == "crm" { Mysql } else { Postgres }))
    });
}

/// What is kept of every statement, job log line and AI message.
fn redaction(s: &mut Suite) {
    s.group("redact");
    s.add("query", "a statement is saved to history", 1, None, || sql::redact_text(QUERY));
    s.add("create_user", "a statement with a secret is saved to history", 1, None, || {
        sql::redact_text("create user app identified by 's3cret'; alter role r password 'x'; select * from s3('https://b/k', 'id', 'key')")
    });
    let big = script(1000);
    let kb = big.len() as f64 / 1024.0;
    s.add("script_1000_statements", "a long script or AI transcript is saved", 100, Some((kb, "KB")), move || sql::redact_text(&big));
    // Text that once made a rule read on to the end each time.
    for (name, piece) in [("repeat_password_for", "password for x "), ("repeat_open_call", "s3("), ("repeat_open_quote", "'set ")] {
        let text = piece.repeat(100 * 1024 / piece.len());
        s.add(&format!("hostile_{name}"), "100 KB built to be slow stays linear", 300, Some((100.0, "KB")), move || sql::redact_secrets(&text));
    }
    // Distinct `$tag$` openers, none closed: each searched the rest of the text in the readings without dollar quotes.
    let mut tags = String::new();
    for i in 0.. {
        if tags.len() >= 100 * 1024 {
            break;
        }
        tags.push_str(&format!("$t{i}$ "));
    }
    s.add("hostile_repeat_dollar_tags", "100 KB built to be slow stays linear", 300, Some((100.0, "KB")), move || sql::redact_secrets(&tags));
    let url = "connect with postgres://app:pa/ss@db.internal:5432/sales?sslmode=require or Server=h;Password=pw; then run it ".repeat(100);
    s.add("urls_and_key_values", "an AI message with connection strings is saved", 20, Some((url.len() as f64 / 1024.0, "KB")), move || sql::redact_text(&url));
}

fn profile(kind: ConnectorKind, read_only: bool) -> ConnectionProfile {
    let mut config = ConnectionConfig::new(kind, AuthMethod::None);
    config.read_only = read_only;
    ConnectionProfile {
        id: "bench".into(),
        name: "Bench".into(),
        config,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    }
}

fn ai_and_lineage(s: &mut Suite) {
    s.group("ai");
    let p = profile(ConnectorKind::Postgres, false);
    s.add("review_query", "the assistant's SQL is checked against the connection's policy", 1, None, {
        let p = p.clone();
        move || databrain_ai::policy::review_sql(&p, QUERY)
    });
    let ro = profile(ConnectorKind::Postgres, true);
    s.add("review_query_read_only", "the same on a read-only connection", 1, None, move || databrain_ai::policy::review_sql(&ro, QUERY));
    let medium = script(100);
    s.add("review_script_100", "the assistant proposes a 100-statement script", 15, Some((100.0, "statements")), move || {
        databrain_ai::policy::review_sql(&p, &medium)
    });
    // A tool step's data with a 4 KB SQL argument, redacted and cut as it is saved.
    let big_sql = format!("{} -- postgres://u:pw@h/db", "select 1, ".repeat(400));
    s.add("trace_step_redact", "a tool call's trace step redacted and cut before it is saved", 1, None, move || {
        databrain_workspace::ai_trace::step_data(&serde_json::json!({"args": {"sql": big_sql}, "decisions": ["approved", "executed"]})).len()
    });
    // Ghost text's window (4,000 + 1,500 characters) holding a combined
    // statement, checked part by part before it is sent.
    let all = vec![
        ConnectionProfile { id: "c1".into(), name: "Sales PG".into(), ..profile(ConnectorKind::Postgres, false) },
        ConnectionProfile { id: "c2".into(), name: "crm".into(), ..profile(ConnectorKind::Postgres, false) },
    ];
    let mut window = script(30);
    window.push_str(";\nwith o as (@\"Sales PG\" select id, total from orders where day >= :since), c as (@crm select id, name from customers)\n");
    window.push_str("select c.name, sum(o.total) from o join c on c.id = o.id group by 1;\n");
    window.push_str(&script(10));
    s.add("ghost_window_combined", "ghost text's window with a combined statement is checked part by part", 1, None, move || {
        databrain_ai::combined_text::refusal(&all, &window, ConnectorKind::Postgres, Some("p1"))
    });
    // PII masking of a result's columns: table references, then lineage
    // (two readings of the SQL), per result the assistant sees.
    let pii = databrain_workspace::AiPolicy { pii_columns: vec!["crm.customers.name".into(), "sales.orders.total".into()], ..Default::default() };
    let rule_columns: Vec<String> = pii.pii_columns.iter().map(|p| p.rsplit('.').next().unwrap_or("").to_string()).collect();
    let columns: Vec<String> = ["name", "country", "orders", "revenue", "place", "tier"].map(String::from).to_vec();
    s.add("pii_mask_query", "the columns of a result the assistant sees are checked against PII rules", 3, None, move || {
        databrain_ai::pii::masked_columns(
            QUERY,
            ConnectorKind::Postgres,
            &columns,
            &rule_columns,
            &|t, c| databrain_ai::policy::is_pii(&pii, t, c),
            &databrain_ai::pii::NO_VIEWS,
        )
    });

    s.group("lineage");
    s.add("query", "lineage of the statement in the editor", 2, None, || {
        databrain_lineage::analyze(QUERY, ConnectorKind::Postgres, &databrain_lineage::NoCatalog)
    });
    let medium = script(100);
    s.add("script_100", "lineage of a 100-statement script", 30, Some((100.0, "statements")), move || {
        databrain_lineage::analyze(&medium, ConnectorKind::Postgres, &databrain_lineage::NoCatalog)
    });
}

/// result-store: the grid over a result in memory.
fn results(s: &mut Suite) {
    s.group("results");
    const ROWS: usize = 200_000;
    let (schema, data) = batches(ROWS);
    let rows = Some((ROWS as f64, "rows"));
    s.add("append_100_batches", "a result's batches are added as they arrive", 1, None, {
        let (schema, data) = (schema.clone(), data.clone());
        move || {
            let mut r = ResultSet::new("r", schema.clone());
            for b in &data {
                r.push(b.clone());
            }
            r.finish(false);
            r.total_rows()
        }
    });
    let set = {
        let mut r = ResultSet::new("r", schema);
        for b in data {
            r.push(b);
        }
        r.finish(false);
        Arc::new(std::sync::Mutex::new(r))
    };
    let plain = ViewSpec::default();
    s.add("page", "the grid scrolls to another page of 200 rows", 2, None, {
        let (set, mut at) = (set.clone(), 0usize);
        move || {
            at = (at + 200) % (ROWS - 200);
            set.lock().expect("lock").page(&plain, at, 200).expect("page").row_ids.len()
        }
    });
    // A view is cached per spec: two specs in turn, so each is computed.
    let turn = |a: ViewSpec, b: ViewSpec| {
        let mut flip = false;
        move || {
            flip = !flip;
            if flip { a.clone() } else { b.clone() }
        }
    };
    let sort = |column, descending| ViewSpec { sort: vec![SortKey { column, descending }], ..Default::default() };
    s.add("sort_text_200k", "a click on a text column's header sorts the result", 300, rows, {
        let (set, mut next) = (set.clone(), turn(sort(1, false), sort(1, true)));
        move || set.lock().expect("lock").page(&next(), 0, 200).expect("page").view_rows
    });
    s.add("sort_number_200k", "a click on a number column's header sorts the result", 100, rows, {
        let (set, mut next) = (set.clone(), turn(sort(3, false), sort(3, true)));
        move || set.lock().expect("lock").page(&next(), 0, 200).expect("page").view_rows
    });
    let filter = |value: &str| ViewSpec { filters: vec![ColumnFilter { column: 2, op: FilterOp::Equals, value: value.into() }], ..Default::default() };
    s.add("filter_column_200k", "a column filter narrows the result", 20, rows, {
        let (set, mut next) = (set.clone(), turn(filter("city 7"), filter("city 8")));
        move || set.lock().expect("lock").page(&next(), 0, 200).expect("page").view_rows
    });
    let quick = |q: &str| ViewSpec { quick_filter: Some(q.into()), ..Default::default() };
    s.add("quick_filter_200k", "typing in the filter box searches every cell", 400, rows, {
        let (set, mut next) = (set.clone(), turn(quick("order 1999"), quick("customer 00012")));
        move || set.lock().expect("lock").page(&next(), 0, 200).expect("page").view_rows
    });
    s.add("find_200k", "Find in the result", 400, rows, {
        let set = set.clone();
        let spec = ViewSpec::default();
        move || set.lock().expect("lock").find(&spec, "order 19999", 1000).is_ok()
    });
    s.add("column_stats_200k", "the statistics of a column", 1000, rows, {
        let spec = ViewSpec::default();
        let mut col = 0;
        move || {
            col = if col == 3 { 1 } else { 3 };
            set.lock().expect("lock").column_stats(&spec, col).is_ok()
        }
    });
    // The store hands results out by id on every grid request.
    let store = ResultStore::new();
    let (schema, data) = batches(2000);
    store.insert_complete("r1", schema, data, false);
    s.add("store_lookup", "every grid request finds its result by id", 1, None, move || store.get("r1").is_ok());
}

fn export_and_load(s: &mut Suite) {
    s.group("export");
    const ROWS: usize = 100_000;
    let (schema, data) = batches(ROWS);
    let rows = Some((ROWS as f64, "rows"));
    for (name, format, budget) in [
        ("csv", ExportFormat::Csv, 700),
        ("json", ExportFormat::Json, 1400),
        ("sql_insert", ExportFormat::SqlInsert, 1500),
        ("markdown", ExportFormat::Markdown, 1500),
    ] {
        let (schema, data) = (schema.clone(), data.clone());
        let mut opts = ExportOptions::new(format);
        opts.table_name = Some("app.orders".into());
        s.add(&format!("{name}_100k_rows"), "a result is exported or copied", budget, rows, move || {
            databrain_export::export_to_string(schema.clone(), &data, opts.clone()).map(|t| t.len()).expect("export")
        });
    }
    for (name, format, budget) in [("parquet", ExportFormat::Parquet, 500), ("xlsx", ExportFormat::Xlsx, 6000)] {
        let (schema, data) = (schema.clone(), data.clone());
        let path = std::env::temp_dir().join(format!("databrain-bench-{}.{}", std::process::id(), format.extension()));
        s.add(&format!("{name}_100k_rows"), "a result is exported to a file", budget, rows, move || {
            let n = databrain_export::export_file(&path, schema.clone(), &data, ExportOptions::new(format)).expect("export");
            let _ = std::fs::remove_file(&path);
            n
        });
    }
    s.group("load");
    let (copy_schema, copy_data) = (schema.clone(), data.clone());
    s.add("insert_sql_100k_rows", "a load writes its INSERT statements", 1500, rows, move || {
        databrain_export::load::insert_statements(ConnectorKind::Postgres, "app.orders", &schema, &data).map(|v| v.len()).expect("inserts")
    });
    let (stage_schema, stage_data) = (copy_schema.clone(), copy_data.clone());
    let (bq_schema, bq_data) = (copy_schema.clone(), copy_data.clone());
    let ms_data = copy_data.clone();
    let (tsv_schema, tsv_data) = (copy_schema.clone(), copy_data.clone());
    let (array_schema, array_data) = (copy_schema.clone(), copy_data.clone());
    s.add("pg_copy_100k_rows", "a Postgres load writes its COPY data", 1500, rows, move || {
        let c = databrain_export::load::PgCopy::new("app.orders", &copy_schema);
        let mut bytes = 0;
        for b in &copy_data {
            let mut at = 0;
            while let Some((d, n)) = c.next(b, at, 1 << 20).expect("copy") {
                bytes += d.len();
                at += n;
            }
        }
        bytes
    });
    s.add("oracle_array_100k_rows", "an Oracle load writes its bound arrays", 1500, rows, move || {
        let ai = databrain_export::load::ArrayInsert::new(ConnectorKind::Oracle, "app.orders", &array_schema).expect("oracle");
        let mut values = 0;
        for b in &array_data {
            let mut at = 0;
            while let Some((cols, n)) = ai.next(b, at, 10_000, 32 << 20, '.').expect("array") {
                values += cols.iter().map(Vec::len).sum::<usize>();
                at += n;
            }
        }
        values
    });
    s.add("bq_json_100k_rows", "a BigQuery load job writes its JSON lines", 1500, rows, move || {
        let target: Vec<(String, String)> =
            bq_schema.fields().iter().map(|f| (f.name().clone(), databrain_export::load::column_type(ConnectorKind::Bigquery, f).to_string())).collect();
        let j = databrain_export::load::BqJson::new("app.orders", &bq_schema, &target);
        let mut bytes = 0;
        for b in &bq_data {
            let mut at = 0;
            while let Some((d, n)) = j.next(b, at, 64 << 20).expect("json") {
                bytes += d.len();
                at += n;
            }
        }
        bytes
    });
    s.add("mssql_bulk_100k_rows", "a SQL Server load checks and converts its rows for bulk copy", 1500, rows, move || {
        ms_data.iter().map(|b| databrain_connector_mssql::bench_rows(b).expect("bulk rows")).sum::<usize>()
    });
    s.add("ch_tsv_100k_rows", "a ClickHouse load writes its TabSeparated rows", 1500, rows, move || {
        let t = databrain_export::load::ChTsv::new("app.orders", &tsv_schema);
        let mut bytes = 0;
        for b in &tsv_data {
            let mut at = 0;
            while let Some((d, n)) = t.next(b, at, usize::MAX, 16 << 20).expect("tsv") {
                bytes += d.len();
                at += n;
            }
        }
        bytes
    });
    s.add("dbx_stage_100k_rows", "a Databricks bulk load writes its Parquet files", 1500, rows, move || {
        let types: Vec<String> = stage_schema.fields().iter().map(|f| databrain_export::load::column_type(ConnectorKind::Databricks, f).to_string()).collect();
        let st = databrain_export::load::DbxStage::new("app.orders", &stage_schema, &types);
        let mut bytes = 0;
        for b in &stage_data {
            let mut at = 0;
            while let Some((d, n)) = st.next(b, at, 64 << 20).expect("stage") {
                bytes += d.len();
                at += n;
            }
        }
        bytes
    });
}

/// workspace: the SQLite file behind history and the explorer cache.
fn workspace(s: &mut Suite) {
    s.group("workspace");
    let ws = Arc::new(Workspace::open_in_memory().expect("workspace"));
    let entry = |i: usize| NewHistory {
        origin: Origin::User,
        connection_id: Some(if i % 10 == 1 { "c2" } else { "c1" }.into()),
        sql: format!("select * from app.orders_{} where id = {i} -- {QUERY}", i % 97),
        started_at: i as i64,
        duration_ms: 12,
        rows: Some(10),
        status: None,
        error: None,
        output_handle: None,
        result_id: None,
        // Some are a combined statement's join and parts (on c2).
        group_id: (i % 10 < 3).then(|| format!("job{}:0", i / 10)),
        group_join: i % 10 == 2,
        ..Default::default()
    };
    for i in 0..20_000 {
        ws.add_history(entry(i)).expect("history");
    }
    s.add("history_add", "a statement that ran is saved (redacted) to history", 2, None, {
        let (ws, mut i) = (ws.clone(), 20_000usize);
        move || {
            i += 1;
            ws.add_history(entry(i)).expect("history")
        }
    });
    // A typical trace (600 bytes): every statement saves one with its row.
    let trace = r#"{"phases":[{"phase":"session","start_us":12,"us":154000},{"phase":"submit","start_us":154012,"us":2100},{"phase":"server","start_us":156112,"us":903211},{"phase":"first_row","start_us":1059323,"us":1200},{"phase":"fetch","start_us":1060523,"us":412000},{"phase":"finish","start_us":1472523,"us":310}],"plan_us":240,"session":{"cached":false,"credentials_us":1800,"connect_us":151000},"fetch":{"rows":12000,"batches":6,"bytes":1843200,"longest_gap_us":91000}}"#;
    s.add("history_add_traced", "a statement that ran is saved to history with its trace", 2, None, {
        let (ws, mut i) = (ws.clone(), 1_000_000usize);
        move || {
            i += 1;
            ws.add_history(NewHistory { trace_json: Some(trace.to_string()), run_id: Some("job".into()), stmt_index: Some(0), ..entry(i) }).expect("history")
        }
    });
    s.add("history_recent", "the history panel opens", 5, None, {
        let ws = ws.clone();
        move || ws.list_history(&HistoryQuery { limit: Some(200), ..Default::default() }).expect("history").len()
    });
    s.add("history_on_connection", "the history panel filtered on a connection (with the combined queries a part of it is in)", 10, None, {
        let ws = ws.clone();
        move || ws.list_history(&HistoryQuery { connection_id: Some("c2".into()), limit: Some(50), ..Default::default() }).expect("history").len()
    });
    // The assistant's trace: a model request and five tool calls, written
    // as a turn writes them; a conversation of 40 turns read back.
    let session = ws
        .save_ai_session(databrain_workspace::AiSessionRecord {
            id: String::new(),
            title: "bench".into(),
            connection_id: None,
            provider_id: None,
            model: None,
            created_at: 0,
            updated_at: 0,
        })
        .expect("session");
    let trace_step = |kind: &str, i: i64| databrain_workspace::NewAiStep {
        kind: kind.into(),
        started_at: i,
        duration_ms: Some(12),
        tool: (kind == "tool").then(|| "run_query".into()),
        decision: Some("executed".into()),
        rule: Some(serde_json::json!([{"code": "ask_read"}])),
        data: serde_json::json!({"args": {"sql": QUERY}, "results": [{"rows": 1200, "rows_sent": 50, "masked": ["email"]}]}),
        ..Default::default()
    };
    let sid = session.id.clone();
    let turn = move |id: &str| databrain_workspace::NewAiTrace {
        id: id.into(),
        session_id: Some(sid.clone()),
        caller: "app".into(),
        owner: "app:bench".into(),
        ..Default::default()
    };
    for t in 0..40 {
        ws.ai_trace_open(&turn(&format!("turn-{t}"))).expect("trace");
        let steps: Vec<_> = (0..10).map(|i| trace_step(if i % 2 == 0 { "model" } else { "tool" }, i)).collect();
        ws.ai_trace_add_steps(&format!("turn-{t}"), &steps).expect("steps");
    }
    s.add("ai_trace_steps_write", "a turn's model request and five tool calls saved to its trace", 2, None, {
        let (ws, mut n) = (ws.clone(), 0usize);
        move || {
            n += 1;
            let id = format!("w-{n}");
            ws.ai_trace_open(&turn(&id)).expect("trace");
            let steps: Vec<_> = (0..6).map(|i| trace_step(if i == 0 { "model" } else { "tool" }, i)).collect();
            ws.ai_trace_add_steps(&id, &steps).expect("steps").len()
        }
    });
    s.add("ai_trace_load", "a conversation's trace opens: 40 turns, 400 steps", 20, None, {
        let (ws, sid) = (ws.clone(), session.id.clone());
        move || {
            let turns = ws.ai_traces_of_session(&sid).expect("traces");
            turns.iter().take(40).map(|t| ws.ai_trace_steps(&t.id, None, 200).expect("steps").len()).sum::<usize>()
        }
    });
    s.add("history_search_20k", "a search in 20,000 history entries", 60, None, {
        let ws = ws.clone();
        move || ws.list_history(&HistoryQuery { search: Some("orders_42 revenue".into()), limit: Some(200), ..Default::default() }).expect("history").len()
    });
    // History's trace filters: 20,000 entries, half with a trace.
    let traced = Arc::new(Workspace::open_in_memory().expect("workspace"));
    for i in 0..20_000 {
        traced
            .add_history(NewHistory { trace_json: (i % 2 == 0).then(|| trace.to_string()), duration_ms: (i % 50) as i64 * 100, ..entry(i) })
            .expect("history");
    }
    s.add("history_took_longest_20k", "History filtered on the part that took longest, 20,000 entries (half traced)", 60, None, {
        let ws = traced.clone();
        move || {
            let q =
                HistoryQuery { took_longest: Some(databrain_workspace::SlowPart::Session), slower_than_ms: Some(1000), limit: Some(50), ..Default::default() };
            ws.list_history(&q).expect("history").len()
        }
    });
    let objects: Vec<DbObject> = (0..5000)
        .map(|i| DbObject {
            schema: "app".into(),
            name: format!("table_{i:05}"),
            kind: ObjectKind::Table,
            comment: Some("a table".into()),
            row_estimate: Some(i),
        })
        .collect();
    s.add("explorer_cache_put_5k", "a schema of 5,000 objects is listed and cached", 200, Some((5000.0, "objects")), {
        let ws = ws.clone();
        move || ws.meta_put_schema("c1", "app", &objects).expect("cache")
    });
    s.add("explorer_cache_read_5k", "the explorer opens that schema from the cache", 30, Some((5000.0, "objects")), move || {
        ws.meta_listing("c1", "app").expect("cache").map(|l| l.objects.len())
    });
}

/// Tells the bench when a run has finished.
struct Done(std::sync::Mutex<mpsc::Sender<()>>);

impl EventSink for Done {
    fn emit(&self, event: JobEvent) {
        if matches!(event, JobEvent::JobFinished { .. }) {
            let _ = self.0.lock().expect("lock").send(());
        }
    }
}

/// query-engine, end to end on a SQLite file: plan, guard, session, the
/// driver, the result store, history.
fn engine(s: &mut Suite) {
    s.group("engine");
    let path = std::env::temp_dir().join(format!("databrain-bench-{}-{}.db", std::process::id(), uuid::Uuid::new_v4()));
    let mut reg = ConnectorRegistry::new();
    reg.register(Arc::new(databrain_connector_sqlite::SqliteConnector));
    let ws = Arc::new(Workspace::open_in_memory().expect("workspace"));
    let mut config = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    config.file_path = Some(path.to_string_lossy().into());
    let conn = ws.save_connection(ConnectionProfile { id: String::new(), config, ..profile(ConnectorKind::Sqlite, false) }).expect("connection").id;
    let (tx, rx) = mpsc::channel();
    let engine = QueryEngine::new(reg, ws, Arc::new(MemoryStore::default()), Arc::new(ResultStore::new()), Arc::new(Done(std::sync::Mutex::new(tx))));
    let rx = Arc::new(std::sync::Mutex::new(rx));
    // Run `sql` in a tab of its own to the end, then close the tab (its
    // results and session).
    let run = {
        let (engine, rx) = (engine.clone(), rx.clone());
        move |sql: &str| {
            let req = RunRequest {
                connection_id: conn.clone(),
                tab_id: "bench".into(),
                sql: sql.into(),
                base_offset: 0,
                row_limit: None,
                confirmed: true,
                origin: Origin::User,
                session_key: None,
                output_name: None,
                params: Default::default(),
                output_masks: None,
                part_rows: None,
                pushdown: None,
                only_part: None,
                reuse_parts: false,
                ai_parts: None,
                ai_step: None,
            };
            match engine.run(req).expect("run") {
                RunResponse::Started { statements, .. } => {
                    rx.lock().expect("lock").recv_timeout(std::time::Duration::from_secs(120)).expect("the run finishes");
                    engine.close_tab("bench");
                    statements.len()
                }
                RunResponse::NeedsConfirmation { reasons, .. } => panic!("not run: {reasons:?}"),
            }
        }
    };
    run("create table big as with recursive c(x) as (select 1 union all select x + 1 from c where x < 100000) \
         select x as id, 'customer ' || x as name, x * 1.5 as amount, 'note about order ' || x as note from c");
    s.add("run_select_1", "the smallest run: what DataBrain adds to a statement", 5, None, {
        let run = run.clone();
        move || run("select 1")
    });
    s.add("run_select_100k_rows", "a query's 100,000 rows arrive in the grid's store", 600, Some((100_000.0, "rows")), {
        let run = run.clone();
        move || run("select * from big")
    });
    let many = (0..200).map(|i| format!("select {i} as n, 'x' as s")).collect::<Vec<_>>().join(";\n");
    s.add("run_script_200", "a script of 200 small statements runs", 400, Some((200.0, "statements")), {
        let run = run.clone();
        move || run(&many)
    });
    // Writes: the run marks its database written at its first write and
    // when it ends (a combined query's parts read before or meanwhile
    // aren't reused). In one transaction, so the time is DataBrain's and
    // not 200 syncs of the runner's disk (which put CI over the budget).
    run("create table w (id integer)");
    let writes = (0..200).map(|i| format!("insert into w values ({i})")).collect::<Vec<_>>().join(";\n");
    let writes = format!("begin;\n{writes};\ncommit");
    s.add("run_writes_200", "a script of 200 inserts runs in one transaction (one write mark for the run)", 100, Some((202.0, "statements")), move || {
        run(&writes)
    });
    for suffix in ["", "-wal", "-shm", "-journal"] {
        s.temp_files.push(std::path::PathBuf::from(format!("{}{suffix}", path.display())));
    }
}
