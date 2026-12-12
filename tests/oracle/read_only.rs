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
