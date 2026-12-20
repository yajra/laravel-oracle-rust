//! The SQL compiler and configuration remain usable with no native client or framework.
use laravel_oracle::{
    Error, OracleConfig, Output, Procedure, Result, Row, Value, Version, col,
    query::{Join, Lock, between_query},
    schema::{Blueprint, Identity, Type},
    values,
};

#[test]
fn environment_defaults_descriptors_and_redaction() -> Result<()> {
    let defaults = OracleConfig::from_lookup(|_| None)?;
    assert_eq!(defaults.port, 1521);
    assert_eq!(defaults.server_version, Version::V11g);
    assert_eq!(defaults.max_name_len, 30);
    assert!(!defaults.blob_as_stream);
    assert_eq!(defaults.date_format(), "YYYY-MM-DD HH24:MI:SS");
    assert!(defaults.descriptor().is_err());
    let cfg = OracleConfig::from_lookup(|key| {
        Some(
            match key {
                "DB_HOST" => "bad)host",
                "DB_TNS" => "trusted_alias",
                "DB_PASSWORD" => "secret",
                "DB_USERNAME" => "example_user",
                "OCI_LIB_DIR" => "/opt/instantclient",
                "DB_EDITION" => "",
                "DB_BLOB_AS_STREAM" => "true",
                "DB_SERVER_VERSION" => "23.26.1",
                "ORA_MAX_NAME_LEN" => "128",
                _ => return None,
            }
            .into(),
        )
    })?;
    assert_eq!(cfg.descriptor()?, "trusted_alias");
    assert!(cfg.edition.is_none());
    assert!(cfg.blob_as_stream);
    assert_eq!(cfg.max_name_len, 128);
    assert_eq!(cfg.server_version, Version::V23ai);
    assert_eq!(
        cfg.client_lib_dir.as_deref(),
        Some(std::path::Path::new("/opt/instantclient"))
    );
    for secret in ["trusted_alias", "example_user", "bad)host", "secret"] {
        assert!(!format!("{cfg:?}").contains(secret));
    }
    for (key, value) in [
        ("DB_PORT", "0"),
        ("DB_PORT", "65536"),
        ("ORA_MAX_NAME_LEN", "129"),
        ("ORA_MAX_NAME_LEN", "0"),
        ("DB_SERVER_VERSION", "bad"),
        ("DB_BLOB_AS_STREAM", "bad"),
    ] {
        assert!(OracleConfig::from_lookup(|k| (k == key).then(|| value.into())).is_err());
    }
    let unsafe_host = OracleConfig {
        host: "db)(SERVER=other".into(),
        service_name: "db".into(),
        ..Default::default()
    };
    assert!(unsafe_host.descriptor().is_err());
    Ok(())
}

#[cfg(feature = "oci")]
#[test]
fn blob_streams_start_at_the_source_offset_and_clone_independently() -> Result<()> {
    use laravel_oracle::BlobStream;
    use std::io::{Cursor, Read, Seek, SeekFrom};

    let mut source = Cursor::new(b"prefix-data");
    source.set_position(7);
    let mut original = BlobStream::new(source)?;
    assert_eq!(format!("{original:?}"), "[LOB]");
    original.seek(SeekFrom::Start(1)).unwrap();
    let mut copy = original.clone();
    let mut tail = String::new();
    copy.read_to_string(&mut tail).unwrap();
    assert_eq!(tail, "ata");
    assert_eq!(original.stream_position().unwrap(), 1);
    original.rewind().unwrap();
    let mut full = String::new();
    original.read_to_string(&mut full).unwrap();
    assert_eq!(full, "data");
    Ok(())
}

#[test]
fn missing_or_invalid_connect_settings_name_the_relevant_key() -> Result<()> {
    let mut cfg = OracleConfig {
        host: "db".into(),
        password: "private".into(),
        ..Default::default()
    };
    let message = cfg.descriptor().unwrap_err().to_string();
    for key in ["DB_SERVICE_NAME", "DB_DATABASE", "DB_TNS"] {
        assert!(message.contains(key), "{message}");
    }
    assert!(!message.contains("private"));

    cfg.database = "ORCL".into();
    assert!(cfg.descriptor()?.contains("(SID = ORCL)"));
    cfg.service_name = "FREEPDB1".into();
    assert!(cfg.descriptor()?.contains("(SERVICE_NAME = FREEPDB1)"));
    cfg.tns = "alias".into();
    assert_eq!(cfg.descriptor()?, "alias");

    cfg.tns.clear();
    let check = |config: &OracleConfig, key: &str| {
        let error = config.descriptor().unwrap_err().to_string();
        assert!(error.contains(key), "{error}");
        assert!(!error.contains("bad)name"));
    };
    cfg.service_name = "bad)name".into();
    check(&cfg, "DB_SERVICE_NAME");
    cfg.service_name.clear();
    cfg.database = "bad)name".into();
    check(&cfg, "DB_DATABASE");
    cfg.database = "ORCL".into();
    cfg.port = 0;
    check(&cfg, "DB_PORT");
    cfg.port = 1521;
    cfg.protocol.clear();
    check(&cfg, "protocol");
    cfg.protocol = "TCP".into();
    cfg.load_balance.clear();
    check(&cfg, "DB_LOAD_BALANCE");
    Ok(())
}

#[cfg(feature = "oci")]
#[test]
fn missing_credentials_are_reported_before_loading_oci() {
    let mut cfg = OracleConfig {
        tns: "example_alias".into(),
        ..Default::default()
    };
    assert!(matches!(cfg.connect(), Err(Error::Config(msg)) if msg.contains("DB_USERNAME")));
    cfg.username = "example_user".into();
    assert!(matches!(cfg.connect(), Err(Error::Config(msg)) if msg.contains("DB_PASSWORD")));
}

#[test]
fn session_precedence_and_quoting() -> Result<()> {
    let mut cfg = OracleConfig {
        schema: Some("first".into()),
        session_vars: vec![
            ("nls_date_format".into(), "YYYY".into()),
            ("NLS_LANGUAGE".into(), "Joe's".into()),
        ],
        session: vec![
            ("NLS_DATE_FORMAT".into(), "YYYY-MM-DD".into()),
            ("current_schema".into(), "second".into()),
        ],
        ..Default::default()
    };
    assert_eq!(cfg.date_format(), "YYYY-MM-DD");
    let sql = cfg.session_sql()?.unwrap();
    assert_eq!(sql.matches("NLS_DATE_FORMAT").count(), 1);
    assert!(sql.contains("NLS_DATE_FORMAT  = 'YYYY-MM-DD'"));
    assert!(sql.contains("CURRENT_SCHEMA  = second"));
    assert!(sql.contains("NLS_LANGUAGE  = 'Joe''s'"));
    assert!(sql.ends_with("EDITION  = ora$base"));
    cfg.edition = Some("something else".into());
    assert!(cfg.session_sql().is_err());
    cfg.edition = None;
    cfg.session.push(("NLS_SORT = 'x'".into(), "test".into()));
    assert!(cfg.session_sql().is_err());
    cfg.skip_session_vars = true;
    assert!(cfg.session_sql()?.is_none());
    Ok(())
}

#[test]
fn in_list_groups_only_at_the_oracle_limit_and_preserves_values() -> Result<()> {
    let cfg = OracleConfig::default();
    for length in [0, 1, 999, 1_000, 1_001, 2_000, 2_001] {
        for negative in [false, true] {
            let list = if negative {
                col("id").not_in_list(0..length)
            } else {
                col("id").in_list(0..length)
            };
            let query = cfg
                .table("jobs")
                .filter(col("owner").eq(9))
                .filter(list)
                .filter(col("end").gt(3))
                .to_sql()?;
            assert_eq!(query.bindings.len(), length as usize + 2);
            assert_eq!(query.bindings[0], 9.into());
            assert_eq!(query.bindings.last(), Some(&3.into()));
            assert!(query.sql.ends_with(&format!("\"END\" > :{}", length + 2)));
            let chunks = (length as usize).div_ceil(1_000);
            assert_eq!(query.sql.matches(" in (").count(), chunks);
            if chunks > 1 {
                let joiner = if negative {
                    ") and \"ID\" not in ("
                } else {
                    ") or \"ID\" in ("
                };
                assert_eq!(query.sql.matches(joiner).count(), chunks - 1);
                assert!(query.sql.contains("and (\"ID\""));
            } else if chunks == 0 {
                assert!(query.sql.contains(if negative { "1 = 1" } else { "0 = 1" }));
            }
        }
    }
    Ok(())
}

#[test]
fn identifiers_values_and_json_paths_stay_separate() -> Result<()> {
    let cfg = OracleConfig {
        server_version: Version::V19c,
        ..Default::default()
    };
    let query = cfg
        .table("order")
        .select(["odd\"name", "details->items[2]->O'Reilly as note"])
        .filter(col("user").eq("secret's text"))
        .to_sql()?;
    assert!(query.sql.contains("\"ODD\"\"NAME\""));
    assert!(query.sql.contains(r#"'$."items"[2]."O''Reilly"'"#));
    assert!(query.sql.contains(r#"from "ORDER" where "USER" = :1"#));
    assert_eq!(query.bindings, [Value::from("secret's text")]);
    assert!(!format!("{query:?}").contains("secret"));
    for invalid in [
        "json->",
        "json->items[-1]",
        "json->items[0]x",
        "json->items[0",
        "json->x\n",
    ] {
        assert!(cfg.table("items").select([invalid]).to_sql().is_err());
    }
    let q = cfg.table("items");
    let update = q
        .filter(col("id").eq(7))
        .update_sql(&values!["items.data->count"=>10])?;
    assert!(
        update
            .sql
            .contains("set \"DATA\" = json_transform(\"DATA\"")
    );
    assert!(update.sql.contains(":1 FORMAT JSON"));
    assert_eq!(update.bindings, ["10".into(), 7.into()]);
    Ok(())
}

#[test]
fn subquery_bindings_and_all_write_targets_are_checked() -> Result<()> {
    let cfg = OracleConfig::default();
    let table = || cfg.table("users");
    let sub = || {
        cfg.table("roles")
            .select(["level"])
            .filter(col("status").eq("active"))
    };
    let query = table()
        .filter(between_query(sub(), 5, 10))
        .filter(col("id").eq(7))
        .to_sql()?;
    assert_eq!(
        query.bindings,
        ["active".into(), 5.into(), 10.into(), 7.into()]
    );
    let joined = table()
        .join(
            Join::Inner,
            "roles",
            col("roles.user_id").eq_column(col("users.id")) & col("roles.status").eq(2),
        )
        .filter(col("users.id").eq(3));
    let update =
        joined.update_from_sql(&[("name", "guest".into()), ("role", col("roles.id").into())])?;
    assert_eq!(update.bindings, ["guest".into(), 2.into(), 3.into()]);
    assert!(update.sql.starts_with("merge into \"USERS\""));
    assert!(joined.truncate_sql(false).is_err());
    assert!(table().filter(col("id").eq(1)).truncate_sql(false).is_err());
    assert!(table().limit(2).insert_sql(&[values!["a"=>1]]).is_err());
    assert!(
        table()
            .insert_sql(&[values!["a"=>1], values!["b"=>2]])
            .is_err()
    );
    assert!(table().update_sql(&values!["a"=>1,"A"=>2]).is_err());
    assert!(
        table()
            .increment_each_sql(&[("a", 1)], &values!["a"=>2])
            .is_err()
    );
    assert!(
        table()
            .upsert_sql(&[values!["name"=>"x"]], &["missing"], &["name"])
            .is_err()
    );
    assert!(table().lock(Lock::NoWait).delete_sql().is_err());
    assert!(table().group_by("id").update_sql(&values!["a"=>1]).is_err());
    Ok(())
}

#[test]
fn pagination_arithmetic_and_version_gates() -> Result<()> {
    let cfg = OracleConfig::default();
    let table = || cfg.table("jobs");
    for (page, size) in [(0, 1), (1, 0), (u64::MAX, 2), (2, u64::MAX)] {
        assert!(table().for_page(page, size).is_err());
    }
    assert!(table().offset(u64::MAX).limit(1).to_sql().is_err());
    assert!(table().select(["data->key"]).to_sql().is_err());
    assert!(
        table()
            .join_lateral(Join::Left, table(), "s")
            .to_sql()
            .is_err()
    );
    assert!(table().update_sql(&values!["data->key"=>1]).is_err());
    let mut schema = Blueprint::new("orders");
    schema.integer("id").generated_as(Identity::Always);
    assert!(schema.to_sql(&cfg).is_err());
    let mut invalid = Blueprint::new("test");
    invalid.column("amount", Type::Decimal(39, 2));
    assert!(invalid.to_sql(&cfg).is_err());
    let mut dup = Blueprint::new("items");
    dup.id();
    dup.integer("ID");
    assert!(dup.to_sql(&cfg).is_err());
    let tiny = OracleConfig {
        max_name_len: 1,
        ..Default::default()
    };
    assert!(tiny.index_name("xx", &["x".into()], "pk").is_err());
    Ok(())
}

#[test]
fn procedure_bind_names_and_order_are_validated() -> Result<()> {
    let call = Procedure::new("hr.payroll.raise_pay")
        .input("employee", 7)
        .in_out("pay", 100, Output::Number)
        .cursor(":history");
    assert_eq!(
        call.to_sql()?,
        "begin hr.payroll.raise_pay(:employee,:pay,:history); end;"
    );
    assert_eq!(
        call.parameters()
            .map(|(k, v, kind)| (k, v.clone(), kind.is_some()))
            .collect::<Vec<_>>(),
        [("employee", 7.into(), false), ("pay", 100.into(), true)]
    );
    assert!(Procedure::new("pkg.run(); end").to_sql().is_err());
    assert!(
        Procedure::new("p")
            .input("a", 1)
            .out("A", Output::Number)
            .to_sql()
            .is_err()
    );
    assert!(
        Procedure::new("f")
            .returns(Output::Number)
            .input("result", 1)
            .to_sql()
            .is_err()
    );
    assert!(Procedure::new("a.b.c.d").to_sql().is_err());
    Ok(())
}

#[test]
fn typed_rows_distinguish_nulls_missing_values_and_numeric_overflow() -> Result<()> {
    let row = Row::new(
        values!["ID"=>"9007199254740993","Optional"=>Value::Null,"Raw"=>vec![0u8,255],"Rate"=>"0.5","FLAG"=>"1"],
    );
    assert_eq!(row.get::<u64>("id")?, 9_007_199_254_740_993);
    assert_eq!(row.get::<Option<String>>("OPTIONAL")?, None);
    assert!(row.get::<Option<String>>("missing").is_err());
    assert!(row.get::<u8>("id").is_err());
    assert_eq!(row.get::<Vec<u8>>("raw")?, [0, 255]);
    assert_eq!(row.get::<f64>("rate")?, 0.5);
    assert!(row.get::<bool>("flag")?);
    let error = |code| Error::Database {
        code,
        message: "test".into(),
    };
    assert!(error(1).is_unique_constraint());
    for code in [3113, 3114, 3135, 12170, 12537, 27146, 25408, 56600] {
        assert!(error(code).is_lost_connection());
    }
    let cfg = OracleConfig {
        reconnect_errors: vec![12541],
        ..Default::default()
    };
    assert!(cfg.is_lost_connection(&error(12541)));
    assert!(!cfg.is_lost_connection(&error(942)));
    Ok(())
}

#[test]
fn json_boolean_binds_are_text_only_in_json_predicates() -> Result<()> {
    for server_version in [Version::V12c, Version::V19c, Version::V21c, Version::V23ai] {
        let db = OracleConfig {
            server_version,
            ..Default::default()
        };
        let statement = db
            .table("users")
            .filter(col("active").eq(true))
            .filter(col("options->Active").eq(false))
            .filter(col("options->enabled").in_list([true, false]))
            .filter(col("options->count").eq(3))
            .filter(col("flags").json_contains([false]))
            .filter(col("verified").null_safe_eq(false))
            .to_sql()?;
        assert_eq!(
            statement.bindings,
            [
                true.into(),
                "false".into(),
                "true".into(),
                "false".into(),
                3.into(),
                "false".into(),
                false.into()
            ]
        );
        assert!(
            statement
                .sql
                .contains(r#"json_value("OPTIONS", '$."Active"') = :2"#)
        );
        assert!(statement.sql.contains("jt.value=:6"));
    }
    Ok(())
}
