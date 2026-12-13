//! MongoDB connector (official `mongodb` driver).
//!
//! Explorer: databases are the schemas, collections and views the tables.
//! Queries: mongosh-style calls or JSON database commands (see [`shell`]);
//! documents stream as rows, top-level fields as columns, nested documents
//! and arrays as JSON text (`databrain_connector_core::documents`).
//! Describe samples documents to list fields and their types.

pub mod analyze;
pub mod shell;

pub use analyze::analyze;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use databrain_auth::{AuthMethodKind, Credential, CredentialSource};
use databrain_connector_core::documents::{Cell, Row, RowBatcher};
use databrain_connector_core::{
    Capabilities, ColumnInfo, ConnectionConfig, Connector, ConnectorError, ConnectorInfo, ConnectorKind, DbObject, ExecOptions, ExecSummary, FieldSpec,
    IndexInfo, ObjectDetail, ObjectKind, QueryStream, Result, SchemaInfo, Session, StreamEvent, StreamSender, TableLayout, Value,
};
use futures::StreamExt;
use mongodb::bson::{Bson, Document, doc};
use mongodb::options::ClientOptions;
use secrecy::ExposeSecret;

use shell::Output;

#[derive(Debug, Default)]
pub struct MongoConnector;

const SAMPLE: i64 = 200;

#[async_trait]
impl Connector for MongoConnector {
    fn validate(&self, cfg: &ConnectionConfig) -> std::result::Result<(), String> {
        if cfg.opt("uri").is_none() && cfg.host.as_deref().is_none_or(|h| h.trim().is_empty()) {
            return Err("Enter a host or a connection string (mongodb://… or mongodb+srv://…)".into());
        }
        if cfg.ssh.is_some() && cfg.opt("uri").is_some() {
            return Err("An SSH tunnel needs the host and port; leave the connection string empty".into());
        }
        Ok(())
    }

    fn info(&self) -> ConnectorInfo {
        ConnectorInfo {
            kind: ConnectorKind::Mongodb,
            traits: ConnectorKind::Mongodb.traits(),
            display_name: "MongoDB",
            default_port: Some(27017),
            uses_file: false,
            auth_methods: vec![AuthMethodKind::Password, AuthMethodKind::None],
            capabilities: Capabilities { ssh: true },
            fields: vec![
                FieldSpec::new("uri", "Connection string")
                    .placeholder("mongodb+srv://cluster0.example.net/ (optional)")
                    .help("Overrides host and port; the user and password below are added to it. Atlas: copy it from Connect → Drivers."),
                FieldSpec::new("host", "Host").placeholder("localhost"),
                FieldSpec::new("port", "Port").placeholder("27017"),
                FieldSpec::new("database", "Database")
                    .placeholder("(all databases)")
                    .help("Default database for db.… commands; empty lists every database you can read"),
                FieldSpec::new("auth_source", "Authentication database").placeholder("admin"),
                FieldSpec::new("tls", "TLS").placeholder("false").help("true for TLS (mongodb+srv:// uses TLS already)"),
            ],
            note: Some("Queries are mongosh-style (db.orders.find({status: \"A\"}).limit(10)) or a JSON command ({\"find\": \"orders\"})."),
        }
    }

    async fn connect(&self, cfg: &ConnectionConfig, creds: Arc<dyn CredentialSource>) -> Result<Box<dyn Session>> {
        let uri = match cfg.opt("uri") {
            Some(u) => u.to_string(),
            None => {
                let host = cfg.host_or_default().trim();
                let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
                let mut u = format!("mongodb://{host}:{}/", cfg.port.unwrap_or(27017));
                if cfg.opt("tls").is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1") {
                    u.push_str("?tls=true");
                }
                u
            }
        };
        let mut o = ClientOptions::parse(&uri).await.map_err(|e| {
            // user:password@ in the string: reserved characters must be percent-encoded there.
            let has_userinfo = uri.split_once("://").is_some_and(|(_, r)| r.contains('@'));
            let hint = if has_userinfo {
                " If the password contains @ : / ? # [ ] or %, percent-encode it in the connection string (@ is %40), or leave the user and password out of the string and enter them in the fields below."
            } else {
                ""
            };
            ConnectorError::config(format!("Invalid connection string: {e}.{hint}"))
        })?;
        o.app_name = Some("DataBrain".into());
        o.connect_timeout.get_or_insert(Duration::from_secs(15));
        o.server_selection_timeout.get_or_insert(Duration::from_secs(15));
        if let Credential::Password { user, password } = creds.get().await? {
            if !user.trim().is_empty() {
                let mut c = o.credential.take().unwrap_or_default();
                c.username = Some(user);
                c.password = Some(password.expose_secret().to_string());
                if let Some(src) = cfg.opt("auth_source") {
                    c.source = Some(src.to_string());
                }
                o.credential = Some(c);
            }
        } else if let (Some(src), Some(c)) = (cfg.opt("auth_source"), o.credential.as_mut()) {
            c.source = Some(src.to_string());
        }
        let database = cfg.database.clone().filter(|d| !d.trim().is_empty()).or_else(|| o.default_database.clone());
        let client = mongodb::Client::with_options(o).map_err(err)?;
        let s = MongoSession { client, database, tags: Default::default() };
        // Fail now (wrong host, password…) rather than on the first query.
        s.ping().await?;
        Ok(Box::new(s))
    }
}

fn err(e: mongodb::error::Error) -> ConnectorError {
    use mongodb::error::ErrorKind as K;
    let msg = e.to_string();
    match *e.kind {
        K::Authentication { .. } => ConnectorError::new(databrain_connector_core::ErrorKind::Auth, format!("Sign-in failed: {msg}")),
        K::ServerSelection { .. } | K::Io(_) | K::DnsResolve { .. } | K::ConnectionPoolCleared { .. } => ConnectorError::connection(msg),
        _ => ConnectorError::query(msg),
    }
}

/// A user that may not read `system.profile` or set the profiler
/// (Unauthorized, 13): the role to grant.
fn profile_refusal(e: &mongodb::error::Error, run: &databrain_connector_core::RunRef, db: &str) -> Option<databrain_connector_core::ServerDetails> {
    let code = match &*e.kind {
        mongodb::error::ErrorKind::Command(c) => c.code,
        _ => return None,
    };
    (code == 13).then(|| refused_profile(run, db))
}

fn refused_profile(run: &databrain_connector_core::RunRef, db: &str) -> databrain_connector_core::ServerDetails {
    let user = run.user.clone().filter(|u| !u.is_empty()).unwrap_or_else(|| "your_user".into());
    databrain_connector_core::ServerDetails::Missing {
        message: format!("Your user can't read the profiler's record (system.profile) of the database {db}."),
        grant: Some(format!(
            "use {db}\ndb.grantRolesToUser({}, [{{ role: 'dbAdmin', db: {} }}])",
            serde_json::to_string(&user).unwrap_or_default(),
            serde_json::to_string(db).unwrap_or_default()
        )),
    }
}

/// Server details from a `system.profile` document.
fn profile_details(d: &Document) -> databrain_connector_core::ServerDetails {
    use databrain_connector_core::DetailItem;
    let num = |k: &str| match d.get(k) {
        Some(Bson::Int32(n)) => Some(n.to_string()),
        Some(Bson::Int64(n)) => Some(n.to_string()),
        Some(Bson::Double(n)) => Some(n.to_string()),
        _ => None,
    };
    let mut items = Vec::new();
    for (label, key) in
        [("Time (ms)", "millis"), ("Documents examined", "docsExamined"), ("Keys examined", "keysExamined"), ("Documents returned", "nreturned")]
    {
        if let Some(value) = num(key) {
            items.push(DetailItem { label: label.into(), value });
        }
    }
    if let Ok(p) = d.get_str("planSummary") {
        items.push(DetailItem { label: "Plan".into(), value: p.to_string() });
    }
    databrain_connector_core::ServerDetails::Found { source: "system.profile".into(), items, note: None }
}

pub struct MongoSession {
    client: mongodb::Client,
    /// The connection's database (`db.` refers to it).
    database: Option<String>,
    /// Whether the server takes a `comment` on every command (4.4+), so a
    /// command can be found and stopped on the server; read once.
    tags: Arc<tokio::sync::OnceCell<bool>>,
}

/// A command's `comment` (a unique tag) when the server takes one on every
/// command and the user didn't write their own: Stop finds the command by it.
fn tag_command(cmd: &mut Document, tag: &str, tags: bool) {
    if tags && !cmd.contains_key("comment") {
        cmd.insert("comment", tag);
    }
}

/// Stop the commands tagged `tag` on the server: found among this user's own
/// operations (`$currentOp`; a `getMore` of its cursor carries the tag of
/// the command that opened it) and killed (`killOp`; a user may always
/// kill their own operations). Best effort, a few seconds at most.
async fn kill_tagged(client: &mongodb::Client, tag: &str) {
    let admin = client.database("admin");
    let find = async {
        let pipeline = vec![
            doc! {"$currentOp": {"allUsers": false, "idleConnections": false}},
            doc! {"$match": {"$or": [{"command.comment": tag}, {"cursor.originatingCommand.comment": tag}, {"originatingCommand.comment": tag}]}},
        ];
        let mut ops = Vec::new();
        if let Ok(mut cur) = admin.aggregate(pipeline).await {
            while let Some(Ok(op)) = cur.next().await {
                if let Some(id) = op.get("opid") {
                    ops.push(id.clone());
                }
            }
        }
        for id in ops {
            let _ = admin.run_command(doc! {"killOp": 1, "op": id}).await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), find).await;
}

/// Whether the server takes `comment` on every command (MongoDB 4.4+).
async fn takes_comments(client: &mongodb::Client) -> bool {
    let Ok(d) = client.database("admin").run_command(doc! {"buildInfo": 1}).await else { return false };
    let v: Vec<u32> = d.get_str("version").unwrap_or("0").split('.').filter_map(|p| p.parse().ok()).collect();
    (v.first().copied().unwrap_or(0), v.get(1).copied().unwrap_or(0)) >= (4, 4)
}

impl MongoSession {
    fn db(&self, name: Option<&str>) -> Result<mongodb::Database> {
        let n = name
            .map(str::to_string)
            .or_else(|| self.database.clone())
            .ok_or_else(|| ConnectorError::query("No database chosen: start with `use <database>` or set the connection's database"))?;
        Ok(self.client.database(&n))
    }

    async fn sample(&self, db: &str, coll: &str) -> Result<Vec<Document>> {
        let c = self.client.database(db).collection::<Document>(coll);
        let mut cur = c.aggregate([doc! {"$sample": {"size": SAMPLE}}]).await.map_err(err)?;
        let mut out = Vec::new();
        while let Some(d) = cur.next().await {
            out.push(d.map_err(err)?);
        }
        Ok(out)
    }
}

/// Top-level fields of a document as cells.
fn row_of(d: Document) -> Row {
    d.into_iter().map(|(k, v)| (k, cell(v))).collect()
}

fn cell(v: Bson) -> Cell {
    match v {
        Bson::Null | Bson::Undefined => Cell::null(),
        Bson::Boolean(b) => Cell::new(Value::Bool(b), "bool"),
        Bson::Int32(i) => Cell::new(Value::Int(i as i64), "int"),
        Bson::Int64(i) => Cell::new(Value::Int(i), "long"),
        Bson::Double(f) => Cell::new(Value::Float(f), "double"),
        Bson::String(s) => Cell::new(Value::Text(s), "string"),
        Bson::ObjectId(o) => Cell::new(Value::Text(o.to_hex()), "objectId"),
        Bson::DateTime(t) => Cell::new(Value::TimestampTz(t.timestamp_millis().saturating_mul(1000)), "date"),
        Bson::Decimal128(d) => Cell::new(Value::Text(d.to_string()), "decimal"),
        Bson::Binary(b) => Cell::new(Value::Bytes(b.bytes), "binData"),
        Bson::Symbol(s) => Cell::new(Value::Text(s), "symbol"),
        Bson::Timestamp(t) => Cell::new(Value::Text(format!("Timestamp({}, {})", t.time, t.increment)), "timestamp"),
        Bson::RegularExpression(r) => Cell::new(Value::Text(format!("/{}/{}", r.pattern, r.options)), "regex"),
        Bson::JavaScriptCode(c) => Cell::new(Value::Text(c), "javascript"),
        Bson::MinKey => Cell::new(Value::Text("MinKey".into()), "minKey"),
        Bson::MaxKey => Cell::new(Value::Text("MaxKey".into()), "maxKey"),
        v @ Bson::Document(_) => Cell::json(&v.into_relaxed_extjson(), "object"),
        v @ Bson::Array(_) => Cell::json(&v.into_relaxed_extjson(), "array"),
        v => Cell::json(&v.into_relaxed_extjson(), "other"),
    }
}

/// MongoDB type name of a value (describe).
fn type_name(v: &Bson) -> &'static str {
    match v {
        Bson::Document(_) => "object",
        Bson::Array(_) => "array",
        other => cell(other.clone()).db_type,
    }
}

async fn emit(tx: &StreamSender, evs: Vec<StreamEvent>) -> bool {
    for e in evs {
        if !tx.send(e).await {
            return false;
        }
    }
    true
}

/// Resolves when nobody reads the stream any more.
async fn receiver_gone(tx: &StreamSender) {
    while !tx.is_closed() {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn run(s: &MongoSession, text: &str, opts: &ExecOptions, tx: &StreamSender, tag: &str) -> Result<()> {
    let mut plan = shell::parse(text, opts.max_rows).map_err(ConnectorError::query)?;
    let db = s.db(plan.db.as_deref())?;
    let tags = *s.tags.get_or_init(|| takes_comments(&s.client)).await;
    tag_command(&mut plan.command, tag, tags);
    // Its tag, for the trace (`system.profile` finds it). A comment the user
    // wrote is their text: not kept.
    if plan.command.get_str("comment") == Ok(tag) {
        tx.send(StreamEvent::Server(databrain_connector_core::ServerReport::id(tag))).await;
    }
    let mut rows = RowBatcher::new(opts.batch_size);
    let max = opts.max_rows.unwrap_or(usize::MAX);
    match plan.output {
        Output::Cursor => {
            let mut cmd = plan.command;
            if !cmd.contains_key("cursor") && cmd.contains_key("aggregate") {
                cmd.insert("cursor", doc! {});
            }
            let mut cur = db.run_cursor_command(cmd).await.map_err(err)?;
            while let Some(d) = cur.next().await {
                if rows.rows() as usize >= max {
                    break;
                }
                if !emit(tx, rows.push(row_of(d.map_err(err)?))?).await {
                    return Ok(());
                }
            }
        }
        Output::Document => {
            let mut d = db.run_command(plan.command).await.map_err(err)?;
            // Results of commands that return a cursor's first batch inline.
            if let Ok(c) = d.get_document("cursor")
                && let Ok(batch) = c.get_array("firstBatch")
            {
                for b in batch.clone() {
                    if let Bson::Document(x) = b {
                        emit(tx, rows.push(row_of(x))?).await;
                    }
                }
                return finish(rows, tx).await;
            }
            d.remove("$clusterTime");
            d.remove("operationTime");
            emit(tx, rows.push(row_of(d))?).await;
        }
        Output::Count => {
            let d = db.run_command(plan.command).await.map_err(err)?;
            let n = d.get("n").and_then(|v| v.as_i64().or_else(|| v.as_i32().map(i64::from)).or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(0);
            emit(tx, rows.push(vec![("count".into(), Cell::new(Value::Int(n), "long"))])?).await;
        }
        Output::Distinct(field) => {
            let d = db.run_command(plan.command).await.map_err(err)?;
            for v in d.get_array("values").cloned().unwrap_or_default() {
                if rows.rows() as usize >= max {
                    break;
                }
                emit(tx, rows.push(vec![(field.clone(), cell(v))])?).await;
            }
        }
        Output::Write => {
            let d = db.run_command(plan.command).await.map_err(err)?;
            if let Ok(errs) = d.get_array("writeErrors") {
                let first = errs.first().and_then(|e| e.as_document()).and_then(|e| e.get_str("errmsg").ok()).unwrap_or("write failed");
                return Err(ConnectorError::query(format!("{first} ({} write errors)", errs.len())));
            }
            let num = |k: &str| d.get(k).and_then(|v| v.as_i32().map(i64::from).or_else(|| v.as_i64()));
            let n = num("nModified").or(num("n")).unwrap_or(0).max(0) as u64;
            if let Ok(up) = d.get_array("upserted") {
                tx.send(StreamEvent::Notice(format!("{} document(s) inserted by upsert", up.len()))).await;
            }
            tx.send(StreamEvent::Done(ExecSummary { rows_affected: Some(n) })).await;
            return Ok(());
        }
    }
    finish(rows, tx).await
}

async fn finish(rows: RowBatcher, tx: &StreamSender) -> Result<()> {
    let evs = rows.finish()?;
    emit(tx, evs).await;
    tx.send(StreamEvent::Done(ExecSummary { rows_affected: None })).await;
    Ok(())
}

#[async_trait]
impl Session for MongoSession {
    fn kind(&self) -> ConnectorKind {
        ConnectorKind::Mongodb
    }

    /// Each command runs on its own; no session transaction is kept open.
    fn transaction_state(&self) -> databrain_connector_core::TxState {
        databrain_connector_core::TxState::None
    }

    /// Server details: the profiler's record of the command, found by its
    /// tag (`comment`) in the connection's database's `system.profile`.
    async fn server_details(&self, run: &databrain_connector_core::RunRef) -> Result<databrain_connector_core::ServerDetails> {
        use databrain_connector_core::ServerDetails;
        // DataBrain's tags: `databrain:<hex>`.
        let Some(tag) = run
            .query_id
            .as_deref()
            .filter(|t| !t.is_empty() && t.len() <= 128 && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':')))
        else {
            return Ok(ServerDetails::NotFound { message: "This command has no tag to find it by (MongoDB before 4.4, or a comment of your own).".into() });
        };
        let Ok(db) = self.db(None) else {
            return Ok(ServerDetails::NotFound {
                message: "The profiler keeps a record per database: set the connection's database to look the command up there.".into(),
            });
        };
        let name = db.name().to_string();
        let level = match db.run_command(doc! {"profile": -1}).await {
            Ok(d) => d.get_i32("was").ok().or_else(|| d.get_f64("was").ok().map(|f| f as i32)).unwrap_or(0),
            Err(e) => return profile_refusal(&e, run, &name).map(Ok).unwrap_or_else(|| Err(err(e))),
        };
        if level == 0 {
            return Ok(ServerDetails::Missing {
                message: format!("The profiler is off for the database {name}, so it keeps no record of commands."),
                grant: Some(format!("use {name}\ndb.setProfilingLevel(1)  // records commands slower than slowms (100 ms by default)")),
            });
        }
        let found = db
            .collection::<Document>("system.profile")
            // The command itself, not a getMore of its cursor.
            .find_one(doc! {"command.comment": tag, "op": {"$ne": "getmore"}})
            .sort(doc! {"ts": -1})
            .await;
        match found {
            Ok(Some(d)) => Ok(profile_details(&d)),
            Ok(None) => Ok(ServerDetails::NotFound {
                message:
                    "Not in system.profile: at level 1 the profiler records only commands slower than slowms (100 ms by default), and keeps the newest ones."
                        .into(),
            }),
            Err(e) => profile_refusal(&e, run, &name).map(Ok).unwrap_or_else(|| Err(err(e))),
        }
    }

    async fn server_version(&self) -> Result<String> {
        let d = self.client.database("admin").run_command(doc! {"buildInfo": 1}).await.map_err(err)?;
        Ok(format!("MongoDB {}", d.get_str("version").unwrap_or("?")))
    }

    async fn ping(&self) -> Result<()> {
        self.client.database("admin").run_command(doc! {"ping": 1}).await.map(|_| ()).map_err(err)
    }

    async fn execute(&self, stmt: databrain_connector_core::Statement<'_>, opts: ExecOptions) -> Result<QueryStream> {
        let sql = stmt.sql();
        let (tx, stream) = QueryStream::channel(4);
        let s = MongoSession { client: self.client.clone(), database: self.database.clone(), tags: self.tags.clone() };
        let text = sql.to_string();
        tokio::spawn(async move {
            // Its tag on the server: Stop (or nobody reading any more) stops
            // the command there, not only here (a dropped open cursor is
            // killed by the driver).
            let tag = format!("databrain:{}", mongodb::bson::oid::ObjectId::new().to_hex());
            let r = tokio::select! {
                r = run(&s, &text, &opts, &tx, &tag) => r,
                _ = opts.cancel.cancelled() => {
                    kill_tagged(&s.client, &tag).await;
                    Err(ConnectorError::cancelled())
                }
                _ = receiver_gone(&tx) => {
                    kill_tagged(&s.client, &tag).await;
                    return;
                }
            };
            if let Err(e) = r {
                tx.send_err(e).await;
            }
        });
        Ok(stream)
    }

    async fn list_schemas(&self) -> Result<Vec<SchemaInfo>> {
        let names = match self.client.list_database_names().authorized_databases(true).await {
            Ok(n) => n,
            // No listDatabases right: the connection's database only.
            Err(e) => match &self.database {
                Some(d) => vec![d.clone()],
                None => return Err(err(e)),
            },
        };
        let mut out: Vec<SchemaInfo> = names
            .into_iter()
            .filter(|n| !matches!(n.as_str(), "config" | "local"))
            .map(|n| SchemaInfo { is_default: self.database.as_deref() == Some(n.as_str()), name: n, catalog: None })
            .collect();
        out.sort_by(|a, b| b.is_default.cmp(&a.is_default).then((a.name == "admin").cmp(&(b.name == "admin"))).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    async fn list_objects(&self, schema: &str) -> Result<Vec<DbObject>> {
        let mut cur = self.client.database(schema).list_collections().await.map_err(err)?;
        let mut out = Vec::new();
        while let Some(c) = cur.next().await {
            let c = c.map_err(err)?;
            if c.name.starts_with("system.") {
                continue;
            }
            let kind = if matches!(c.collection_type, mongodb::results::CollectionType::View) { ObjectKind::View } else { ObjectKind::Table };
            out.push(DbObject { schema: schema.to_string(), name: c.name, kind, comment: None, row_estimate: None });
        }
        out.sort_by(|a, b| a.kind.is_relation().cmp(&b.kind.is_relation()).then(a.name.cmp(&b.name)));
        out.sort_by_key(|o| o.kind == ObjectKind::View);
        Ok(out)
    }

    /// Fields found in a sample of documents, with their types.
    async fn describe(&self, schema: &str, name: &str) -> Result<ObjectDetail> {
        // This collection only (not the database's every collection), its
        // options kept for the DDL below.
        let info = self
            .client
            .database(schema)
            .list_collections()
            .filter(doc! {"name": name})
            .await
            .map_err(err)?
            .next()
            .await
            .transpose()
            .map_err(err)?
            .ok_or_else(|| ConnectorError::query(format!("collection not found: {schema}.{name}")))?;
        let kind = if matches!(info.collection_type, mongodb::results::CollectionType::View) { ObjectKind::View } else { ObjectKind::Table };
        let mut object = DbObject { schema: schema.to_string(), name: name.to_string(), kind, comment: None, row_estimate: None };
        let coll = self.client.database(schema).collection::<Document>(name);
        object.row_estimate = coll.estimated_document_count().await.ok().map(|n| n as i64);
        let docs = self.sample(schema, name).await?;
        let mut fields: Vec<(String, Vec<&'static str>, usize)> = Vec::new();
        for d in &docs {
            for (k, v) in d {
                let t = type_name(v);
                match fields.iter_mut().find(|f| f.0 == *k) {
                    Some(f) => {
                        if !f.1.contains(&t) {
                            f.1.push(t);
                        }
                        f.2 += 1;
                    }
                    None => fields.push((k.clone(), vec![t], 1)),
                }
            }
        }
        let columns = fields
            .into_iter()
            .map(|(name, types, seen)| ColumnInfo {
                is_primary_key: name == "_id",
                nullable: seen < docs.len() || types.contains(&"null"),
                data_type: types.join(" | "),
                default: None,
                comment: (seen < docs.len()).then(|| format!("in {seen} of {} sampled documents", docs.len())),
                name,
            })
            .collect();
        // DDL: the collection's options and indexes as shell commands.
        let mut ddl = String::new();
        let opts = mongodb::bson::to_document(&info.options).unwrap_or_default();
        let opts: Document = opts.into_iter().filter(|(_, v)| !matches!(v, Bson::Null)).collect();
        let q = serde_json::to_string(name).unwrap_or_default();
        ddl.push_str(&format!(
            "db.createCollection({q}{});\n",
            if opts.is_empty() { String::new() } else { format!(", {}", Bson::Document(opts).into_relaxed_extjson()) }
        ));
        if let Ok(mut ix) = coll.list_indexes().await {
            while let Some(Ok(i)) = ix.next().await {
                if i.keys.get("_id").is_some() && i.keys.len() == 1 {
                    continue;
                }
                let o: Document = mongodb::bson::to_document(&i.options).unwrap_or_default().into_iter().filter(|(_, v)| !matches!(v, Bson::Null)).collect();
                ddl.push_str(&format!(
                    "db.getCollection({q}).createIndex({}{});\n",
                    Bson::Document(i.keys).into_relaxed_extjson(),
                    if o.is_empty() { String::new() } else { format!(", {}", Bson::Document(o).into_relaxed_extjson()) }
                ));
            }
        }
        Ok(ObjectDetail { object, columns, ddl: Some(ddl), foreign_keys: vec![] })
    }

    async fn table_layout(&self, schema: &str, name: &str) -> Result<TableLayout> {
        let coll = self.client.database(schema).collection::<Document>(name);
        let mut l = TableLayout { row_estimate: coll.estimated_document_count().await.ok().map(|n| n as i64), ..Default::default() };
        // Storage of the documents and indexes (collStats; views have none).
        if let Ok(st) = self.client.database(schema).run_command(doc! { "collStats": name }).await {
            let num = |k: &str| {
                st.get(k).and_then(|v| match v {
                    Bson::Int32(n) => Some(*n as i64),
                    Bson::Int64(n) => Some(*n),
                    Bson::Double(n) => Some(*n as i64),
                    _ => None,
                })
            };
            l.size_bytes = num("totalSize").or_else(|| num("storageSize").map(|s| s + num("totalIndexSize").unwrap_or(0)));
        }
        let mut ix = coll.list_indexes().await.map_err(err)?;
        while let Some(i) = ix.next().await {
            let i = i.map_err(err)?;
            let o = i.options.unwrap_or_default();
            let method = i.keys.values().find_map(|v| v.as_str().map(str::to_string));
            l.indexes.push(IndexInfo {
                primary: i.keys.keys().eq(["_id"].iter()),
                name: o.name.unwrap_or_default(),
                columns: i.keys.keys().cloned().collect(),
                unique: o.unique.unwrap_or(false),
                method,
            });
        }
        Ok(l)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_keep_types() {
        let d = doc! {"_id": mongodb::bson::oid::ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap(), "n": 3, "at": mongodb::bson::DateTime::from_millis(1000), "tags": ["a"], "addr": {"city": "HN"}};
        let r = row_of(d);
        assert_eq!(r[0].1, Cell::new(Value::Text("65a1b2c3d4e5f60718293a4b".into()), "objectId"));
        assert_eq!(r[1].1.db_type, "int");
        assert_eq!(r[2].1.value, Value::TimestampTz(1_000_000));
        assert_eq!(r[3].1, Cell::new(Value::Text("[\"a\"]".into()), "array"));
        assert_eq!(r[4].1.value, Value::Text("{\"city\":\"HN\"}".into()));
    }

    /// A command is tagged so Stop can find it on the server: not when the
    /// user wrote a comment, nor on a server before 4.4 (it refuses a
    /// comment on most commands).
    #[test]
    fn commands_are_tagged_for_stop() {
        let mut c = doc! {"find": "people", "filter": {}};
        tag_command(&mut c, "databrain:1", true);
        assert_eq!(c.get_str("comment").unwrap(), "databrain:1");
        let mut c = doc! {"find": "people", "comment": "mine"};
        tag_command(&mut c, "databrain:1", true);
        assert_eq!(c.get_str("comment").unwrap(), "mine");
        let mut c = doc! {"count": "people"};
        tag_command(&mut c, "databrain:1", false);
        assert!(!c.contains_key("comment"));
    }

    /// Server details from the profiler's document; an unauthorized user
    /// is told the role, with the user and database quoted.
    #[test]
    fn server_details_from_the_profiler() {
        use databrain_connector_core::{RunRef, ServerDetails};
        let d = profile_details(&doc! {"millis": 12, "docsExamined": 5000_i64, "nreturned": 3, "keysExamined": 0, "planSummary": "COLLSCAN"});
        let ServerDetails::Found { items, .. } = d else { panic!() };
        let got: Vec<(&str, &str)> = items.iter().map(|i| (i.label.as_str(), i.value.as_str())).collect();
        assert_eq!(got, [("Time (ms)", "12"), ("Documents examined", "5000"), ("Keys examined", "0"), ("Documents returned", "3"), ("Plan", "COLLSCAN")]);
        let r = refused_profile(&RunRef { user: Some("o'neil".into()), ..Default::default() }, "shop");
        assert!(
            matches!(&r, ServerDetails::Missing { grant: Some(g), .. } if g.contains(r#"db.grantRolesToUser("o'neil", [{ role: 'dbAdmin', db: "shop" }])"#)),
            "{r:?}"
        );
    }

    /// Live: Server details reads the profiler's record of a command by its
    /// tag; with the profiler off it says so.
    #[ignore = "live: needs DATABRAIN_MONGO_URI (cargo test -- --ignored)"]
    #[tokio::test]
    async fn live_server_details_read_the_profiler() {
        use databrain_connector_core::{RunRef, ServerDetails};
        let Ok(uri) = std::env::var("DATABRAIN_MONGO_URI") else {
            panic!("live test: DATABRAIN_MONGO_URI not set (run with --ignored)");
        };
        use databrain_auth::{AuthMethod, InlineCredentialSource};
        let mut cfg = ConnectionConfig::new(ConnectorKind::Mongodb, AuthMethod::None);
        cfg.options.insert("uri".into(), uri.clone());
        cfg.database = Some("databrain_details".into());
        let s = MongoConnector.connect(&cfg, Arc::new(InlineCredentialSource::new(AuthMethod::None, None))).await.unwrap();
        let q = |t: &'static str| {
            let s = &s;
            async move { s.execute(databrain_connector_core::Statement::internal(t), ExecOptions::default()).await.unwrap().collect_reported().await }
        };
        q("db.t.insertOne({a: 1})").await.unwrap();
        q("db.runCommand({profile: 0})").await.unwrap();
        let (_, report) = q("db.t.find({a: 1})").await.unwrap();
        let run = RunRef { query_id: report.query_id.clone(), ..Default::default() };
        assert!(run.query_id.as_deref().is_some_and(|t| t.starts_with("databrain:")), "tagged: {run:?}");
        assert!(matches!(s.server_details(&run).await.unwrap(), ServerDetails::Missing { grant: Some(g), .. } if g.contains("setProfilingLevel")));
        // Every command recorded (slowms 0 at level 1 would do too).
        q("db.runCommand({profile: 2})").await.unwrap();
        let (_, report) = q("db.t.find({a: 1})").await.unwrap();
        let d = s.server_details(&RunRef { query_id: report.query_id, ..Default::default() }).await.unwrap();
        q("db.runCommand({profile: 0})").await.unwrap();
        q("db.dropDatabase()").await.ok();
        let ServerDetails::Found { items, .. } = &d else { panic!("{d:?}") };
        assert!(items.iter().any(|i| i.label == "Documents examined"), "{items:?}");
    }

    /// Live: Stop ends the command on the server (it ran on before, its
    /// future only dropped here); a finished command is left alone.
    #[ignore = "live: needs DATABRAIN_MONGO_URI (cargo test -- --ignored)"]
    #[tokio::test]
    async fn live_stop_ends_the_command_on_the_server() {
        let Ok(uri) = std::env::var("DATABRAIN_MONGO_URI") else {
            panic!("live test: DATABRAIN_MONGO_URI not set (run with --ignored)");
        };
        use databrain_auth::{AuthMethod, InlineCredentialSource};
        let mut cfg = ConnectionConfig::new(ConnectorKind::Mongodb, AuthMethod::None);
        cfg.options.insert("uri".into(), uri.clone());
        cfg.database = Some("databrain_stop".into());
        let s = MongoConnector.connect(&cfg, Arc::new(InlineCredentialSource::new(AuthMethod::None, None))).await.unwrap();
        let q = |t: &'static str| {
            let s = &s;
            async move { s.execute(databrain_connector_core::Statement::internal(t), ExecOptions::default()).await.unwrap().collect().await }
        };
        q("db.slow.drop()").await.ok();
        q("db.slow.insertMany([{a: 1}, {a: 2}, {a: 3}, {a: 4}, {a: 5}, {a: 6}, {a: 7}, {a: 8}, {a: 9}, {a: 10}])").await.unwrap();
        // 10 documents, 2 s each: 20 s on the server.
        let cancel = databrain_connector_core::CancellationToken::new();
        let stream = s
            .execute(
                databrain_connector_core::Statement::internal("db.slow.find({$where: 'sleep(2000) || true'})"),
                ExecOptions { cancel: cancel.clone(), ..Default::default() },
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let client = mongodb::Client::with_uri_str(&uri).await.unwrap();
        // The find's operations on the server, and whether each is being killed.
        let ops = || async {
            let mut cur = client
                .database("admin")
                .aggregate(vec![doc! {"$currentOp": {"allUsers": true}}, doc! {"$match": {"ns": "databrain_stop.slow"}}])
                .await
                .unwrap();
            let mut v = vec![];
            while let Some(Ok(d)) = cur.next().await {
                v.push(d.get_bool("killPending").unwrap_or(false));
            }
            v
        };
        assert_eq!(ops().await.len(), 1, "the find runs");
        cancel.cancel();
        let e = tokio::time::timeout(Duration::from_secs(10), stream.collect()).await.expect("stopped").unwrap_err();
        assert_eq!(e.kind, databrain_connector_core::ErrorKind::Cancelled);
        // Killed by the time Stop returns (not left for the server to notice
        // the dropped connection, which many commands never check).
        assert!(ops().await.iter().all(|killed| *killed), "the find was not killed on the server");
        let running = || async {
            let mut cur = client
                .database("admin")
                .aggregate(vec![doc! {"$currentOp": {"allUsers": true}}, doc! {"$match": {"ns": "databrain_stop.slow"}}])
                .await
                .unwrap();
            let mut n = 0;
            while let Some(Ok(_)) = cur.next().await {
                n += 1;
            }
            n
        };
        let mut left = running().await;
        for _ in 0..20 {
            if left == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            left = running().await;
        }
        assert_eq!(left, 0, "the find still runs on the server");
        // The kill itself, on a command whose connection stays open (the
        // server never sees it dropped): only killOp by its tag stops it.
        let other = mongodb::Client::with_uri_str(&uri).await.unwrap();
        let slow = tokio::spawn(async move {
            other
                .database("databrain_stop")
                .run_command(doc! {"find": "slow", "filter": {"$where": "sleep(2000) || true"}, "comment": "databrain:kept-open"})
                .await
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        kill_tagged(&client, "databrain:kept-open").await;
        let r = tokio::time::timeout(Duration::from_secs(5), slow).await.expect("killed on the server, not left to run 20 s").unwrap();
        assert!(r.is_err_and(|e| e.to_string().to_lowercase().contains("interrupted")));
        // A command that finished: answered as usual.
        assert_eq!(q("db.slow.countDocuments({})").await.unwrap().num_rows(), 1);
        q("db.slow.drop()").await.unwrap();
    }

    /// Live test: DATABRAIN_MONGO_URI=mongodb://localhost:27017 cargo test -p databrain-connector-mongodb -- --nocapture
    #[ignore = "live: needs DATABRAIN_MONGO_URI (cargo test -- --ignored)"]
    #[tokio::test]
    async fn live_roundtrip() {
        let Ok(uri) = std::env::var("DATABRAIN_MONGO_URI") else {
            panic!("live test: DATABRAIN_MONGO_URI not set (run with --ignored)");
        };
        use databrain_auth::{AuthMethod, InlineCredentialSource};
        let mut cfg = ConnectionConfig::new(ConnectorKind::Mongodb, AuthMethod::None);
        cfg.options.insert("uri".into(), uri);
        cfg.database = Some("databrain_test".into());
        let s = MongoConnector.connect(&cfg, Arc::new(InlineCredentialSource::new(AuthMethod::None, None))).await.unwrap();
        let q = |t: &str| {
            let t = t.to_string();
            let s = &s;
            async move { s.execute(databrain_connector_core::Statement::internal(&t), ExecOptions::default()).await.unwrap().collect().await }
        };
        q("db.people.drop()").await.ok();
        assert_eq!(q("db.people.insertMany([{name: 'An', age: 30, tags: ['a']}, {name: 'Binh', age: 41.5}])").await.unwrap().summary.rows_affected, Some(2));
        let r = q("db.people.find({}, {_id: 0}).sort({name: 1})").await.unwrap();
        assert_eq!(r.num_rows(), 2);
        let schema = r.batches[0].schema();
        assert_eq!(schema.field(0).name(), "name");
        assert_eq!(schema.field(1).data_type(), &databrain_connector_core::arrow::datatypes::DataType::Float64);
        assert_eq!(q("db.people.countDocuments({age: {$gt: 35}})").await.unwrap().num_rows(), 1);
        // The command's tag, for its trace (`system.profile` finds it); a comment the user wrote isn't kept.
        let report = |t: &str| {
            let t = t.to_string();
            let s = &s;
            async move { s.execute(databrain_connector_core::Statement::internal(&t), ExecOptions::default()).await.unwrap().collect_reported().await.unwrap().1 }
        };
        assert!(report("db.people.find({})").await.query_id.is_some_and(|id| id.starts_with("databrain:")));
        assert_eq!(report("db.people.find({}).comment('mine')").await.query_id, None);
        assert_eq!(q("db.people.updateMany({}, {$set: {ok: true}})").await.unwrap().summary.rows_affected, Some(2));
        assert!(s.list_schemas().await.unwrap().iter().any(|d| d.name == "databrain_test"));
        assert!(s.list_objects("databrain_test").await.unwrap().iter().any(|o| o.name == "people"));
        let d = s.describe("databrain_test", "people").await.unwrap();
        assert!(d.columns.iter().any(|c| c.name == "age" && c.data_type.contains("double")));
        assert!(d.ddl.unwrap().starts_with("db.createCollection(\"people\")"));
        q("db.people.drop()").await.unwrap();
    }
}
