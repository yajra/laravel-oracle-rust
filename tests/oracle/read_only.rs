//! These checks run the compiled queries with a CREATE SESSION login. CTEs supply the test data.
use super::config;
use laravel_oracle::{
    Connection, FromRow, Query, Result, col,
    query::{Op, Predicate},
};

fn rows<T: FromRow>(db: &Connection, data: &str, query: Query<'_, Connection>) -> Result<Vec<T>> {
    let stmt = query.to_sql()?;
    db.select(
        &format!("with sample as ({data}) {}", stmt.sql),
        &stmt.bindings,
    )
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn large_in_and_not_in_lists_filter_across_all_chunks() -> Result<()> {
    let db = config()?.connect()?;
    let data = "select 1 id from dual union all select 1000 from dual
                union all select 1001 from dual union all select 4001 from dual
                union all select 5000 from dual union all select 5001 from dual";
    let ids = |filter| {
        rows::<i64>(
            &db,
            data,
            db.table("sample")
                .select(["id"])
                .filter(filter)
                .order_by("id"),
        )
    };
    assert_eq!(
        ids(col("id").in_list(1..=5000))?,
        [1, 1000, 1001, 4001, 5000]
    );
    assert_eq!(ids(col("id").not_in_list(1..=5000))?, [5001]);
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn selected_lobs_keep_unicode_and_distinguish_empty_from_null() -> Result<()> {
    use laravel_oracle::Value;

    let db = config()?.connect()?;
    let text = "文🪴".repeat(20_000);
    let values = db.select::<String>(
        "select to_nclob(:1) from dual",
        &[Value::Clob(text.clone())],
    )?;
    assert_eq!(values.len(), 1);
    assert!(values[0] == text, "NCLOB contents changed");

    let mut results = Vec::new();
    for sql in [
        "select empty_clob(), empty_blob() from dual",
        "select to_clob(null), to_blob(null) from dual",
    ] {
        db.each::<(Value, Value)>(sql, &[], |row| {
            results.push(row);
            Ok(())
        })?;
    }
    assert_eq!(
        results,
        [
            (Value::Text(String::new()), Value::Bytes(Vec::new())),
            (Value::Null, Value::Null),
        ]
    );
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn plsql_clob_outputs_keep_supplementary_characters_at_read_boundaries() -> Result<()> {
    use laravel_oracle::{Output, Procedure, Value};

    let db = config()?.connect()?;
    let round_trip = |value| {
        db.call(
            &Procedure::new("to_clob")
                .input("payload", value)
                .returns(Output::Clob),
        )?
        .get::<Option<String>>("result")
    };
    // The emoji straddles the driver's first 8,192 UTF-16 code units.
    let text = "文🪴".repeat(20_000);
    let actual = round_trip(Value::Clob(text.clone()))?.unwrap();
    assert_eq!(text.len(), actual.len());
    assert!(text == actual, "PL/SQL CLOB contents changed");
    assert_eq!(round_trip(Value::Null)?, None);
    Ok(())
}

#[test]
#[ignore = "requires Oracle 12c or later"]
fn json_filters_keep_boolean_values_and_case_sensitive_paths() -> Result<()> {
    let db = config()?.connect()?;
    let documents = r#"
        select 1 id, '{"Active":true,"active":false,"languages":[{"names":["en","de"]}],"flags":[false,true]}' doc from dual
        union all select 2, '{"Active":false,"languages":[{"names":["de"]}],"flags":[false]}' from dual
        union all select 3, '{"Active":true,"languages":[{"names":[]}],"flags":[]}' from dual"#;
    let ids = |condition: Predicate| {
        rows::<i64>(
            &db,
            documents,
            db.table("sample")
                .select(["id"])
                .filter(condition)
                .order_by("id"),
        )
    };
    assert_eq!(ids(col("doc->Active").eq(true))?, [1, 3]);
    assert_eq!(ids(col("doc->Active").eq(false))?, [2]);
    assert_eq!(ids(col("doc->active").eq(false))?, [1]);
    assert_eq!(ids(col("doc->Active").ne(true))?, [2]);
    assert_eq!(ids(col("doc->flags").json_contains([true]))?, [1]);
    assert_eq!(ids(col("doc->Active").in_list([false, true]))?, [1, 2, 3]);
    assert_eq!(ids(col("doc->active").null_safe_eq(false))?, [1]);
    assert_eq!(ids(!col("doc->active").json_contains_key())?, [2, 3]);
    let names = || col("doc->languages[0]->names");
    assert_eq!(ids(names().json_length(Op::Eq, 0))?, [3]);
    assert_eq!(ids(names().json_length(Op::Gt, 1))?, [1]);
    assert_eq!(ids(names().json_contains(["en", "de"]))?, [1]);
    assert_eq!(ids(!names().json_contains(["en"]))?, [2, 3]);
    assert_eq!(
        ids(names().json_contains(["en"]) | names().json_length(Op::Eq, 0))?,
        [1, 3]
    );
    Ok(())
}

#[test]
#[ignore = "requires an Oracle login"]
fn regex_like_and_null_safe_predicates() -> Result<()> {
    use laravel_oracle::{Value, query::RegexMode::*};
    let db = config()?.connect()?;
    let data = "select 1 id, 'alpha-12' code, null label from dual
        union all select 2, 'beta-2', 'one' from dual
        union all select 3, 'beta-x', 'two' from dual
        union all select 4, 'ALPHA-5', null from dual";
    let ids = |predicate| {
        rows::<i64>(
            &db,
            data,
            db.table("sample")
                .select(["id"])
                .filter(predicate)
                .order_by("id"),
        )
    };
    let code = || col("code");
    assert_eq!(ids(code().regex("[[:digit:]]+$", Default))?, [1, 2, 4]);
    assert_eq!(ids(code().not_regex("[[:digit:]]+$", Default))?, [3]);
    assert_eq!(ids(code().regex("^alpha-", Insensitive))?, [1, 4]);
    assert_eq!(ids(code().regex("^alpha-", Sensitive))?, [1]);
    assert_eq!(ids(code().like("Alpha%"))?, [1, 4]);
    assert_eq!(ids(code().not_like("Alpha%"))?, [2, 3]);
    assert_eq!(ids(code().like_sensitive("alpha%"))?, [1]);
    assert_eq!(ids(col("label").null_safe_eq(Value::Null))?, [1, 4]);
    assert_eq!(ids(!col("label").null_safe_eq(Value::Null))?, [2, 3]);
    assert_eq!(ids(col("label").null_safe_eq("two"))?, [3]);
    assert_eq!(ids(!col("label").null_safe_eq("two"))?, [1, 2, 4]);
    Ok(())
}

#[test]
#[ignore = "requires an Oracle login"]
fn date_comparisons_discard_time_and_time_predicates_preserve_seconds() -> Result<()> {
    use laravel_oracle::query::DatePart::*;
    let db = config()?.connect()?;
    let data = "select 1 id, timestamp '2024-12-31 23:59:59' at_time from dual
        union all select 2, timestamp '2025-01-01 08:45:30' from dual
        union all select 3, timestamp '2025-01-02 08:45:42' from dual";
    let ids = |predicate| {
        rows::<i64>(
            &db,
            data,
            db.table("sample")
                .select(["id"])
                .filter(predicate)
                .order_by("id"),
        )
    };
    for (operator, expected) in [
        (Op::Eq, vec![2]),
        (Op::Ne, vec![1, 3]),
        (Op::Ge, vec![2, 3]),
        (Op::Gt, vec![3]),
        (Op::Lt, vec![1]),
        (Op::Le, vec![1, 2]),
    ] {
        assert_eq!(
            ids(col("at_time").date_part(Date, operator, "2025-01-01"))?,
            expected
        );
    }
    let clock = || col("at_time");
    assert_eq!(ids(clock().date_part(Time, Op::Eq, "08:45"))?, [2, 3]);
    assert_eq!(ids(clock().date_part(Time, Op::Eq, "08:45:30"))?, [2]);
    assert_eq!(
        ids(clock().date_part(Year, Op::Eq, 2025) & clock().date_part(Day, Op::Gt, 1))?,
        [3]
    );
    assert_eq!(ids(clock().date_part(Month, Op::Eq, 12))?, [1]);
    Ok(())
}

#[test]
#[ignore = "requires an Oracle login"]
fn union_limits_offsets_and_ordered_branches_use_the_right_bindings() -> Result<()> {
    let mut cfg = config()?;
    for version in [cfg.server_version, laravel_oracle::Version::V11g] {
        cfg.server_version = version;
        let db = cfg.connect()?;
        let ids = || db.table("sample").select(["id"]);
        let data = "select level id from dual connect by level <= 20";
        let union = || {
            ids()
                .filter(col("id").le(10))
                .union(ids().filter(col("id").gt(10)))
                .order_by("id")
        };
        let read = |query| rows::<i64>(&db, data, query);
        assert_eq!(read(union().limit(5))?, [1, 2, 3, 4, 5]);
        assert_eq!(read(union().offset(15))?, [16, 17, 18, 19, 20]);
        assert_eq!(read(union().offset(0))?, (1..=20).collect::<Vec<_>>());
        assert_eq!(read(union().offset(6).limit(3))?, [7, 8, 9]);
        assert_eq!(read(union().limit(1))?, [1]);
        assert!(read(union().limit(0))?.is_empty());
        let nested = ids()
            .filter(col("id").eq(1))
            .union(
                ids()
                    .filter(col("id").gt(10))
                    .order_by(col("id").desc())
                    .limit(2),
            )
            .order_by("id");
        assert_eq!(read(nested)?, [1, 19, 20]);
        let few = ids().filter(col("id").le(3));
        assert_eq!(
            read(few.clone().union_all(few.clone()).order_by("id").limit(4))?,
            [1, 1, 2, 2]
        );
        assert_eq!(
            read(
                few.clone()
                    .union(few)
                    .union(ids().filter(col("id").eq(15)))
                    .order_by("id")
                    .limit(4)
            )?,
            [1, 2, 3, 15]
        );
        let total = union().offset(8).limit(3).count_sql()?;
        assert_eq!(
            db.select::<u64>(
                &format!("with sample as ({data}) {}", total.sql),
                &total.bindings
            )?,
            [20]
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires an Oracle login"]
fn legacy_pagination_keeps_explicit_rn_and_removes_only_synthetic_columns() -> Result<()> {
    let mut cfg = config()?;
    cfg.server_version = laravel_oracle::Version::V11g;
    let db = cfg.connect()?;
    let source = db.table("dual").select(["dummy as rn"]);
    for query in [
        db.table("dual").select(["dummy as rn"]),
        db.table("dual").from_sub(source.clone(), "items"),
        source.clone().union_all(source),
    ] {
        let rows = query.offset(0).limit(2).get::<laravel_oracle::Row>()?;
        assert!(!rows.is_empty());
        for row in rows {
            assert_eq!(row.fields().len(), 1);
            assert_eq!(row.get::<String>("rn")?, "X");
        }
    }
    let row = db
        .table("dual")
        .limit(2)
        .get::<laravel_oracle::Row>()?
        .remove(0);
    assert_eq!(row.fields().len(), 1);
    assert!(row.get::<String>("rn").is_err());
    Ok(())
}

#[test]
#[ignore = "requires an Oracle login"]
fn group_limits_apply_offsets_within_each_partition() -> Result<()> {
    let db = config()?.connect()?;
    let data = "select level id, mod(level, 2) team from dual connect by level <= 8";
    for (offset, expected) in [(0, [1, 2, 3, 4]), (1, [3, 4, 5, 6]), (2, [5, 6, 7, 8])] {
        let query = db
            .table("sample")
            .select(["id"])
            .order_by("id")
            .group_limit(2, "team")
            .offset(offset);
        let mut ids = rows::<i64>(&db, data, query)?;
        ids.sort();
        assert_eq!(ids, expected);
    }
    let no_order = db.table("sample").select(["team"]).group_limit(1, "team");
    let mut teams = rows::<i64>(&db, data, no_order)?;
    teams.sort();
    assert_eq!(teams, [0, 1]);
    Ok(())
}

#[test]
#[ignore = "requires Oracle 12c or later"]
fn lateral_joins_bind_to_the_outer_table_and_preserve_unmatched_rows() -> Result<()> {
    use laravel_oracle::query::Join;
    let db = config()?.connect()?;
    let data = "select level id from dual connect by level <= 3";
    let related = db
        .table("sample as other")
        .select(["other.id"])
        .filter(col("other.id").eq_column(col("s.id")))
        .filter(col("other.id").gt(1));
    let read = |kind| {
        rows::<(i64, Option<i64>)>(
            &db,
            data,
            db.table("sample s")
                .select(["s.id", "r.id as related_id"])
                .join_lateral(kind, related.clone(), "r")
                .order_by("s.id"),
        )
    };
    assert_eq!(read(Join::Inner)?, [(2, Some(2)), (3, Some(3))]);
    assert_eq!(read(Join::Left)?, [(1, None), (2, Some(2)), (3, Some(3))]);
    Ok(())
}

#[test]
#[ignore = "requires an Oracle login"]
fn distinct_and_grouped_counts_keep_filters_and_discard_pagination() -> Result<()> {
    let db = config()?.connect()?;
    let data = "select 1 team, 1 seat from dual
        union all select 1, 2 from dual
        union all select 1, 2 from dual
        union all select 2, 1 from dual
        union all select 3, 1 from dual";
    let base = db.table("sample").filter(col("team").lt(3));
    let count = |query: Query<'_, Connection>| -> Result<u64> {
        let stmt = query.order_by("team").offset(1).limit(1).count_sql()?;
        Ok(db.select::<u64>(
            &format!("with sample as ({data}) {}", stmt.sql),
            &stmt.bindings,
        )?[0])
    };
    assert_eq!(count(base.clone())?, 4);
    assert_eq!(count(base.clone().select(["team"]).distinct())?, 2);
    assert_eq!(count(base.clone().select(["team", "seat"]).distinct())?, 3);
    assert_eq!(count(base.group_by("team").having(col("team").gt(1)))?, 1);
    Ok(())
}
