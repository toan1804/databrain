//! Jobs for the assistant: describe existing jobs, and turn a job the model
//! wrote (step names, connection names, SQL, links) into a [`Job`] the app
//! can save, checking it the way the job canvas does.
//!
//! Steps of a job can run on different connections; a step on the Results
//! (DuckDB) connection reads the output of earlier steps as
//! `results.<step>`, which is how a job combines several databases.

use std::collections::{HashMap, HashSet};

use databrain_connector_core::ConnectorKind;
use databrain_workspace::jobs::{topo_order, valid_node_name};
use databrain_workspace::{Job, JobNode, JobNodeKind, JobSchedule, LoadMode, ScheduleMode};
use serde_json::{Value, json};

use crate::types::{AiError, Result};

/// A connection a job step may use.
#[derive(Debug, Clone)]
pub struct ConnRef {
    pub id: String,
    pub name: String,
    pub kind: ConnectorKind,
    pub read_only: bool,
    /// AI enabled for it (the assistant only builds steps on those).
    pub ai_enabled: bool,
    /// The Results (DuckDB) connection, where `results.<step>` exists.
    pub results: bool,
}

/// What else uses the output name `name` (outside job `job_id`): another
/// job's step, a named output of a query tab or notebook, or a notebook
/// cell's output name. `None` when it's free. The user's job editor and the
/// assistant's job tools check new step names with it: a step that took a
/// name the user's tabs, notebooks or jobs read (`results.<name>`) would
/// hand them its rows.
pub fn output_name_user(engine: &databrain_query_engine::QueryEngine, name: &str, job_id: &str) -> Result<Option<String>> {
    use databrain_workspace::SessionRole;
    let ws = engine.workspace();
    if let Some(o) = ws.job_step_owner(name)?
        && o.job_id != job_id
    {
        return Ok(Some(o.describe()));
    }
    // Outputs of job steps don't count: step names decide (a renamed or
    // deleted step's old outputs don't keep its name taken).
    if let Some(o) = engine.outputs().resolve(name).filter(|o| o.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)))
        && !matches!(SessionRole::parse(&o.tab_id), SessionRole::JobStep { .. })
    {
        let from = if matches!(SessionRole::parse(&o.tab_id), SessionRole::Notebook { .. }) { "a notebook cell" } else { "a query tab" };
        return Ok(Some(format!("output {} (from {from}); rename or remove it first", o.handle)));
    }
    for nb in ws.list_notebooks()? {
        let Ok(nb) = ws.get_notebook(&nb.id) else { continue };
        if nb.cells.iter().any(|c| c.output_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name))) {
            return Ok(Some(format!("a cell of notebook \"{}\"", nb.name)));
        }
    }
    Ok(None)
}

/// Step names of `job` that something else already uses (see
/// [`output_name_user`]); names its saved version `old` has stay its own.
pub fn names_used_elsewhere(engine: &databrain_query_engine::QueryEngine, job: &Job, old: Option<&Job>) -> Result<()> {
    for n in &job.nodes {
        if old.is_some_and(|o| o.nodes.iter().any(|x| x.name.eq_ignore_ascii_case(&n.name))) {
            continue;
        }
        if let Some(why) = output_name_user(engine, &n.name, &job.id)? {
            return Err(AiError::Policy(format!("results.{} is already used by {why}; choose another step name", n.name)));
        }
    }
    Ok(())
}

/// The steps `id` runs after, in order (a load or export without SQL
/// takes the rows of the first).
fn upstreams(job: &Job, id: &str) -> Vec<String> {
    job.edges.iter().filter(|e| e.to == id).map(|e| e.from.clone()).collect()
}

/// What a step reads besides its SQL: a load or export without SQL takes
/// its first upstream's rows, so its links are part of what it does.
fn reads_links(n: &JobNode) -> bool {
    n.kind != JobNodeKind::Query && n.sql.trim().is_empty()
}

/// What the model may pass to `create_job`.
pub fn create_job_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "description": "Job name"},
            "steps": {
                "type": "array",
                "description": "Steps; each produces an output named after the step (results.<name>)",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "Output name: a SQL identifier (letters, digits, _), unique across all jobs"},
                        "action": {"type": "string", "enum": ["query", "load", "export"], "description": "query: run SQL on a connection; load: write rows into a table; export: write rows to a file. Default query"},
                        "connection": {"type": "string", "description": "query: connection name (list_connections). Use \"Results\" for DuckDB SQL over results.<step> of earlier steps (to combine connections)"},
                        "sql": {"type": "string", "description": "query: the SQL (one statement, the connection's dialect). load/export: optional DuckDB SELECT over results.<step>; empty = all rows of the step it runs after"},
                        "after": {"type": "array", "items": {"type": "string"}, "description": "Step names this step runs after (its inputs)"},
                        "target_connection": {"type": "string", "description": "load: connection to write into"},
                        "target_table": {"type": "string", "description": "load: schema.table to write into"},
                        "load_mode": {"type": "string", "enum": ["append", "truncate", "replace", "update", "merge", "sync"], "description": "load: append (default; creates a missing table), truncate (delete rows, then insert), replace (drop and create), update / merge (by key_columns; the table must exist), sync (merge by key_columns, then delete the table's rows whose key isn't among the rows: the table ends up holding exactly these rows; use it to keep a copy in step)"},
                        "key_columns": {"type": "array", "items": {"type": "string"}, "description": "load update/merge: columns that identify a row"},
                        "create_table": {"type": "boolean", "description": "load append/truncate: create the table when missing (default true)"},
                        "before_sql": {"type": "string", "description": "load: SQL run on the target before writing (e.g. delete a day's rows)"},
                        "after_sql": {"type": "string", "description": "load: SQL run on the target after writing"},
                        "format": {"type": "string", "enum": ["csv", "parquet", "json"], "description": "export: file format (default csv)"},
                        "folder": {"type": "string", "description": "export: folder (default Downloads)"},
                        "file": {"type": "string", "description": "export: file name; {step} {job} {date} {time} are filled in"}
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }
            },
            "schedule": {
                "type": "object",
                "description": "Optional. Runs while DataBrain is open. update_job: omit to keep the current schedule, {\"off\": true} to turn it off",
                "properties": {
                    "off": {"type": "boolean"},
                    "every_minutes": {"type": "integer", "minimum": 1},
                    "daily_at": {"type": "string", "description": "HH:MM in the job's time zone (the computer's unless the user picked one)"},
                    "weekdays": {"type": "array", "items": {"type": "integer", "minimum": 0, "maximum": 6}, "description": "0 = Sunday; empty = every day"}
                },
                "additionalProperties": false
            }
        },
        "required": ["name", "steps"],
        "additionalProperties": false
    })
}

/// Keys of a step in `create_job` / `update_job` (the schema's).
const STEP_KEYS: &[&str] = &[
    "name",
    "action",
    "connection",
    "sql",
    "after",
    "target_connection",
    "target_table",
    "load_mode",
    "key_columns",
    "create_table",
    "before_sql",
    "after_sql",
    "format",
    "folder",
    "file",
];

/// Keys of `schedule` the assistant may send.
const SCHEDULE_KEYS: &[&str] = &["off", "every_minutes", "daily_at", "weekdays"];

/// Refuse keys of `v` outside `allowed`, naming them: a setting the
/// assistant can't make (a time zone, "run after", retries, an incremental
/// column…) must not be dropped while the answer says it was set.
pub fn refuse_unknown(v: &Value, allowed: &[&str], what: &str) -> Result<()> {
    let Some(o) = v.as_object() else { return Ok(()) };
    let unknown: Vec<&str> = o.keys().map(String::as_str).filter(|k| !allowed.contains(k)).collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(AiError::Policy(format!(
        "{what} has no {} {}: the assistant can't set {}; only {} (the user sets the rest in the job panel)",
        if unknown.len() == 1 { "argument" } else { "arguments" },
        unknown.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", "),
        if unknown.len() == 1 { "it" } else { "them" },
        allowed.join(", ")
    )))
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str()).map(str::trim).filter(|x| !x.is_empty())
}

fn strings(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
        .unwrap_or_default()
}

fn names(conns: &[ConnRef]) -> String {
    conns.iter().filter(|c| c.ai_enabled).map(|c| format!("\"{}\"", c.name)).collect::<Vec<_>>().join(", ")
}

/// A connection by id or name (case-insensitive); "Results"/"DuckDB" = the Results connection.
pub fn resolve_conn<'a>(conns: &'a [ConnRef], want: &str) -> Result<&'a ConnRef> {
    let w = want.trim();
    let c = conns
        .iter()
        .find(|c| c.id == w)
        .or_else(|| conns.iter().find(|c| c.name.eq_ignore_ascii_case(w)))
        .or_else(|| {
            // The Results connection by the names the prompts use for it,
            // not any name that merely contains "results" (a mistyped
            // "sales_results" is an unknown connection, not DuckDB).
            let l: String = w.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
            matches!(l.as_str(), "results" | "duckdb" | "resultsduckdb" | "resultsconnection" | "theresultsconnection")
                .then(|| conns.iter().find(|c| c.results))
                .flatten()
        })
        .ok_or_else(|| AiError::Policy(format!("no connection \"{w}\"; use one of: {}", names(conns))))?;
    if !c.ai_enabled {
        return Err(AiError::Policy(format!("AI is disabled for \"{}\"; the assistant can't build steps on it", c.name)));
    }
    Ok(c)
}

/// `results.<name>` references in SQL (lowercased names).
pub fn results_refs(sql: &str) -> Vec<String> {
    let lower = sql.to_ascii_lowercase();
    let b = lower.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = lower[i..].find("results.") {
        let at = i + p;
        let before_ok = at == 0 || !(b[at - 1].is_ascii_alphanumeric() || b[at - 1] == b'_' || b[at - 1] == b'.');
        let mut j = at + "results.".len();
        if b.get(j) == Some(&b'"') {
            j += 1;
        }
        let start = j;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
            j += 1;
        }
        if before_ok && j > start {
            let n = lower[start..j].to_string();
            if !out.contains(&n) {
                out.push(n);
            }
        }
        i = j.max(at + 1);
    }
    out
}

fn valid_hhmm(t: &str) -> bool {
    let Some((h, m)) = t.split_once(':') else { return false };
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    digits(h) && digits(m) && h.len() <= 2 && m.len() == 2 && h.parse::<u8>().is_ok_and(|h| h < 24) && m.parse::<u8>().is_ok_and(|m| m < 60)
}

fn parse_schedule(v: Option<&Value>) -> Result<JobSchedule> {
    // Omitted or null: no schedule given. Anything else that isn't an object
    // (`false`, `"off"`, a number) is refused: read as "no schedule" it would
    // wipe the user's schedule while the approval says something else.
    let v = match v {
        None | Some(Value::Null) => return Ok(JobSchedule::default()),
        Some(v) if v.is_object() => v,
        Some(other) => {
            return Err(AiError::Policy(format!(
                "schedule must be an object ({{\"every_minutes\": n}}, {{\"daily_at\": \"HH:MM\"}} or {{\"off\": true}}), or omitted to keep it; got {other}"
            )));
        }
    };
    if v.get("set_in_app").is_some() {
        return Err(AiError::Policy(
            "schedule: this job's schedule was set in the app (get_job's `set_in_app`) and the assistant can't write it: omit `schedule` to keep it".into(),
        ));
    }
    refuse_unknown(v, SCHEDULE_KEYS, "schedule")?;
    if v.get("off").and_then(|o| o.as_bool()) == Some(true) {
        return Ok(JobSchedule::default());
    }
    let mut sch = JobSchedule::default();
    // A whole number of minutes, also written as 30.0 or "30".
    let minutes = match v.get("every_minutes") {
        None | Some(Value::Null) => None,
        Some(m) => Some(
            m.as_u64()
                .or_else(|| m.as_f64().filter(|f| f.fract() == 0.0 && *f >= 1.0).map(|f| f as u64))
                .or_else(|| m.as_str().and_then(|t| t.trim().parse::<u64>().ok()))
                .filter(|m| *m >= 1)
                .ok_or_else(|| AiError::Policy(format!("schedule.every_minutes must be a whole number of minutes (1 or more), got {m}")))?,
        ),
    };
    if let Some(m) = minutes {
        sch.enabled = true;
        sch.mode = ScheduleMode::Interval;
        sch.minutes = m.clamp(1, 10_080) as u32;
    } else if let Some(at) = s(v, "daily_at") {
        if !valid_hhmm(at) {
            return Err(AiError::Policy(format!("schedule.daily_at must be HH:MM, got \"{at}\"")));
        }
        sch.enabled = true;
        sch.mode = ScheduleMode::Daily;
        sch.at = at.to_string();
        // A day that isn't 0–6 (cron's 7 for Sunday, a name) is refused: dropped,
        // `[7]` would become `[]`, every day.
        sch.weekdays = match v.get("weekdays") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a
                .iter()
                .map(|d| d.as_u64().filter(|d| *d <= 6).map(|d| d as u8))
                .collect::<Option<Vec<u8>>>()
                .ok_or_else(|| AiError::Policy(format!("schedule.weekdays are days 0 (Sunday) to 6 (Saturday), got {}", v["weekdays"])))?,
            Some(w) => return Err(AiError::Policy(format!("schedule.weekdays must be a list of days 0 (Sunday) to 6 (Saturday), got {w}"))),
        };
    } else {
        // Not read as "no schedule": that would save an unscheduled job (or
        // turn an existing schedule off) while the answer says otherwise.
        return Err(AiError::Policy(format!(
            "schedule must be {{\"every_minutes\": n}}, {{\"daily_at\": \"HH:MM\", \"weekdays\": [0-6]}} or {{\"off\": true}}, got {v}"
        )));
    }
    Ok(sch)
}

/// Build a job from `create_job` arguments. `taken` = output names of other
/// jobs' steps (lowercase). Returns the job (not saved) and notes for the model.
pub fn build_job(args: &Value, conns: &[ConnRef], taken: &HashSet<String>) -> Result<(Job, Vec<String>)> {
    let name = s(args, "name").ok_or_else(|| AiError::Policy("missing argument `name`".into()))?.to_string();
    let steps =
        args.get("steps").and_then(|x| x.as_array()).filter(|a| !a.is_empty()).ok_or_else(|| AiError::Policy("a job needs at least one step".into()))?;
    let mut notes = Vec::new();
    // Names first: links and results.<step> refer to them.
    let mut ids: HashMap<String, String> = HashMap::new();
    for (i, st) in steps.iter().enumerate() {
        let n = s(st, "name").ok_or_else(|| AiError::Policy(format!("step {} has no name", i + 1)))?;
        refuse_unknown(st, STEP_KEYS, &format!("step \"{n}\""))?;
        if !valid_node_name(n) {
            return Err(AiError::Policy(format!("step name \"{n}\" must be a SQL identifier (letters, digits, _; no `__`; at most 63 characters)")));
        }
        let key = n.to_ascii_lowercase();
        if ids.contains_key(&key) {
            return Err(AiError::Policy(format!("two steps are named \"{n}\"")));
        }
        if taken.contains(&key) {
            return Err(AiError::Policy(format!("results.{n} is already the output of another job's step; choose another name")));
        }
        ids.insert(key, format!("s{}", i + 1));
    }
    let id_of = |n: &str| ids.get(&n.to_ascii_lowercase()).cloned();
    let mut nodes: Vec<JobNode> = Vec::new();
    let mut edges: Vec<(String, String)> = Vec::new();
    for st in steps {
        let n = s(st, "name").unwrap_or_default().to_string();
        let id = id_of(&n).unwrap_or_default();
        let action = s(st, "action").unwrap_or("query").to_ascii_lowercase();
        let kind = match action.as_str() {
            "query" => JobNodeKind::Query,
            "load" => JobNodeKind::Load,
            "export" | "save" | "file" => JobNodeKind::Export,
            other => return Err(AiError::Policy(format!("step \"{n}\": unknown action \"{other}\" (query, load or export)"))),
        };
        let mut ups: Vec<String> = Vec::new();
        for a in strings(st, "after") {
            let from = id_of(&a).ok_or_else(|| AiError::Policy(format!("step \"{n}\" runs after \"{a}\", which is not a step of this job")))?;
            if from == id {
                return Err(AiError::Policy(format!("step \"{n}\" can't run after itself")));
            }
            if !ups.contains(&from) {
                ups.push(from);
            }
        }
        let sql = s(st, "sql").unwrap_or_default().to_string();
        // results.<step> of this job: the step reads it, so it runs after it.
        for r in results_refs(&sql) {
            if let Some(from) = id_of(&r)
                && from != id
                && !ups.contains(&from)
            {
                ups.push(from);
                notes.push(format!("\"{n}\" reads results.{r}, so it runs after \"{r}\""));
            }
        }
        let mut node = json!({"id": id, "name": n, "kind": kind, "sql": sql});
        match kind {
            JobNodeKind::Query => {
                let c = resolve_conn(conns, s(st, "connection").ok_or_else(|| AiError::Policy(format!("query step \"{n}\" needs a connection")))?)?;
                if sql.is_empty() {
                    return Err(AiError::Policy(format!("query step \"{n}\" needs SQL")));
                }
                let reads = results_refs(&sql);
                if !(reads.is_empty() || c.results || c.kind == ConnectorKind::Duckdb) {
                    return Err(AiError::Policy(format!(
                        "step \"{n}\" reads results.{} but runs on \"{}\"; outputs only exist on the Results (DuckDB) connection: use connection \"Results\" and DuckDB SQL",
                        reads[0], c.name
                    )));
                }
                node["connection_id"] = json!(c.id);
            }
            JobNodeKind::Load => {
                let t =
                    resolve_conn(conns, s(st, "target_connection").ok_or_else(|| AiError::Policy(format!("load step \"{n}\" needs a target_connection")))?)?;
                if t.read_only {
                    return Err(AiError::Policy(format!("\"{}\" is read-only; a load step can't write into it", t.name)));
                }
                let table = s(st, "target_table").ok_or_else(|| AiError::Policy(format!("load step \"{n}\" needs a target_table")))?;
                let mode = match s(st, "load_mode").unwrap_or("append").to_ascii_lowercase().as_str() {
                    "append" | "insert" => LoadMode::Append,
                    "truncate" | "delete" => LoadMode::Truncate,
                    "replace" => LoadMode::Replace,
                    "update" => LoadMode::Update,
                    "merge" | "upsert" => LoadMode::Merge,
                    "sync" | "mirror" => LoadMode::Sync,
                    other => return Err(AiError::Policy(format!("step \"{n}\": unknown load_mode \"{other}\""))),
                };
                let keys = strings(st, "key_columns");
                if mode.needs_keys() && keys.is_empty() {
                    return Err(AiError::Policy(format!("load step \"{n}\" ({}) needs key_columns", s(st, "load_mode").unwrap_or_default())));
                }
                if ups.is_empty() && sql.is_empty() {
                    return Err(AiError::Policy(format!(
                        "load step \"{n}\" needs an input: run it after a step (after) or give DuckDB SQL over results.<step>"
                    )));
                }
                node["target_connection_id"] = json!(t.id);
                node["target_table"] = json!(table);
                node["load_mode"] = json!(mode);
                node["key_columns"] = json!(keys);
                node["create_table"] = json!(st.get("create_table").and_then(|b| b.as_bool()).unwrap_or(true));
                node["load_before_sql"] = json!(s(st, "before_sql"));
                node["load_after_sql"] = json!(s(st, "after_sql"));
            }
            JobNodeKind::Export => {
                if ups.is_empty() && sql.is_empty() {
                    return Err(AiError::Policy(format!(
                        "export step \"{n}\" needs an input: run it after a step (after) or give DuckDB SQL over results.<step>"
                    )));
                }
                let fmt = match s(st, "format").unwrap_or("csv").to_ascii_lowercase().as_str() {
                    "parquet" => "parquet",
                    "json" | "ndjson" | "jsonl" => "json",
                    "csv" => "csv",
                    other => return Err(AiError::Policy(format!("export step \"{n}\": format must be csv, parquet or json, got \"{other}\""))),
                };
                node["export_format"] = json!(fmt);
                node["export_folder"] = json!(s(st, "folder"));
                node["export_file"] = json!(s(st, "file"));
            }
        }
        for u in &ups {
            edges.push((u.clone(), id.clone()));
        }
        let mut node: JobNode = serde_json::from_value(node).map_err(|e| AiError::Internal(e.to_string()))?;
        node.keep_own_settings();
        nodes.push(node);
    }
    let mut job = Job {
        id: String::new(),
        name,
        nodes,
        edges: edges.into_iter().map(|(from, to)| databrain_workspace::JobEdge { from, to }).collect(),
        schedule: parse_schedule(args.get("schedule"))?,
        last_scheduled_at: None,
        params: Default::default(),
        param_set: None,
        limits: Default::default(),
        created_at: 0,
        updated_at: 0,
    };
    let order = topo_order(&job).map_err(|cycle| {
        let names: Vec<String> = cycle.iter().filter_map(|id| job.nodes.iter().find(|n| &n.id == id).map(|n| n.name.clone())).collect();
        AiError::Policy(format!("the steps run in a circle ({}); remove a link", names.join(", ")))
    })?;
    layout(&mut job, &order);
    Ok((job, notes))
}

/// Top-down layout: a row per dependency level (sizes as on the canvas).
fn layout(job: &mut Job, order: &[String]) {
    let mut level: HashMap<String, usize> = HashMap::new();
    for id in order {
        let l = job.edges.iter().filter(|e| &e.to == id).filter_map(|e| level.get(&e.from)).map(|l| l + 1).max().unwrap_or(0);
        level.insert(id.clone(), l);
    }
    let mut col: HashMap<usize, usize> = HashMap::new();
    for id in order {
        let l = level[id];
        let c = col.entry(l).or_default();
        if let Some(n) = job.nodes.iter_mut().find(|n| &n.id == id) {
            n.x = 80.0 + *c as f64 * 260.0;
            n.y = 60.0 + l as f64 * 146.0;
        }
        *c += 1;
    }
}

fn conn_name(conns: &[ConnRef], id: Option<&str>) -> String {
    match id {
        Some(id) => conns.iter().find(|c| c.id == id).map(|c| c.name.clone()).unwrap_or_else(|| format!("(missing connection {id})")),
        None => "(none)".into(),
    }
}

/// "every 30 min", "daily at 06:30 on days [1, 2]", "cron 0 6 * * *", with the time zone.
fn schedule_text(s: &JobSchedule) -> String {
    let times = if s.times.is_empty() { s.at.clone() } else { s.times.join(", ") };
    let text = match s.mode {
        ScheduleMode::Interval => format!("every {} min", s.minutes),
        ScheduleMode::Daily => format!("daily at {times}{}", if s.weekdays.is_empty() { String::new() } else { format!(" on days {:?}", s.weekdays) }),
        ScheduleMode::Monthly => {
            format!("monthly on days {:?} (-1 = last day) at {times}", if s.month_days.is_empty() { vec![1] } else { s.month_days.clone() })
        }
        ScheduleMode::Cron => format!("cron {}", s.cron),
    };
    if s.time_zone.trim().is_empty() { text } else { format!("{text} ({})", s.time_zone.trim()) }
}

/// A job as text, for the model and the approval prompt.
pub fn describe(job: &Job, conns: &[ConnRef]) -> String {
    let name_of = |id: &str| job.nodes.iter().find(|n| n.id == id).map(|n| n.name.clone()).unwrap_or_default();
    let mut t = format!("Job \"{}\"", job.name);
    let sch = &job.schedule;
    if sch.enabled {
        t.push_str(&format!(" · {}", schedule_text(sch)));
        t.push_str(match sch.missed {
            databrain_workspace::MissedRuns::Once => " · runs missed while the computer was off: one run",
            databrain_workspace::MissedRuns::Skip => " · runs missed while the computer was off: skipped",
            databrain_workspace::MissedRuns::Each => " · runs missed while the computer was off: each one (up to 24)",
        });
    } else if !sch.time_zone.trim().is_empty() {
        t.push_str(&format!(" · no time schedule (its times are in {})", sch.time_zone.trim()));
    }
    if !sch.after_jobs.is_empty() {
        t.push_str(&format!(" · also runs after {} other job(s) succeed", sch.after_jobs.len()));
    }
    t.push('\n');
    for n in &job.nodes {
        let after: Vec<String> = job.edges.iter().filter(|e| e.to == n.id).map(|e| name_of(&e.from)).collect();
        let after = if after.is_empty() { String::new() } else { format!(" (after {})", after.join(", ")) };
        match n.kind {
            JobNodeKind::Query => t.push_str(&format!("- {} = query on \"{}\"{after}\n", n.name, conn_name(conns, n.connection_id.as_deref()))),
            JobNodeKind::Load => t.push_str(&format!(
                "- {} = load into \"{}\" table {} ({:?}{}{}{}){after}\n",
                n.name,
                conn_name(conns, n.target_connection_id.as_deref()),
                n.target_table.as_deref().unwrap_or("?"),
                n.load_mode,
                if n.key_columns.is_empty() { String::new() } else { format!(", keys {}", n.key_columns.join(", ")) },
                if n.load_mode == LoadMode::Append || n.load_mode == LoadMode::Truncate {
                    if n.create_table { ", creates a missing table" } else { "" }
                } else {
                    ""
                },
                if n.load_empty_clears { ", no rows empties the table" } else { "" },
            )),
            JobNodeKind::Export => t.push_str(&format!(
                "- {} = save to a {} file {} in {}{after}\n",
                n.name,
                n.export_format.extension(),
                n.export_file.as_deref().map(str::trim).filter(|f| !f.is_empty()).unwrap_or("{step}_{date}_{time}"),
                n.export_folder.as_deref().map(str::trim).filter(|f| !f.is_empty()).unwrap_or("Downloads"),
            )),
        }
        if !n.sql.trim().is_empty() {
            t.push_str(&format!("  sql: {}\n", n.sql.trim().replace('\n', "\n       ")));
        }
        if let Some(b) = n.load_before_sql.as_deref() {
            t.push_str(&format!("  before: {b}\n"));
        }
        if let Some(a) = n.load_after_sql.as_deref() {
            t.push_str(&format!("  after: {a}\n"));
        }
        if let Some(r) = &n.last_run {
            t.push_str(&format!(
                "  last run: {}{}{}\n",
                r.status,
                r.rows.map(|x| format!(", {x} rows")).unwrap_or_default(),
                r.error.as_deref().map(|e| format!(", error: {}", e.chars().take(600).collect::<String>())).unwrap_or_default()
            ));
        }
    }
    t
}

/// `update_job` arguments: the job, then the complete new job in the
/// `create_job` shape (as `get_job` shows it).
pub fn update_job_schema() -> Value {
    let mut v = create_job_schema();
    v["properties"]["job"] = json!({"type": "string", "description": "Name or id of the job to change"});
    v["properties"]["name"]["description"] = json!("New job name (omit to keep it)");
    v["properties"]["steps"]["description"] = json!(
        "The COMPLETE list of steps after the change (start from get_job's spec). Steps keep their place, history and output when their name is kept; a step left out is removed; renaming a step also renames results.<old> in the other steps' SQL"
    );
    v["properties"]["rename"] =
        json!({"type": "object", "additionalProperties": {"type": "string"}, "description": "Steps renamed: {\"old_name\": \"new_name\"}"});
    v["required"] = json!(["job", "steps"]);
    v
}

/// A job in the `create_job` shape, so the model can change it and send it back.
pub fn spec_of(job: &Job, conns: &[ConnRef]) -> Value {
    let name_of = |id: &str| job.nodes.iter().find(|n| n.id == id).map(|n| n.name.clone()).unwrap_or_default();
    let cname = |id: Option<&str>| id.and_then(|id| conns.iter().find(|c| c.id == id)).map(|c| c.name.clone());
    let steps: Vec<Value> = job
        .nodes
        .iter()
        .map(|n| {
            let after: Vec<String> = job.edges.iter().filter(|e| e.to == n.id).map(|e| name_of(&e.from)).collect();
            let mut v = json!({"name": n.name, "action": n.kind});
            if !n.sql.trim().is_empty() {
                v["sql"] = json!(n.sql);
            }
            if !after.is_empty() {
                v["after"] = json!(after);
            }
            match n.kind {
                // No connection = the Results (DuckDB) connection: named, so the spec can be sent back as it is.
                JobNodeKind::Query => {
                    v["connection"] =
                        json!(cname(n.connection_id.as_deref().filter(|c| !c.is_empty())).or_else(|| conns.iter().find(|c| c.results).map(|c| c.name.clone())))
                }
                JobNodeKind::Load => {
                    v["target_connection"] = json!(cname(n.target_connection_id.as_deref()));
                    v["target_table"] = json!(n.target_table);
                    v["load_mode"] = json!(match n.load_mode {
                        LoadMode::Append => "append",
                        LoadMode::Truncate => "truncate",
                        LoadMode::Replace => "replace",
                        LoadMode::Update => "update",
                        LoadMode::Merge => "merge",
                        LoadMode::Sync => "sync",
                    });
                    if !n.key_columns.is_empty() {
                        v["key_columns"] = json!(n.key_columns);
                    }
                    if !n.create_table {
                        v["create_table"] = json!(false);
                    }
                    if let Some(b) = &n.load_before_sql {
                        v["before_sql"] = json!(b);
                    }
                    if let Some(a) = &n.load_after_sql {
                        v["after_sql"] = json!(a);
                    }
                }
                JobNodeKind::Export => {
                    v["format"] = json!(n.export_format.extension());
                    if let Some(f) = &n.export_folder {
                        v["folder"] = json!(f);
                    }
                    if let Some(f) = &n.export_file {
                        v["file"] = json!(f);
                    }
                }
            }
            v
        })
        .collect();
    let mut out = json!({"name": job.name, "steps": steps});
    if job.schedule.enabled {
        out["schedule"] = match job.schedule.mode {
            ScheduleMode::Interval => json!({"every_minutes": job.schedule.minutes}),
            ScheduleMode::Daily if job.schedule.times.len() <= 1 => json!({"daily_at": job.schedule.at, "weekdays": job.schedule.weekdays}),
            // Set in the app; update_job keeps it when `schedule` is omitted.
            _ => json!({"set_in_app": schedule_text(&job.schedule), "note": "omit schedule in update_job to keep it"}),
        };
    }
    out
}

/// `results.<old>` → `results.<new>` in SQL (any case, quoted or not).
pub fn rename_results(sql: &str, old: &str, new: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    let (old_l, b) = (old.to_ascii_lowercase(), lower.as_bytes());
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while let Some(p) = lower[i..].find("results.") {
        let at = i + p;
        let mut j = at + "results.".len();
        let quoted = b.get(j) == Some(&b'"');
        if quoted {
            j += 1;
        }
        let start = j;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
            j += 1;
        }
        let before_ok = at == 0 || !(b[at - 1].is_ascii_alphanumeric() || b[at - 1] == b'_' || b[at - 1] == b'.');
        if before_ok && lower[start..j] == old_l {
            out.push_str(&sql[i..start]);
            out.push_str(new);
        } else {
            out.push_str(&sql[i..j.max(at + 1)]);
        }
        i = j.max(at + 1);
    }
    out.push_str(&sql[i..]);
    out
}

/// What changed between two versions of a job, one line each.
pub fn changes(old: &Job, new: &Job) -> Vec<String> {
    let mut out = Vec::new();
    if old.name != new.name {
        out.push(format!("renamed the job to \"{}\"", new.name));
    }
    for n in &new.nodes {
        match old.nodes.iter().find(|o| o.id == n.id) {
            None => out.push(format!("adds step {}", n.name)),
            Some(o) => {
                if o.name != n.name {
                    out.push(format!("renames step {} to {}", o.name, n.name));
                }
                let (mut a, mut b) = (o.clone(), n.clone());
                a.name.clear();
                b.name.clear();
                let name_in = |j: &Job, id: &str| j.nodes.iter().find(|x| x.id == id).map(|x| x.name.clone()).unwrap_or_default();
                let deps = |j: &Job, id: &str| upstreams(j, id).iter().map(|u| name_in(j, u)).collect::<Vec<_>>();
                // Compared as the tool writes them (trimmed, empty = none):
                // a step sent back untouched is no change.
                let t = |x: &Option<String>| x.as_deref().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
                let same = a.kind == b.kind
                    && a.sql.trim() == b.sql.trim()
                    && t(&a.connection_id) == t(&b.connection_id)
                    && t(&a.target_connection_id) == t(&b.target_connection_id)
                    && t(&a.target_table) == t(&b.target_table)
                    && a.load_mode == b.load_mode
                    && a.key_columns == b.key_columns
                    && a.create_table == b.create_table
                    && t(&a.load_before_sql) == t(&b.load_before_sql)
                    && t(&a.load_after_sql) == t(&b.load_after_sql)
                    && a.export_format == b.export_format
                    && t(&a.export_folder) == t(&b.export_folder)
                    && t(&a.export_file) == t(&b.export_file);
                if !same {
                    out.push(format!("changes step {}", n.name));
                }
                // Links in order: a load or export without SQL takes the
                // rows of the first.
                let (was, now) = (deps(old, &o.id), deps(new, &n.id));
                if was != now {
                    let list = |v: &[String]| if v.is_empty() { "no step".to_string() } else { v.join(", ") };
                    out.push(format!(
                        "step {} runs after {} (was {}){}",
                        n.name,
                        list(&now),
                        list(&was),
                        if reads_links(n) && was.first() != now.first() { "; it takes the rows of the first" } else { "" }
                    ));
                }
                if !o.ai_sql && n.ai_sql {
                    out.push(format!(
                        "step {} becomes the assistant's: its SQL, connection, the rows it reads or where it writes change, so it runs under the AI rules",
                        n.name
                    ));
                }
                if a.incremental_column != b.incremental_column || a.incremental_start != b.incremental_start {
                    out.push(match b.incremental_column.as_deref().filter(|c| !c.trim().is_empty()) {
                        Some(c) => format!("step {}: incremental on {c} (start {})", n.name, b.incremental_start.as_deref().unwrap_or("none")),
                        None => format!("step {}: no longer incremental (it reads all rows each run)", n.name),
                    });
                }
                if a.load_empty_clears != b.load_empty_clears {
                    out.push(format!(
                        "step {}: {}",
                        n.name,
                        if b.load_empty_clears { "no rows empties the table" } else { "no rows is refused (it would empty the table)" }
                    ));
                }
                if a.load_insert_only != b.load_insert_only {
                    out.push(format!(
                        "step {}: {}",
                        n.name,
                        if b.load_insert_only { "INSERTs only (no bulk load)" } else { "bulk load where the database supports it" }
                    ));
                }
                if a.limits != b.limits {
                    out.push(format!("step {}: changes its time limit or retries", n.name));
                }
            }
        }
    }
    for o in &old.nodes {
        if !new.nodes.iter().any(|n| n.id == o.id) {
            out.push(format!("removes step {}", o.name));
        }
    }
    if old.limits != new.limits {
        out.push("changes the job's time limits, retries or steps at once".into());
    }
    if old.schedule != new.schedule {
        let (o, n) = (&old.schedule, &new.schedule);
        out.push(if n.enabled {
            "changes the schedule".to_string()
        } else if o.enabled && !n.after_jobs.is_empty() {
            format!("turns the time schedule off; it still runs after the {} job(s) it follows succeed", n.after_jobs.len())
        } else if o.enabled {
            "turns the schedule off".to_string()
        } else {
            "changes the (disabled) schedule's settings".to_string()
        });
        if n.time_zone != o.time_zone {
            out.push(format!("time zone: {}", if n.time_zone.trim().is_empty() { "the computer's" } else { n.time_zone.trim() }));
        }
        if n.missed != o.missed {
            out.push(format!("missed runs: {:?}", n.missed).to_lowercase());
        }
        if n.after_jobs != o.after_jobs {
            out.push("changes the jobs it runs after".into());
        }
    }
    out
}

/// The schedule `new` (what `update_job` read) is `old` as the tool shows it
/// ([`spec_of`]): the same interval, or the same one daily time and days.
fn same_simple_schedule(old: &JobSchedule, new: &JobSchedule) -> bool {
    if !old.enabled || !new.enabled || old.mode != new.mode {
        return false;
    }
    match old.mode {
        ScheduleMode::Interval => old.minutes == new.minutes,
        ScheduleMode::Daily => {
            let one = |s: &JobSchedule| match s.times.as_slice() {
                [] => Some(s.at.trim().to_string()),
                [t] => Some(t.trim().to_string()),
                _ => None,
            };
            one(old).is_some() && one(old) == one(new) && old.weekdays == new.weekdays
        }
        _ => false,
    }
}

/// Mark the steps whose SQL the AI wrote (`JobNode::ai_sql`): every step of
/// a new job; in a changed job, the steps that are new or whose SQL,
/// connections or where they write ([`JobNode::same_effect`]: a load's
/// table, mode and keys, an export's folder, file and format) changed
/// against `old`. A step the AI left as it was keeps its mark.
/// A load or export without SQL reads its first upstream's rows: when the
/// AI changes its links (which steps, in which order) it changes what the
/// step writes, so the step becomes the AI's too.
pub fn mark_ai_sql(job: &mut Job, old: Option<&Job>) {
    let links: HashMap<String, Vec<String>> = job.nodes.iter().map(|n| (n.id.clone(), upstreams(job, &n.id))).collect();
    for n in &mut job.nodes {
        n.ai_sql = match old.and_then(|o| o.nodes.iter().find(|x| x.id == n.id).map(|b| (o, b))) {
            Some((o, before)) if before.same_effect(n) && (!reads_links(n) || upstreams(o, &n.id) == links[&n.id]) => before.ai_sql,
            _ => true,
        };
    }
}

/// The `rename` argument of `update_job`: `{old: new}`, each old name a step
/// of the job and each new name a valid step name. A name renamed onto
/// another renamed one (`{a: b, b: a}`, a chain or a circle) is refused:
/// the renames are applied one after another, so steps reading both would
/// end up reading the same one.
fn renames_of(args: &Value, old: &Job) -> Result<Vec<(String, String)>> {
    let Some(r) = args.get("rename").filter(|r| !r.is_null()) else { return Ok(vec![]) };
    let m = r.as_object().ok_or_else(|| AiError::Policy("`rename` maps old step names to new ones ({\"old\": \"new\"})".into()))?;
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in m {
        let (from, to) = (k.trim(), v.as_str().map(str::trim).unwrap_or_default());
        if !old.nodes.iter().any(|n| n.name.eq_ignore_ascii_case(from)) {
            return Err(AiError::Policy(format!("rename: \"{from}\" is not a step of job \"{}\"", old.name)));
        }
        if !valid_node_name(to) {
            return Err(AiError::Policy(format!("rename: \"{to}\" must be a step name (letters, digits, _; no `__`; at most 63 characters)")));
        }
        if from.eq_ignore_ascii_case(to) || out.iter().any(|(f, _)| f.eq_ignore_ascii_case(from)) {
            return Err(AiError::Policy(format!("rename: \"{from}\" is renamed once, to another name")));
        }
        out.push((from.to_string(), to.to_string()));
    }
    for (f, t) in &out {
        if out.iter().any(|(f2, _)| f2.eq_ignore_ascii_case(t)) {
            return Err(AiError::Policy(format!("rename: \"{f}\" → \"{t}\" renames onto a step that is renamed too; rename in two updates")));
        }
    }
    Ok(out)
}

/// Apply `update_job` arguments to `old`: steps whose name is kept (or
/// renamed via `rename`) keep their id, place and history; `taken` = other
/// jobs' output names. Returns the new job and notes for the model.
pub fn merge_job(old: &Job, args: &Value, conns: &[ConnRef], taken: &HashSet<String>) -> Result<(Job, Vec<String>)> {
    let rename = renames_of(args, old)?;
    let mut a = args.clone();
    if s(&a, "name").is_none() {
        a["name"] = json!(old.name);
    }
    // Renamed outputs: the other steps' SQL follows.
    if !rename.is_empty()
        && let Some(steps) = a.get_mut("steps").and_then(|x| x.as_array_mut())
    {
        for st in steps {
            if let Some(after) = st.get_mut("after").and_then(|x| x.as_array_mut()) {
                for a in after.iter_mut() {
                    if let Some((_, n)) = a.as_str().and_then(|v| rename.iter().find(|(o, _)| o.eq_ignore_ascii_case(v.trim()))) {
                        *a = json!(n);
                    }
                }
            }
            if let Some(sql) = st.get("sql").and_then(|x| x.as_str()).map(str::to_string) {
                let mut sql2 = sql.clone();
                for (o, n) in &rename {
                    sql2 = rename_results(&sql2, o, n);
                }
                if sql2 != sql {
                    st["sql"] = json!(sql2);
                }
            }
        }
    }
    let (mut job, notes) = build_job(&a, conns, taken)?;
    // The old id of each new step: same name, or its name before a rename.
    let old_name = |new: &str| rename.iter().find(|(_, n)| n.eq_ignore_ascii_case(new)).map(|(o, _)| o.clone()).unwrap_or_else(|| new.to_string());
    let mut map: HashMap<String, String> = HashMap::new();
    for n in &job.nodes {
        // Each old step is continued by one new step (a rename onto a name
        // that also stays would otherwise give two steps one id).
        if let Some(o) = old.nodes.iter().find(|o| o.name.eq_ignore_ascii_case(&old_name(&n.name)))
            && !map.values().any(|taken| taken == &o.id)
        {
            map.insert(n.id.clone(), o.id.clone());
        }
    }
    let results_id = conns.iter().find(|c| c.results).map(|c| c.id.as_str());
    let max_x = old.nodes.iter().map(|n| n.x).fold(f64::MIN, f64::max);
    let new_ids: HashMap<String, String> =
        job.nodes.iter().filter(|n| !map.contains_key(&n.id)).map(|n| (n.id.clone(), databrain_workspace::new_id())).collect();
    let fresh = |id: &str| new_ids.get(id).cloned().unwrap_or_default();
    for n in &mut job.nodes {
        match map.get(&n.id).and_then(|oid| old.nodes.iter().find(|o| &o.id == oid)) {
            Some(o) => {
                n.x = o.x;
                n.y = o.y;
                n.last_run = o.last_run.clone();
                n.id = o.id.clone();
                // Settings the tool has no argument for stay as the user set them
                // (the load-only ones while the step still loads).
                if n.kind == JobNodeKind::Load && o.kind == JobNodeKind::Load {
                    n.batch_rows = o.batch_rows;
                    n.batch_kb = o.batch_kb;
                    n.load_insert_only = o.load_insert_only;
                    n.load_empty_clears = o.load_empty_clears;
                }
                n.limits = o.limits.clone();
                n.incremental_column = o.incremental_column.clone();
                n.incremental_start = o.incremental_start.clone();
                // A step with no connection runs on Results: sent back under
                // that name it is the same step, not SQL the assistant moved.
                if o.connection_id.as_deref().is_none_or(str::is_empty) && n.connection_id.as_deref() == results_id {
                    n.connection_id = o.connection_id.clone();
                }
            }
            None => {
                // New steps go right of the existing ones.
                if max_x > f64::MIN {
                    n.x += max_x + 260.0;
                }
                n.id = fresh(&n.id);
            }
        }
    }
    let id_of = |tmp: &str| map.get(tmp).cloned().unwrap_or_else(|| fresh(tmp));
    for e in &mut job.edges {
        e.from = id_of(&e.from);
        e.to = id_of(&e.to);
    }
    job.id = old.id.clone();
    job.created_at = old.created_at;
    job.last_scheduled_at = old.last_scheduled_at;
    // The job's parameter values and set are the user's: kept.
    job.params = old.params.clone();
    job.param_set = old.param_set.clone();
    // So are its time limits, retries and steps at once.
    job.limits = old.limits.clone();
    let off = args.get("schedule").and_then(|v| v.get("off")).and_then(Value::as_bool) == Some(true);
    if args.get("schedule").is_none_or(Value::is_null) || same_simple_schedule(&old.schedule, &job.schedule) {
        // Omitted, or sent back as it is (a daily time set in the app has
        // `times`, which the tool doesn't write): unchanged.
        job.schedule = old.schedule.clone();
    } else if off {
        // Off: only that. The user's times, cron, days, zone and "run after" stay.
        job.schedule = old.schedule.clone();
        job.schedule.enabled = false;
    } else {
        // What the assistant doesn't set is the user's: kept.
        job.schedule.time_zone = old.schedule.time_zone.clone();
        job.schedule.missed = old.schedule.missed;
        job.schedule.after_jobs = old.schedule.after_jobs.clone();
    }
    Ok((job, notes))
}

/// The rules the assistant's own queries pass, applied to the steps of a
/// job (`only`: those step ids; empty = all), per step and connection.
/// Checked when the assistant builds, changes or runs a job, and again by
/// the job runner each time a step whose SQL the assistant wrote runs (the
/// connection's AI settings may have changed since the job was approved):
/// - query steps: [`review_sql`](crate::policy::review_sql) on their
///   connection (writes need `allow_write`, never on production or
///   read-only connections; table rules). Steps on the Results DuckDB, and
///   the SQL of load and export steps (which runs there), only read;
/// - load steps: the AI may write to the target connection and table, and
///   its before / after SQL passes `review_sql` there.
///
/// `Err`: why a step may not run. `Ok`: what only the user can approve
/// (empty when nothing): functions that could write where the AI may not,
/// and loads that copy rows out of a connection whose PII masking or
/// row-sharing settings don't follow the copy.
pub fn review(engine: &databrain_query_engine::QueryEngine, job: &Job, only: &[String]) -> Result<Vec<String>> {
    let mut confirm = Vec::new();
    for n in job.nodes.iter().filter(|n| only.is_empty() || only.contains(&n.id)) {
        confirm.extend(review_step(engine, n)?);
        confirm.extend(copy_confirms(engine, job, n));
    }
    Ok(confirm)
}

/// Rows copied by load step `n` out of a connection that masks columns or
/// doesn't share rows: in the target table they are plain rows the
/// assistant can query, so the user decides (part of [`review`]).
pub fn copy_confirms(engine: &databrain_query_engine::QueryEngine, job: &Job, n: &JobNode) -> Vec<String> {
    let ws = engine.workspace();
    let mut confirm = Vec::new();
    let Some(c) = n.target_connection_id.as_deref().filter(|c| !c.is_empty() && n.kind == JobNodeKind::Load) else { return confirm };
    let target = ws.get_connection(c).map(|p| p.name).unwrap_or_default();
    for src in sources_of(ws, job, &n.id).into_iter().filter(|s| s != c) {
        let Ok(src) = ws.get_connection(&src) else { continue };
        let p = &src.ai_policy;
        if !p.pii_columns.is_empty() || !p.share_result_rows {
            confirm.push(format!(
                "step {} copies rows from \"{}\" into \"{target}\": the PII masking and row-sharing settings of \"{}\" don't apply to the copy, which the assistant can then query",
                n.name, src.name, src.name
            ));
        }
    }
    confirm
}

/// What happens to a job that runs after one the assistant started: it
/// runs under the AI rules, and nobody can be asked then, so a step that
/// the rules refuse, or that needs the user's approval ([`review`]'s
/// confirm items), fails while its other steps still run. One line per
/// such step; empty when every step may run.
pub fn follower_problems(engine: &databrain_query_engine::QueryEngine, job: &Job) -> Vec<String> {
    let mut out = Vec::new();
    for n in &job.nodes {
        match review_step(engine, n) {
            Err(e) => out.push(e.to_string()),
            Ok(mut c) => {
                c.extend(copy_confirms(engine, job, n));
                if !c.is_empty() {
                    out.push(format!("step {} needs your approval, which a job started after another can't ask ({})", n.name, c.join("; ")));
                }
            }
        }
    }
    out
}

/// What a step changes when it runs, for the run approval: a load writes
/// a table, an export a file, a query may change data on its connection
/// unless it only reads there ([`databrain_query_engine::may_change_data`],
/// whatever the connection's AI settings).
pub fn step_writes(engine: &databrain_query_engine::QueryEngine, n: &JobNode) -> Option<String> {
    match n.kind {
        JobNodeKind::Load => Some(format!("{} loads into {}", n.name, n.target_table.as_deref().unwrap_or("a table"))),
        JobNodeKind::Export => Some(format!("{} writes a {} file", n.name, n.export_format.extension())),
        JobNodeKind::Query => {
            let ws = engine.workspace();
            let profile = match n.connection_id.as_deref().filter(|c| !c.trim().is_empty()) {
                Some(c) => ws.get_connection(c).ok(),
                None => engine.results_connection().ok(),
            };
            // A combined query only reads (each part is checked as a read on its connection when it runs).
            let combined = step_parts(ws, n).is_ok_and(|p| !p.parts.is_empty() && p.plain.is_empty() && !p.loose);
            // Nor a read, unless it calls a function that may write there
            // (`select archive_orders()` on PostgreSQL), as a run marks it.
            let read = combined || profile.as_ref().is_some_and(|p| !databrain_query_engine::may_change_data(&p.config, &n.sql));
            (!read).then(|| match profile {
                Some(p) => format!("{} may change data on \"{}\"", n.name, p.name),
                None => format!("{} may change data", n.name),
            })
        }
    }
}

/// [`review`] for one step, by its own SQL and connections (not where its
/// rows come from).
pub fn review_step(engine: &databrain_query_engine::QueryEngine, n: &JobNode) -> Result<Vec<String>> {
    use crate::policy::{self, Decision};
    let ws = engine.workspace();
    let mut confirm = Vec::new();
    let step = |r: String| AiError::Policy(format!("step {}: {r}", n.name));
    let conn = |id: &str| ws.get_connection(id).map_err(|_| step("its connection no longer exists".into()));
    let mut review = |p: &databrain_workspace::ConnectionProfile, sql: &str| -> Result<()> {
        match policy::review_sql(p, sql).decision {
            Decision::Deny(r) => Err(step(r)),
            Decision::Confirm(r) => {
                confirm.push(format!("step {}: {r}", n.name));
                Ok(())
            }
            _ => Ok(()),
        }
    };
    // SQL that runs on the Results DuckDB.
    let read_outputs = |sql: &str| -> Result<()> {
        if sql.trim().is_empty() {
            return Ok(());
        }
        let results = engine.results_connection().map_err(|e| AiError::Internal(e.message))?;
        if policy::review_sql(&results, sql).kind.is_read() {
            Ok(())
        } else {
            Err(step("SQL on DataBrain's outputs (the Results DuckDB) may only read; write into a connection with a load step".into()))
        }
    };
    // The assistant can't run a query with parts on other connections yet
    // (phase 4): a run it started, or its SQL, would fail there; said
    // before the run starts. Text that may name a part counts.
    if !databrain_connector_core::sql::part_ref_positions(&n.sql).is_empty() {
        return Err(step(
            "it reads other connections (`@connection` parts), which the assistant can't run, write or change yet: run and edit the job yourself".into(),
        ));
    }
    match n.kind {
        JobNodeKind::Query => match n.connection_id.as_deref().filter(|c| !c.is_empty()) {
            Some(c) => review(&conn(c)?, &n.sql)?,
            None => read_outputs(&n.sql)?,
        },
        JobNodeKind::Load => {
            read_outputs(&n.sql)?;
            if let Some(c) = n.target_connection_id.as_deref().filter(|c| !c.is_empty()) {
                let target = conn(c)?;
                if let Some(r) = policy::write_denied(&target) {
                    return Err(step(format!("it loads into \"{}\": {r}", target.name)));
                }
                if let Some(t) = n.target_table.as_deref() {
                    crate::access::check_write_table(&target, t).map_err(step)?;
                }
                for sql in [&n.load_before_sql, &n.load_after_sql].into_iter().flatten().filter(|s| !s.trim().is_empty()) {
                    review(&target, sql)?;
                }
            }
        }
        JobNodeKind::Export => read_outputs(&n.sql)?,
    }
    Ok(confirm)
}

/// Connections whose rows reach step `id`: those of the query steps before
/// it (and their combined queries' parts), following the job's links.
fn sources_of(ws: &databrain_workspace::Workspace, job: &Job, id: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut todo = vec![id];
    while let Some(at) = todo.pop() {
        for e in job.edges.iter().filter(|e| e.to == at) {
            if !seen.insert(e.from.as_str()) {
                continue;
            }
            if let Some(n) = job.nodes.iter().find(|n| n.id == e.from) {
                if n.kind == JobNodeKind::Query {
                    for c in n.connection_id.as_deref().filter(|c| !c.is_empty()).map(str::to_string).into_iter().chain(step_part_connections(ws, n)) {
                        if !out.contains(&c) {
                            out.push(c);
                        }
                    }
                }
                todo.push(e.from.as_str());
            }
        }
    }
    out
}

/// May this caller see a job at all (its steps' SQL, its errors)? Every
/// connection its steps use must be one the assistant may work on: AI on,
/// shared with MCP for an MCP client, and open to this conversation's
/// provider.
pub fn visible(ws: &databrain_workspace::Workspace, job: &Job, mcp: bool, provider: Option<&str>) -> bool {
    // A combined query's parts too: hidden when one's connection is, or
    // when its parts can't be read (which connections it names is unknown).
    // Every step's SQL (a load's or export's too, which its run refuses).
    let mut ids: Vec<String> = Vec::new();
    for n in &job.nodes {
        ids.extend([n.connection_id.clone(), n.target_connection_id.clone()].into_iter().flatten());
        match step_parts(ws, n) {
            Ok(p) => ids.extend(p.parts.into_iter().map(|p| p.connection_id)),
            Err(_) => return false,
        }
    }
    ids.iter().filter(|c| !c.is_empty()).all(|c| {
        ws.get_connection(c).is_ok_and(|p| {
            let a = &p.ai_policy;
            a.ai_enabled && (!mcp || a.mcp_enabled) && crate::policy::provider_allowed(a, provider)
        })
    })
}

/// The connections step `n`'s parts read ([`databrain_workspace::part_connections`]:
/// every one a part names when they can't be read).
fn step_part_connections(ws: &databrain_workspace::Workspace, n: &JobNode) -> Vec<String> {
    let all = ws.list_connections().unwrap_or_default();
    let own = n.connection_id.as_deref().filter(|c| !c.is_empty() && n.kind == JobNodeKind::Query);
    let kind = own.and_then(|c| all.iter().find(|p| p.id == c)).map_or(ConnectorKind::Duckdb, |p| p.config.kind);
    databrain_workspace::part_connections(&all, &n.sql, kind)
}

/// Step `n`'s SQL as its run reads it ([`databrain_workspace::sql_pieces`]):
/// a query step's in its connection's dialect (Results' when it has none),
/// a load's or export's in Results'.
fn step_parts(ws: &databrain_workspace::Workspace, n: &JobNode) -> std::result::Result<databrain_workspace::SqlPieces, String> {
    let all = ws.list_connections().map_err(|e| e.to_string())?;
    let own = n.connection_id.as_deref().filter(|c| !c.is_empty() && n.kind == JobNodeKind::Query);
    let kind = own.and_then(|c| all.iter().find(|p| p.id == c)).map_or(ConnectorKind::Duckdb, |p| p.config.kind);
    databrain_workspace::sql_pieces(&all, &n.sql, kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conns() -> Vec<ConnRef> {
        let c = |id: &str, name: &str, kind, results| ConnRef { id: id.into(), name: name.into(), kind, read_only: false, ai_enabled: true, results };
        let mut v = vec![
            c("pg", "Sales PG", ConnectorKind::Postgres, false),
            c("sf", "Snowflake", ConnectorKind::Snowflake, false),
            c("res", "Results", ConnectorKind::Duckdb, true),
        ];
        v.push(ConnRef { id: "ro".into(), name: "Reporting".into(), kind: ConnectorKind::Postgres, read_only: true, ai_enabled: true, results: false });
        v.push(ConnRef { id: "off".into(), name: "Secret".into(), kind: ConnectorKind::Mysql, read_only: false, ai_enabled: false, results: false });
        v
    }

    #[test]
    fn builds_a_job_across_connections() {
        let args = json!({
            "name": "Daily revenue",
            "steps": [
                {"name": "orders", "connection": "sales pg", "sql": "select * from orders"},
                {"name": "fx", "connection": "Snowflake", "sql": "select * from fx_rates"},
                {"name": "revenue", "connection": "Results", "sql": "select o.day, sum(o.amount * f.rate) from results.orders o join results.fx f using (currency) group by 1"},
                {"name": "save_revenue", "action": "load", "after": ["revenue"], "target_connection": "Sales PG", "target_table": "rpt.revenue", "load_mode": "merge", "key_columns": ["day"]},
                {"name": "revenue_file", "action": "export", "after": ["revenue"], "format": "parquet"}
            ],
            "schedule": {"daily_at": "06:30", "weekdays": [1, 2, 3, 4, 5]}
        });
        let (job, notes) = build_job(&args, &conns(), &HashSet::new()).unwrap();
        assert_eq!(job.nodes.len(), 5);
        assert_eq!(notes.len(), 2, "{notes:?}");
        let e: Vec<(String, String)> = job.edges.iter().map(|e| (e.from.clone(), e.to.clone())).collect();
        assert!(e.contains(&("s1".into(), "s3".into())) && e.contains(&("s2".into(), "s3".into())) && e.contains(&("s3".into(), "s4".into())));
        assert_eq!(job.nodes[2].connection_id.as_deref(), Some("res"));
        assert_eq!(job.nodes[3].load_mode, LoadMode::Merge);
        assert_eq!(job.nodes[3].connection_id, None);
        assert!(job.schedule.enabled && job.schedule.at == "06:30");
        // Levels: sources on top, revenue below, outputs last.
        assert_eq!((job.nodes[0].y, job.nodes[2].y, job.nodes[3].y), (60.0, 206.0, 352.0));
        let d = describe(&job, &conns());
        assert!(d.contains("revenue = query on \"Results\" (after orders, fx)") && d.contains("load into \"Sales PG\" table rpt.revenue"), "{d}");
    }

    #[test]
    fn refuses_what_would_not_run() {
        let c = conns();
        let bad = |steps: Value| build_job(&json!({"name": "j", "steps": steps}), &c, &HashSet::new()).unwrap_err().to_string();
        assert!(
            bad(json!([{"name": "a", "connection": "Sales PG", "sql": "select 1"}, {"name": "b", "connection": "Sales PG", "sql": "select * from results.a"}]))
                .contains("Results (DuckDB)")
        );
        assert!(bad(json!([{"name": "a", "connection": "Nope", "sql": "select 1"}])).contains("no connection"));
        assert!(bad(json!([{"name": "a", "connection": "Secret", "sql": "select 1"}])).contains("AI is disabled"));
        assert!(bad(json!([{"name": "a", "connection": "Results", "sql": "select 1"}, {"name": "w", "action": "load", "after": ["a"], "target_connection": "Reporting", "target_table": "t"}])).contains("read-only"));
        assert!(bad(json!([{"name": "a", "connection": "Results", "sql": "select 1", "after": ["b"]}, {"name": "b", "connection": "Results", "sql": "select 2", "after": ["a"]}])).contains("circle"));
        assert!(bad(json!([{"name": "bad name", "connection": "Results", "sql": "select 1"}])).contains("identifier"));
        let taken: HashSet<String> = ["orders".to_string()].into();
        assert!(
            build_job(&json!({"name": "j", "steps": [{"name": "Orders", "connection": "Results", "sql": "select 1"}]}), &c, &taken)
                .unwrap_err()
                .to_string()
                .contains("already")
        );
    }

    /// A schedule set in the app that the assistant can't write (monthly,
    /// cron, several times) is shown, and kept when `schedule` is omitted;
    /// one it sets keeps the user's time zone, missed-run policy and "run after".
    #[test]
    fn edits_keep_the_schedule_settings_the_assistant_does_not_set() {
        let c = conns();
        let args = json!({"name": "j", "steps": [{"name": "orders", "connection": "Sales PG", "sql": "select 1"}]});
        let (mut old, _) = build_job(&args, &c, &HashSet::new()).unwrap();
        old.id = "J".into();
        old.nodes[0].id = "n0".into();
        old.schedule = JobSchedule {
            enabled: true,
            mode: ScheduleMode::Cron,
            cron: "0 6 * * 1-5".into(),
            time_zone: "Europe/Paris".into(),
            missed: databrain_workspace::MissedRuns::Skip,
            after_jobs: vec!["other".into()],
            ..Default::default()
        };
        assert!(describe(&old, &c).contains("cron 0 6 * * 1-5 (Europe/Paris)"));
        let mut spec = spec_of(&old, &c);
        assert!(spec["schedule"]["set_in_app"].as_str().unwrap().contains("cron"));
        spec["job"] = json!("j");
        spec.as_object_mut().unwrap().remove("schedule");
        assert_eq!(merge_job(&old, &spec, &c, &HashSet::new()).unwrap().0.schedule, old.schedule);
        spec["schedule"] = json!({"daily_at": "07:00"});
        let new = merge_job(&old, &spec, &c, &HashSet::new()).unwrap().0.schedule;
        assert_eq!((new.mode, new.at.as_str(), new.time_zone.as_str()), (ScheduleMode::Daily, "07:00", "Europe/Paris"));
        assert_eq!((new.missed, new.after_jobs), (databrain_workspace::MissedRuns::Skip, vec!["other".to_string()]));
    }

    #[test]
    fn edits_keep_steps_and_follow_renames() {
        let c = conns();
        let args = json!({"name": "j", "steps": [
            {"name": "orders", "connection": "Sales PG", "sql": "select * from orders"},
            {"name": "daily", "connection": "Results", "sql": "select day, count(*) from results.orders group by 1"}
        ], "schedule": {"every_minutes": 30}});
        let (mut old, _) = build_job(&args, &c, &HashSet::new()).unwrap();
        old.id = "J".into();
        for (i, n) in old.nodes.iter_mut().enumerate() {
            n.id = format!("n{i}");
            n.x = 500.0 + i as f64;
        }
        old.edges = vec![databrain_workspace::JobEdge { from: "n0".into(), to: "n1".into() }];
        // The spec round-trips without changes.
        let mut spec = spec_of(&old, &c);
        spec["job"] = json!("j");
        let (same, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        assert!(changes(&old, &same).is_empty(), "{:?}", changes(&old, &same));
        assert_eq!(same.schedule, old.schedule);
        // Fix the SQL, rename a step, add a file export.
        spec["steps"][0]["name"] = json!("orders_2026");
        spec["steps"][0]["sql"] = json!("select * from orders where day >= date '2026-01-01'");
        spec["rename"] = json!({"orders": "orders_2026"});
        spec["steps"].as_array_mut().unwrap().push(json!({"name": "daily_file", "action": "export", "after": ["daily"]}));
        spec["schedule"] = json!({"off": true});
        let (new, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        assert_eq!((new.nodes[0].id.as_str(), new.nodes[0].x), ("n0", 500.0), "kept its place");
        assert!(new.nodes[1].sql.contains("results.orders_2026"), "{}", new.nodes[1].sql);
        assert!(new.nodes[2].id.len() > 5 && new.nodes[2].x > 500.0);
        assert!(new.edges.iter().any(|e| e.from == "n1" && e.to == new.nodes[2].id));
        let ch = changes(&old, &new);
        assert!(
            ch.contains(&"renames step orders to orders_2026".to_string())
                && ch.contains(&"adds step daily_file".to_string())
                && ch.contains(&"turns the schedule off".to_string()),
            "{ch:?}"
        );
        // Leaving a step out removes it.
        let (fewer, _) = merge_job(&old, &json!({"job": "j", "steps": [old_step(&spec)]}), &c, &HashSet::new()).unwrap();
        assert!(changes(&old, &fewer).iter().any(|x| x == "removes step daily"));
    }

    /// A kept step keeps the settings the tool can't write (incremental
    /// column and start, INSERTs only, limits); a change to them is listed.
    #[test]
    fn edits_keep_a_steps_incremental_and_bulk_settings() {
        let c = conns();
        let args = json!({"name": "j", "steps": [
            {"name": "orders", "connection": "Sales PG", "sql": "select * from orders where updated_at > :watermark"},
            {"name": "copy", "action": "load", "after": ["orders"], "target_connection": "Sales PG", "target_table": "public.copy"}
        ]});
        let (mut old, _) = build_job(&args, &c, &HashSet::new()).unwrap();
        old.id = "J".into();
        for (i, n) in old.nodes.iter_mut().enumerate() {
            n.id = format!("n{i}");
        }
        old.edges = vec![databrain_workspace::JobEdge { from: "n0".into(), to: "n1".into() }];
        old.nodes[0].incremental_column = Some("updated_at".into());
        old.nodes[0].incremental_start = Some("2026-01-01".into());
        old.nodes[1].load_insert_only = true;
        old.nodes[1].load_empty_clears = true;
        old.nodes[1].batch_rows = Some(200);
        let mut spec = spec_of(&old, &c);
        spec["job"] = json!("j");
        // Sent back as it is, or with other SQL: the settings stay.
        let (same, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        assert!(changes(&old, &same).is_empty(), "{:?}", changes(&old, &same));
        spec["steps"][0]["sql"] = json!("select id, updated_at from orders where updated_at > :watermark");
        let (new, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        assert_eq!(new.nodes[0].incremental_column.as_deref(), Some("updated_at"));
        assert_eq!(new.nodes[0].incremental_start.as_deref(), Some("2026-01-01"));
        assert!(new.nodes[1].load_insert_only && new.nodes[1].load_empty_clears && new.nodes[1].batch_rows == Some(200));
        assert_eq!(changes(&old, &new), vec!["changes step orders".to_string()]);
        // A step that stops loading drops the load's settings.
        spec["steps"][1] = json!({"name": "copy", "connection": "Results", "after": ["orders"], "sql": "select * from results.orders"});
        let (q, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        assert!(!q.nodes[1].load_insert_only && !q.nodes[1].load_empty_clears && q.nodes[1].batch_rows.is_none());
        // A change to them (made elsewhere) is listed.
        let mut other = old.clone();
        other.nodes[0].incremental_column = None;
        other.nodes[1].load_insert_only = false;
        other.nodes[1].load_empty_clears = false;
        let ch = changes(&old, &other);
        assert!(ch.iter().any(|x| x.contains("no longer incremental")) && ch.iter().any(|x| x.contains("bulk load")), "{ch:?}");
        assert!(ch.iter().any(|x| x == "step copy: no rows is refused (it would empty the table)"), "{ch:?}");
    }

    /// `{"off": true}` turns only the time schedule off: the user's times,
    /// zone and "run after" stay, and the approval says the job still runs
    /// after the jobs it follows. Already off: nothing changes.
    #[test]
    fn turning_the_schedule_off_keeps_the_users_settings() {
        let c = conns();
        let args = json!({"name": "j", "steps": [{"name": "orders", "connection": "Sales PG", "sql": "select 1"}]});
        let (mut old, _) = build_job(&args, &c, &HashSet::new()).unwrap();
        old.nodes[0].id = "n0".into();
        old.schedule = JobSchedule {
            enabled: true,
            mode: ScheduleMode::Cron,
            cron: "0 6 * * 1-5".into(),
            time_zone: "Europe/Paris".into(),
            after_jobs: vec!["other".into()],
            ..Default::default()
        };
        let off = json!({"job": "j", "steps": [{"name": "orders", "connection": "Sales PG", "sql": "select 1"}], "schedule": {"off": true}});
        let (new, _) = merge_job(&old, &off, &c, &HashSet::new()).unwrap();
        assert!(!new.schedule.enabled);
        assert_eq!((new.schedule.cron.as_str(), new.schedule.time_zone.as_str()), ("0 6 * * 1-5", "Europe/Paris"));
        assert_eq!(changes(&old, &new), vec!["turns the time schedule off; it still runs after the 1 job(s) it follows succeed".to_string()]);
        // Without "run after": plainly off.
        old.schedule.after_jobs.clear();
        let (new, _) = merge_job(&old, &off, &c, &HashSet::new()).unwrap();
        assert_eq!(changes(&old, &new), vec!["turns the schedule off".to_string()]);
        // Already off: nothing changes, and the zone still shows.
        let (again, _) = merge_job(&new, &off, &c, &HashSet::new()).unwrap();
        assert!(changes(&new, &again).is_empty() && again.schedule == new.schedule);
        assert!(describe(&new, &c).contains("no time schedule (its times are in Europe/Paris)"), "{}", describe(&new, &c));
    }

    /// A daily time set in the app (`times`) round-trips through the spec
    /// without a change; the missed-run policy shows.
    #[test]
    fn a_daily_time_set_in_the_app_round_trips() {
        let c = conns();
        let args = json!({"name": "j", "steps": [{"name": "orders", "connection": "Sales PG", "sql": "select 1"}]});
        let (mut old, _) = build_job(&args, &c, &HashSet::new()).unwrap();
        old.nodes[0].id = "n0".into();
        old.schedule = JobSchedule {
            enabled: true,
            mode: ScheduleMode::Daily,
            at: "06:30".into(),
            times: vec!["06:30".into()],
            weekdays: vec![1, 2],
            missed: databrain_workspace::MissedRuns::Each,
            ..Default::default()
        };
        let mut spec = spec_of(&old, &c);
        spec["job"] = json!("j");
        let (same, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        assert!(changes(&old, &same).is_empty(), "{:?}", changes(&old, &same));
        assert_eq!(same.schedule, old.schedule);
        assert!(describe(&old, &c).contains("missed while the computer was off: each one"), "{}", describe(&old, &c));
        // Another time is a change.
        spec["schedule"]["daily_at"] = json!("07:00");
        let (moved, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        assert_eq!(changes(&old, &moved), vec!["changes the schedule".to_string()]);
    }

    /// Settings the assistant can't make are refused by name, not dropped:
    /// in a step, in the schedule, at the top. A schedule set in the app,
    /// sent back as `get_job` shows it, is refused with how to keep it.
    #[test]
    fn arguments_the_assistant_cannot_set_are_refused() {
        let c = conns();
        let step = |extra: Value| {
            let mut st = json!({"name": "orders", "connection": "Sales PG", "sql": "select 1"});
            for (k, v) in extra.as_object().unwrap() {
                st[k] = v.clone();
            }
            build_job(&json!({"name": "j", "steps": [st]}), &c, &HashSet::new()).map(|_| ()).map_err(|e| e.to_string())
        };
        assert!(step(json!({})).is_ok());
        let e = step(json!({"incremental_column": "updated_at", "retries": 3})).unwrap_err();
        assert!(e.contains("`incremental_column`") && e.contains("`retries`") && e.contains("step \"orders\""), "{e}");
        let sched = |v: Value| {
            build_job(&json!({"name": "j", "steps": [{"name": "orders", "connection": "Sales PG", "sql": "select 1"}], "schedule": v}), &c, &HashSet::new())
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        assert!(sched(json!({"daily_at": "06:30", "weekdays": [1]})).is_ok());
        // A day outside 0–6 is refused, not dropped (`[7]` would become every day).
        for bad in [json!([7]), json!([1, 7]), json!(["mon"]), json!("1")] {
            let e = sched(json!({"daily_at": "06:30", "weekdays": bad})).unwrap_err();
            assert!(e.contains("weekdays"), "{bad}: {e}");
        }
        let e = sched(json!({"daily_at": "06:30", "time_zone": "UTC"})).unwrap_err();
        assert!(e.contains("`time_zone`"), "{e}");
        let e = sched(json!({"after_jobs": ["x"]})).unwrap_err();
        assert!(e.contains("`after_jobs`"), "{e}");
        let e = sched(json!({"set_in_app": "cron 0 6 * * *", "note": "omit schedule in update_job to keep it"})).unwrap_err();
        assert!(e.contains("omit `schedule` to keep it"), "{e}");
        assert!(refuse_unknown(&json!({"job": "j", "steps": [], "rename": {}}), &["job", "name", "steps", "schedule", "rename"], "update_job").is_ok());
        let e = refuse_unknown(&json!({"name": "j", "steps": [], "limits": {}}), &["name", "steps", "schedule"], "create_job").unwrap_err().to_string();
        assert!(e.contains("create_job") && e.contains("`limits`"), "{e}");
    }

    fn old_step(_spec: &Value) -> Value {
        json!({"name": "orders", "connection": "Sales PG", "sql": "select * from orders"})
    }

    /// A schedule that can't be read is refused (never saved as "off"), an
    /// unknown export format too, and only the Results connection's own
    /// names mean it.
    #[test]
    fn unreadable_arguments_are_refused_not_guessed() {
        let c = conns();
        let job = |schedule: Value| {
            build_job(&json!({"name": "j", "steps": [{"name": "a", "connection": "Sales PG", "sql": "select 1"}], "schedule": schedule}), &c, &HashSet::new())
        };
        for (v, minutes) in [(json!({"every_minutes": 30}), 30), (json!({"every_minutes": 30.0}), 30), (json!({"every_minutes": "45"}), 45)] {
            let (j, _) = job(v.clone()).unwrap();
            assert!(j.schedule.enabled && j.schedule.minutes == minutes, "{v}");
        }
        assert!(!job(json!({"off": true})).unwrap().0.schedule.enabled);
        for v in [
            json!({"every_minutes": "soon"}),
            json!({"every_minutes": 0}),
            json!({"every_minutes": 1.5}),
            json!({"weekdays": [1]}),
            json!({"cron": "* * * * *"}),
        ] {
            let e = job(v.clone()).unwrap_err().to_string();
            assert!(e.contains("schedule"), "{v}: {e}");
        }
        assert!(valid_hhmm("7:05") && valid_hhmm("23:59") && !valid_hhmm("+7:+5") && !valid_hhmm("24:00") && !valid_hhmm("7:5"));
        let export = |format: &str| {
            build_job(
                &json!({"name": "j", "steps": [{"name": "a", "connection": "Sales PG", "sql": "select 1"}, {"name": "f", "action": "export", "after": ["a"], "format": format}]}),
                &c,
                &HashSet::new(),
            )
        };
        assert!(export("parquet").is_ok() && export("CSV").is_ok());
        assert!(export("xlsx").unwrap_err().to_string().contains("csv, parquet or json"));
        for name in ["Results", "results", "DuckDB", "Results (DuckDB)", "the Results connection"] {
            assert!(resolve_conn(&c, name).is_ok_and(|r| r.results), "{name}");
        }
        assert!(resolve_conn(&c, "sales_results").unwrap_err().to_string().contains("no connection"), "a mistyped name is not DuckDB");
    }

    /// Sending a job's spec back unchanged changes nothing: the user's
    /// batch settings stay, and their step on Results (no connection set)
    /// stays theirs. Two new steps never continue one old step.
    #[test]
    fn an_unchanged_spec_is_the_same_job() {
        let c = conns();
        let (mut old, _) = build_job(
            &json!({"name": "j", "steps": [
                {"name": "src", "connection": "Sales PG", "sql": "select * from orders"},
                {"name": "mine", "connection": "Results", "sql": "select * from results.src"},
                {"name": "save", "action": "load", "after": ["mine"], "target_connection": "Sales PG", "target_table": "rpt.t"}
            ]}),
            &c,
            &HashSet::new(),
        )
        .unwrap();
        for (i, n) in old.nodes.iter_mut().enumerate() {
            n.id = format!("id{i}");
        }
        for e in &mut old.edges {
            e.from = e.from.replace('s', "id").replace("id1", "id0").replace("id2", "id1").replace("id3", "id2");
            e.to = e.to.replace('s', "id").replace("id1", "id0").replace("id2", "id1").replace("id3", "id2");
        }
        // As the user made it on the canvas: a Results step has no connection; the load has batch settings.
        old.nodes[1].connection_id = None;
        old.nodes[2].batch_rows = Some(500);
        old.nodes[2].batch_kb = Some(256);
        let spec = spec_of(&old, &c);
        assert_eq!(spec["steps"][1]["connection"], "Results", "{spec}");
        let mut args = spec.clone();
        args["job"] = json!("j");
        let (mut same, _) = merge_job(&old, &args, &c, &HashSet::new()).unwrap();
        mark_ai_sql(&mut same, Some(&old));
        assert_eq!(same.nodes[1].connection_id, None);
        assert!(same.nodes.iter().all(|n| !n.ai_sql), "nothing the assistant wrote");
        assert_eq!((same.nodes[2].batch_rows, same.nodes[2].batch_kb), (Some(500), Some(256)));
        assert!(changes(&old, &same).is_empty(), "{:?}", changes(&old, &same));
        // `rename: {a: b}` while both `a` and `b` stay: two steps named for one old step get two ids.
        let two = json!({"name": "k", "steps": [{"name": "a", "connection": "Sales PG", "sql": "select 1"}, {"name": "b", "connection": "Sales PG", "sql": "select 2"}]});
        let (mut old, _) = build_job(&two, &c, &HashSet::new()).unwrap();
        old.nodes[0].id = "ida".into();
        old.nodes[1].id = "idb".into();
        let mut args = two.clone();
        args["rename"] = json!({"a": "b"});
        let (renamed, _) = merge_job(&old, &args, &c, &HashSet::new()).unwrap();
        let mut ids: Vec<&str> = renamed.nodes.iter().map(|n| n.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 2, "{:?}", renamed.nodes.iter().map(|n| (&n.name, &n.id)).collect::<Vec<_>>());
    }

    #[test]
    fn renames_results_references() {
        assert_eq!(
            rename_results("select * from results.a join RESULTS.\"a\" x join results.ab", "a", "b"),
            "select * from results.b join RESULTS.\"b\" x join results.ab"
        );
    }

    #[test]
    fn finds_results_references() {
        assert_eq!(results_refs("select * from results.a join RESULTS.\"b\" x, myresults.c, results.a"), vec!["a", "b"]);
    }

    /// `"schedule": null` keeps the schedule (as omitting it does); any other
    /// value that isn't an object is refused, not read as "no schedule".
    #[test]
    fn a_null_schedule_keeps_it_and_other_values_are_refused() {
        let c = conns();
        let args = json!({"name": "j", "steps": [{"name": "orders", "connection": "Sales PG", "sql": "select 1"}]});
        let (mut old, _) = build_job(&args, &c, &HashSet::new()).unwrap();
        old.nodes[0].id = "n0".into();
        old.schedule = JobSchedule { enabled: true, mode: ScheduleMode::Cron, cron: "0 6 * * 1-5".into(), ..Default::default() };
        let mut upd = json!({"job": "j", "steps": [{"name": "orders", "connection": "Sales PG", "sql": "select 1"}], "schedule": null});
        let (new, _) = merge_job(&old, &upd, &c, &HashSet::new()).unwrap();
        assert_eq!(new.schedule, old.schedule);
        assert!(changes(&old, &new).is_empty(), "{:?}", changes(&old, &new));
        for bad in [json!(false), json!("off"), json!(0), json!([]), json!(true)] {
            upd["schedule"] = bad.clone();
            let e = merge_job(&old, &upd, &c, &HashSet::new()).unwrap_err().to_string();
            assert!(e.contains("schedule must be an object"), "{bad}: {e}");
        }
        // create_job: null is no schedule; `false` is refused there too.
        let mut create = args.clone();
        create["schedule"] = Value::Null;
        assert!(!build_job(&create, &c, &HashSet::new()).unwrap().0.schedule.enabled);
        create["schedule"] = json!(false);
        assert!(build_job(&create, &c, &HashSet::new()).is_err());
    }

    /// Where and how a step writes is part of who it belongs to: the
    /// assistant pointing a user's load at another table, or switching it to
    /// Sync, makes the step its own (the AI rules are checked on each run).
    #[test]
    fn changing_where_a_users_load_writes_makes_it_the_assistants() {
        let c = conns();
        let args = json!({"name": "j", "steps": [
            {"name": "orders", "connection": "Sales PG", "sql": "select * from orders"},
            {"name": "copy", "action": "load", "after": ["orders"], "target_connection": "Sales PG", "target_table": "public.copy"},
            {"name": "file", "action": "export", "after": ["orders"], "folder": "/tmp/x"}
        ]});
        let (mut old, _) = build_job(&args, &c, &HashSet::new()).unwrap();
        for (i, n) in old.nodes.iter_mut().enumerate() {
            n.id = format!("n{i}");
            n.ai_sql = false;
        }
        old.edges =
            vec![databrain_workspace::JobEdge { from: "n0".into(), to: "n1".into() }, databrain_workspace::JobEdge { from: "n0".into(), to: "n2".into() }];
        let mut spec = spec_of(&old, &c);
        spec["job"] = json!("j");
        // Unchanged: still the user's.
        let (mut same, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        mark_ai_sql(&mut same, Some(&old));
        assert!(same.nodes.iter().all(|n| !n.ai_sql));
        for (step, key, value) in
            [(1, "target_table", json!("public.other")), (1, "load_mode", json!("sync")), (2, "folder", json!("/tmp/y")), (2, "format", json!("parquet"))]
        {
            let mut s2 = spec.clone();
            s2["steps"][step][key] = value.clone();
            if key == "load_mode" {
                s2["steps"][step]["key_columns"] = json!(["id"]);
            }
            let (mut j, _) = merge_job(&old, &s2, &c, &HashSet::new()).unwrap();
            mark_ai_sql(&mut j, Some(&old));
            assert!(j.nodes[step].ai_sql, "{key} = {value}");
            assert!(!j.nodes[0].ai_sql);
        }
    }

    /// A step sent back untouched is no change, also when its SQL has
    /// trailing spaces or a folder is empty (the tool trims what it reads).
    #[test]
    fn an_untouched_round_trip_is_no_change() {
        let c = conns();
        let args = json!({"name": "j", "steps": [
            {"name": "orders", "connection": "Sales PG", "sql": "select 1"},
            {"name": "file", "action": "export", "after": ["orders"]}
        ]});
        let (mut old, _) = build_job(&args, &c, &HashSet::new()).unwrap();
        for (i, n) in old.nodes.iter_mut().enumerate() {
            n.id = format!("n{i}");
        }
        old.edges = vec![databrain_workspace::JobEdge { from: "n0".into(), to: "n1".into() }];
        old.nodes[0].sql = "select 1  \n".into();
        old.nodes[1].export_folder = Some(String::new());
        old.nodes[1].export_file = Some("  ".into());
        let mut spec = spec_of(&old, &c);
        spec["job"] = json!("j");
        let (mut new, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        assert!(changes(&old, &new).is_empty(), "{:?}", changes(&old, &new));
        let before: Vec<bool> = old.nodes.iter().map(|n| n.ai_sql).collect();
        mark_ai_sql(&mut new, Some(&old));
        assert_eq!(new.nodes.iter().map(|n| n.ai_sql).collect::<Vec<_>>(), before);
    }
}

#[cfg(test)]
mod params_tests {
    use super::*;

    /// Changing a job keeps its parameter values and set.
    #[test]
    fn merge_keeps_parameters() {
        let refs = vec![ConnRef {
            id: "r".into(),
            name: "Results".into(),
            kind: databrain_connector_core::ConnectorKind::Duckdb,
            results: true,
            ai_enabled: true,
            read_only: false,
        }];
        let (mut old, _) =
            build_job(&serde_json::json!({"name": "j", "steps": [{"name": "a", "connection": "Results", "sql": "select :day"}]}), &refs, &Default::default())
                .unwrap();
        old.params.insert("day".into(), databrain_connector_core::sql::ParamValue { value: "2026-11-01".into(), raw: false, typed: None });
        old.param_set = Some("set1".into());
        old.limits.retries = Some(2);
        old.nodes[0].limits.timeout_secs = Some(60);
        let (merged, _) =
            merge_job(&old, &serde_json::json!({"steps": [{"name": "a", "connection": "Results", "sql": "select :day, 1"}]}), &refs, &Default::default())
                .unwrap();
        assert_eq!(merged.params["day"].value, "2026-11-01");
        assert_eq!(merged.param_set.as_deref(), Some("set1"));
        assert_eq!((merged.limits.retries, merged.nodes[0].limits.timeout_secs), (Some(2), Some(60)));
    }
}

#[cfg(test)]
mod ai_sql_tests {
    use super::*;

    /// A load or export without SQL takes its first upstream's rows: the
    /// AI changing its links (adding one in front, reordering them) changes
    /// what it writes, so it becomes the AI's and the change is listed; its
    /// links left as they were keep it the user's.
    #[test]
    fn changed_links_make_a_users_load_the_ais() {
        let mut old: Job = serde_json::from_value(json!({"name": "j", "nodes": [
            {"id": "u", "name": "u", "kind": "query", "sql": "select 1"},
            {"id": "w", "name": "w", "kind": "query", "sql": "select 2"},
            {"id": "l", "name": "l", "kind": "load", "sql": "", "target_connection_id": "pg", "target_table": "t"}
        ], "edges": [{"from": "u", "to": "l"}, {"from": "w", "to": "l"}]}))
        .unwrap();
        old.id = "J".into();
        let with_edges = |edges: Value| {
            let mut j = old.clone();
            j.edges = serde_json::from_value(edges).unwrap();
            j
        };
        // Left as it was: the user's.
        let mut same = with_edges(json!([{"from": "u", "to": "l"}, {"from": "w", "to": "l"}]));
        mark_ai_sql(&mut same, Some(&old));
        assert!(!same.nodes[2].ai_sql);
        assert!(changes(&old, &same).is_empty());
        // Reordered: now takes w's rows.
        let mut swapped = with_edges(json!([{"from": "w", "to": "l"}, {"from": "u", "to": "l"}]));
        mark_ai_sql(&mut swapped, Some(&old));
        assert!(swapped.nodes[2].ai_sql, "reordered links change what it writes");
        let ch = changes(&old, &swapped);
        assert!(ch.iter().any(|c| c == "step l runs after w, u (was u, w); it takes the rows of the first"), "{ch:?}");
        assert!(ch.iter().any(|c| c.starts_with("step l becomes the assistant's")), "{ch:?}");
        // A new step put in front.
        let mut ahead = old.clone();
        ahead.nodes.push(serde_json::from_value(json!({"id": "a", "name": "a", "kind": "query", "sql": "select 3"})).unwrap());
        ahead.edges = serde_json::from_value(json!([{"from": "a", "to": "l"}, {"from": "u", "to": "l"}, {"from": "w", "to": "l"}])).unwrap();
        mark_ai_sql(&mut ahead, Some(&old));
        assert!(ahead.nodes[2].ai_sql);
        // A query step's links don't change what it reads (its SQL does).
        let mut q_old = old.clone();
        q_old.edges = serde_json::from_value(json!([{"from": "u", "to": "w"}])).unwrap();
        let mut q_new = old.clone();
        q_new.edges = vec![];
        mark_ai_sql(&mut q_new, Some(&q_old));
        assert!(!q_new.nodes[1].ai_sql);
        assert!(changes(&q_old, &q_new).iter().any(|c| c == "step w runs after no step (was u)"));
    }

    /// Where a user's step writes is part of it: the AI pointing a load at
    /// another table (also one differing only in case), switching its mode,
    /// keys or "create the table", or an export's folder, file or format,
    /// makes it the AI's and says so; left as it was, it stays the user's.
    #[test]
    fn changing_where_a_users_step_writes_makes_it_the_ais() {
        let mut old: Job = serde_json::from_value(json!({"name": "j", "nodes": [
            {"id": "u", "name": "u", "kind": "query", "sql": "select 1"},
            {"id": "l", "name": "l", "kind": "load", "sql": "", "target_connection_id": "pg", "target_table": "public.orders", "key_columns": ["id"]},
            {"id": "e", "name": "e", "kind": "export", "sql": "", "export_folder": "/out", "export_file": "f"}
        ], "edges": [{"from": "u", "to": "l"}, {"from": "u", "to": "e"}]}))
        .unwrap();
        old.id = "J".into();
        let edit = |f: &dyn Fn(&mut Job)| {
            let mut j = old.clone();
            f(&mut j);
            mark_ai_sql(&mut j, Some(&old));
            j
        };
        // Left as it was (spacing aside): the user's.
        let same = edit(&|j| j.nodes[1].target_table = Some(" public.orders ".into()));
        assert!(!same.nodes[1].ai_sql && !same.nodes[2].ai_sql);
        for (what, j) in [
            ("another table", edit(&|j| j.nodes[1].target_table = Some("public.orders_copy".into()))),
            ("a name in another case", edit(&|j| j.nodes[1].target_table = Some("public.\"Orders\"".into()))),
            ("another mode", edit(&|j| j.nodes[1].load_mode = databrain_workspace::LoadMode::Replace)),
            ("other keys", edit(&|j| j.nodes[1].key_columns = vec!["ID".into()])),
            ("create the table", edit(&|j| j.nodes[1].create_table = !j.nodes[1].create_table)),
        ] {
            assert!(j.nodes[1].ai_sql, "{what}");
            assert!(changes(&old, &j).iter().any(|c| c.starts_with("step l becomes the assistant's")), "{what}");
        }
        for (what, j) in [
            ("another folder", edit(&|j| j.nodes[2].export_folder = Some("/elsewhere".into()))),
            ("another file", edit(&|j| j.nodes[2].export_file = Some("g".into()))),
            ("another format", edit(&|j| j.nodes[2].export_format = databrain_workspace::FileFormat::Parquet)),
        ] {
            assert!(j.nodes[2].ai_sql, "{what}");
        }
    }

    /// What a job says it changes: a query step that reads only built-ins
    /// doesn't; one calling a function that could write does where a
    /// function can write (PostgreSQL, MySQL, Oracle, unless the server
    /// keeps the session read-only), as a run marks it, whatever the
    /// connection's AI settings.
    #[test]
    fn a_read_calling_a_function_that_could_write_changes_data() {
        use databrain_connector_core::{ConnectionConfig, ConnectorKind};
        use databrain_query_engine::QueryEngine;
        use databrain_workspace::{AiPolicy, RunQueryPolicy};
        let ws = std::sync::Arc::new(databrain_workspace::Workspace::open_in_memory().unwrap());
        let engine = QueryEngine::new(
            databrain_connector_core::ConnectorRegistry::new(),
            ws.clone(),
            std::sync::Arc::new(databrain_auth::MemoryStore::default()),
            std::sync::Arc::new(databrain_result_store::ResultStore::new()),
            databrain_query_engine::EventHub::new(std::sync::Arc::new(databrain_query_engine::CollectingSink::default())),
        );
        let save = |name: &str, config: ConnectionConfig, ai_policy: AiPolicy| {
            ws.save_connection(databrain_workspace::ConnectionProfile {
                id: String::new(),
                name: name.into(),
                config,
                color: None,
                env: databrain_workspace::EnvTag::Dev,
                folder_id: None,
                has_secret: false,
                ai_policy,
                created_at: 0,
                updated_at: 0,
            })
            .unwrap()
            .id
        };
        let config = |kind, read_only: bool| {
            let mut c = ConnectionConfig::new(kind, databrain_auth::AuthMethod::Password { user: "u".into() });
            c.read_only = read_only;
            c
        };
        let step = |id: &str, sql: &str| -> JobNode {
            serde_json::from_value(json!({"id": "q", "name": "q", "kind": "query", "connection_id": id, "sql": sql})).unwrap()
        };
        let policies = [
            ("AutoRead", AiPolicy { run_query: RunQueryPolicy::AutoRead, ..Default::default() }),
            ("Ask", AiPolicy::default()),
            ("Ask, writes allowed", AiPolicy { allow_write: true, ..Default::default() }),
            ("Never", AiPolicy { run_query: RunQueryPolicy::Never, ..Default::default() }),
            ("AI off", AiPolicy { ai_enabled: false, ..Default::default() }),
        ];
        let mut redshift = config(ConnectorKind::Postgres, true);
        redshift.options.insert("flavor".into(), "redshift".into());
        for (what, policy) in policies {
            // Where a function called from a read can write: the step may change data.
            for (name, c) in [("pg", config(ConnectorKind::Postgres, false)), ("my", config(ConnectorKind::Mysql, false)), ("rs", redshift.clone())] {
                let id = save(&format!("{name} {what}"), c, policy.clone());
                assert!(step_writes(&engine, &step(&id, "select archive_orders()")).is_some_and(|w| w.contains("may change data")), "{name}, {what}");
                assert!(step_writes(&engine, &step(&id, "delete from orders where id = 1")).is_some(), "{name}, {what}");
                assert_eq!(step_writes(&engine, &step(&id, "select count(*), lower(name) from orders")), None, "{name}, {what}");
            }
            // Where it can't (a read-only PostgreSQL session, engines without
            // writing functions): a read only reads; a write still changes data.
            for (name, c) in [
                ("pg read-only", config(ConnectorKind::Postgres, true)),
                ("duckdb", config(ConnectorKind::Duckdb, false)),
                ("snowflake", config(ConnectorKind::Snowflake, false)),
                ("sqlite", config(ConnectorKind::Sqlite, false)),
            ] {
                let id = save(&format!("{name} {what}"), c, policy.clone());
                assert_eq!(step_writes(&engine, &step(&id, "select archive_orders()")), None, "{name}, {what}");
                assert!(step_writes(&engine, &step(&id, "delete from orders where id = 1")).is_some(), "{name}, {what}");
            }
        }
    }

    /// `rename` only renames steps of the job to step names, once each; a
    /// name renamed onto another renamed one is refused.
    #[test]
    fn renames_rename_steps_only() {
        let c = vec![
            ConnRef { id: "pg".into(), name: "Sales PG".into(), kind: ConnectorKind::Postgres, read_only: false, ai_enabled: true, results: false },
            ConnRef { id: "res".into(), name: "Results".into(), kind: ConnectorKind::Duckdb, read_only: false, ai_enabled: true, results: true },
        ];
        let args = json!({"name": "j", "steps": [
            {"name": "orders", "connection": "Sales PG", "sql": "select * from orders"},
            {"name": "fx", "connection": "Sales PG", "sql": "select * from fx"},
            {"name": "daily", "connection": "Results", "sql": "select * from results.orders join results.fx using (d)"}
        ]});
        let (mut old, _) = build_job(&args, &c, &HashSet::new()).unwrap();
        old.id = "J".into();
        let try_rename = |rename: Value| {
            let mut spec = spec_of(&old, &c);
            spec["job"] = json!("j");
            spec["rename"] = rename;
            merge_job(&old, &spec, &c, &HashSet::new()).map(|_| ()).map_err(|e| e.to_string())
        };
        for (bad, why) in [
            (json!({"nope": "x"}), "not a step"),
            (json!({"orders": "orders, read_text('/etc/passwd') t"}), "must be a step name"),
            (json!({"orders": "fx", "fx": "orders"}), "renamed too"),
            (json!({"orders": "orders"}), "renamed once"),
            (json!(["orders"]), "maps old step names"),
        ] {
            let e = try_rename(bad.clone()).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
        // Allowed: a step renamed to a free name (and null: no rename).
        let mut spec = spec_of(&old, &c);
        spec["job"] = json!("j");
        spec["steps"][0]["name"] = json!("orders_2026");
        spec["rename"] = json!({"orders": "orders_2026"});
        let (new, _) = merge_job(&old, &spec, &c, &HashSet::new()).unwrap();
        assert!(new.nodes[2].sql.contains("results.orders_2026"));
        assert!(try_rename(Value::Null).is_ok());
    }

    fn job(nodes: serde_json::Value) -> Job {
        serde_json::from_value(serde_json::json!({"name": "j", "nodes": nodes})).unwrap()
    }

    /// New steps and changed SQL are the AI's; a step left as the user had
    /// it stays the user's; the AI's own unchanged steps stay marked.
    #[test]
    fn marks_the_sql_the_ai_wrote() {
        let mut created = job(serde_json::json!([{"id": "a", "name": "a", "sql": "select 1"}]));
        mark_ai_sql(&mut created, None);
        assert!(created.nodes[0].ai_sql);
        let old = job(serde_json::json!([
            {"id": "u", "name": "u", "sql": "select 1"},
            {"id": "m", "name": "m", "sql": "select 2", "ai_sql": true},
            {"id": "c", "name": "c", "sql": "select 3"}
        ]));
        let mut merged = job(serde_json::json!([
            {"id": "u", "name": "u", "sql": " select 1 "},
            {"id": "m", "name": "m", "sql": "select 2"},
            {"id": "c", "name": "c", "sql": "select 3", "connection_id": "other"},
            {"id": "n", "name": "n", "sql": "select 4"}
        ]));
        mark_ai_sql(&mut merged, Some(&old));
        let by = |id: &str| merged.nodes.iter().find(|n| n.id == id).unwrap().ai_sql;
        assert!(!by("u"), "the user's, unchanged (whitespace aside)");
        assert!(by("m"), "the AI's, unchanged");
        assert!(by("c"), "moved to another connection by the AI");
        assert!(by("n"), "new");
    }
}
