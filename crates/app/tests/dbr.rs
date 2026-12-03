//! `dbr` (`databrain query`): SQL from a terminal on saved connections,
//! with their rules: production asks (refused without a terminal unless
//! --yes), read-only refuses writes, `:name` values, a table capped at 1,000
//! rows, every row as CSV, and the runs in the history as the terminal's.

use std::sync::Arc;

use databrain_app::api::{self, AppState, SaveConnectionArgs};
use databrain_app::cli::query::{Answer, Io, Terminal, parse, run_with};
use databrain_auth::{AuthMethod, MemoryStore};
use databrain_connector_core::{ConnectionConfig, ConnectorKind};
use databrain_query_engine::{EventSink, JobEvent};
use databrain_workspace::{ConnectionProfile, EnvTag, Origin, Workspace};

struct Quiet;
impl EventSink for Quiet {
    fn emit(&self, _: JobEvent) {}
}

struct NoUi;
impl databrain_app::ai_api::UiBridge for NoUi {
    fn emit(&self, _: &str, _: serde_json::Value) {}
    fn open_url(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn state() -> AppState {
    AppState::new(Arc::new(Workspace::open_in_memory().unwrap()), Arc::new(MemoryStore::default()), Arc::new(Quiet), Arc::new(NoUi))
}

fn sqlite(st: &AppState, name: &str, path: &std::path::Path, env: EnvTag, read_only: bool) {
    let mut c = ConnectionConfig::new(ConnectorKind::Sqlite, AuthMethod::None);
    c.file_path = Some(path.to_string_lossy().into_owned());
    c.read_only = read_only;
    let profile = ConnectionProfile {
        id: String::new(),
        name: name.into(),
        config: c,
        color: None,
        env,
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    api::save_connection(st, SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();
}

/// `dbr <args>` with `answer` to a question: the exit code, what it printed, its messages.
async fn dbr_full(st: &AppState, args: &[&str], tty: bool, answer: Answer, cancel: databrain_connector_core::CancellationToken) -> (u8, String, String) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let opts = parse(&args, |p| p.is_file() || p.is_dir()).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let ask = move |_: &str| answer;
    let code = run_with(st, opts, Io { out: &mut out, err: &mut err, ask: &ask, cancel }, Terminal { out: tty, width: 120 }).await;
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// `dbr <args>` without a terminal to ask in: the exit code and what it printed.
async fn dbr(st: &AppState, args: &[&str], tty: bool) -> (u8, String) {
    let (code, out, _) = dbr_full(st, args, tty, Answer::NoTerminal, Default::default()).await;
    (code, out)
}

#[tokio::test(flavor = "multi_thread")]
async fn dbr_runs_sql_with_each_connections_rules() {
    let dir = tempfile::tempdir().unwrap();
    let st = state();
    sqlite(&st, "Sales", &dir.path().join("sales.db"), EnvTag::Dev, false);
    sqlite(&st, "Prod", &dir.path().join("prod.db"), EnvTag::Prod, false);
    // Read-only, on the same file as Sales (a read-only connection doesn't create its file).
    sqlite(&st, "Archive", &dir.path().join("sales.db"), EnvTag::None, true);

    // A table in the terminal: the rows, numbers to the right, the footer.
    let (code, _) = dbr(&st, &["-c", "sales", "-i", "create table t (id integer, name text); insert into t values (1, 'a'), (2, null)"], true).await;
    assert_eq!(code, 0);
    let (code, out) = dbr(&st, &["-c", "Sales", "-i", "select id, name from t order by id"], true).await;
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("id │ name") && out.contains(" 2 │ NULL") && out.contains("2 rows · Sales"), "{out}");
    // :name values.
    let (code, out) = dbr(&st, &["-c", "Sales", "-i", "-p", "id=2", "--csv", "select id from t where id = :id"], true).await;
    assert_eq!((code, out.as_str()), (0, "id\n2\n"));

    // Production: a write asks; without a terminal it is refused unless --yes.
    let (code, _) = dbr(&st, &["-c", "Prod", "-i", "--yes", "create table p (id integer)"], false).await;
    assert_eq!(code, 0);
    let (code, _) = dbr(&st, &["-c", "Prod", "-i", "insert into p values (1)"], false).await;
    assert_eq!(code, 2, "refused without a terminal");
    let (_, out) = dbr(&st, &["-c", "Prod", "-i", "--csv", "select count(*) as n from p"], false).await;
    assert_eq!(out, "n\n0\n", "nothing written");
    let (code, _) = dbr(&st, &["-c", "Prod", "-i", "--yes", "insert into p values (1)"], false).await;
    assert_eq!(code, 0);
    let (_, out) = dbr(&st, &["-c", "Prod", "-i", "--csv", "select count(*) as n from p"], false).await;
    assert_eq!(out, "n\n1\n");

    // Asked in a terminal: no leaves it, yes runs it.
    let (code, _, err) = dbr_full(&st, &["-c", "Prod", "-i", "insert into p values (2)"], false, Answer::No, Default::default()).await;
    assert_eq!(code, 2, "{err}");
    let (code, _, _) = dbr_full(&st, &["-c", "Prod", "-i", "insert into p values (2)"], false, Answer::Yes, Default::default()).await;
    assert_eq!(code, 0);
    let (_, out) = dbr(&st, &["-c", "Prod", "-i", "--csv", "select count(*) as n from p"], false).await;
    assert_eq!(out, "n\n2\n");

    // Read-only refuses the write, --yes or not, and says why.
    let (code, _, err) = dbr_full(&st, &["-c", "Archive", "-i", "--yes", "create table x (id integer)"], false, Answer::Yes, Default::default()).await;
    assert_ne!(code, 0);
    assert!(err.to_lowercase().contains("read-only"), "{err}");
    let (code, out) = dbr(&st, &["-c", "Archive", "-i", "--csv", "select count(*) as n from sqlite_master where name = 'x'"], false).await;
    assert_eq!((code, out.as_str()), (0, "n\n0\n"), "reads are fine, and nothing was created");

    // A table shows at most 1,000 rows; CSV every row.
    let many = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 1500) select i from n";
    let (code, out) = dbr(&st, &["-c", "Sales", "-i", "--limit", "1000", many], true).await;
    assert_eq!(code, 0);
    assert!(out.contains("1000 rows (more not read"), "{}", out.lines().last().unwrap_or(""));
    let (code, _) = dbr(&st, &["-c", "Sales", "-i", "--limit", "1001", many], true).await;
    assert_eq!(code, 2);
    let (code, out) = dbr(&st, &["-c", "Sales", "-i", "--csv", many], true).await;
    assert_eq!((code, out.lines().count()), (0, 1501));

    // A :name without a value: a bad command line (2), before anything runs.
    let (code, _, err) = dbr_full(&st, &["-c", "Sales", "-i", "select * from t where id = :id"], false, Answer::No, Default::default()).await;
    assert_eq!(code, 2);
    assert!(err.contains(":id"), "{err}");
    // Ctrl-C: stopped (130), nothing printed.
    let stop = databrain_connector_core::CancellationToken::new();
    stop.cancel();
    let (code, out, _) = dbr_full(&st, &["-c", "Sales", "-i", "--csv", many], false, Answer::No, stop).await;
    assert_eq!((code, out.as_str()), (130, ""));

    // A failed statement: exit 1.
    let (code, _) = dbr(&st, &["-c", "Sales", "-i", "select * from nope"], false).await;
    assert_eq!(code, 1);

    // In the history as the terminal's.
    let origins: Vec<Origin> = st.workspace.list_history(&Default::default()).unwrap().into_iter().map(|h| h.origin).collect();
    assert!(origins.contains(&Origin::Cli), "{origins:?}");
}

/// Data files go to the local DuckDB by their full path (the history's SQL
/// runs again from anywhere); a folder is data, whatever its name; JSON
/// keeps every column and every digit.
#[cfg(feature = "duckdb-engine")]
#[tokio::test(flavor = "multi_thread")]
async fn dbr_reads_data_files_and_folders() {
    let dir = tempfile::tempdir().unwrap();
    let st = state();
    let csv = dir.path().join("orders.csv");
    std::fs::write(&csv, "id,total\n1,120.50\n2,35.00\n").unwrap();
    let rel = pathdiff(&csv);
    let (code, out) = dbr(&st, &["-i", "--json", &rel], false).await;
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.lines().count(), 2, "{out}");
    let sql: Vec<String> = st.workspace.list_history(&Default::default()).unwrap().into_iter().map(|h| h.sql).collect();
    assert!(
        sql.iter().any(|s| s.contains(&csv.canonicalize().unwrap().to_string_lossy().to_string())
            || s.contains(&std::path::absolute(&csv).unwrap().to_string_lossy().to_string())),
        "{sql:?}"
    );

    // A folder named without a dot (Parquet files in it) is data, not SQL.
    let folder = dir.path().join("events");
    std::fs::create_dir(&folder).unwrap();
    let target = folder.join("part-0.parquet");
    let (code, _) = dbr(&st, &["-i", &format!("COPY (SELECT 1 AS a, 2 AS b) TO '{}' (FORMAT parquet)", target.display())], false).await;
    assert_eq!(code, 0);
    let (code, out, err) = dbr_full(&st, &["-i", "--csv", &folder.to_string_lossy()], false, Answer::No, Default::default()).await;
    assert_eq!((code, out.as_str()), (0, "a,b\n1,2\n"), "{err}");

    // JSON: two columns of one name both kept; digits a double can't hold stay text.
    let (code, out) =
        dbr(&st, &["-i", "--json", "select 1 as id, 2 as id, 0.1000000000000000055::decimal(38,19) as d, 123456789012345678901234::hugeint as h"], false).await;
    assert_eq!(code, 0);
    assert_eq!(out, "{\"id\":1,\"id_2\":2,\"d\":\"0.1000000000000000055\",\"h\":\"123456789012345678901234\"}\n");

    // Ctrl-C before anything ran: no statement runs, nothing printed (130),
    // for SQL on the local DuckDB (no -c) and for a data file alike.
    let n = |st: &AppState| st.workspace.list_history(&Default::default()).unwrap().len();
    let before = n(&st);
    // A run started and stopped before its statement writes no history,
    // but still ends with JobFinished: none comes when it never starts.
    let mut events = st.hub.subscribe();
    for args in [vec!["-i", "--csv", "select 1 as x"], vec!["-i", "--csv", rel.as_str()]] {
        let stop = databrain_connector_core::CancellationToken::new();
        stop.cancel();
        let (code, out, _) = dbr_full(&st, &args, false, Answer::No, stop).await;
        assert_eq!((code, out.as_str()), (130, ""), "{args:?}");
    }
    // The run tells its waiter before the hub: a moment for a late one.
    // (Only a stopped one counts: the --json query above may still end on
    // the hub; a stopped run that finished its statement writes history.)
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    while let Ok(ev) = events.try_recv() {
        assert!(!matches!(ev, JobEvent::JobFinished { status: databrain_workspace::RunStatus::Cancelled, .. }), "a run started: {ev:?}");
    }
    assert_eq!(n(&st), before, "nothing ran, so nothing is in the history");
}

/// Every format dbr reads, typed as a user types it (relative, any case,
/// a space in the name): its rows printed, never the name run as SQL.
#[tokio::test(flavor = "multi_thread")]
async fn dbr_reads_every_data_format() {
    let ext = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/duckdb-extensions");
    if ext.is_dir() {
        databrain_connector_duckdb::set_extension_dir(Some(ext.to_string_lossy().into_owned()));
    }
    let dir = tempfile::tempdir().unwrap();
    let st = state();
    let rows = [
        ("test.csv", "id,name\n1,a\n2,b\n"),
        ("Test Data.CSV", "id,name\n1,a\n2,b\n"),
        ("test.tsv", "id\tname\n1\ta\n2\tb\n"),
        ("test.json", r#"[{"id":1,"name":"a"},{"id":2,"name":"b"}]"#),
        ("test.jsonl", "{\"id\":1,\"name\":\"a\"}\n{\"id\":2,\"name\":\"b\"}\n"),
        ("test.ndjson", "{\"id\":1,\"name\":\"a\"}\n{\"id\":2,\"name\":\"b\"}\n"),
        ("test.psv", "id|name\n1|a\n2|b\n"),
        ("test.txt", "id,name\n1,a\n2,b\n"),
    ];
    for (name, text) in rows {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    let pq = dir.path().join("test.parquet");
    let (code, _) =
        dbr(&st, &["-i", &format!("COPY (SELECT * FROM (VALUES (1, 'a'), (2, 'b')) t(id, name)) TO '{}' (FORMAT parquet)", pq.display())], false).await;
    assert_eq!(code, 0);
    std::fs::copy(&pq, dir.path().join("test.pq")).unwrap();
    // Compressed, any case: DuckDB writes them, then copied under upper-case names
    // (another name: on macOS and Windows the case alone names the same file).
    let values = "SELECT * FROM (VALUES (1, 'a'), (2, 'b')) t(id, name)";
    for (name, opts) in [
        ("test.csv.gz", "FORMAT csv, COMPRESSION gzip"),
        ("test.tsv.zst", "FORMAT csv, DELIMITER '\t', COMPRESSION zstd"),
        ("test.jsonl.gz", "FORMAT json, COMPRESSION gzip"),
    ] {
        let to = dir.path().join(name);
        let (code, out) = dbr(&st, &["-i", &format!("COPY ({values}) TO '{}' ({opts})", to.display())], false).await;
        assert_eq!(code, 0, "{name}: {out}");
        std::fs::copy(&to, dir.path().join(format!("UP_{}", name.to_uppercase()))).unwrap();
    }
    let mut wb = rust_xlsxwriter::Workbook::new();
    let s = wb.add_worksheet();
    s.write_string(0, 0, "id").unwrap();
    s.write_string(0, 1, "name").unwrap();
    for (r, n) in [(1u32, "a"), (2, "b")] {
        s.write_number(r, 0, r as f64).unwrap();
        s.write_string(r, 1, n).unwrap();
    }
    wb.save(dir.path().join("test.xlsx")).unwrap();

    let more =
        ["test.parquet", "test.pq", "test.xlsx", "test.csv.gz", "UP_TEST.CSV.GZ", "test.tsv.zst", "UP_TEST.TSV.ZST", "test.jsonl.gz", "UP_TEST.JSONL.GZ"];
    for name in rows.iter().map(|r| r.0).chain(more) {
        let typed = pathdiff(&dir.path().join(name));
        let (code, out, err) = dbr_full(&st, &["-i", "--csv", &typed], false, Answer::No, Default::default()).await;
        assert_eq!(code, 0, "{name}: {err}");
        // Excel keeps every number as a double.
        let want = if name.ends_with(".xlsx") { "id,name\n1.0,a\n2.0,b\n" } else { "id,name\n1,a\n2,b\n" };
        assert_eq!(out, want, "{name}: {err}");
    }
}

/// `-c` takes the exact name: a part of one or a typo runs nothing (it once
/// ran on the only connection holding it); a connection that can't be
/// reached is named, and the run stops there.
#[tokio::test(flavor = "multi_thread")]
async fn the_connection_is_the_one_named() {
    let dir = tempfile::tempdir().unwrap();
    let st = state();
    sqlite(&st, "Sales", &dir.path().join("sales.db"), EnvTag::None, false);
    // A server nothing listens on.
    let mut c = ConnectionConfig::new(ConnectorKind::Postgres, AuthMethod::None);
    c.host = Some("127.0.0.1".into());
    c.port = Some(1);
    c.database = Some("x".into());
    let profile = ConnectionProfile {
        id: String::new(),
        name: "Unreachable PG".into(),
        config: c,
        color: None,
        env: EnvTag::None,
        folder_id: None,
        has_secret: false,
        ai_policy: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    api::save_connection(&st, SaveConnectionArgs { profile, secret: None, clear_secret: false, extra_secrets: Default::default() }).unwrap();

    for typed in ["sale", "Saels", "pg"] {
        let (code, out, err) = dbr_full(&st, &["-c", typed, "-i", "select 1"], false, Answer::No, Default::default()).await;
        assert_eq!((code, out.as_str()), (2, ""), "{typed}: {err}");
        assert!(err.contains(&format!("no connection named \"{typed}\"")) && err.contains("did you mean"), "{typed}: {err}");
    }
    assert!(st.workspace.list_history(&Default::default()).unwrap().is_empty(), "nothing ran");

    // Checked before the first statement (a script's header isn't printed);
    // said once, the rest on it skipped, data files read all the same.
    let csv = dir.path().join("d.csv");
    std::fs::write(&csv, "a\n1\n").unwrap();
    let csv = pathdiff(&csv);
    for tty in [true, false] {
        let (code, out, err) =
            dbr_full(&st, &["-c", "unreachable pg", "-i", "select 1; select 2", "select 3", &csv], tty, Answer::No, Default::default()).await;
        assert_eq!(code, 1, "{err}");
        assert!(err.starts_with("dbr: couldn't connect to \"Unreachable PG\": "), "{err}");
        assert_eq!(err.matches("couldn't connect").count(), 1, "said once: {err}");
        assert!(!out.contains("statement") && out.contains('1'), "only the CSV's rows: {out}");
    }
    // A statement failing on a connection that opened is that statement's error.
    let (code, _, err) = dbr_full(&st, &["-c", "Sales", "-i", "select * from no_such_table"], false, Answer::No, Default::default()).await;
    assert_eq!(code, 1);
    assert!(err.contains("statement 1") && !err.contains("couldn't connect"), "{err}");
}

/// `-x`: each row as a record with its values whole, even piped; a table
/// cuts them at 40 characters.
#[tokio::test(flavor = "multi_thread")]
async fn expanded_rows_show_long_values_whole() {
    let st = state();
    let long = "x".repeat(300);
    let sql = format!("select 1 as id, '{long}' as body, null as note");
    let (code, table) = dbr(&st, &["-i", &sql], true).await;
    assert_eq!(code, 0);
    assert!(table.contains('…') && !table.contains(&long), "{table}");
    for tty in [true, false] {
        let (code, out) = dbr(&st, &["-i", "-x", &sql], tty).await;
        assert_eq!(code, 0, "{out}");
        let body: String = out.lines().filter(|l| l.starts_with("body") || l.starts_with("     ")).map(|l| l.split_once("│ ").unwrap().1).collect();
        assert_eq!(body, long, "{out}");
        assert!(out.starts_with("── row 1 ──\nid   │ 1\n") && out.contains("note │ NULL\n") && out.contains("1 row · "), "{out}");
    }
}

/// `p` relative to the current directory when it can be (as a user types it).
fn pathdiff(p: &std::path::Path) -> String {
    let cwd = std::env::current_dir().unwrap();
    let mut up = std::path::PathBuf::new();
    let mut base = cwd.as_path();
    loop {
        if let Ok(rest) = p.strip_prefix(base) {
            return up.join(rest).to_string_lossy().into_owned();
        }
        match base.parent() {
            Some(b) => {
                base = b;
                up.push("..");
            }
            None => return p.to_string_lossy().into_owned(),
        }
    }
}

/// CSV, JSON and TSV are printed as the rows are read: the first rows come
/// while the query still runs, and a reader that falls behind holds it up
/// (a few batches queue, no more).
#[tokio::test(flavor = "multi_thread")]
async fn rows_come_while_the_query_runs() {
    let st = state();
    let dir = tempfile::tempdir().unwrap();
    sqlite(&st, "Big", &dir.path().join("big.db"), EnvTag::None, false);
    let conn = st.workspace.list_connections().unwrap().into_iter().find(|c| c.name == "Big").unwrap();
    let (tap, mut rx) = st.engine.tap_rows("cli:tapped");
    let engine = st.engine.clone();
    let hub = st.hub.clone();
    let req = databrain_query_engine::RunRequest {
        connection_id: conn.id.clone(),
        tab_id: "cli:tapped".into(),
        sql: "with recursive c(i) as (select 1 union all select i + 1 from c where i < 200000) select i from c".into(),
        base_offset: 0,
        row_limit: None,
        confirmed: false,
        origin: Origin::Cli,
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
    let run = tokio::spawn(async move { engine.run_and_wait(&hub, req, None).await });
    let first = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv()).await.unwrap().unwrap();
    assert_eq!(first.index, 0);
    assert!(first.batch.num_rows() > 0);
    // Not read further: the query waits for the reader.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!run.is_finished(), "the query ran on without its reader");
    // Read to the end: every row, in order, then the run ends.
    let mut rows = first.batch.num_rows();
    while let Some(b) = rx.recv().await {
        rows += b.batch.num_rows();
        if rows >= 200_000 {
            break;
        }
    }
    assert_eq!(rows, 200_000);
    let out = run.await.unwrap().unwrap();
    assert_eq!(out[0].result.as_ref().unwrap().total_rows, 200_000);
    drop(tap);
}

/// What `dbr --csv` is handed is the stored result exactly: for a result
/// that moved to disk (every row, in order, as `for_each_batch` reads it),
/// and for one cut by the row limit (never more rows than it keeps).
#[tokio::test(flavor = "multi_thread")]
async fn tapped_rows_are_the_stored_result() {
    use databrain_connector_core::arrow::compute::concat_batches;
    let st = state();
    let dir = tempfile::tempdir().unwrap();
    api::set_results_spill(&st.engine, dir.path());
    st.engine.outputs().set_budget(0); // the 16 MB floor: 8 MB per result
    sqlite(&st, "Big", &dir.path().join("big.db"), EnvTag::None, false);
    let conn = st.workspace.list_connections().unwrap().into_iter().find(|c| c.name == "Big").unwrap();
    // About 22 MB: past a result's 8 MB, so it continues on disk.
    let sql = "with recursive c(i) as (select 1 union all select i + 1 from c where i < 200000) \
               select i, substr(replace(hex(zeroblob(50)), '0', 'x'), 1, 100) || i as s from c";
    for (n, limit) in [(200_000, None), (1234, Some(1234))] {
        let tab = format!("cli:tapped{n}");
        let (tap, mut rx) = st.engine.tap_rows(&tab);
        let req = databrain_query_engine::RunRequest {
            connection_id: conn.id.clone(),
            tab_id: tab.clone(),
            sql: sql.into(),
            base_offset: 0,
            row_limit: limit,
            confirmed: false,
            origin: Origin::Cli,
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
        let run = {
            let (engine, hub) = (st.engine.clone(), st.hub.clone());
            tokio::spawn(async move { engine.run_and_wait(&hub, req, None).await })
        };
        let mut run = std::pin::pin!(run);
        let mut tapped = Vec::new();
        let out = loop {
            tokio::select! {
                b = rx.recv() => tapped.extend(b.map(|b| b.batch)),
                out = &mut run => break out.unwrap().unwrap(),
            }
        };
        while let Ok(b) = rx.try_recv() {
            tapped.push(b.batch);
        }
        drop(tap);
        let info = out[0].result.clone().unwrap_or_else(|| panic!("{:?}", out[0].error));
        assert_eq!(info.on_disk, limit.is_none(), "{info:?}");
        assert_eq!(info.total_rows, n);
        assert_eq!(info.truncated, limit.is_some());
        let rs = st.engine.results().get(&info.id).unwrap();
        let schema = rs.lock().schema();
        let mut stored = Vec::new();
        databrain_result_store::for_each_batch(&rs, &Default::default(), 10_000, &mut |b| {
            stored.push(b);
            Ok(())
        })
        .unwrap();
        let tapped_rows: usize = tapped.iter().map(|b| b.num_rows()).sum();
        assert_eq!(tapped_rows, info.total_rows, "{limit:?}: as many rows as the result keeps");
        assert_eq!(concat_batches(&schema, &tapped).unwrap(), concat_batches(&schema, &stored).unwrap(), "{limit:?}");
    }
}

/// A reader that goes away (`dbr --csv … | head`) stops the query, and
/// dbr ends quietly (exit 0), as a pipe expects.
#[tokio::test(flavor = "multi_thread")]
async fn a_reader_that_goes_away_stops_the_query() {
    struct Head(usize);
    impl std::io::Write for Head {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
            }
            self.0 -= 1;
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let st = state();
    let dir = tempfile::tempdir().unwrap();
    sqlite(&st, "Big", &dir.path().join("big.db"), EnvTag::None, false);
    let args: Vec<String> = ["-c", "Big", "-i", "--csv", "with recursive c(i) as (select 1 union all select i + 1 from c where i < 100000000) select i from c"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let opts = parse(&args, |_| false).unwrap();
    let (mut out, mut err) = (Head(1), Vec::new());
    let ask = |_: &str| Answer::NoTerminal;
    let started = std::time::Instant::now();
    let code = run_with(&st, opts, Io { out: &mut out, err: &mut err, ask: &ask, cancel: Default::default() }, Terminal { out: false, width: 120 }).await;
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "the query wasn't stopped: {:?}", started.elapsed());
}

/// A combined query runs without `-c` (its parts name their connections);
/// with `-c` it is refused before anything runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_combined_query_names_its_own_connections() {
    let dir = tempfile::tempdir().unwrap();
    let st = state();
    sqlite(&st, "Sales", &dir.path().join("sales.db"), EnvTag::Dev, false);
    sqlite(&st, "CRM", &dir.path().join("crm.db"), EnvTag::Dev, false);
    assert_eq!(dbr(&st, &["-c", "Sales", "-i", "create table o (id integer, c integer); insert into o values (1, 10), (2, 20)"], false).await.0, 0);
    assert_eq!(dbr(&st, &["-c", "CRM", "-i", "create table c (id integer, name text); insert into c values (10, 'Ann'), (20, 'Bo')"], false).await.0, 0);
    let q = "with o as (@Sales select * from o), c as (@crm select * from c) select c.name from o join c on c.id = o.c order by 1";
    let (code, out) = dbr(&st, &["-i", "--csv", q], false).await;
    assert_eq!((code, out.as_str()), (0, "name\nAnn\nBo\n"));
    let (code, _, err) = dbr_full(&st, &["-c", "Sales", "-i", q], false, Answer::NoTerminal, Default::default()).await;
    assert_eq!(code, 2);
    assert!(err.contains("names its connections itself: leave out -c"), "{err}");
}
