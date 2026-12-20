//! Cases from the Laravel OCI8 connector and query builder tests, grouped by SQL behavior.
use laravel_oracle::{OracleConfig, Result, Value, Version, col, query::Lock, values};

#[test]
fn multi_host_connect_descriptors_preserve_failover_and_version_options() -> Result<()> {
    let mut cfg = OracleConfig {
        host: "localhost, oracle.host".into(),
        port: 1234,
        database: "ORCL".into(),
        schema: Some("users".into()),
        ..Default::default()
    };
    let addresses = "(ADDRESS = (PROTOCOL = TCP)(HOST = localhost)(PORT = 1234))(ADDRESS = (PROTOCOL = TCP)(HOST = oracle.host)(PORT = 1234))";
    for balance in ["yes", "no"] {
        cfg.load_balance = balance.into();
        assert_eq!(
            cfg.descriptor()?,
            format!(
                "(DESCRIPTION = {addresses} (LOAD_BALANCE = {balance}) (FAILOVER = on) (CONNECT_DATA = (SERVER = DEDICATED) (SID = ORCL)))"
            )
        );
    }
    cfg.service_name = "ORCL".into();
    cfg.connect_timeout = "10".into();
    cfg.transport_connect_timeout = "3".into();
    cfg.expire_time = "5".into();
    for (version, options) in [
        (Version::V11g, "(CONNECT_TIMEOUT = 10)"),
        (
            Version::V12c,
            "(CONNECT_TIMEOUT = 10) (RETRY_COUNT = 3) (RETRY_DELAY = 1) (TRANSPORT_CONNECT_TIMEOUT = 3)",
        ),
        (
            Version::V19c,
            "(CONNECT_TIMEOUT = 10) (RETRY_COUNT = 3) (RETRY_DELAY = 1) (TRANSPORT_CONNECT_TIMEOUT = 3) (EXPIRE_TIME = 5)",
        ),
    ] {
        cfg.server_version = version;
        assert_eq!(
            cfg.descriptor()?,
            format!(
                "(DESCRIPTION = {addresses} (LOAD_BALANCE = no) (FAILOVER = on) {options} (CONNECT_DATA = (SERVER = DEDICATED) (SERVICE_NAME = ORCL)))"
            )
        );
    }
    for tns in [
        "xe",
        "(DESCRIPTION = (ADDRESS = (PROTOCOL = TCP)(HOST = localhost)(PORT = 4321)) (CONNECT_DATA =(SID = ORCL)))",
    ] {
        cfg.tns = tns.into();
        assert_eq!(cfg.descriptor()?, tns);
    }
    Ok(())
}

#[test]
fn table_prefix_and_explicit_owner_leave_result_aliases_intact() -> Result<()> {
    let cfg = OracleConfig {
        prefix: "p_".into(),
        prefix_schema: "default_owner".into(),
        ..Default::default()
    };
    assert_eq!(cfg.table_name("order")?, r#""DEFAULT_OWNER"."P_ORDER""#);
    let select = cfg
        .table(r#"other.some"table as group"#)
        .select(["id as foo.bar", "from", "select"])
        .filter(col("where").eq("a'b"))
        .to_sql()?;
    assert_eq!(
        select.sql,
        r#"select "ID" as "FOO.BAR", "FROM", "SELECT" from "OTHER"."P_SOME""TABLE" "P_GROUP" where "WHERE" = :1"#
    );
    assert_eq!(select.bindings, [Value::from("a'b")]);
    Ok(())
}

#[test]
fn lock_modes_keep_for_update_outside_the_rownum_limit() -> Result<()> {
    let db = OracleConfig {
        server_version: Version::V23ai,
        ..Default::default()
    };
    for (mode, tail) in [
        (Lock::Update, ""),
        (Lock::NoWait, " nowait"),
        (Lock::Wait(9), " wait 9"),
        (Lock::SkipLocked, " skip locked"),
    ] {
        let stmt = db
            .table("jobs")
            .filter(col("status").eq("new"))
            .order_by("id")
            .lock(mode)
            .limit(1)
            .to_sql()?;
        assert_eq!(
            stmt.sql,
            format!(
                r#"select * from (select * from "JOBS" where "STATUS" = :1 order by "ID" asc) where rownum = 1 for update{tail}"#
            )
        );
        assert_eq!(stmt.bindings, [Value::from("new")]);
    }
    Ok(())
}

#[test]
fn returning_outputs_follow_inputs_and_defaults_need_no_input() -> Result<()> {
    let db = OracleConfig::default();
    let orders = db.table("orders");
    let empty = orders.insert_get_id_sql(&values![], "")?;
    assert_eq!(
        empty.sql,
        r#"insert into "ORDERS" ("ID") values(DEFAULT) returning "ID" into :1"#
    );
    assert!(empty.bindings.is_empty());
    let stmt = orders.insert_get_id_sql(&values!["name"=>"invoice", "amount"=>42], "order_id")?;
    assert_eq!(
        stmt.sql,
        r#"insert into "ORDERS" ("NAME", "AMOUNT") values (:1, :2) returning "ORDER_ID" into :3"#
    );
    assert_eq!(stmt.bindings, ["invoice".into(), 42.into()]);
    let source = db
        .table("pending")
        .select(["client", "total"])
        .filter(col("total").gt(100));
    let insert = orders.insert_using_sql(&["name", "amount"], source)?;
    assert_eq!(
        insert.sql,
        r#"insert into "ORDERS" ("NAME", "AMOUNT") select "CLIENT", "TOTAL" from "PENDING" where "TOTAL" > :1"#
    );
    assert_eq!(insert.bindings, [Value::from(100)]);
    Ok(())
}

#[test]
fn merge_updates_exclude_match_columns_and_cache_ignores_by_key() -> Result<()> {
    let db = OracleConfig::default();
    let rows = [
        values!["key"=>"a", "value"=>1],
        values!["key"=>"b", "value"=>2],
    ];
    let cached = db.table("cache").insert_or_ignore_sql(&rows)?;
    assert!(cached.sql.contains(
        r#"on ("LARAVEL_SOURCE"."KEY" = "LARAVEL_TARGET"."KEY") when not matched then insert"#
    ));
    assert!(!cached.sql.contains("when matched then update"));
    let table = db.table("counters");
    let merge = table.upsert_sql(&rows, &["key"], &["KEY", "value"])?;
    assert!(merge.sql.contains(
        r#"when matched then update set "VALUE" = "LARAVEL_SOURCE"."VALUE" when not matched"#
    ));
    assert_eq!(merge.bindings, ["a".into(), 1.into(), "b".into(), 2.into()]);
    assert_eq!(cached.bindings, merge.bindings);
    assert!(table.upsert_sql(&rows, &["unknown"], &["value"]).is_err());
    assert!(table.upsert_sql(&rows, &[], &["value"]).is_err());
    Ok(())
}

#[test]
fn qualified_json_updates_distinguish_strings_from_serialized_values() -> Result<()> {
    let db = OracleConfig {
        server_version: Version::V19c,
        ..Default::default()
    };
    for (value, expected, json) in [
        (Value::Null, Value::from("null"), true),
        (true.into(), "true".into(), true),
        (7.into(), "7".into(), true),
        (1.25.into(), "1.25".into(), true),
        ("false".into(), "false".into(), false),
        (
            Value::Json("[1,2]".into()),
            Value::Json("[1,2]".into()),
            true,
        ),
    ] {
        let stmt = db
            .table("users u")
            .filter(col("u.id").eq(9))
            .update_sql(&values!["u.options->preferences->key.with.dot" => value])?;
        let format = if json { " FORMAT JSON" } else { "" };
        assert_eq!(
            stmt.sql,
            format!(
                r#"update "USERS" "U" set "OPTIONS" = json_transform("OPTIONS", SET '$."preferences"."key.with.dot"' = :1{format}) where "U"."ID" = :2"#
            )
        );
        assert_eq!(stmt.bindings, [expected, 9.into()]);
    }
    Ok(())
}

#[test]
fn truncate_cascade_is_available_from_12c() -> Result<()> {
    for (version, expected) in [
        (Version::V11g, r#"truncate table "TASKS""#),
        (Version::V12c, r#"truncate table "TASKS" cascade"#),
    ] {
        let cfg = OracleConfig {
            server_version: version,
            ..Default::default()
        };
        assert_eq!(cfg.table("tasks").truncate_sql(true)?.sql, expected);
        assert_eq!(
            cfg.table("tasks").truncate_sql(false)?.sql,
            r#"truncate table "TASKS""#
        );
    }
    Ok(())
}

#[test]
fn vector_projection_preserves_labels_and_resets_with_select() -> Result<()> {
    let db = OracleConfig {
        server_version: Version::V23ai,
        ..Default::default()
    };
    let docs = db
        .table("docs as d")
        .select(["d.id"])
        .add_vector("d.embedding as features")
        .add_json("d.metadata");
    let sql = docs.to_sql()?.sql;
    assert!(sql.contains(r#"vector_serialize("D"."EMBEDDING" returning clob) as "FEATURES""#));
    assert!(sql.contains(r#"json_serialize("D"."METADATA" returning clob) as "METADATA""#));
    assert!(
        !docs
            .select(["d.embedding"])
            .to_sql()?
            .sql
            .contains("serialize")
    );
    assert!(
        OracleConfig::default()
            .table("docs")
            .add_vector("embedding")
            .to_sql()
            .is_err()
    );
    Ok(())
}

#[test]
fn vector_binds_follow_sql_order_and_respect_version() -> Result<()> {
    let db = OracleConfig {
        server_version: Version::V23ai,
        ..Default::default()
    };
    let vector = &[1., 2., 3.];
    let query = db
        .table("docs")
        .select(["id"])
        .select_vector_distance("embedding", vector, "distance")
        .filter(col("id").gt(0))
        .where_vector_similar_to("embedding", vector, 0.75);
    let stmt = query.to_sql()?;
    assert_eq!(
        stmt.sql,
        r#"select "ID", vector_distance("EMBEDDING", to_vector(:1), cosine) as "DISTANCE" from "DOCS" where "ID" > :2 and vector_distance("EMBEDDING", to_vector(:3), cosine) <= :4 order by vector_distance("EMBEDDING", to_vector(:5), cosine) asc"#
    );
    let json = Value::from("[1,2,3]");
    assert_eq!(
        stmt.bindings,
        [
            json.clone(),
            0.into(),
            json.clone(),
            0.25.into(),
            json.clone()
        ]
    );
    assert_eq!(query.count_sql()?.bindings, [0.into(), json, 0.25.into()]);
    assert!(
        OracleConfig::default()
            .table("docs")
            .order_by_vector_distance("e", vector)
            .to_sql()
            .is_err()
    );
    for v in [&[][..], &[f64::INFINITY], &[f64::NAN]] {
        assert!(
            db.table("docs")
                .select_vector_distance("e", v, "d")
                .to_sql()
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn nullable_blob_batches_type_only_the_matching_null() -> Result<()> {
    let db = OracleConfig::default();
    let files = db.table("files");
    let mut rows = [
        values!["id"=>1, "data"=>Value::Null, "name"=>Value::Null],
        values!["id"=>2, "data"=>vec![0u8,255], "name"=>"file"],
    ];
    for position in [2, 5] {
        let sql = files.insert_sql(&rows)?;
        let merge = files.upsert_sql(&rows, &["id"], &["data"])?;
        for stmt in [sql, merge] {
            assert_eq!(stmt.bindings[position - 1], Value::Null);
            assert_eq!(stmt.sql.matches("to_blob(").count(), 1);
            assert!(
                stmt.sql
                    .contains(&format!("to_blob(hextoraw(:{position}))"))
            );
        }
        rows.reverse();
    }
    Ok(())
}
