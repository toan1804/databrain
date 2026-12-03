//! mongosh-style commands → MongoDB database commands.
//!
//! Accepted (one command per run, optional `use <db>` lines before it):
//! - `db.orders.find({status: "A"}, {name: 1}).sort({at: -1}).limit(10)`
//! - `db.getCollection("my orders").aggregate([...])`, `db.getSiblingDB("x").orders.find()`
//! - `findOne`, `countDocuments`, `estimatedDocumentCount`, `distinct`, `insertOne`,
//!   `insertMany`, `updateOne`, `updateMany`, `replaceOne`, `deleteOne`, `deleteMany`,
//!   `createIndex`, `dropIndex`, `drop`, `getIndexes`
//! - `db.runCommand({...})`, `db.adminCommand({...})`, `db.getCollectionNames()`,
//!   `db.createCollection("x")`, `db.stats()`
//! - a JSON database command: `{"find": "orders", "filter": {...}}`
//!
//! Arguments are relaxed JSON (JSON5: unquoted keys, single quotes, trailing
//! commas) with `ObjectId("…")`, `ISODate("…")`, `new Date("…")`,
//! `NumberLong(…)`, `NumberInt(…)`, `NumberDecimal("…")` and `UUID("…")`.

use databrain_connector_core::mongo_text::matching;
use mongodb::bson::{Bson, Document, doc};

/// What running the command produces.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// A cursor command (`find`, `aggregate`, `listCollections`…): one row per document.
    Cursor,
    /// One document shown as one row (`runCommand`, `stats`…).
    Document,
    /// A write: rows affected from `n` / `nModified`.
    Write,
    /// `count` → one row `{count: n}`.
    Count,
    /// `distinct` → one row per value, in a column named after the field.
    Distinct(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Database to run on (`None` = the connection's).
    pub db: Option<String>,
    pub command: Document,
    pub output: Output,
    /// The shell method written (`find`, `countDocuments`, `runCommand`…);
    /// `None` for a JSON command.
    pub method: Option<String>,
}

pub fn parse(text: &str, max_rows: Option<usize>) -> Result<Plan, String> {
    let mut db: Option<String> = None;
    let mut rest = text.trim();
    // `use shop` lines.
    loop {
        let line_end = rest.find('\n').unwrap_or(rest.len());
        let line = rest[..line_end].trim().trim_end_matches(';').trim();
        if let Some(name) = line.strip_prefix("use ").map(str::trim).filter(|n| !n.is_empty() && !n.contains(char::is_whitespace)) {
            db = Some(name.trim_matches(|c| c == '"' || c == '\'').to_string());
            rest = rest[line_end..].trim_start();
            continue;
        }
        break;
    }
    let rest = rest.trim().trim_end_matches(';').trim();
    if rest.is_empty() {
        return Err("Write a command, e.g. db.orders.find({}) or {\"find\": \"orders\"}".into());
    }
    if rest.starts_with('{') {
        let command = to_document(&value(rest)?)?;
        let name = command.keys().next().cloned().unwrap_or_default();
        let output = match name.as_str() {
            "find" | "aggregate" | "listCollections" | "listIndexes" => Output::Cursor,
            "insert" | "update" | "delete" | "findAndModify" => Output::Write,
            _ => Output::Document,
        };
        return Ok(Plan { db, command, output, method: None });
    }
    if !(rest.starts_with("db.") || rest.starts_with("db[")) {
        return Err("Start with db. (db.orders.find({})) or write a JSON command ({\"find\": \"orders\"})".into());
    }
    let calls = chain(rest)?;
    let mut it = calls.into_iter();
    match it.next() {
        Some(Seg::Name(n)) if n == "db" => {}
        _ => return Err("Start with db. (db.orders.find({})) or write a JSON command ({\"find\": \"orders\"})".into()),
    }
    let mut coll: Option<String> = None;
    let mut call: Option<(String, Vec<serde_json::Value>)> = None;
    for seg in it.by_ref() {
        match seg {
            Seg::Call(m, args) if coll.is_none() && m == "getSiblingDB" => db = Some(str_arg(&args, 0, &m)?),
            Seg::Call(m, args) if coll.is_none() && m == "getCollection" => coll = Some(str_arg(&args, 0, &m)?),
            Seg::Name(n) if coll.is_none() => coll = Some(n),
            Seg::Call(m, args) => {
                call = Some((m, args));
                break;
            }
            Seg::Name(n) => return Err(format!("unexpected .{n}")),
        }
    }
    let (method, args) = call.ok_or("Call a method, e.g. .find({})")?;
    let modifiers: Vec<(String, Vec<serde_json::Value>)> = it
        .map(|s| match s {
            Seg::Call(m, a) => Ok((m, a)),
            Seg::Name(n) => Err(format!("unexpected .{n}")),
        })
        .collect::<Result<_, _>>()?;
    let plan = match coll {
        None => db_method(db, &method, &args),
        Some(c) => coll_method(db, &c, &method, &args, &modifiers, max_rows),
    };
    plan.map(|p| Plan { method: Some(method), ..p })
}

fn db_method(db: Option<String>, method: &str, args: &[serde_json::Value]) -> Result<Plan, String> {
    let d = |command: Document, output| Ok(Plan { db: db.clone(), command, output, method: None });
    match method {
        "runCommand" => {
            let command = doc_arg(args, 0, method)?;
            let output = match command.keys().next().map(String::as_str) {
                Some("find" | "aggregate" | "listCollections" | "listIndexes") => Output::Cursor,
                _ => Output::Document,
            };
            d(command, output)
        }
        "adminCommand" => Ok(Plan { db: Some("admin".into()), command: doc_arg(args, 0, method)?, output: Output::Document, method: None }),
        "getCollectionNames" | "getCollectionInfos" => d(doc! {"listCollections": 1, "nameOnly": method == "getCollectionNames"}, Output::Cursor),
        "createCollection" => {
            let mut c = doc! {"create": str_arg(args, 0, method)?};
            if args.len() > 1 {
                c.extend(doc_arg(args, 1, method)?);
            }
            d(c, Output::Document)
        }
        "stats" => d(doc! {"dbStats": 1}, Output::Document),
        "dropDatabase" => d(doc! {"dropDatabase": 1}, Output::Document),
        m => Err(format!("db.{m}() is not supported here; use db.runCommand({{…}})")),
    }
}

fn coll_method(
    db: Option<String>,
    coll: &str,
    method: &str,
    args: &[serde_json::Value],
    modifiers: &[(String, Vec<serde_json::Value>)],
    max_rows: Option<usize>,
) -> Result<Plan, String> {
    let opt_doc = |i: usize| -> Result<Option<Document>, String> { if args.len() > i { Ok(Some(doc_arg(args, i, method)?)) } else { Ok(None) } };
    let plan = |command: Document, output| Ok(Plan { db: db.clone(), command, output, method: None });
    // Arguments past the last one a method takes are refused, not ignored.
    let at_most = |n: usize| -> Result<(), String> {
        if args.len() > n { Err(format!("{method}() takes at most {n} argument{}", if n == 1 { "" } else { "s" })) } else { Ok(()) }
    };
    match method {
        "find" | "findOne" => {
            at_most(3)?;
            let mut c = doc! {"find": coll, "filter": opt_doc(0)?.unwrap_or_default()};
            if let Some(p) = opt_doc(1)? {
                c.insert("projection", p);
            }
            c.extend(options(args, 2, method, FIND_OPTIONS)?);
            for (m, a) in modifiers {
                match m.as_str() {
                    "sort" => c.insert("sort", doc_arg(a, 0, m)?),
                    "projection" | "project" => c.insert("projection", doc_arg(a, 0, m)?),
                    "limit" => c.insert("limit", int_arg(a, 0, m)?),
                    "skip" => c.insert("skip", int_arg(a, 0, m)?),
                    "hint" => c.insert("hint", a.first().map(json_to_bson).transpose()?.unwrap_or(Bson::Null)),
                    "maxTimeMS" => c.insert("maxTimeMS", int_arg(a, 0, m)?),
                    "batchSize" => c.insert("batchSize", int_arg(a, 0, m)?),
                    "collation" => c.insert("collation", doc_arg(a, 0, m)?),
                    "comment" => c.insert("comment", a.first().map(json_to_bson).transpose()?.unwrap_or(Bson::Null)),
                    "allowDiskUse" => c.insert("allowDiskUse", a.first().and_then(serde_json::Value::as_bool).unwrap_or(true)),
                    "toArray" | "pretty" => None,
                    "count" => return plan(doc! {"count": coll, "query": c.get_document("filter").cloned().unwrap_or_default()}, Output::Count),
                    _ => return Err(format!(".{m}() is not supported after find")),
                };
            }
            if method == "findOne" {
                c.insert("limit", 1);
                c.insert("singleBatch", true);
            } else if let Some(n) = max_rows {
                // The engine keeps at most `max_rows`: don't ask for more.
                let n = n as i64;
                let lim = c.get("limit").and_then(Bson::as_i64).filter(|l| *l > 0);
                if lim.is_none_or(|l| l > n) {
                    c.insert("limit", n);
                }
            }
            plan(c, Output::Cursor)
        }
        "aggregate" => {
            at_most(2)?;
            let pipeline = args.first().ok_or("aggregate needs a pipeline: aggregate([{$match: {}}])")?;
            let stages = match json_to_bson(pipeline)? {
                Bson::Array(a) => a,
                Bson::Document(d) => vec![Bson::Document(d)],
                _ => return Err("aggregate needs a pipeline array".into()),
            };
            let mut c = doc! {"aggregate": coll, "pipeline": stages, "cursor": {}};
            if let Some(o) = opt_doc(1)? {
                c.extend(o);
            }
            plan(c, Output::Cursor)
        }
        "countDocuments" | "count" => {
            at_most(2)?;
            let mut c = doc! {"count": coll, "query": opt_doc(0)?.unwrap_or_default()};
            c.extend(options(args, 1, method, COUNT_OPTIONS)?);
            plan(c, Output::Count)
        }
        "estimatedDocumentCount" => {
            at_most(1)?;
            let mut c = doc! {"count": coll};
            c.extend(options(args, 0, method, &["maxTimeMS", "comment"])?);
            plan(c, Output::Count)
        }
        "distinct" => {
            at_most(3)?;
            let key = str_arg(args, 0, method)?;
            let mut c = doc! {"distinct": coll, "key": key.clone(), "query": opt_doc(1)?.unwrap_or_default()};
            c.extend(options(args, 2, method, DISTINCT_OPTIONS)?);
            plan(c, Output::Distinct(key))
        }
        "insertOne" | "insertMany" => {
            at_most(2)?;
            let docs = if method == "insertOne" {
                vec![Bson::Document(doc_arg(args, 0, method)?)]
            } else {
                match args.first().map(json_to_bson).transpose()? {
                    Some(Bson::Array(a)) => a,
                    _ => return Err("insertMany needs an array of documents".into()),
                }
            };
            let allowed = if method == "insertMany" { INSERT_MANY_OPTIONS } else { &INSERT_MANY_OPTIONS[1..] };
            let mut c = doc! {"insert": coll, "documents": docs};
            c.extend(options(args, 1, method, allowed)?);
            plan(c, Output::Write)
        }
        "updateOne" | "updateMany" | "replaceOne" => {
            at_most(3)?;
            let q = doc_arg(args, 0, method)?;
            let u = args.get(1).ok_or(format!("{method} needs a filter and an update"))?;
            let u = json_to_bson(u)?;
            if !matches!(u, Bson::Document(_) | Bson::Array(_)) {
                return Err(format!("{method}: the update must be a document or a pipeline"));
            }
            let mut one = doc! {"q": q, "u": u, "multi": method == "updateMany"};
            let allowed = if method == "replaceOne" { REPLACE_OPTIONS } else { UPDATE_OPTIONS };
            let (opts, statement) = split_options(options(args, 2, method, allowed)?, &["upsert", "collation", "arrayFilters", "hint"]);
            one.extend(statement);
            let mut c = doc! {"update": coll, "updates": [one]};
            c.extend(opts);
            plan(c, Output::Write)
        }
        "deleteOne" | "deleteMany" => {
            at_most(2)?;
            // As in mongosh, a filter is required: `{}` (every document) is written out.
            let q = doc_arg(args, 0, method).map_err(|_| format!("{method}() needs a filter: {method}({{…}}), or {method}({{}}) for every document"))?;
            let (opts, statement) = split_options(options(args, 1, method, DELETE_OPTIONS)?, &["collation", "hint"]);
            let mut one = doc! {"q": q, "limit": if method == "deleteOne" { 1 } else { 0 }};
            one.extend(statement);
            let mut c = doc! {"delete": coll, "deletes": [one]};
            c.extend(opts);
            plan(c, Output::Write)
        }
        "createIndex" => {
            let key = doc_arg(args, 0, method)?;
            let mut index = doc! {"key": key.clone(), "name": index_name(&key)};
            if let Some(o) = opt_doc(1)? {
                index.extend(o);
            }
            plan(doc! {"createIndexes": coll, "indexes": [index]}, Output::Document)
        }
        "dropIndex" => {
            at_most(1)?;
            let index = args.first().map(json_to_bson).transpose()?.ok_or("dropIndex needs a name or key")?;
            plan(doc! {"dropIndexes": coll, "index": index}, Output::Document)
        }
        "getIndexes" => {
            at_most(0)?;
            plan(doc! {"listIndexes": coll}, Output::Cursor)
        }
        "drop" => {
            at_most(1)?;
            let mut c = doc! {"drop": coll};
            c.extend(options(args, 0, method, &["writeConcern", "comment"])?);
            plan(c, Output::Document)
        }
        "stats" => {
            at_most(0)?;
            plan(doc! {"collStats": coll}, Output::Document)
        }
        m => Err(format!(".{m}() is not supported; use find, aggregate, countDocuments, distinct, insert/update/delete…, or db.runCommand({{…}})")),
    }
}

/// Options of `find(filter, projection, options)` (fields of the `find` command).
const FIND_OPTIONS: &[&str] = &[
    "sort",
    "projection",
    "limit",
    "skip",
    "hint",
    "collation",
    "maxTimeMS",
    "batchSize",
    "comment",
    "allowDiskUse",
    "let",
    "readConcern",
    "min",
    "max",
    "returnKey",
    "showRecordId",
    "noCursorTimeout",
    "allowPartialResults",
];
const COUNT_OPTIONS: &[&str] = &["limit", "skip", "hint", "collation", "maxTimeMS", "comment", "readConcern"];
const DISTINCT_OPTIONS: &[&str] = &["collation", "maxTimeMS", "comment", "readConcern", "hint"];
/// insertMany's; insertOne takes all but `ordered`.
const INSERT_MANY_OPTIONS: &[&str] = &["ordered", "writeConcern", "bypassDocumentValidation", "comment"];
const UPDATE_OPTIONS: &[&str] = &["upsert", "collation", "arrayFilters", "hint", "writeConcern", "comment", "let", "bypassDocumentValidation"];
const REPLACE_OPTIONS: &[&str] = &["upsert", "collation", "hint", "writeConcern", "comment", "let", "bypassDocumentValidation"];
const DELETE_OPTIONS: &[&str] = &["collation", "hint", "writeConcern", "comment", "let"];

/// The options document at `i` (empty when not given). An option this
/// method doesn't take here is refused, never dropped: `deleteMany(f,
/// {collation: …})` without its collation would match other documents.
fn options(args: &[serde_json::Value], i: usize, method: &str, allowed: &[&str]) -> Result<Document, String> {
    if args.len() <= i {
        return Ok(Document::new());
    }
    let o = doc_arg(args, i, method)?;
    if let Some(k) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("{method}(): the option {k} is not supported here (it takes {}); use db.runCommand({{…}})", allowed.join(", ")));
    }
    Ok(o)
}

/// Options split into the command's (`writeConcern`, `comment`…) and the
/// one statement's (those named in `statement`: `collation`, `hint`…).
fn split_options(o: Document, statement: &[&str]) -> (Document, Document) {
    let (mut cmd, mut one) = (Document::new(), Document::new());
    for (k, v) in o {
        if statement.contains(&k.as_str()) {
            one.insert(k, v);
        } else {
            cmd.insert(k, v);
        }
    }
    (cmd, one)
}

/// `{a: 1, b: -1}` → `a_1_b_-1` (MongoDB's default index name).
fn index_name(key: &Document) -> String {
    key.iter()
        .map(|(k, v)| {
            format!(
                "{k}_{}",
                match v {
                    Bson::Int32(i) => i.to_string(),
                    Bson::Int64(i) => i.to_string(),
                    Bson::Double(f) => f.to_string(),
                    Bson::String(s) => s.clone(),
                    _ => "1".into(),
                }
            )
        })
        .collect::<Vec<_>>()
        .join("_")
}

#[derive(Debug)]
enum Seg {
    Name(String),
    Call(String, Vec<serde_json::Value>),
}

/// `db.a.b(x).c(y)` → segments. `db["my coll"]` is a name too.
fn chain(text: &str) -> Result<Vec<Seg>, String> {
    let b = text.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    let ident = |i: &mut usize| {
        let s = *i;
        // Any byte of a character outside ASCII counts as part of a name
        // (`db.khách`): names end at an ASCII delimiter, so on a boundary.
        while *i < b.len() && (b[*i].is_ascii_alphanumeric() || b[*i] == b'_' || b[*i] == b'$' || b[*i] == b'-' || b[*i] >= 0x80) {
            *i += 1;
        }
        text[s..*i].to_string()
    };
    let skip_ws = |i: &mut usize| {
        while *i < b.len() && b[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    loop {
        skip_ws(&mut i);
        if i >= b.len() {
            break;
        }
        if !out.is_empty() {
            match b[i] {
                b'.' => i += 1,
                b'[' => {
                    let end = matching(b, i).ok_or("unclosed [")?;
                    let name: String = json5::from_str(&text[i + 1..end]).map_err(|e| format!("bad collection name: {e}"))?;
                    out.push(Seg::Name(name));
                    i = end + 1;
                    continue;
                }
                _ => return Err(format!("unexpected `{}` at {}", String::from_utf8_lossy(&b[i..]).chars().next().unwrap_or('?'), i + 1)),
            }
            skip_ws(&mut i);
        }
        let name = ident(&mut i);
        if name.is_empty() {
            return Err(format!("expected a name at {}", i + 1));
        }
        skip_ws(&mut i);
        if i < b.len() && b[i] == b'(' {
            let end = matching(b, i).ok_or_else(|| format!("unclosed ( after {name}"))?;
            out.push(Seg::Call(name, args(&text[i + 1..end])?));
            i = end + 1;
        } else {
            out.push(Seg::Name(name));
        }
    }
    Ok(out)
}

fn args(text: &str) -> Result<Vec<serde_json::Value>, String> {
    if text.trim().is_empty() {
        return Ok(vec![]);
    }
    match value(&format!("[{text}]"))? {
        serde_json::Value::Array(a) => Ok(a),
        _ => unreachable!(),
    }
}

/// Relaxed JSON with shell helpers → JSON (extended JSON for helpers).
fn value(text: &str) -> Result<serde_json::Value, String> {
    let v: serde_json::Value =
        json5::from_str(&helpers(text)).map_err(|e| format!("Could not read the arguments: {}", e.to_string().lines().next().unwrap_or_default()))?;
    if let Some(n) = too_large(&v) {
        return Err(format!("{n} is larger than a 64-bit integer holds (it would be rounded): write it as NumberDecimal(\"{n}\")"));
    }
    Ok(integers(v))
}

/// A whole number past the 64-bit range (read as an unsigned one): stored
/// as a double it would lose digits.
fn too_large(v: &serde_json::Value) -> Option<u64> {
    use serde_json::Value as J;
    match v {
        J::Number(n) if n.as_i64().is_none() => n.as_u64(),
        J::Array(a) => a.iter().find_map(too_large),
        J::Object(o) => o.values().find_map(too_large),
        _ => None,
    }
}

/// JSON5 reads every number as a float: whole numbers written without a
/// point become integers again (`limit(5)`, `{age: 30}`, `{at: -1}`).
fn integers(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        J::Number(n) => match n.as_f64() {
            Some(f) if n.as_i64().is_none() && f.fract() == 0.0 && f.abs() < 9.0e15 => J::from(f as i64),
            _ => J::Number(n),
        },
        J::Array(a) => J::Array(a.into_iter().map(integers).collect()),
        J::Object(o) => J::Object(o.into_iter().map(|(k, v)| (k, integers(v))).collect()),
        v => v,
    }
}

/// Replace `ObjectId("x")` etc. (outside strings) by extended JSON.
fn helpers(text: &str) -> String {
    const H: &[&str] = &["new Date", "ObjectId", "ISODate", "NumberLong", "NumberInt", "NumberDecimal", "UUID", "Date"];
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'"' || c == b'\'' {
            let start = i;
            i += 1;
            while i < b.len() && b[i] != c {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(b.len());
            out.push_str(&text[start..i]);
            continue;
        }
        let prev_word = i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'$');
        if !prev_word && let Some(h) = H.iter().find(|h| text[i..].starts_with(*h) && text[i + h.len()..].trim_start().starts_with('(')) {
            let open = i + h.len() + (text[i + h.len()..].len() - text[i + h.len()..].trim_start().len());
            if let Some(close) = matching(b, open) {
                let inner = text[open + 1..close].trim();
                let unq = inner.trim_matches(|c| c == '"' || c == '\'');
                let rep = match *h {
                    "ObjectId" => format!("{{\"$oid\": \"{unq}\"}}"),
                    "ISODate" | "new Date" | "Date" if inner.is_empty() => format!("{{\"$date\": {{\"$numberLong\": \"{}\"}}}}", now_ms()),
                    "ISODate" | "new Date" | "Date" => format!("{{\"$date\": \"{}\"}}", iso(unq)),
                    "NumberLong" => format!("{{\"$numberLong\": \"{unq}\"}}"),
                    "NumberInt" => unq.to_string(),
                    "NumberDecimal" => format!("{{\"$numberDecimal\": \"{unq}\"}}"),
                    _ => format!("{{\"$uuid\": \"{unq}\"}}"),
                };
                out.push_str(&rep);
                i = close + 1;
                continue;
            }
        }
        // A whole character at a time: `i` stays on a character boundary,
        // which the slices above need (a byte at a time would cut `ê` in two).
        let ch = text[i..].chars().next().unwrap_or(char::REPLACEMENT_CHARACTER);
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn now_ms() -> String {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis().to_string()).unwrap_or_default()
}

/// `2024-01-02` → `2024-01-02T00:00:00Z`; times without a zone are UTC.
fn iso(s: &str) -> String {
    let s = s.trim();
    if !s.contains('T') && !s.contains(' ') {
        return format!("{s}T00:00:00Z");
    }
    let s = s.replacen(' ', "T", 1);
    let has_zone = s.ends_with('Z') || s[s.find('T').unwrap_or(0)..].contains(['+', '-']);
    if has_zone { s } else { format!("{s}Z") }
}

fn json_to_bson(v: &serde_json::Value) -> Result<Bson, String> {
    Bson::try_from(v.clone()).map_err(|e| format!("invalid value: {e}"))
}

fn to_document(v: &serde_json::Value) -> Result<Document, String> {
    match json_to_bson(v)? {
        Bson::Document(d) => Ok(d),
        _ => Err("expected a document {…}".into()),
    }
}

fn doc_arg(args: &[serde_json::Value], i: usize, m: &str) -> Result<Document, String> {
    to_document(args.get(i).ok_or_else(|| format!("{m}() needs a document argument"))?)
}

fn str_arg(args: &[serde_json::Value], i: usize, m: &str) -> Result<String, String> {
    args.get(i).and_then(|v| v.as_str()).map(str::to_string).ok_or_else(|| format!("{m}() needs a name in quotes"))
}

fn int_arg(args: &[serde_json::Value], i: usize, m: &str) -> Result<i64, String> {
    args.get(i).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).ok_or_else(|| format!("{m}() needs a number"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text outside ASCII (field names, values, comments, a pasted
    /// no-break space) is read, never a crash: the parser also runs for
    /// classification and the AI's table rules.
    #[test]
    fn text_outside_ascii_is_read() {
        let p = parse("db.khách.find({tên: 'Nguyễn', \"họ\": 'Trần'})", Some(10)).unwrap();
        assert_eq!(p.command.get_str("find").unwrap(), "khách");
        let f = p.command.get_document("filter").unwrap();
        assert_eq!((f.get_str("tên").unwrap(), f.get_str("họ").unwrap()), ("Nguyễn", "Trần"));
        let p = parse("db.t.find({_id: ObjectId('65a1b2c3d4e5f60718293a4b'), ghi_chú: 'đã xong'})", None).unwrap();
        assert!(matches!(p.command.get_document("filter").unwrap().get("_id"), Some(Bson::ObjectId(_))));
        // Whatever the text, an answer (a command or an error).
        for text in [
            "db.t.find({a: 1}) // tìm tất cả",
            "db.t.find({a:\u{a0}1})",
            "db.t.find({é",
            "db.tên.aggregate([{$match: {\"đ\": 1}}])",
            "é",
            "db.t.find({a: 'ê\\",
            "db.t.find({a: Date('ngày')})",
            "db.t🙂.find()",
            "db.t.find()🙂",
            "{\"find\": \"đơn_hàng\"}",
        ] {
            let _ = parse(text, Some(10));
            let _ = crate::analyze::analyze(text);
        }
    }

    #[test]
    fn shell_calls_become_commands() {
        let p = parse("db.orders.find({status: 'A', _id: ObjectId('65a1b2c3d4e5f60718293a4b')}, {name: 1}).sort({at: -1}).limit(5)", Some(100)).unwrap();
        assert_eq!(p.output, Output::Cursor);
        assert_eq!(p.command.get_str("find").unwrap(), "orders");
        let f = p.command.get_document("filter").unwrap();
        assert_eq!(f.get_str("status").unwrap(), "A");
        assert!(matches!(f.get("_id"), Some(Bson::ObjectId(_))));
        assert_eq!(p.command.get_document("sort").unwrap().get_i32("at").unwrap(), -1);
        assert_eq!(p.command.get_i64("limit").unwrap(), 5);
        // The row cap limits an unbounded find.
        let p = parse("db.orders.find()", Some(1001)).unwrap();
        assert_eq!(p.command.get_i64("limit").unwrap(), 1001);
        // getSiblingDB, getCollection, use, ISODate.
        let p = parse("use shop\ndb.getCollection(\"my orders\").countDocuments({at: {$gte: ISODate('2024-01-02')}})", None).unwrap();
        assert_eq!(p.db.as_deref(), Some("shop"));
        assert_eq!(p.output, Output::Count);
        assert_eq!(p.command.get_str("count").unwrap(), "my orders");
        assert!(matches!(p.command.get_document("query").unwrap().get_document("at").unwrap().get("$gte"), Some(Bson::DateTime(_))));
        let p = parse("db.getSiblingDB('crm').customers.aggregate([{$match: {}}, {$count: 'n'},])", None).unwrap();
        assert_eq!((p.db.as_deref(), p.command.get_str("aggregate").unwrap()), (Some("crm"), "customers"));
        assert_eq!(p.command.get_array("pipeline").unwrap().len(), 2);
        assert_eq!(parse("db[\"a.b\"].distinct('k')", None).unwrap().output, Output::Distinct("k".into()));
    }

    #[test]
    fn writes_and_json_commands() {
        let p = parse("db.orders.updateMany({s: 'A'}, {$set: {s: 'B'}}, {upsert: true});", None).unwrap();
        assert_eq!(p.output, Output::Write);
        let u = p.command.get_array("updates").unwrap()[0].as_document().unwrap().clone();
        assert!(u.get_bool("multi").unwrap() && u.get_bool("upsert").unwrap());
        let p = parse("db.orders.deleteOne({_id: 1})", None).unwrap();
        assert_eq!(p.command.get_array("deletes").unwrap()[0].as_document().unwrap().get_i32("limit").unwrap(), 1);
        assert_eq!(
            parse("db.t.createIndex({a: 1, b: -1})", None).unwrap().command.get_array("indexes").unwrap()[0].as_document().unwrap().get_str("name").unwrap(),
            "a_1_b_-1"
        );
        let p = parse(r#"{"find": "orders", "filter": {"a": {"$gt": 1}}}"#, None).unwrap();
        assert_eq!(p.output, Output::Cursor);
        assert_eq!(parse("db.runCommand({ping: 1})", None).unwrap().output, Output::Document);
        assert_eq!(parse("db.adminCommand({listDatabases: 1})", None).unwrap().db.as_deref(), Some("admin"));
    }

    /// Integers keep every digit up to the 64-bit limit (past 2^53, where a
    /// double would round them); a larger one is refused, not rounded.
    #[test]
    fn large_integers_keep_their_digits() {
        let p = parse("db.t.find({a: 9007199254740993, b: -9223372036854775807, c: NumberLong(12345678901234567)})", None).unwrap();
        let f = p.command.get_document("filter").unwrap();
        assert_eq!(f.get_i64("a").unwrap(), 9_007_199_254_740_993);
        assert_eq!(f.get_i64("b").unwrap(), -9_223_372_036_854_775_807);
        assert_eq!(f.get_i64("c").unwrap(), 12_345_678_901_234_567);
        let p = parse(r#"{"insert": "t", "documents": [{"n": 12345678901234567}]}"#, None).unwrap();
        assert_eq!(p.command.get_array("documents").unwrap()[0].as_document().unwrap().get_i64("n").unwrap(), 12_345_678_901_234_567);
        assert!(parse("db.t.find({a: 18446744073709551615})", None).unwrap_err().contains("NumberDecimal"));
        // Written as a decimal number: a double, as in mongosh.
        assert!(matches!(parse("db.t.find({a: 1.5e16})", None).unwrap().command.get_document("filter").unwrap().get("a"), Some(Bson::Double(_))));
    }

    /// An option is sent where the server reads it, or the command is
    /// refused: never dropped (a delete without its collation matches other
    /// documents).
    #[test]
    fn options_are_sent_or_refused() {
        let one = |p: &Plan, key: &str| p.command.get_array(key).unwrap()[0].as_document().unwrap().clone();
        let p = parse("db.t.deleteMany({name: 'é'}, {collation: {locale: 'fr', strength: 1}, writeConcern: {w: 1}})", None).unwrap();
        assert_eq!(p.command.keys().next().unwrap(), "delete");
        assert_eq!(one(&p, "deletes").get_document("collation").unwrap().get_str("locale").unwrap(), "fr");
        assert!(p.command.get_document("writeConcern").is_ok(), "the command's own options stay on the command");
        let p = parse("db.t.updateMany({a: 1}, {$set: {'x.$[e]': 0}}, {arrayFilters: [{e: 1}], upsert: true, comment: 'c'})", None).unwrap();
        let u = one(&p, "updates");
        assert!(u.get_array("arrayFilters").is_ok() && u.get_bool("upsert").unwrap());
        assert_eq!(p.command.get_str("comment").unwrap(), "c");
        let p = parse("db.t.find({a: 1}, {a: 1}, {collation: {locale: 'en'}, hint: {a: 1}})", Some(10)).unwrap();
        assert!(p.command.get_document("collation").is_ok() && p.command.get_document("hint").is_ok());
        assert!(parse("db.t.find({}).collation({locale: 'en'})", None).unwrap().command.get_document("collation").is_ok());
        assert_eq!(parse("db.t.countDocuments({}, {limit: 5})", None).unwrap().command.get_i32("limit").unwrap(), 5);
        assert!(!parse("db.t.insertMany([{a: 1}], {ordered: false})", None).unwrap().command.get_bool("ordered").unwrap());
        assert!(parse("db.t.distinct('k', {}, {collation: {locale: 'en'}})", None).unwrap().command.get_document("collation").is_ok());
        // Refused: an option the method doesn't take, an argument too many.
        assert!(parse("db.t.deleteMany({}, {colation: {locale: 'fr'}})", None).unwrap_err().contains("colation"));
        assert!(parse("db.t.insertOne({a: 1}, {ordered: false})", None).unwrap_err().contains("ordered"));
        assert!(parse("db.t.replaceOne({}, {a: 1}, {arrayFilters: []})", None).unwrap_err().contains("arrayFilters"));
        assert!(parse("db.t.deleteOne({a: 1}, {}, {})", None).unwrap_err().contains("at most 2"));
        assert!(parse("db.t.find({}, {}, {}, {})", None).unwrap_err().contains("at most 3"));
        assert!(parse("db.t.getIndexes({})", None).is_err());
    }

    /// As in mongosh, a delete names its filter; `{}` is every document.
    #[test]
    fn deletes_need_a_filter() {
        assert!(parse("db.t.deleteMany()", None).unwrap_err().contains("needs a filter"));
        assert!(parse("db.t.deleteOne()", None).unwrap_err().contains("needs a filter"));
        let p = parse("db.t.deleteMany({})", None).unwrap();
        assert!(p.command.get_array("deletes").unwrap()[0].as_document().unwrap().get_document("q").unwrap().is_empty());
    }

    #[test]
    fn helpful_errors() {
        assert!(parse("", None).unwrap_err().contains("Write a command"));
        assert!(parse("select * from t", None).unwrap_err().contains("db."));
        assert!(parse("db.t.find({a: })", None).unwrap_err().contains("arguments"));
        assert!(parse("db.t.mapReduce()", None).unwrap_err().contains("not supported"));
        assert!(parse("db.t.find(", None).unwrap_err().contains("unclosed"));
        // Helpers inside strings are kept as text.
        let p = parse("db.t.find({note: 'ObjectId(\"x\")'})", None).unwrap();
        assert_eq!(p.command.get_document("filter").unwrap().get_str("note").unwrap(), "ObjectId(\"x\")");
    }

    /// A combined query's MongoDB part ends where this parser's command
    /// does (connector-core reads it by hand, `sql/combined.rs` `part`):
    /// over strings, comments and brackets holding `)`, the part is the
    /// whole command, which this parser accepts, and nothing after it.
    #[test]
    fn combined_parts_end_where_the_command_does() {
        use databrain_connector_core::ConnectorKind;
        use databrain_connector_core::sql::{ConnectionRef, parse_combined};
        let corpus = [
            r#"db.orders.find({note: ")"})"#,
            r#"db.orders.find({t: 'it\'s )'})"#,
            r#"db.orders.find({a: "\")"})"#,
            r#"db.orders.find({a: "\\"}, {_id: 0})"#,
            r#"db.orders.find({a: 'x"y)'})"#,
            "db.orders.find({a: 1} /* ) */, {_id: 0})",
            "db.orders.find({a: 1} /* it's ( */)",
            "db.orders.find({a: 1}, // ) it's\n {_id: 0})",
            "db.orders.find({a: 1} // (\n)",
            r#"db.orders.find({a: "/* not a comment )"})"#,
            r#"db.orders.find({a: "// not a comment )"})"#,
            r#"db.orders.aggregate([{$match: {a: "("}}, {$group: {_id: "$a", n: {$sum: 1}}}])"#,
            r#"db.orders.find({a: {$in: ["]", "}", ")"]}}).sort({at: -1}).limit(5)"#,
            r#"db.getCollection("my (orders)").find({})"#,
            r#"db["odd)name"].find({})"#,
            r#"db.getSiblingDB("shop").orders.countDocuments({a: "))"})"#,
            r#"{"find": "orders", "filter": {"a": ")"}}"#,
            r#"{find: 'orders', filter: {a: '(', b: [1, 2, {c: ")"}]}}"#,
            r#"db.orders.find({at: ISODate("2024-01-01T00:00:00Z"), id: ObjectId('65a1b2c3d4e5f60718293a4b')})"#,
            "use shop\ndb.orders.find({a: ')'})",
            r#"db.khách.find({ghi_chú: "đã xong )"})"#,
        ];
        for command in corpus {
            let text = format!("with o as (@mongo {command}), p as (@pg select ')' as x) select * from o, p");
            let mut kinds = |r: &ConnectionRef| match r {
                ConnectionRef::Name(n) if n == "mongo" => Ok(ConnectorKind::Mongodb),
                _ => Ok(ConnectorKind::Postgres),
            };
            let combined = parse_combined(&text, &mut kinds).unwrap_or_else(|e| panic!("{command}: {e:?}")).expect(command);
            let part = &combined.parts[0];
            assert_eq!(part.sql, command, "the part isn't the command");
            // The `)` closing the part comes right after the command.
            let start = text.find(command).unwrap();
            assert_eq!(part.body_span.end, start + command.len() + 1, "{command}: the part ends elsewhere");
            assert_eq!(combined.parts[1].sql, "select ')' as x", "{command}: the next part moved");
            parse(&part.sql, None).unwrap_or_else(|e| panic!("{command}: the parser refuses the part: {e}"));
        }
    }
}
