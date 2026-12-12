//! Join dependencies from Laravel OCI8's ReorderJoinsTest, including Rust bind ordering.
use laravel_oracle::{
    OracleConfig, Result, Value, Version, col,
    query::{Join::*, exists},
    values,
};

fn in_order(sql: &str, fragments: &[&str]) {
    let mut rest = sql;
    for fragment in fragments {
        rest = rest
            .split_once(fragment)
            .unwrap_or_else(|| panic!("expected {fragment} in order in {sql}"))
            .1;
    }
}

#[test]
fn forward_reference_matches_the_already_ordered_query() -> Result<()> {
    let db = OracleConfig::default();
    let base = db.table("users u").select(["u.id"]);
    let orders = col("o.user_id").eq_column(col("S.user_id"));
    let stats = col("u.id").eq_column(col("s.user_id"));
    let expected = base
        .clone()
        .join(Inner, "stats AS s", stats.clone())
        .join(Inner, "orders o", orders.clone())
        .to_sql()?;
    assert_eq!(
        expected.sql,
        r#"select "U"."ID" from "USERS" "U" inner join "STATS" "S" on "U"."ID" = "S"."USER_ID" inner join "ORDERS" "O" on "O"."USER_ID" = "S"."USER_ID""#
    );
    let reversed = base
        .join(Inner, "orders o", orders)
        .join(Inner, "stats AS s", stats);
    assert_eq!(reversed.to_sql()?, expected);
    assert_eq!(reversed.to_sql()?, expected);
    Ok(())
}

#[test]
fn schema_qualified_tables_and_prefixed_aliases_use_their_sql_names() -> Result<()> {
    let db = OracleConfig {
        prefix: "p_".into(),
        ..Default::default()
    };
    let query = db
        .table("sales.users as u")
        .join(
            Left,
            "sales.orders   As   o",
            col("sales.stats.id").eq_column(col("o.id")),
        )
        .join(Left, "sales.stats", col("stats.id").eq_column(col("u.id")))
        .to_sql()?;
    in_order(
        &query.sql,
        &[
            r#"left join "SALES"."P_STATS""#,
            r#"left join "SALES"."P_ORDERS" "P_O""#,
        ],
    );
    Ok(())
}

#[test]
fn derived_table_and_nested_predicate_binds_follow_final_sql_for_reads_and_writes() -> Result<()> {
    let db = OracleConfig::default();
    let source = db.table("stats").select(["id"]).filter(col("code").eq(10));
    let query = db
        .table("users u")
        .join(
            Inner,
            "orders o",
            col("o.active").eq(30)
                & !(col("s.id").eq_column(col("o.id")) | col("o.id").eq_column(col("s.id"))),
        )
        .join_sub(
            Left,
            source,
            "s",
            col("s.id").eq_column(col("u.id")) & col("u.kind").eq(20),
        )
        .filter(col("u.id").gt(40));
    for stmt in [
        query.to_sql()?,
        query.count_sql()?,
        query.exists_sql()?,
        query.delete_sql()?,
    ] {
        in_order(
            &stmt.sql,
            &[
                r#"left join (select "ID" from "STATS" where "CODE" = :1) "S""#,
                r#""U"."KIND" = :2"#,
                r#"inner join "ORDERS" "O""#,
                r#""O"."ACTIVE" = :3"#,
                r#""U"."ID" > :4"#,
            ],
        );
        assert_eq!(stmt.bindings, [10.into(), 20.into(), 30.into(), 40.into()]);
    }
    for stmt in [
        query.update_sql(&values!["a" => 5])?,
        query.update_from_sql(&[("a", 5.into())])?,
    ] {
        in_order(
            &stmt.sql,
            &[":1", "left join", ":2", ":3", "inner join", ":4", ":5"],
        );
        assert_eq!(
            stmt.bindings,
            [5.into(), 10.into(), 20.into(), 30.into(), 40.into()]
        );
    }
    Ok(())
}

#[test]
fn available_joins_break_ties_by_input_order_including_mixed_kinds() -> Result<()> {
    let db = OracleConfig::default();
    let source = db.table("stats").select(["id"]);
    let stmt = db
        .table("users u")
        .join(Left, "orders a", col("a.id").eq_column(col("s.id")))
        .join(Right, "orders b", col("b.id").eq_column(col("d2.id")))
        .join_sub(
            Inner,
            source.clone(),
            "d1",
            col("d1.id").eq_column(col("u.id")),
        )
        .join_sub(
            Left,
            source.clone(),
            "d2",
            col("d2.id").eq_column(col("u.id")),
        )
        .join(Inner, "stats s", col("s.id").eq_column(col("u.id")))
        .cross_join("orders c")
        .join_sub(
            Right,
            source.clone(),
            "d3",
            col("d3.id").eq_column(col("c.id")),
        )
        .cross_join_sub(source, "d4")
        .to_sql()?;
    in_order(
        &stmt.sql,
        &[
            r#") "D1" on"#,
            r#") "D2" on"#,
            r#"right join "ORDERS" "B""#,
            r#"inner join "STATS" "S""#,
            r#"left join "ORDERS" "A""#,
            r#"cross join "ORDERS" "C""#,
            "right join (",
            r#") "D3" on"#,
            "cross join (",
            r#") "D4""#,
        ],
    );
    Ok(())
}

#[test]
fn neither_bound_text_nor_a_subquery_local_alias_is_a_dependency() -> Result<()> {
    let db = OracleConfig {
        server_version: Version::V19c,
        ..Default::default()
    };
    let sub = db.table("events s").filter(col("s.type").eq("open"));
    let stmt = db
        .table("users u")
        .join(
            Inner,
            "orders o",
            col("o.name").eq("s.id") & col("o.details->s.id").eq(42) & exists(sub),
        )
        .join(Left, "stats s", col("s.id").eq_column(col("u.id")))
        .to_sql()?;
    in_order(&stmt.sql, &[r#"join "ORDERS""#, r#"join "STATS""#]);
    assert_eq!(
        stmt.bindings,
        [Value::from("s.id"), 42.into(), "open".into()]
    );
    Ok(())
}

#[test]
fn cycle_falls_back_to_the_entire_original_order_and_unknown_names_are_untouched() -> Result<()> {
    let db = OracleConfig::default();
    for other in ["b", "unresolved"] {
        let stmt = db
            .table("users u")
            .join(
                Left,
                "orders a",
                col("a.id").eq_column(col(format!("{other}.id"))),
            )
            .join(Left, "stats b", col("b.id").eq_column(col("a.id")))
            .cross_join("unrelated")
            .to_sql()?;
        in_order(
            &stmt.sql,
            &[r#"join "ORDERS""#, r#"join "STATS""#, r#"join "UNRELATED""#],
        );
    }
    Ok(())
}

#[test]
fn correlated_subqueries_follow_their_outer_joins_without_capturing_local_aliases() -> Result<()> {
    let db = OracleConfig {
        server_version: Version::V19c,
        ..Default::default()
    };
    let lateral = db
        .table("events e")
        .select(["e.id"])
        .filter(col("e.order_id").eq_column(col("o.id")));
    let matching = db
        .table("history h")
        .filter(col("h.status").eq_column(col("s.code")));
    let stmt = db
        .table("users u")
        .join(
            Inner,
            "orders o",
            col("o.id").eq_column(col("u.id")) & exists(matching),
        )
        .join_lateral(Left, lateral, "latest")
        .join(Left, "stats s", col("s.id").eq_column(col("u.id")))
        .cross_join("extra e")
        .to_sql()?;
    in_order(
        &stmt.sql,
        &[
            r#"join "STATS""#,
            r#"join "ORDERS""#,
            "join lateral",
            r#"join "EXTRA""#,
        ],
    );
    Ok(())
}
