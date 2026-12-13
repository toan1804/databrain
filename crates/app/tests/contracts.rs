//! Contracts between the backend and the UI that no compiler checks: the
//! commands `ui/src/lib/api.ts` calls and the arguments it sends, the
//! commands the e2e mock answers, and the event names both sides use. Read
//! from the sources, as the traits test reads `sourceTraits.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

// ------------------------------------------------------------------ a small TS/JS reader

/// Where the string, template or comment starting at `i` ends (one past it),
/// or `None` when none starts there.
fn skip_ts_token(b: &[u8], i: usize) -> Option<usize> {
    match b[i] {
        q @ (b'"' | b'\'' | b'`') => {
            let mut j = i + 1;
            while j < b.len() && b[j] != q {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            Some((j + 1).min(b.len()))
        }
        b'/' if b.get(i + 1) == Some(&b'/') => Some(b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |p| i + p)),
        b'/' if b.get(i + 1) == Some(&b'*') => Some(find(b, i + 2, "*/").map_or(b.len(), |p| p + 2)),
        // A regular expression (`/can't/`): where a value starts, not after one.
        b'/' if b[..i].iter().rev().find(|c| !c.is_ascii_whitespace()).is_none_or(|c| b"(,=:[!&|?{};".contains(c)) => {
            let (mut j, mut class) = (i + 1, false);
            while j < b.len() && b[j] != b'\n' && (class || b[j] != b'/') {
                match b[j] {
                    b'\\' => j += 1,
                    b'[' => class = true,
                    b']' => class = false,
                    _ => {}
                }
                j += 1;
            }
            Some((j + 1).min(b.len()))
        }
        _ => None,
    }
}

fn find(b: &[u8], from: usize, pat: &str) -> Option<usize> {
    b.get(from..)?.windows(pat.len()).position(|w| w == pat.as_bytes()).map(|p| p + from)
}

/// The index of the bracket closing the one at `open` (`(`, `[`, `{`),
/// skipping strings and comments.
fn closing(b: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        if let Some(end) = skip_ts_token(b, i) {
            i = end;
            continue;
        }
        match b[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unclosed bracket at byte {open}")
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// A string literal at `i`: its text and where it ends.
fn string_at(b: &[u8], i: usize) -> Option<(String, usize)> {
    let q = *b.get(i)?;
    if q != b'"' && q != b'\'' {
        return None;
    }
    let end = skip_ts_token(b, i)?;
    Some((String::from_utf8_lossy(&b[i + 1..end - 1]).into_owned(), end))
}

/// An object literal's entries at its top level.
enum Entry {
    Key(String),
    Spread(String),
}

/// The top-level entries of the object literal whose `{` is at `open`.
fn object_entries(b: &[u8], open: usize) -> Vec<Entry> {
    let close = closing(b, open);
    let mut out = Vec::new();
    let mut start = open + 1;
    let mut depth = 0usize;
    let mut i = open + 1;
    let mut push = |s: &[u8]| {
        let s = String::from_utf8_lossy(s);
        let s = s.trim();
        // Leading comments (`/** … */ key: …`).
        let mut t = s.as_bytes();
        loop {
            let k = skip_ws(t, 0);
            if k >= t.len() {
                break;
            }
            match skip_ts_token(t, k) {
                Some(e) if t[k] == b'/' => t = &t[e..],
                _ => break,
            }
        }
        let s = String::from_utf8_lossy(t).trim().to_string();
        if s.is_empty() {
            return;
        }
        if let Some(rest) = s.strip_prefix("...") {
            out.push(Entry::Spread(rest.trim().to_string()));
        } else if let Some((k, _)) = string_at(s.as_bytes(), 0) {
            out.push(Entry::Key(k));
        } else {
            let k: String = s.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$').collect();
            assert!(!k.is_empty(), "can't read an object key in `{s}`");
            out.push(Entry::Key(k));
        }
    };
    while i < close {
        if let Some(end) = skip_ts_token(b, i) {
            i = end;
            continue;
        }
        match b[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                push(&b[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    push(&b[start..close]);
    out
}

/// Where `word` appears in code (not in strings or comments) as a whole word.
fn code_positions(b: &[u8], word: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    while i < b.len() {
        if let Some(end) = skip_ts_token(b, i) {
            i = end;
            continue;
        }
        if b[i..].starts_with(word.as_bytes()) && (i == 0 || !ident(b[i - 1])) && !b.get(i + word.len()).is_some_and(|&c| ident(c)) {
            out.push(i);
            i += word.len();
            continue;
        }
        i += 1;
    }
    out
}

/// A `call` in api.ts: the command, its line and its top-level argument keys
/// (`None`: no arguments).
struct Call {
    cmd: String,
    line: usize,
    keys: Option<Vec<Entry>>,
}

fn line_of(b: &[u8], i: usize) -> usize {
    b[..i].iter().filter(|&&c| c == b'\n').count() + 1
}

fn api_calls(text: &str) -> Vec<Call> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for at in code_positions(b, "call") {
        let mut i = at + 4;
        // The definition (`async function call<T>(cmd: string, …)`).
        if b[..at].ends_with(b"function ") {
            continue;
        }
        // The result type: `call<{ jobs: X[] }>(`, `call<Record<string, T>>(`.
        if b.get(i) == Some(&b'<') {
            let mut depth = 0usize;
            loop {
                if let Some(end) = skip_ts_token(b, i) {
                    i = end;
                    continue;
                }
                match b[i] {
                    b'<' => depth += 1,
                    b'>' if b[i - 1] != b'=' => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        if b.get(i) != Some(&b'(') {
            continue;
        }
        let line = line_of(b, at);
        let j = skip_ws(b, i + 1);
        let (cmd, end) = string_at(b, j).unwrap_or_else(|| panic!("api.ts:{line}: `call` with a command that isn't a string literal"));
        let k = skip_ws(b, end);
        let keys = match b[k] {
            b')' => None,
            b',' => {
                let o = skip_ws(b, k + 1);
                assert_eq!(b[o], b'{', "api.ts:{line}: `{cmd}`'s arguments must be an object literal to be checked");
                Some(object_entries(b, o))
            }
            _ => panic!("api.ts:{line}: can't read the call of `{cmd}`"),
        };
        out.push(Call { cmd, line, keys });
    }
    out
}

// ------------------------------------------------------------------ the Rust commands

/// The commands `generate_handler!` registers: name → module.
fn registered() -> BTreeMap<String, String> {
    let lib = read("crates/app/src/lib.rs");
    let start = lib.find("generate_handler![").expect("generate_handler! in lib.rs");
    let end = start + lib[start..].find(']').unwrap();
    lib[start + "generate_handler![".len()..end]
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|p| {
            let p = p.strip_prefix("commands::").unwrap_or_else(|| panic!("{p}: expected commands::<module>::<name>"));
            let (m, n) = p.split_once("::").unwrap();
            (n.to_string(), m.to_string())
        })
        .collect()
}

/// A command's parameter: its name and whether the UI may leave it out.
#[derive(Debug)]
struct Param {
    name: String,
    optional: bool,
}

/// Split `s` at commas outside `<>`, `()` and `[]`.
fn split_top(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    let b = s.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'<' | b'(' | b'[' => depth += 1,
            b'>' if i > 0 && (b[i - 1] == b'-' || b[i - 1] == b'=') => {}
            b'>' | b')' | b']' => depth -= 1,
            b',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out.into_iter().map(str::trim).filter(|p| !p.is_empty()).collect()
}

/// Types Tauri passes itself (never sent by the UI).
fn injected(ty: &str) -> bool {
    let t = ty.trim_start_matches("tauri::").trim_start_matches("ipc::");
    ["State<", "AppHandle", "Window", "WebviewWindow", "Webview", "Request<"].iter().any(|p| t.starts_with(p))
}

fn params_of(src: &str) -> Vec<Param> {
    split_top(src)
        .into_iter()
        .filter_map(|p| {
            let (name, ty) = p.split_once(':').unwrap_or_else(|| panic!("can't read the parameter `{p}`"));
            let (name, ty) = (name.trim().trim_start_matches("mut ").trim(), ty.trim());
            (!injected(ty)).then(|| Param { name: name.to_string(), optional: ty.starts_with("Option<") || ty.starts_with("std::option::Option<") })
        })
        .collect()
}

/// Every `#[tauri::command]` in `crates/app/src/commands/<module>.rs`: name → parameters.
fn commands_of(module: &str) -> BTreeMap<String, Vec<Param>> {
    let text = read(&format!("crates/app/src/commands/{module}.rs"));
    let mut out = BTreeMap::new();
    for (at, _) in text.match_indices("#[tauri::command]") {
        let rest = &text[at..];
        let f = rest.find("fn ").unwrap();
        let open = f + rest[f..].find('(').unwrap();
        let name = rest[f + 3..open].trim().split('<').next().unwrap().trim().to_string();
        let mut depth = 0;
        let mut close = open;
        for (i, c) in rest[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = open + i;
                        break;
                    }
                }
                _ => {}
            }
        }
        out.insert(name, params_of(&rest[open + 1..close]));
    }
    out
}

/// Tauri's name for a parameter's key (`connection_id` → `connectionId`).
fn camel(snake: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for c in snake.chars() {
        if c == '_' && !out.is_empty() {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

fn snake(camel: &str) -> String {
    let mut out = String::new();
    for c in camel.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The problems of one call's arguments against the command's parameters.
fn arg_problems(cmd: &str, keys: &[String], params: &[Param]) -> Vec<String> {
    let mut out = Vec::new();
    for p in params.iter().filter(|p| !p.optional) {
        if !keys.iter().any(|k| *k == camel(&p.name)) {
            out.push(format!("`{cmd}` needs `{}` (parameter `{}`), which the call doesn't send", camel(&p.name), p.name));
        }
    }
    for k in keys {
        if !params.iter().any(|p| camel(&p.name) == *k) {
            let hint = match params.iter().find(|p| p.name == snake(k) || p.name == *k) {
                Some(p) => format!(" (Tauri expects `{}`)", camel(&p.name)),
                None => String::new(),
            };
            out.push(format!("`{cmd}` has no parameter for the key `{k}`{hint}"));
        }
    }
    out
}

#[test]
fn the_parameter_reader_handles_nested_generics() {
    let p = params_of(
        "state: State<'_, AppState>, app: tauri::AppHandle, pairs: Option<Vec<(String, String)>>, map: std::collections::HashMap<String, Vec<u8>>, mut f: Box<dyn Fn(u8) -> u8>",
    );
    let got: Vec<_> = p.iter().map(|p| (p.name.as_str(), p.optional)).collect();
    assert_eq!(got, [("pairs", true), ("map", false), ("f", false)]);
    assert_eq!(camel("connection_id"), "connectionId");
    assert_eq!(snake("connectionId"), "connection_id");
    let params = params_of("state: State<'_, AppState>, connection_id: String, limit: Option<u32>");
    assert!(arg_problems("x", &["connectionId".into()], &params).is_empty());
    assert_eq!(
        arg_problems("x", &["connection_id".into(), "extra".into()], &params),
        [
            "`x` needs `connectionId` (parameter `connection_id`), which the call doesn't send",
            "`x` has no parameter for the key `connection_id` (Tauri expects `connectionId`)",
            "`x` has no parameter for the key `extra`",
        ]
    );
}

#[test]
fn the_call_reader_reads_types_with_braces_and_arrows() {
    let calls = api_calls(
        r#"
        async function call<T>(cmd: string, args?: Record<string, unknown>) {}
        const api = {
          a: () => call<{ jobs: X[]; f: (a: number) => void }>("list_jobs"),
          // call("in_a_comment")
          b: (id: string) => call<Record<string, Y<Z>>>("get_x", { id, /** c */ limit: 5, "q-k": f(1, 2), nested: { inner: 1 } }),
        };"#,
    );
    let got: Vec<_> = calls
        .iter()
        .map(|c| (c.cmd.as_str(), c.keys.as_ref().map(|k| k.iter().map(|e| if let Entry::Key(k) = e { k.as_str() } else { "..." }).collect::<Vec<_>>())))
        .collect();
    assert_eq!(got, [("list_jobs", None), ("get_x", Some(vec!["id", "limit", "q-k", "nested"]))]);
}

/// Every command api.ts calls is registered and every registered command is
/// called; each call sends every parameter the command needs and nothing else.
#[test]
fn api_ts_calls_match_the_registered_commands() {
    let handlers = registered();
    let mut commands: BTreeMap<String, Vec<Param>> = BTreeMap::new();
    for module in handlers.values().collect::<BTreeSet<_>>() {
        commands.extend(commands_of(module));
    }
    let calls = api_calls(&read("ui/src/lib/api.ts"));
    let mut problems = Vec::new();
    let called: BTreeSet<&str> = calls.iter().map(|c| c.cmd.as_str()).collect();
    for c in &called {
        if !handlers.contains_key(*c) {
            problems.push(format!("api.ts calls `{c}`, which generate_handler! (crates/app/src/lib.rs) doesn't register"));
        }
    }
    for (h, m) in &handlers {
        if !called.contains(h.as_str()) {
            problems.push(format!("`{h}` (commands/{m}.rs) is registered but api.ts never calls it"));
        }
        if !commands.contains_key(h) {
            problems.push(format!("`{h}` is registered but commands/{m}.rs has no #[tauri::command] fn {h}"));
        }
    }
    for c in &calls {
        let Some(params) = commands.get(&c.cmd) else { continue };
        let mut keys = Vec::new();
        for e in c.keys.iter().flatten() {
            match e {
                Entry::Key(k) => keys.push(k.clone()),
                Entry::Spread(s) => problems.push(format!("api.ts:{}: `{}` spreads `{s}` into its arguments: write the keys out", c.line, c.cmd)),
            }
        }
        problems.extend(arg_problems(&c.cmd, &keys, params).into_iter().map(|p| format!("api.ts:{}: {p}", c.line)));
    }
    assert!(problems.is_empty(), "api.ts and the commands disagree:\n  {}", problems.join("\n  "));
}

/// The commands the e2e tests mock (`backend()`, `answer()`, the mock's
/// built-in handlers, `handlers.x`): each is one the app registers, so a
/// renamed command can't leave a test answering a name nothing calls.
#[test]
fn e2e_mocks_answer_registered_commands() {
    let handlers = registered();
    let dir = root().join("ui/e2e");
    let mut mocked: Vec<(String, String)> = Vec::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.extend(std::fs::read_dir(dir.join("screenshots")).into_iter().flatten().map(|e| e.unwrap().path()));
    for path in files.into_iter().filter(|p| p.extension().is_some_and(|e| e == "ts" || e == "js")) {
        let name = path.strip_prefix(&dir).unwrap().display().to_string();
        let text = std::fs::read_to_string(&path).unwrap();
        let b = text.as_bytes();
        let mut add = |k: String, at: usize| {
            if !k.starts_with("__") {
                mocked.push((k, format!("{name}:{}", line_of(b, at))));
            }
        };
        // backend({ … }) and the object backend() returns.
        for at in code_positions(b, "backend") {
            let paren = skip_ws(b, at + "backend".len());
            if b.get(paren) != Some(&b'(') {
                continue;
            }
            let i = skip_ws(b, paren + 1);
            let body = if b.get(i) == Some(&b'{') {
                Some(i)
            } else if b[..at].ends_with(b"function ") {
                // `function backend(over…): … { return { … }; }`
                find(b, closing(b, paren), "return {").map(|r| r + "return ".len())
            } else {
                None
            };
            for e in body.map(|o| object_entries(b, o)).unwrap_or_default() {
                if let Entry::Key(k) = e {
                    add(k, at);
                }
            }
        }
        // answer(page, "cmd", …)
        for at in code_positions(b, "answer") {
            let i = skip_ws(b, at + "answer".len());
            if b.get(i) != Some(&b'(') {
                continue;
            }
            let args = &text[i + 1..closing(b, i)];
            if let Some(cmd) = split_top(args).get(1).and_then(|a| string_at(a.as_bytes(), 0)) {
                add(cmd.0, at);
            }
        }
        // handlers.cmd = / handlers.cmd ??= and the mock's `builtins = { … }`.
        for at in code_positions(b, "handlers") {
            if b.get(at + "handlers".len()) == Some(&b'.') {
                let k: String = text[at + "handlers.".len()..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                add(k, at);
            }
        }
        for at in code_positions(b, "builtins") {
            let i = skip_ws(b, at + "builtins".len());
            let o = skip_ws(b, i + 1);
            if b.get(i) == Some(&b'=') && b.get(o) == Some(&b'{') {
                for e in object_entries(b, o) {
                    if let Entry::Key(k) = e {
                        add(k, at);
                    }
                }
            }
        }
    }
    assert!(mocked.iter().any(|(k, _)| k == "list_connections"), "the e2e reader found no mocked command");
    // A Tauri plugin's command (`plugin:dialog|open`) counts when the app adds the plugin.
    let lib = std::fs::read_to_string(root().join("crates/app/src/lib.rs")).unwrap();
    let plugin =
        |k: &str| k.strip_prefix("plugin:").and_then(|r| r.split_once('|')).is_some_and(|(name, _)| lib.contains(&format!(".plugin(tauri_plugin_{name}::")));
    let unknown: Vec<_> = mocked.iter().filter(|(k, _)| !handlers.contains_key(k) && !plugin(k)).map(|(k, at)| format!("{at}: `{k}`")).collect();
    assert!(unknown.is_empty(), "e2e mocks answer commands the app doesn't register:\n  {}", unknown.join("\n  "));
    assert!(!plugin("plugin:nope|open") && plugin("plugin:dialog|open"), "plugins are read from lib.rs");
}

/// Every `*_EVENT` name the backend emits on has a `listen` in api.ts, and
/// every `listen` there has a backend constant.
#[test]
fn event_names_match_api_ts_listeners() {
    let mut emitted = BTreeMap::new();
    let src = root().join("crates/app/src");
    let mut stack = vec![src.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e == "rs") {
                for line in std::fs::read_to_string(&p).unwrap().lines() {
                    let l = line.trim_start().trim_start_matches("pub ").trim_start_matches("pub(crate) ");
                    if let Some(rest) = l.strip_prefix("const ")
                        && let Some((name, value)) = rest.split_once(": &str = \"")
                        && name.ends_with("_EVENT")
                    {
                        let value = value.split('"').next().unwrap().to_string();
                        emitted.insert(value, format!("{} {name}", p.strip_prefix(&src).unwrap().display()));
                    }
                }
            }
        }
    }
    assert!(emitted.contains_key("job-event"), "no *_EVENT constant found: {emitted:?}");
    let api = read("ui/src/lib/api.ts");
    let b = api.as_bytes();
    let mut listened = BTreeSet::new();
    for at in code_positions(b, "listen") {
        let mut i = at + "listen".len();
        if b.get(i) == Some(&b'<') {
            i = at + api[at..].find('>').unwrap() + 1;
        }
        if b.get(i) == Some(&b'(')
            && let Some((name, _)) = string_at(b, skip_ws(b, i + 1))
        {
            listened.insert(name);
        }
    }
    let mut problems: Vec<String> =
        emitted.iter().filter(|(e, _)| !listened.contains(*e)).map(|(e, at)| format!("{at} = \"{e}\" has no listen(\"{e}\") in api.ts")).collect();
    problems.extend(listened.iter().filter(|e| !emitted.contains_key(*e)).map(|e| format!("api.ts listens to \"{e}\", which no *_EVENT constant names")));
    assert!(problems.is_empty(), "event names disagree:\n  {}", problems.join("\n  "));
}
