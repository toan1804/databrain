//! `tests/corpus/results_refs.txt`: the `results.<name>` references the
//! backend finds. The UI's scanner (`ui/src/lib/sqlText.ts`) runs the same
//! file (`sqlText.corpus.test.ts`), so the two read strings, comments and
//! names alike.

use databrain_connector_core::external::referenced_results;

struct Case {
    sql: String,
    /// (name, start, end): the name as written at chars `start..end`.
    refs: Vec<(String, usize, usize)>,
}

fn corpus() -> Vec<Case> {
    include_str!("corpus/results_refs.txt")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (sql, refs) = l.rsplit_once(" => ").unwrap_or_else(|| panic!("bad corpus line: {l}"));
            let refs: Vec<(String, usize, usize)> = serde_json::from_str(refs).unwrap_or_else(|e| panic!("bad references in `{l}`: {e}"));
            Case { sql: sql.replace("\\n", "\n"), refs }
        })
        .collect()
}

#[test]
fn backend_finds_the_corpus_references() {
    let cases = corpus();
    assert!(cases.len() > 20);
    for c in cases {
        // The spans hold the name as written: the corpus is consistent.
        for (name, start, end) in &c.refs {
            let written: String = c.sql.chars().skip(*start).take(end - start).collect();
            let unquoted = written.strip_prefix('"').and_then(|w| w.strip_suffix('"')).map(|w| w.replace("\"\"", "\""));
            assert_eq!(unquoted.as_deref().unwrap_or(&written), name, "{:?}: the span {start}..{end} isn't the name", c.sql);
        }
        let mut want: Vec<String> = Vec::new();
        for (name, ..) in &c.refs {
            if !want.iter().any(|w| w.eq_ignore_ascii_case(name)) {
                want.push(name.clone());
            }
        }
        assert_eq!(referenced_results(&c.sql), want, "{:?}", c.sql);
    }
}
