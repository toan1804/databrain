use super::*;
use databrain_connector_core::ConnectorKind as K;

fn cat(parts: &[String]) -> Option<CatalogTable> {
    // Like the explorer cache: a schema, when given, must match.
    if parts.len() > 1 && !parts[parts.len() - 2].eq_ignore_ascii_case("sales") {
        return None;
    }
    let name = parts.last()?.to_lowercase();
    let cols: &[&str] = match name.as_str() {
        "orders" => &["id", "customer_id", "amount", "status", "created_at"],
        "customers" => &["id", "name", "country"],
        _ => return None,
    };
    Some(CatalogTable { name: format!("sales.{name}"), columns: cols.iter().map(|c| c.to_string()).collect(), view_sql: None })
}

fn run(sql: &str) -> Lineage {
    analyze(sql, K::Postgres, &cat)
}

fn name(g: &Lineage, id: &str) -> String {
    g.nodes.iter().find(|n| n.id == id).unwrap().name.clone()
}

/// `orders.amount -aggregate-> Result.total` style lines, sorted.
fn edges(g: &Lineage) -> Vec<String> {
    let mut v: Vec<String> = g
        .edges
        .iter()
        .map(|e| {
            let k = serde_json_kind(e.kind);
            format!(
                "{}{} -{k}-> {}{}",
                name(g, &e.from),
                e.from_column.as_ref().map(|c| format!(".{c}")).unwrap_or_default(),
                name(g, &e.to),
                e.to_column.as_ref().map(|c| format!(".{c}")).unwrap_or_default()
            )
        })
        .collect();
    v.sort();
    v
}

fn serde_json_kind(k: EdgeKind) -> &'static str {
    match k {
        EdgeKind::Direct => "direct",
        EdgeKind::Transform => "transform",
        EdgeKind::Aggregate => "aggregate",
        EdgeKind::Filter => "filter",
        EdgeKind::Join => "join",
    }
}

#[test]
fn select_join_aggregate_filter() {
    let g = run("select c.name, sum(o.amount) as total, upper(c.country) country_u \
         from orders o join customers c on c.id = o.customer_id \
         where o.status = 'paid' group by 1, 3");
    assert_eq!(
        edges(&g),
        vec![
            "sales.customers.country -transform-> Result.country_u",
            "sales.customers.id -join-> Result",
            "sales.customers.name -direct-> Result.name",
            "sales.orders.amount -aggregate-> Result.total",
            "sales.orders.customer_id -join-> Result",
            "sales.orders.status -filter-> Result",
        ]
    );
    assert!(g.warnings.is_empty(), "{:?}", g.warnings);
    assert_eq!(g.statements[0].kind, "select");
    let detail = |c: &str| g.edges.iter().find(|e| e.from_column.as_deref() == Some(c) && e.to_column.is_none()).and_then(|e| e.detail.clone());
    assert_eq!(detail("customer_id").as_deref(), Some("JOIN customers c ON c.id = o.customer_id"));
    assert_eq!(detail("status").as_deref(), Some("WHERE o.status = 'paid'"));
    let g2 = run("select o.id from orders o left join customers c using (id)");
    assert!(g2.edges.iter().all(|e| e.kind != EdgeKind::Join || e.detail.as_deref() == Some("LEFT JOIN customers c USING (id)")), "{:?}", g2.edges);
    let total = g.nodes.iter().find(|n| n.name == "Result").unwrap().columns.iter().find(|c| c.name == "total").unwrap();
    assert_eq!(total.expr.as_deref(), Some("sum(o.amount)"));
}

#[test]
fn ctes_star_and_subqueries() {
    let g = run("with paid as (select * from orders where status = 'paid'), \
              per_c as (select customer_id, count(*) n from paid group by customer_id) \
         select p.customer_id, p.n, (select max(amount) from orders) as top from per_c p");
    let e = edges(&g);
    assert!(e.contains(&"paid.customer_id -direct-> per_c.customer_id".to_string()), "{e:#?}");
    assert!(e.contains(&"sales.orders.amount -direct-> paid.amount".to_string()), "star expanded from the catalog");
    assert!(e.contains(&"sales.orders.status -filter-> paid".to_string()));
    assert!(e.contains(&"per_c.n -direct-> Result.n".to_string()));
    assert!(e.contains(&"sales.orders.amount -aggregate-> SELECT.max(amount)".to_string()), "{e:#?}");
    assert!(e.contains(&"SELECT.max(amount) -transform-> Result.top".to_string()), "{e:#?}");
    let paid = g.nodes.iter().find(|n| n.name == "paid").unwrap();
    assert_eq!(paid.kind, NodeKind::Cte);
    assert_eq!(paid.columns.len(), 5);
}

#[test]
fn union_by_position_and_unknown_tables() {
    let g = run("select id, name from customers union all select id, label from archive.people");
    let e = edges(&g);
    assert!(e.contains(&"archive.people.label -direct-> SELECT.label".to_string()), "{e:#?}");
    let res = g.nodes.iter().find(|n| n.kind == NodeKind::Result).unwrap();
    assert_eq!(res.name, "Result");
    assert_eq!(res.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["id", "name"]);
    assert!(e.iter().any(|x| x.ends_with("-direct-> Result.name") && x.starts_with("SELECT.label")), "{e:#?}");
    assert_eq!(g.unknown_tables, vec!["archive.people"]);
    // Star on an uncached table: one edge for the whole table, and a warning.
    let g = run("select * from archive.people");
    assert_eq!(edges(&g), vec!["archive.people -direct-> Result.people.*"]);
    assert!(g.warnings[0].message.contains("not cached"));
}

#[test]
fn script_links_written_tables() {
    let g = run("create table tmp_paid as select id, amount from orders where status = 'paid';\n\
         insert into mart_total (total) select sum(amount) from tmp_paid;\n\
         select * from mart_total");
    let e = edges(&g);
    assert!(e.contains(&"sales.orders.amount -direct-> SELECT.amount".to_string()), "{e:#?}");
    assert!(e.contains(&"SELECT.amount -direct-> tmp_paid.amount".to_string()));
    assert!(e.contains(&"tmp_paid.amount -aggregate-> SELECT.sum(amount)".to_string()), "same node read by the next statement: {e:#?}");
    assert!(e.contains(&"SELECT.sum(amount) -direct-> mart_total.total".to_string()));
    // INSERT doesn't tell the table's other columns: `*` stays one edge.
    assert!(e.contains(&"mart_total -direct-> Result 3.mart_total.*".to_string()), "{e:#?}");
    // CREATE TABLE AS does: `*` expands.
    let g2 = run("create table t2 as select id, amount from orders; select * from t2");
    assert!(edges(&g2).contains(&"t2.amount -direct-> Result 2.amount".to_string()), "{:#?}", edges(&g2));
    let kinds: Vec<&str> = g.statements.iter().map(|s| s.kind.as_str()).collect();
    assert_eq!(kinds, vec!["create_table_as", "insert", "select"]);
    assert!(g.nodes.iter().find(|n| n.name == "tmp_paid").unwrap().written);
    assert_eq!(g.unknown_tables, vec!["mart_total"], "tables the script creates are not unknown; one it inserts into is");
}

#[test]
fn warnings_not_guesses() {
    let g = run("select nope, o.id from orders o join customers c on true");
    assert!(g.warnings.iter().any(|w| w.message == "Unknown column nope"), "{:?}", g.warnings);
    let g = run("select id from orders o join customers c on c.id = o.customer_id");
    assert!(g.warnings.iter().any(|w| w.message.contains("ambiguous")), "{:?}", g.warnings);
    // Two uncached tables: an unqualified column can't be assigned.
    let g = run("select x from a join b on a.k = b.k");
    assert!(g.warnings.iter().any(|w| w.message.contains("Can't tell which table x")), "{:?}", g.warnings);
}

#[test]
fn spans_point_at_the_sql() {
    let sql = "select 1;\nselect o.amount as amt from orders o";
    let g = run(sql);
    let res = g.nodes.iter().find(|n| n.name == "Result 2").unwrap();
    let r = res.columns[0].span.unwrap();
    assert_eq!(&sql[r.start..r.end], "amt");
    let e = g.edges.iter().find(|e| e.to_column.as_deref() == Some("amt")).unwrap();
    let r = e.span.unwrap();
    assert_eq!(&sql[r.start..r.end], "o.amount");
    assert_eq!(&sql[g.statements[1].range.start..g.statements[1].range.end], "select o.amount as amt from orders o");
    // Multi-byte text before the span.
    let sql = "select 'é😀' as x, o.status from orders o";
    let g = run(sql);
    let e = g.edges.iter().find(|e| e.to_column.as_deref() == Some("status")).unwrap();
    let r = e.span.unwrap();
    assert_eq!(&sql[r.start..r.end], "o.status");
}

#[test]
fn recursive_cte_and_dialects() {
    let g = run("with recursive t(n) as (select 1 union all select n + 1 from t where n < 5) select n from t");
    let e = edges(&g);
    assert!(e.contains(&"t.n -direct-> Result.n".to_string()), "{e:#?}");
    assert!(g.nodes.iter().filter(|n| n.name == "t").count() == 1, "placeholder merged");
    let g = analyze("select top 5 [o].[amount] from [sales].[orders] as [o]", K::Mssql, &cat);
    assert_eq!(edges(&g), vec!["sales.orders.amount -direct-> Result.amount"]);
    let g = analyze("select `o`.amount from orders `o`", K::Mysql, &cat);
    assert_eq!(edges(&g), vec!["sales.orders.amount -direct-> Result.amount"]);
}

#[test]
fn unparsable_statement_is_partial() {
    let g = run("select from from orders where (((;\nselect id from customers");
    assert!(g.partial);
    assert_eq!(g.statements[0].kind, "error");
    assert!(g.statements[0].error.is_some());
    assert!(g.nodes.iter().any(|n| n.name == "sales.orders"), "tables found by tokens");
    assert_eq!(edges(&g), vec!["sales.customers.id -direct-> Result 2.id"]);
}

/// `from -kind-> to [statements]` lines of the table-level chain, sorted.
fn flows_of(g: &Lineage) -> Vec<String> {
    let mut v: Vec<String> =
        g.flows.iter().map(|f| format!("{} -{}-> {} {:?}", name(g, &f.from), serde_json_kind(f.kind), name(g, &f.to), f.statements)).collect();
    v.sort();
    v
}

#[test]
fn chain_through_insert_update_ctas_merge_delete() {
    let g =
        run("insert into a (id, amount) select o.id, o.amount from (select * from orders where status = 'paid') o join customers c on c.id = o.customer_id;\n\
         update b set total = a.amount * 2 from a where b.id = a.id;\n\
         create table c as select * from b;\n\
         merge into d using c on d.id = c.id when matched then update set total = c.total when not matched then insert (id, total) values (c.id, c.total);\n\
         delete from d using customers x where d.id = x.id and x.country = 'VN';\n\
         select * from d");
    let kinds: Vec<&str> = g.statements.iter().map(|s| s.kind.as_str()).collect();
    assert_eq!(kinds, vec!["insert", "update", "create_table_as", "merge", "delete", "select"]);
    assert_eq!(
        flows_of(&g),
        vec![
            "a -transform-> b [1]",
            "b -direct-> c [2]",
            "c -direct-> d [3]",
            "d -direct-> Result 6 [5]",
            "sales.customers -filter-> d [4]",
            "sales.customers -join-> a [0]",
            "sales.orders -direct-> a [0]",
        ],
        "the whole chain, table to table"
    );
    let e = edges(&g);
    assert!(e.contains(&"a.amount -transform-> b.total".to_string()), "{e:#?}");
    assert!(e.contains(&"a.id -filter-> b".to_string()), "UPDATE … WHERE: {e:#?}");
    assert!(e.contains(&"c.total -direct-> d.total".to_string()) && e.contains(&"c.id -direct-> d.id".to_string()), "{e:#?}");
    assert!(e.contains(&"c.id -join-> d".to_string()), "MERGE … ON: {e:#?}");
    assert!(e.contains(&"sales.customers.country -filter-> d".to_string()), "{e:#?}");
    assert!(!g.edges.iter().any(|e| e.from == e.to), "no self edges (b.id in WHERE, d.id in ON)");
    for t in ["a", "b", "c", "d"] {
        assert!(g.nodes.iter().find(|n| n.name == t).unwrap().written, "{t} written");
    }
    assert!(g.warnings.iter().all(|w| !w.message.contains("not traced yet")), "{:?}", g.warnings);
    // Every edge says which statement it comes from.
    let upd = g.edges.iter().find(|e| e.to_column.as_deref() == Some("total") && name(&g, &e.to) == "b").unwrap();
    assert_eq!(upd.statement, Some(1));
}

#[test]
fn chain_names_ddl_and_temp_tables() {
    // Written unqualified, read qualified (and the other way round): one node.
    let g =
        run("create table tmp as select id, amount from orders;\nselect amount from public.tmp;\ninsert into stage.t2 select * from tmp;\nselect * from t2");
    assert_eq!(g.nodes.iter().filter(|n| n.name.ends_with("tmp")).count(), 1, "{:?}", g.nodes.iter().map(|n| &n.name).collect::<Vec<_>>());
    assert!(flows_of(&g).contains(&"public.tmp -direct-> stage.t2 [2]".to_string()), "{:#?}", flows_of(&g));
    assert!(flows_of(&g).contains(&"stage.t2 -direct-> Result 4 [3]".to_string()), "{:#?}", flows_of(&g));
    // CREATE TABLE (cols) then INSERT without a column list: by position.
    let g = run("create temp table s (k int, v text);\ninsert into s select id, name from customers;\nselect v from s");
    let s = g.nodes.iter().find(|n| n.name == "s").unwrap();
    assert!(s.temporary && s.written && s.columns_known);
    let e = edges(&g);
    assert!(e.contains(&"SELECT.name -direct-> s.v".to_string()), "{e:#?}");
    assert!(e.contains(&"s.v -direct-> Result 3.v".to_string()), "{e:#?}");
    assert_eq!(g.statements[0].kind, "create_table");
    // A table recreated with other columns: the query's, not the catalog's.
    let g = run("drop table orders;\ncreate table orders as select 1 as x;\nselect * from orders");
    let e = edges(&g);
    assert!(e.contains(&"sales.orders.x -direct-> Result 3.x".to_string()), "{e:#?}");
    assert!(!e.iter().any(|x| x.contains("customer_id")), "{e:#?}");
    // SET a = a + 1 isn't a self loop; TRUNCATE / ALTER are known statements.
    let g = run("update orders set amount = amount + 1 where status = 'x';\ntruncate table customers;\nalter table customers add column vip boolean");
    assert!(g.edges.is_empty(), "{:?}", edges(&g));
    assert!(g.nodes.iter().find(|n| n.name == "sales.customers").unwrap().columns.iter().any(|c| c.name == "vip"));
    let kinds: Vec<&str> = g.statements.iter().map(|s| s.kind.as_str()).collect();
    assert_eq!(kinds, vec!["update", "truncate", "alter"]);
    assert!(g.warnings.is_empty(), "{:?}", g.warnings);
}

#[test]
fn select_into_starts_a_chain() {
    let g =
        analyze("select id, amount into #stage from orders where status = 'paid';\ninsert into mart (id, total) select id, amount from #stage", K::Mssql, &cat);
    assert_eq!(g.statements[0].kind, "select_into");
    let f = flows_of(&g);
    assert!(f.contains(&"#stage -direct-> mart [1]".to_string()), "{f:#?}");
    assert!(f.contains(&"sales.orders -direct-> #stage [0]".to_string()), "{f:#?}");
    assert!(!f.contains(&"sales.orders -filter-> #stage [0]".to_string()), "values beat the filter for the same pair: {f:#?}");
}

#[test]
fn chain_review_cases() {
    // The catalog's `orders` is sales.orders, not a written archive.orders.
    let g = run("insert into archive.orders (id) select id from customers;\nselect * from orders");
    assert!(g.nodes.iter().any(|n| n.name == "sales.orders") && g.nodes.iter().any(|n| n.name == "archive.orders"));
    assert!(edges(&g).contains(&"sales.orders.amount -direct-> Result 2.amount".to_string()), "{:#?}", edges(&g));
    // Two explicit schemas stay two tables; the first qualified label stays.
    let g = run("create table public.tmp as select id from orders;\nselect id from tmp;\nselect id from other.tmp");
    let names: Vec<&str> = g.nodes.iter().filter(|n| n.kind == NodeKind::Table).map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"public.tmp") && names.contains(&"other.tmp"), "{names:?}");
    assert!(flows_of(&g).contains(&"public.tmp -direct-> Result 2 [1]".to_string()), "{:#?}", flows_of(&g));
    // MySQL multi-table DELETE / UPDATE … JOIN.
    let g = analyze("delete t1 from orders t1 join customers c on c.id = t1.customer_id where c.country = 'VN'", K::Mysql, &cat);
    assert!(!g.nodes.iter().any(|n| n.name == "t1"), "no table named after the alias");
    assert!(g.nodes.iter().find(|n| n.name == "sales.orders").unwrap().written);
    assert!(g.unknown_tables.is_empty(), "{:?}", g.unknown_tables);
    let g = analyze("update orders o join customers c on c.id = o.customer_id set c.name = o.status", K::Mysql, &cat);
    assert!(edges(&g).contains(&"sales.orders.status -direct-> sales.customers.name".to_string()), "{:#?}", edges(&g));
    assert!(g.nodes.iter().find(|n| n.name == "sales.customers").unwrap().written);
    // A recreated table has only its new columns.
    let g = run("select amount from orders;\ncreate table orders as select 1 as x;\nselect * from orders");
    let r3 = g.nodes.iter().find(|n| n.name == "Result 3").unwrap();
    assert_eq!(r3.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["x"]);
    // IF NOT EXISTS on a table that exists: its columns stay.
    let g = run("create table if not exists customers (k int);\nselect * from customers");
    let r2 = g.nodes.iter().find(|n| n.name == "Result 2").unwrap();
    assert_eq!(r2.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["id", "name", "country"]);
    // A table only joined in a subquery decides rows: a join flow, not a value one.
    let g = run("select s.id from (select o.id, c.name from orders o join customers c on c.id = o.customer_id) s");
    assert_eq!(flows_of(&g), vec!["sales.customers -join-> Result [0]", "sales.orders -direct-> Result [0]"]);
    // Dropped only: not drawn, not looked up.
    let g = run("drop table if exists old_stuff");
    assert!(g.nodes.is_empty() && g.unknown_tables.is_empty());
}

/// `WITH … UPDATE/DELETE/INSERT`: the statement reads its CTEs, which are
/// traced like those of a SELECT (no "not traced" warning).
#[test]
fn with_feeds_update_delete_insert() {
    let g = run("with recent as (select customer_id, sum(amount) as total from orders group by customer_id) \
         update customers c set name = r.total from recent r where r.customer_id = c.id");
    assert!(g.warnings.is_empty(), "{:?}", g.warnings);
    assert_eq!(g.statements[0].kind, "update");
    let e = edges(&g);
    for want in ["sales.orders.amount -aggregate-> recent.total", "recent.total -direct-> sales.customers.name", "recent.customer_id -filter-> sales.customers"]
    {
        assert!(e.contains(&want.to_string()), "{want}: {e:#?}");
    }
    assert!(flows_of(&g).iter().any(|f| f.starts_with("sales.orders -aggregate-> sales.customers")), "{:#?}", flows_of(&g));

    let g = run("with gone as (select customer_id from orders where status = 'x') delete from customers where id in (select customer_id from gone)");
    assert!(g.warnings.is_empty(), "{:?}", g.warnings);
    assert_eq!(g.statements[0].kind, "delete");
    assert!(edges(&g).contains(&"sales.orders.customer_id -direct-> gone.customer_id".to_string()), "{:#?}", edges(&g));
    assert!(flows_of(&g).iter().any(|f| f.starts_with("sales.orders -filter-> sales.customers")), "{:#?}", flows_of(&g));

    let g = run("with x as (select id, amount from orders) insert into archive (id, amount) select id, amount from x");
    assert_eq!(g.statements[0].kind, "insert");
    assert!(flows_of(&g).iter().any(|f| f.starts_with("sales.orders -direct-> archive")), "{:#?}", flows_of(&g));
}

/// A recursive CTE without a column list takes its anchor's names, so the
/// recursive step's columns resolve; SQL Server/Oracle write it without
/// RECURSIVE, and a CTE that reads itself is recognised as one.
#[test]
fn recursive_cte_without_column_list_or_keyword() {
    let g = run("with recursive t as (select 1 as n union all select n + 1 from t where n < 5) select n from t");
    let e = edges(&g);
    assert!(e.contains(&"t.n -transform-> SELECT.n + 1".to_string()), "the recursive step reads t.n: {e:#?}");
    assert!(e.contains(&"t.n -direct-> Result.n".to_string()), "{e:#?}");
    assert_eq!(g.nodes.iter().filter(|n| n.name == "t").count(), 1, "placeholder merged");

    let g = analyze(
        "with tree as (select id, customer_id as parent from orders \
         union all select o.id, t.parent from orders o join tree t on o.customer_id = t.id) select parent from tree",
        K::Mssql,
        &cat,
    );
    let e = edges(&g);
    assert!(e.contains(&"tree.parent -direct-> SELECT.parent".to_string()), "the recursive step reads the CTE: {e:#?}");
    assert!(e.contains(&"sales.orders.customer_id -direct-> SELECT.parent".to_string()), "{e:#?}");
    assert_eq!(g.nodes.iter().filter(|n| n.name.eq_ignore_ascii_case("tree")).count(), 1, "not a database table");
    assert!(g.unknown_tables.is_empty(), "{:?}", g.unknown_tables);
}

fn cat_with_views(parts: &[String]) -> Option<CatalogTable> {
    let name = parts.last()?.to_lowercase();
    let view = |cols: &[&str], sql: &str| CatalogTable {
        name: format!("sales.{name}"),
        columns: cols.iter().map(|c| c.to_string()).collect(),
        view_sql: Some(sql.into()),
    };
    match name.as_str() {
        "v_big" => Some(view(
            &["id", "doubled", "name"],
            "CREATE OR REPLACE VIEW sales.v_big AS SELECT o.id, o.amount * 2 AS doubled, c.name FROM orders o JOIN customers c ON c.id = o.customer_id",
        )),
        "v_top" => Some(view(&["who", "doubled"], "create view sales.v_top (who, doubled) as select name, doubled from v_big where doubled > 10")),
        "v_bad" => Some(view(&["x"], "this is not sql")),
        _ => cat(parts),
    }
}

/// A view the SQL reads is traced through its definition into the tables
/// it reads, views of views too; its SQL gets no spans in the editor.
#[test]
fn views_are_expanded() {
    let sql = "select who, doubled from v_top";
    let g = analyze(sql, K::Postgres, &cat_with_views);
    let e = edges(&g);
    for want in [
        "sales.orders.amount -transform-> sales.v_big definition.doubled",
        "sales.v_big definition.doubled -direct-> sales.v_big.doubled",
        "sales.customers.name -direct-> sales.v_big definition.name",
        "sales.v_top definition.name -direct-> sales.v_top.who",
        "sales.v_top.who -direct-> Result.who",
    ] {
        assert!(e.contains(&want.to_string()), "{want}: {e:#?}");
    }
    // The chain goes table → view → view → result.
    assert_eq!(
        flows_of(&g),
        vec![
            "sales.customers -direct-> sales.v_big [0]",
            "sales.orders -transform-> sales.v_big [0]",
            "sales.v_big -direct-> sales.v_top [0]",
            "sales.v_top -direct-> Result [0]"
        ]
    );
    assert!(g.nodes.iter().filter(|n| n.view).count() == 2);
    for n in &g.nodes {
        if let Some(r) = n.span {
            assert!(r.end <= sql.len(), "{} has a span outside the editor's SQL", n.name);
        }
    }
    // A definition that can't be parsed: a plain table with a warning.
    let g = analyze("select x from v_bad", K::Postgres, &cat_with_views);
    assert!(g.warnings.iter().any(|w| w.message.contains("v_bad")), "{:?}", g.warnings);
    assert_eq!(edges(&g), vec!["sales.v_bad.x -direct-> Result.x"]);
    // A view the script writes is its own definition, not the database's.
    let g = analyze("create or replace view v_big as select id from customers; select id from v_big", K::Postgres, &cat_with_views);
    assert!(!edges(&g).iter().any(|e| e.contains("orders")), "{:#?}", edges(&g));
}

/// Columns of `table` the diagram lists (those the SQL uses).
fn used(g: &Lineage, table: &str) -> Vec<String> {
    let n = g.nodes.iter().find(|n| n.kind == NodeKind::Table && n.name == table).unwrap_or_else(|| panic!("no {table}"));
    n.columns.iter().filter(|c| c.used).map(|c| c.name.clone()).collect()
}

#[test]
fn only_the_columns_the_sql_uses_are_marked_used() {
    // Selected, joined on, filtered, grouped and ordered by; the rest isn't.
    let g = run("select c.name, sum(o.amount) total from orders o join customers c on c.id = o.customer_id \
         where o.status = 'paid' group by c.name, c.country order by o.created_at");
    assert_eq!(used(&g, "sales.orders"), vec!["customer_id", "amount", "status", "created_at"]);
    assert_eq!(used(&g, "sales.customers"), vec!["id", "name", "country"]);
    let g = run("select name from customers");
    assert_eq!(used(&g, "sales.customers"), vec!["name"]);
    // All columns are still known (for `*` and resolving names).
    assert_eq!(g.nodes.iter().find(|n| n.name == "sales.customers").unwrap().columns.len(), 3);
    // An output name in ORDER BY is not a table column.
    let g = run("select upper(name) as shout from customers order by shout");
    assert_eq!(used(&g, "sales.customers"), vec!["name"]);
    // Only in a window or a WHERE subquery.
    let g = run("select id, row_number() over (partition by country order by name) from customers \
         where id in (select customer_id from orders where amount > 0)");
    assert_eq!(used(&g, "sales.customers"), vec!["id", "name", "country"]);
    assert_eq!(used(&g, "sales.orders"), vec!["customer_id", "amount"]);
}

#[test]
fn star_uses_every_column_it_returns() {
    let g = run("select * from customers");
    assert_eq!(used(&g, "sales.customers"), vec!["id", "name", "country"]);
    let g = run("select c.*, o.amount from customers c join orders o on o.customer_id = c.id");
    assert_eq!(used(&g, "sales.customers"), vec!["id", "name", "country"]);
    assert_eq!(used(&g, "sales.orders"), vec!["customer_id", "amount"]);
    // A `*` in a CTE or subquery: only what is used further on.
    let g = run("with c as (select * from customers) select name from c where c.country = 'VN'");
    assert_eq!(used(&g, "sales.customers"), vec!["name", "country"]);
    let g = run("select s.amount from (select * from orders) s order by s.created_at");
    assert_eq!(used(&g, "sales.orders"), vec!["amount", "created_at"]);
    // ... and everything when it is returned as is.
    let g = run("with c as (select * from customers) select * from c");
    assert_eq!(used(&g, "sales.customers"), vec!["id", "name", "country"]);
}

#[test]
fn written_tables_and_views_mark_what_they_use() {
    // INSERT … SELECT / CTAS: the target's written columns and what feeds them.
    let g = run("insert into customers (name) select status from orders where amount > 0");
    assert_eq!(used(&g, "sales.customers"), vec!["name"]);
    assert_eq!(used(&g, "sales.orders"), vec!["amount", "status"]);
    let g = run("create table snap as select * from customers");
    assert_eq!(used(&g, "sales.customers"), vec!["id", "name", "country"]);
    assert_eq!(used(&g, "snap"), vec!["id", "name", "country"]);
    // UPDATE / MERGE targets: the columns set and matched on.
    let g = run("update customers c set name = o.status from orders o where o.customer_id = c.id");
    assert_eq!(used(&g, "sales.customers"), vec!["id", "name"]);
    assert_eq!(used(&g, "sales.orders"), vec!["customer_id", "status"]);
    let g = run("merge into customers c using orders o on o.customer_id = c.id when matched then update set country = o.status");
    assert_eq!(used(&g, "sales.customers"), vec!["id", "country"]);
    assert_eq!(used(&g, "sales.orders"), vec!["customer_id", "status"]);
    // A view: the columns read from it, and in its definition only what they need
    // (plus its joins and filters).
    let g = analyze("select doubled from v_big", K::Postgres, &cat_with_views);
    assert_eq!(used(&g, "sales.v_big"), vec!["doubled"]);
    assert_eq!(used(&g, "sales.orders"), vec!["customer_id", "amount"]);
    assert_eq!(used(&g, "sales.customers"), vec!["id"]);
    let g = analyze("select * from v_big", K::Postgres, &cat_with_views);
    assert_eq!(used(&g, "sales.v_big"), vec!["id", "doubled", "name"]);
    assert_eq!(used(&g, "sales.orders"), vec!["id", "customer_id", "amount"]);
    assert_eq!(used(&g, "sales.customers"), vec!["id", "name"]);
}

#[test]
fn clauses_that_name_columns_without_a_value_flowing_mark_them_used() {
    // A named window.
    let g = run("select sum(amount) over w from orders window w as (partition by status order by created_at)");
    assert_eq!(used(&g, "sales.orders"), vec!["amount", "status", "created_at"]);
    // DISTINCT ON a column not in ORDER BY.
    let g = run("select distinct on (customer_id) amount from orders");
    assert_eq!(used(&g, "sales.orders"), vec!["customer_id", "amount"]);
    // RETURNING of UPDATE, DELETE and INSERT.
    let g = run("update orders set amount = 0 where id = 1 returning customer_id");
    assert_eq!(used(&g, "sales.orders"), vec!["id", "customer_id", "amount"]);
    let g = run("delete from orders where id = 1 returning status");
    assert_eq!(used(&g, "sales.orders"), vec!["id", "status"]);
    let g = run("update orders set amount = 0 where id = 1 returning *");
    assert_eq!(used(&g, "sales.orders"), vec!["id", "customer_id", "amount", "status", "created_at"]);
    // INSERT … ON CONFLICT … DO UPDATE … WHERE, with `excluded`.
    let g = run("insert into orders as o (id, amount) select id, 1 from customers \
         on conflict (id) do update set status = excluded.status where o.created_at < now() returning customer_id");
    assert_eq!(used(&g, "sales.orders"), vec!["id", "customer_id", "amount", "status", "created_at"]);
    // A view's ORDER BY doesn't make a column used; its GROUP BY decides rows, so it does.
    let views = |parts: &[String]| -> Option<CatalogTable> {
        let name = parts.last()?.to_lowercase();
        let v = |sql: &str, cols: &[&str]| CatalogTable {
            name: format!("sales.{name}"),
            columns: cols.iter().map(|c| c.to_string()).collect(),
            view_sql: Some(sql.into()),
        };
        match name.as_str() {
            "v_win" => Some(v("create view v_win as select name, rank() over w r from customers window w as (order by country)", &["name", "r"])),
            "v_sorted" => Some(v("create view v_sorted as select id, name from customers order by country", &["id", "name"])),
            "v_grouped" => Some(v(
                "create view v_grouped as select country, count(*) n from orders o join customers c on c.id = o.customer_id group by status, country",
                &["country", "n"],
            )),
            _ => cat(parts),
        }
    };
    let g = analyze("select name from v_win", K::Postgres, &views);
    assert_eq!(used(&g, "sales.customers"), vec!["name"], "a window inside a view: only what the read column needs");
    let g = analyze("select name from v_sorted", K::Postgres, &views);
    assert_eq!(used(&g, "sales.customers"), vec!["name"]);
    let g = analyze("select n from v_grouped", K::Postgres, &views);
    assert_eq!(used(&g, "sales.orders"), vec!["customer_id", "status"]);
}

/// In a script of several statements, each column lists the statements
/// that use it, so the diagram of one statement shows only its own.
#[test]
fn columns_list_the_statements_that_use_them() {
    let g = run("select name from customers; select country from customers where id = 1");
    let c = g.nodes.iter().find(|n| n.name == "sales.customers").unwrap();
    let by = |col: &str| c.columns.iter().find(|x| x.name == col).unwrap().used_by.clone();
    assert_eq!(by("name"), vec![0]);
    assert_eq!(by("country"), vec![1]);
    assert_eq!(by("id"), vec![1]);
    // What a table written by one statement feeds into another counts for both.
    let g = run("insert into customers (name) select status from orders; select name from customers");
    let o = g.nodes.iter().find(|n| n.name == "sales.orders").unwrap();
    assert_eq!(o.columns.iter().find(|x| x.name == "status").unwrap().used_by, vec![0, 1]);
    // A view the script creates uses its tables' columns in its own statement.
    let g = run("create view v as select name from customers where country = 'VN'; select id from orders");
    let c = g.nodes.iter().find(|n| n.name == "sales.customers").unwrap();
    assert_eq!(c.columns.iter().find(|x| x.name == "name").unwrap().used_by, vec![0]);
    assert_eq!(c.columns.iter().find(|x| x.name == "country").unwrap().used_by, vec![0]);
    // One statement: no list.
    let g = run("select name from customers");
    assert!(g.nodes.iter().flat_map(|n| &n.columns).all(|c| c.used_by.is_empty()));
}

fn warnings(g: &Lineage) -> Vec<String> {
    g.warnings.iter().map(|w| w.message.clone()).collect()
}

#[test]
fn column_lists_rename_the_edges_too() {
    let g = run("with c(a, b) as (select id, name from customers) select a from c");
    assert!(edges(&g).contains(&"sales.customers.id -direct-> c.a".to_string()), "{:?}", edges(&g));
    assert!(edges(&g).contains(&"c.a -direct-> Result.a".to_string()), "{:?}", edges(&g));
    let g = run("select s.b from (select id, name from customers) s(a, b)");
    assert!(edges(&g).contains(&"sales.customers.name -direct-> s.b".to_string()), "{:?}", edges(&g));
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
    let g = run("with recursive r(n) as (select id from orders union all select n + 1 from r where n < 5) select n from r");
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
    assert!(edges(&g).iter().any(|e| e.starts_with("sales.orders.id -direct->")), "{:?}", edges(&g));
}

#[test]
fn pseudo_columns_are_values_only_where_the_dialect_has_them() {
    // Postgres: `level` is a column, `user` the current user.
    let g = analyze("select level, user from t", K::Postgres, &NoCatalog);
    assert_eq!(edges(&g), ["t.level -direct-> Result.level"]);
    // Oracle: both are values; CONNECT BY decides the rows.
    let g = analyze("select level, name from t start with parent_id is null connect by prior id = parent_id", K::Oracle, &NoCatalog);
    let e = edges(&g);
    assert!(e.contains(&"t.name -direct-> Result.name".to_string()), "{e:?}");
    assert!(!e.iter().any(|e| e.starts_with("t.level")), "{e:?}");
    assert!(e.contains(&"t.id -filter-> Result".to_string()) && e.contains(&"t.parent_id -filter-> Result".to_string()), "{e:?}");
    // SQLite's rowid is the row's key: a column.
    let g = analyze("select rowid from t", K::Sqlite, &NoCatalog);
    assert_eq!(edges(&g), ["t.rowid -direct-> Result.rowid"]);
}

#[test]
fn select_aliases_in_having_and_qualify() {
    let g = run("select customer_id, sum(amount) total from orders group by customer_id having total > 5");
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
    assert!(edges(&g).contains(&"sales.orders.amount -filter-> Result".to_string()), "{:?}", edges(&g));
    let g = analyze("select id, row_number() over (partition by customer_id order by amount) rn from orders qualify rn = 1", K::Snowflake, &cat);
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
    // A real column of that name wins.
    let g = run("select id as amount from orders having amount > 5");
    assert!(edges(&g).contains(&"sales.orders.amount -filter-> Result".to_string()), "{:?}", edges(&g));
    assert!(!edges(&g).contains(&"sales.orders.id -filter-> Result".to_string()), "{:?}", edges(&g));
}

#[test]
fn apply_sees_the_tables_before_it() {
    let g = analyze("select o.id, x.n from orders o cross apply (select count(*) n from customers c where c.id = o.customer_id) x", K::Mssql, &cat);
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
    assert!(edges(&g).contains(&"sales.orders.customer_id -filter-> x".to_string()), "{:?}", edges(&g));
    // Without APPLY a derived table doesn't.
    let g = analyze("select o.id from orders o cross join (select count(*) n from customers c where c.id = o.customer_id) x", K::Mssql, &cat);
    assert!(!warnings(&g).is_empty());
}

#[test]
fn lambda_parameters_are_not_columns() {
    let g = analyze("select list_filter([1, 2], x -> x > amount) f from orders", K::Duckdb, &cat);
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
    assert_eq!(edges(&g), ["sales.orders.amount -transform-> Result.f"]);
}

#[test]
fn insert_without_a_column_list() {
    // Columns of the target unknown: into the table as a whole, with a warning.
    let g = run("insert into archive select id, amount from orders");
    let e = edges(&g);
    assert!(e.contains(&"SELECT.id -direct-> archive".to_string()) && e.contains(&"SELECT.amount -direct-> archive".to_string()), "{e:?}");
    assert!(g.nodes.iter().find(|n| n.name == "archive").unwrap().columns.is_empty());
    assert!(warnings(&g).iter().any(|w| w.contains("archive")), "{:?}", warnings(&g));
    // Known: by position; values beyond its columns are left out, with a warning.
    let g = run("insert into customers select id, status, status, amount from orders");
    let e = edges(&g);
    assert!(e.contains(&"SELECT.status -direct-> sales.customers.name".to_string()), "{e:?}");
    assert!(!e.iter().any(|e| e.contains("customers.amount")), "{e:?}");
    assert!(warnings(&g).iter().any(|w| w.contains("4 values for 3 columns")), "{:?}", warnings(&g));
    // A column list: those columns.
    let g = run("insert into customers (name) select status from orders");
    assert!(edges(&g).contains(&"SELECT.status -direct-> sales.customers.name".to_string()));
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
}

/// Two schemas with an `orders` each: `hr.orders` is the one a bare name finds.
fn two_schemas(parts: &[String]) -> Option<CatalogTable> {
    let (schema, name) = match parts {
        [n] => ("hr", n.to_lowercase()),
        [s, n] => (s.as_str(), n.to_lowercase()),
        _ => return None,
    };
    let cols: &[&str] = match (schema.to_lowercase().as_str(), name.as_str()) {
        ("hr", "orders") => &["id", "salary"],
        ("sales", "orders") => &["id", "amount"],
        ("sales", "v") => &["id", "amount"],
        _ => return None,
    };
    let view_sql = (name == "v").then(|| "create view v as select id, amount from orders".to_string());
    Some(CatalogTable { name: format!("{}.{name}", schema.to_lowercase()), columns: cols.iter().map(|c| c.to_string()).collect(), view_sql })
}

#[test]
fn use_and_search_path_choose_the_schema_of_bare_names() {
    let tables = |g: &Lineage| g.nodes.iter().filter(|n| n.kind == NodeKind::Table).map(|n| n.name.clone()).collect::<Vec<_>>();
    let g = analyze("select * from orders", K::Postgres, &two_schemas);
    assert_eq!(tables(&g), ["hr.orders"]);
    let g = analyze("set search_path to sales, public; select * from orders", K::Postgres, &two_schemas);
    assert_eq!(tables(&g), ["sales.orders"]);
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
    assert_eq!(g.statements[0].kind, "session");
    let g = analyze("use sales; select * from orders", K::Mysql, &two_schemas);
    assert_eq!(tables(&g), ["sales.orders"]);
    // A table the chosen schema doesn't have (in the cache) is still its.
    let g = analyze("use sales; select * from lines", K::Mysql, &two_schemas);
    assert_eq!(tables(&g), ["sales.lines"]);
    // SQL Server's USE names a database: no schema chosen.
    let g = analyze("use sales; select * from orders", K::Mssql, &two_schemas);
    assert_eq!(tables(&g), ["hr.orders"]);
    // Several schemas chosen, the table cached in none: the bare name is
    // the catalog's, not the first schema's (PII masking matches a bare
    // name to a rule on it in any schema).
    let g = analyze("set search_path to analytics, sales; select * from lines", K::Postgres, &two_schemas);
    assert_eq!(tables(&g), ["lines"]);
    let g = analyze("set search_path to analytics; select * from lines", K::Postgres, &two_schemas);
    assert_eq!(tables(&g), ["analytics.lines"], "one schema chosen: its table");
    // A view's definition reads its own schema's tables (MySQL: the view's database).
    let g = analyze("select amount from sales.v", K::Mysql, &two_schemas);
    assert!(tables(&g).contains(&"sales.orders".to_string()), "{:?}", tables(&g));
    assert!(!tables(&g).contains(&"hr.orders".to_string()), "{:?}", tables(&g));
    // Postgres keeps a view's definition with bare names for the tables on
    // the search path it was read with: the catalog's.
    let g = analyze("select amount from sales.v", K::Postgres, &two_schemas);
    assert!(tables(&g).contains(&"hr.orders".to_string()), "{:?}", tables(&g));
    assert!(!tables(&g).contains(&"sales.orders".to_string()), "{:?}", tables(&g));
}

#[test]
fn session_statements_are_not_warned_about() {
    let g = analyze("begin; set statement_timeout = 5; select id from orders; savepoint a; release savepoint a; commit", K::Postgres, &cat);
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
    assert_eq!(g.statements.iter().map(|s| s.kind.as_str()).collect::<Vec<_>>(), ["session", "session", "select", "session", "session", "session"]);
    let g = analyze("start transaction; select id from orders; rollback", K::Mysql, &cat);
    assert!(warnings(&g).is_empty(), "{:?}", warnings(&g));
}

#[test]
fn quoted_names_keep_their_case_where_the_dialect_does() {
    let tables = |g: &Lineage| g.nodes.iter().filter(|n| n.kind == NodeKind::Table).count();
    // Postgres: "Orders" and orders are two tables; "orders" is orders.
    assert_eq!(tables(&analyze(r#"select a.x, b.y from "Orders" a join orders b on a.id = b.id"#, K::Postgres, &NoCatalog)), 2);
    assert_eq!(tables(&analyze(r#"select a.x, b.y from "orders" a join orders b on a.id = b.id"#, K::Postgres, &NoCatalog)), 1);
    // Snowflake folds to upper case: "ORDERS" is orders.
    assert_eq!(tables(&analyze(r#"select a.x, b.y from "ORDERS" a join orders b on a.id = b.id"#, K::Snowflake, &NoCatalog)), 1);
    assert_eq!(tables(&analyze(r#"select a.x, b.y from "orders" a join orders b on a.id = b.id"#, K::Snowflake, &NoCatalog)), 2);
    // MySQL: one table.
    assert_eq!(tables(&analyze("select a.x, b.y from `Orders` a join orders b on a.id = b.id", K::Mysql, &NoCatalog)), 1);
    // Aliases too: "U" is not u on Postgres (`u.id` can only be a guess: field `id` of a column `u`).
    let untraced = |sql: &str| g_result(&analyze(sql, K::Postgres, &NoCatalog)).columns[0].untraced;
    assert!(untraced(r#"select u.id from users "U""#));
    assert!(!untraced(r#"select "U".id from users "U""#));
    assert!(!untraced(r#"select u.id from users "u""#));
}

#[test]
fn a_table_created_again_is_a_new_node() {
    let g = run("create table t as select id from orders; drop table t; create table t as select name from customers; select * from t");
    let ts: Vec<&Node> = g.nodes.iter().filter(|n| n.name == "t").collect();
    assert_eq!(ts.len(), 2);
    assert_eq!(ts[1].columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["name"]);
    let result = g.nodes.iter().find(|n| n.kind == NodeKind::Result).unwrap();
    assert_eq!(result.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["name"]);
}

#[test]
fn ctes_of_an_untraced_statement_are_not_tables() {
    let g = run("explain with x as (select id from orders) select * from x");
    assert!(!g.nodes.iter().any(|n| n.name == "x"), "{:?}", g.nodes.iter().map(|n| &n.name).collect::<Vec<_>>());
    assert!(!g.unknown_tables.contains(&"x".to_string()));
}

#[test]
fn star_options() {
    // Known columns: EXCLUDE drops, REPLACE computes, RENAME renames.
    let g = analyze("select * exclude (status) replace (amount * 2 as amount) rename (id as order_id) from orders", K::Snowflake, &cat);
    let result = g.nodes.iter().find(|n| n.kind == NodeKind::Result).unwrap();
    assert_eq!(result.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["order_id", "customer_id", "amount", "created_at"]);
    let e = edges(&g);
    assert!(e.contains(&"sales.orders.amount -transform-> Result.amount".to_string()), "{e:?}");
    assert!(e.contains(&"sales.orders.id -direct-> Result.order_id".to_string()), "{e:?}");
    assert!(!e.iter().any(|e| e.contains("status")), "{e:?}");
}

#[test]
fn table_functions_keep_an_edge_from_what_they_read() {
    let g = analyze("select f.value from users u, lateral flatten(input => u.tags) f", K::Snowflake, &NoCatalog);
    let e = edges(&g);
    assert!(e.contains(&"users.tags -transform-> f".to_string()), "{e:?}");
    assert!(g.unknown_tables == ["users"], "{:?}", g.unknown_tables);
    let g = analyze("select * from orders unpivot (val for col in (amount, status)) p", K::Snowflake, &cat);
    let e = edges(&g);
    assert!(e.contains(&"sales.orders.amount -direct-> p.val".to_string()), "{e:?}");
    assert!(g.unknown_tables.is_empty(), "{:?}", g.unknown_tables);
}

#[test]
fn many_statements_stay_fast() {
    // Every edge used to be compared with every other one.
    let cols: Vec<String> = (0..30).map(|i| format!("c{i}")).collect();
    let mut sql = format!("create table t0 as select {} from src;", cols.join(", "));
    for i in 1..400 {
        sql.push_str(&format!("create table t{i} as select * from t{};", i - 1));
    }
    let start = std::time::Instant::now();
    let g = run(&sql);
    // Each statement: the table into its SELECT, the SELECT into the new table.
    assert_eq!(g.edges.len(), 400 * 30 * 2);
    assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
}

fn g_result(g: &Lineage) -> &Node {
    g.nodes.iter().find(|n| n.kind == NodeKind::Result).unwrap()
}

/// sqlparser reads `TABLE ONLY t` as a table `only`: not traced (partial),
/// never as a table of that name; a statement that doesn't parse still
/// finds the table after `ONLY`.
#[test]
fn table_only_is_not_read_as_a_table_named_only() {
    let g = analyze("select 1 union table only orders", K::Snowflake, &cat);
    assert!(g.partial);
    assert!(!g.nodes.iter().any(|n| n.name.eq_ignore_ascii_case("only")), "{:?}", g.nodes.iter().map(|n| &n.name).collect::<Vec<_>>());
    let g = run("table only orders");
    assert!(g.partial && g.nodes.iter().any(|n| n.name == "sales.orders"), "tables found by tokens");
    // Two-part names are read.
    let g = analyze("select 1 union table sales.orders", K::Snowflake, &cat);
    assert!(!g.partial && g.nodes.iter().any(|n| n.name == "sales.orders"));
}

/// Snowflake's `TABLE('sales.orders')` is that table.
#[test]
fn snowflake_table_literal_is_its_table() {
    let g = analyze("select amount as a from table('sales.orders')", K::Snowflake, &cat);
    assert_eq!(edges(&g), vec!["sales.orders.amount -direct-> Result.a"]);
    let g = analyze("select amount as a from table($t)", K::Snowflake, &cat);
    assert!(!g.nodes.iter().any(|n| n.name == "sales.orders"));
}
