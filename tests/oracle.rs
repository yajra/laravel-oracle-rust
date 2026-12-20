#![cfg(feature = "oci")]
use laravel_oracle::{
    Connection, Error, OracleConfig, Result, Row, Value, Version, col,
    schema::{Blueprint, Column, SequenceOptions, Type},
    values,
};
use std::sync::atomic::{AtomicUsize, Ordering};

fn config() -> Result<OracleConfig> {
    assert_eq!(
        std::env::var("OCI8_TEST").as_deref(),
        Ok("1"),
        "set OCI8_TEST=1 for a dedicated scratch schema"
    );
    let config = OracleConfig::from_env()?;
    assert!(config.prefix.is_empty() && config.prefix_schema.is_empty());
    Ok(config)
}

fn unique_name(base: &str) -> String {
    static ID: AtomicUsize = AtomicUsize::new(0);
    format!(
        "{base}_{}_{}",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    )
}

struct Table<'a>(&'a Connection, String);
impl<'a> Table<'a> {
    fn new(db: &'a Connection, build: impl FnOnce(&mut Blueprint)) -> Result<Self> {
        let name = unique_name("jobs");
        db.schema().create(&name, build)?;
        Ok(Self(db, name))
    }
}
impl Drop for Table<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.0.schema().drop_table(&self.1) {
            if std::thread::panicking() {
                eprintln!("cleanup failed for {}: {e}", self.1);
            } else {
                panic!("cleanup failed for {}: {e}", self.1);
            }
        }
    }
}

#[cfg(feature = "laravel")]
#[test]
#[ignore = "requires Oracle test credentials"]
fn matches_php_live_results_and_rollback() -> Result<()> {
    use laravel::testing::prelude::json;
    let settings = config()?;
    let db = settings.connect()?;
    let jobs = Table::new(&db, |t| {
        t.id();
        t.string("name", 50);
        t.unique(&["name"]);
        t.integer("budget").nullable();
        t.text("notes").nullable();
        t.binary("payload").nullable();
    })?;
    let table = || db.table(&jobs.1);
    let read = || {
        table()
            .select(["id", "name", "budget"])
            .order_by("id")
            .get::<(String, String, Option<String>)>()
    };
    let mut captured = String::new();
    macro_rules! record {
        ($name:expr, $value:expr) => {
            captured.push_str(&format!("{}\t{}\n", $name, json!($value)));
        };
    }
    let id = table().insert_get_id(values!["name"=>"Alice","budget"=>Value::Null])?;
    table().insert_many(&[
        values!["name"=>"Bruno","budget"=>15],
        values!["name"=>"Abby","budget"=>30],
    ])?;
    let columns = db.schema().columns(&jobs.1)?;
    record!(
        "columns",
        columns
            .iter()
            .map(|c| (
                &c.name,
                &c.type_name,
                &c.data_type,
                c.nullable,
                c.auto_increment,
                c.length,
                c.precision
            ))
            .collect::<Vec<_>>()
    );
    let indexes = db.schema().indexes(&jobs.1)?;
    record!(
        "indexes",
        indexes
            .iter()
            .map(|i| (&i.columns, &i.index_type, i.unique, i.primary))
            .collect::<Vec<_>>()
    );
    record!("id", id);
    record!("inserted", read()?);
    record!(
        "page",
        table()
            .filter(col("name").like("a%"))
            .order_by("id")
            .offset(1)
            .limit(1)
            .pluck::<String>("name")?
    );
    record!(
        "sensitive",
        table().filter(col("name").like_sensitive("a%")).count()?
    );
    record!(
        "split",
        table().filter(col("id").in_list(1..=1001)).count()?
    );
    record!(
        "empty",
        table()
            .filter(col("id").in_list(Vec::<i32>::new()))
            .count()?
    );
    record!(
        "updated",
        table()
            .filter(col("id").eq(id))
            .update(values!["budget"=>12])?
    );
    table().upsert(
        &[
            values!["name"=>"Bruno","budget"=>99],
            values!["name"=>"Dana","budget"=>77],
        ],
        &["name"],
        &["budget"],
    )?;
    record!("merged", read()?);
    let error = db
        .transaction(|_| {
            table().filter(col("name").eq("Bruno")).delete()?;
            table().insert(values!["name"=>"Alice"])
        })
        .unwrap_err();
    assert!(error.is_unique_constraint(), "{error}");
    record!(
        "rollback",
        settings
            .connect()?
            .table(&jobs.1)
            .order_by("id")
            .pluck::<String>("name")?
    );
    record!("deleted", table().filter(col("name").eq("Abby")).delete()?);
    record!("final", read()?);
    let notes = "abc".repeat(2000);
    let bytes = [&[0, 255, 1][..], "xyz".repeat(2000).as_bytes()].concat();
    let lob_id =
        table().insert_get_id(values!["name"=>"LOB","notes"=>&notes,"payload"=>bytes.clone()])?;
    let record = table().find::<Row>(lob_id)?.unwrap();
    record!(
        "lobs",
        [
            record.get::<String>("notes")? == notes,
            record.get::<Vec<u8>>("payload")? == bytes
        ]
    );
    use laravel_oracle::query::{Join, between_query};
    let rates = Table::new(&db, |t| {
        t.integer("job_id");
        t.integer("amount");
        t.integer("inactive");
    })?;
    let rate = || db.table(&rates.1);
    rate().insert_many(&[
        values!["job_id"=>1,"amount"=>80,"inactive"=>0],
        values!["job_id"=>2,"amount"=>30,"inactive"=>0],
        values!["job_id"=>5,"amount"=>25,"inactive"=>1],
    ])?;
    let joined = || {
        db.table(&format!("{} as j", jobs.1)).join(
            Join::Inner,
            &format!("{} as r", rates.1),
            col("j.id").eq_column(col("r.job_id")),
        )
    };
    record!(
        "joined",
        joined()
            .filter(col("r.inactive").eq(0))
            .update_from(&[("budget", col("r.amount").into())])?
    );
    record!(
        "qualified",
        joined()
            .filter(col("r.inactive").eq(1))
            .update(values!["j.budget"=>40])?
    );
    record!(
        "increment",
        table()
            .filter(col("id").eq(1))
            .increment_each(&[("budget", 4)], values!["name"=>"Alicia"])?
    );
    record!("adjusted", read()?);
    record!(
        "totals",
        [
            table().min::<String>("budget")?,
            table().max::<String>("budget")?,
            Some(table().sum::<String>("budget")?),
            table().avg::<String>("budget")?
        ]
    );
    record!(
        "distinct",
        rate().select(["inactive", "amount"]).distinct().count()?
    );
    record!(
        "grouped",
        rate().select(["inactive"]).group_by("inactive").count()?
    );
    let amount = rate()
        .select(["amount"])
        .filter(col("job_id").eq_column(col("j.id")))
        .filter(col("inactive").eq(0));
    record!(
        "where-between",
        db.table(&format!("{} as j", jobs.1))
            .filter(between_query(amount, 20, 50))
            .pluck::<String>("name")?
    );
    let mut top = rate()
        .group_limit(1, "inactive")
        .order_by(col("amount").desc())
        .pluck::<String>("amount")?;
    top.sort();
    record!("top", top);
    record!(
        "union",
        table()
            .select(["name"])
            .filter(col("budget").lt(40))
            .union_all(table().select(["name"]).filter(col("budget").ge(40)))
            .order_by("name")
            .offset(1)
            .limit(2)
            .pluck::<String>("name")?
    );
    assert_eq!(captured, include_str!("live.tsv"));
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn legacy_sequence_and_trigger_pagination() -> Result<()> {
    let mut cfg = config()?;
    cfg.server_version = Version::V11g;
    let db = cfg.connect()?;
    let jobs = Table::new(&db, |t| {
        t.id().starting_value(8);
        t.string("name", 50);
    })?;
    let seq = db.sequence(&format!("{}_id_seq", jobs.1));
    assert!(seq.exists()?);
    let table = db.table(&jobs.1);
    assert_eq!(table.insert_get_id(values!["name"=>"alpha"])?, 8);
    assert_eq!(table.insert_get_id(values!["name"=>"beta"])?, 9);
    assert_eq!(seq.current_value()?, 9);
    let page = table.order_by("id").limit(1).offset(1).get::<Row>()?;
    assert_eq!(page[0].fields().len(), 2);
    assert_eq!(page[0].get::<String>("name")?, "beta");
    drop(jobs);
    assert!(!seq.exists()?);
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn schema_inspection_changes_and_nested_savepoints() -> Result<()> {
    let cfg = config()?;
    let db = cfg.connect()?;
    let jobs = Table::new(&db, |t| {
        t.id();
        t.string("name", 40).comment("team's name");
        t.index(&["name"]);
        t.comment("jobs");
    })?;
    let schema = db.schema();
    assert!(schema.has_table(&jobs.1)?);
    assert_eq!(schema.column_listing(&jobs.1)?, ["id", "name"]);
    assert_eq!(
        schema.columns(&jobs.1)?[1].comment.as_deref(),
        Some("team's name")
    );
    assert_eq!(schema.indexes(&jobs.1)?.len(), 2);
    schema.add(&jobs.1, Column::new("abbr", Type::String(10)).nullable())?;
    schema.change(&jobs.1, Column::new("abbr", Type::String(20)).nullable())?;
    schema.rename_column(&jobs.1, "abbr", "code")?;
    assert!(schema.has_column(&jobs.1, "code")?);
    schema.drop_columns(&jobs.1, &["code"])?;
    let table = || db.table(&jobs.1);
    db.transaction(|db| {
        table().insert(values!["name"=>"first"])?;
        let inner: Result<()> = db.transaction(|_| {
            table().insert(values!["name"=>"discard"])?;
            Err(Error::Invalid("cancel".into()))
        });
        assert!(inner.is_err());
        table().insert(values!["name"=>"last"])?;
        assert_eq!(cfg.connect()?.table(&jobs.1).count()?, 0);
        Ok(())
    })?;
    assert_eq!(
        cfg.connect()?
            .table(&jobs.1)
            .order_by("id")
            .pluck::<String>("name")?,
        ["first", "last"]
    );
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn sequence_lifecycle() -> Result<()> {
    let db = config()?.connect()?;
    let seq = db.sequence(&unique_name("seq"));
    assert_eq!(seq.current_value()?, 0);
    seq.create(SequenceOptions {
        start: 5,
        increment: 2,
        nocache: true,
        ..Default::default()
    })?;
    assert_eq!(seq.current_value()?, 0);
    assert_eq!(seq.next_value()?, 5);
    assert_eq!(seq.next_value()?, 7);
    assert_eq!(seq.current_value()?, 7);
    seq.drop_if_exists()?;
    seq.drop_if_exists()?;
    assert!(!seq.exists()?);
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn functions_procedures_and_cursors() -> Result<()> {
    use laravel_oracle::{Output, Procedure};
    let db = config()?.connect()?;
    let add = unique_name("add_two");
    db.execute(
        &format!("create function {add}(p1 in number) return number is begin return p1+2; end;"),
        &[],
    )?;
    let value = db.execute_function::<i64>(&add, values!["p1"=>5], Output::Number);
    db.execute(&format!("drop function {add}"), &[])?;
    assert_eq!(value?, 7);
    let routine = unique_name("proc");
    db.execute(&format!("create procedure {routine}(n in out number, txt out varchar2, items out sys_refcursor) as
        begin n:=n*2; txt:='done'; open items for select level as id from dual connect by level<=n order by id; end;"),&[])?;
    let result = db.call_with_cursor::<i64>(
        &Procedure::new(&routine)
            .in_out("n", 2, Output::Number)
            .out("txt", Output::Text(20))
            .cursor("items"),
    );
    db.execute(&format!("drop procedure {routine}"), &[])?;
    let (output, rows) = result?;
    assert_eq!(output.get::<i64>("n")?, 4);
    assert_eq!(output.get::<String>("txt")?, "done");
    assert_eq!(rows, [1, 2, 3, 4]);
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn session_formats_and_precision() -> Result<()> {
    let mut cfg = config()?;
    cfg.session_vars = vec![(
        "NLS_TIMESTAMP_FORMAT".into(),
        "YYYY-MM-DD HH24:MI:SS.FF6".into(),
    )];
    let db = cfg.connect()?;
    let sql =
        "select date '2024-02-29' as d, timestamp '2024-02-29 23:59:58.123456' as t from dual";
    let row = db.select::<Row>(sql, &[])?.remove(0);
    assert_eq!(row.get::<String>("d")?, "2024-02-29 00:00:00");
    assert_eq!(row.get::<String>("t")?, "2024-02-29 23:59:58.123456");
    db.set_date_format("MM/DD/YYYY")?;
    let row = db.select::<Row>(sql, &[])?.remove(0);
    assert_eq!(row.get::<String>("d")?, "02/29/2024");
    assert_eq!(row.get::<String>("t")?, "02/29/2024");
    db.set_date_format("DD/MM/YYYY HH24:MI")?;
    let row = db.select::<Row>(sql, &[])?.remove(0);
    assert_eq!(row.get::<String>("d")?, "29/02/2024 00:00");
    assert_eq!(row.get::<String>("t")?, "29/02/2024 23:59");
    let zones = db.select::<(String, String)>(
        "select timestamp '2024-02-29 12:11:10 -03:30', timestamp '2024-02-29 12:11:10 +05:45' from dual", &[])?;
    assert_eq!(zones[0].0, "2024-02-29 12:11:10 -03:30");
    assert_eq!(zones[0].1, "2024-02-29 12:11:10 +05:45");
    cfg.skip_session_vars = true;
    let db = cfg.connect()?;
    let date = db.select::<(String, String)>(
        "select date '2024-02-29', to_char(date '2024-02-29') from dual",
        &[],
    )?;
    assert_eq!(date[0].0, date[0].1);
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn json_native_and_clob_paths() -> Result<()> {
    use laravel_oracle::query::Op;
    for version in [Version::V19c, config()?.server_version] {
        let mut cfg = config()?;
        cfg.server_version = version;
        let db = cfg.connect()?;
        let table = Table::new(&db, |t| {
            t.id();
            t.json("options");
        })?;
        let q = || db.table(&table.1);
        let id = q().insert_get_id(
            values!["options"=>r#"{"tags":["a","b"],"name":"first","active":false}"#],
        )?;
        if version == Version::V19c {
            // The CLOB-backed definition must enforce IS JSON even without a native JSON type.
            let err = q()
                .insert(values!["options" => "invalid JSON"])
                .unwrap_err();
            assert_eq!(err.code(), Some(2290), "{err}");
            assert_eq!(q().count()?, 1);
        }
        assert_eq!(
            q().filter(col("options->tags").json_contains(["a", "b"]))
                .count()?,
            1
        );
        assert_eq!(
            q().filter(col("options->tags").json_length(Op::Eq, 2))
                .count()?,
            1
        );
        assert_eq!(
            q().filter(col("options->name").json_contains_key())
                .count()?,
            1
        );
        q().filter(col("id").eq(id))
            .update(values!["options->name"=>"after"])?;
        q().filter(col("id").eq(id))
            .update(values!["options->active"=>true])?;
        assert_eq!(
            q().value::<String>("options->name")?.as_deref(),
            Some("after")
        );
        assert_eq!(
            q().value::<String>("options->active")?.as_deref(),
            Some("true")
        );
        let row = q().find::<Row>(id)?.unwrap();
        assert!(row.get::<String>("options")?.contains("after"));
        let aliased = db
            .table(&format!("{} as t", table.1))
            .select(["t.options as setting"])
            .first::<Row>()?
            .unwrap();
        assert_eq!(
            row.get::<String>("options")?,
            aliased.get::<String>("setting")?
        );
        let serialized = db
            .table(&format!("{} as t", table.1))
            .select(["t.id"])
            .add_json("t.options as setting")
            .first::<Row>()?
            .unwrap();
        assert!(serialized.get::<String>("setting")?.contains("after"));
        assert_eq!(q().filter(col("options->active").eq(true)).count()?, 1);
        assert_eq!(q().filter(col("options->active").eq(false)).count()?, 0);
        q().filter(col("id").eq(id))
            .update(values!["options->tags" => Value::Json(r#"["c","d","e"]"#.into())])?;
        assert_eq!(
            q().filter(col("options->tags").json_length(Op::Eq, 3))
                .count()?,
            1
        );
        q().filter(col("id").eq(id))
            .update(values!["options->tags[1]" => "updated"])?;
        assert_eq!(
            q().value::<String>("options->tags[1]")?.as_deref(),
            Some("updated")
        );
        q().filter(col("id").eq(id))
            .update(values!["options->settings" => Value::Json(r#"{"color":"red"}"#.into())])?;
        q().filter(col("id").eq(id))
            .update(values!["options->settings->color" => "blue"])?;
        assert_eq!(
            q().value::<String>("options->settings->color")?.as_deref(),
            Some("blue")
        );
        q().filter(col("id").eq(id))
            .update(values!["options->settings->color" => Value::Null])?;
        assert_eq!(
            q().filter(col("options->settings->color").is_null())
                .count()?,
            1
        );
        assert_eq!(
            q().filter(col("options->settings->color").json_contains_key())
                .count()?,
            1
        );
        let cache_size = db.native().stmt_cache_size()?;
        db.schema()
            .add(&table.1, Column::new("new_value", Type::Integer).nullable())?;
        let refreshed = q().find::<Row>(id)?.unwrap();
        assert_eq!(db.native().stmt_cache_size()?, cache_size);
        let fields = refreshed
            .fields()
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        assert_eq!(fields, db.schema().column_listing(&table.1)?);
        assert_eq!(refreshed.get::<Option<i64>>("new_value")?, None);
    }
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn batch_nulls_and_unicode_lob_updates() -> Result<()> {
    let db = config()?.connect()?;
    let table = Table::new(&db, |t| {
        t.id();
        t.integer("rank").nullable();
        t.text("notes").nullable();
        t.binary("data").nullable();
    })?;
    let q = || db.table(&table.1);
    q().insert_many(&[values!["rank"=>Value::Null], values!["rank"=>2]])?;
    assert_eq!(
        q().order_by("id").pluck::<Option<i64>>("rank")?,
        [None, Some(2)]
    );
    let text = "文🪴".repeat(20_000);
    let bytes: Vec<u8> = (0..=255).cycle().take(150_000).collect();
    q().filter(col("rank").eq(2))
        .update(values!["notes"=>&text,"data"=>bytes.clone()])?;
    let (note, binary) = q()
        .select(["notes", "data"])
        .filter(col("rank").eq(2))
        .first::<(String, Vec<u8>)>()?
        .unwrap();
    assert_eq!(note.len(), text.len());
    assert!(text == note, "CLOB contents changed");
    assert_eq!(binary.len(), bytes.len());
    assert!(binary == bytes, "BLOB contents changed");
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn page_writes_and_streamed_reads() -> Result<()> {
    for version in [Version::V11g, config()?.server_version] {
        let mut cfg = config()?;
        cfg.server_version = version;
        let db = cfg.connect()?;
        let tasks = Table::new(&db, |t| {
            t.id();
            t.integer("score");
            t.integer("rank").nullable();
        })?;
        let q = || db.table(&tasks.1);
        assert!(!q().exists()?);
        assert_eq!(q().sum::<i64>("score")?, 0);
        assert_eq!(q().min::<i64>("score")?, None);
        assert_eq!(q().avg::<f64>("score")?, None);
        q().insert_many(&[
            values!["score"=>10],
            values!["score"=>20],
            values!["score"=>30],
        ])?;
        assert!(q().exists()?);
        assert!(!q().limit(0).exists()?);
        assert!(q().limit(0).first::<Row>()?.is_none());
        let page = q().order_by("id").for_page(2, 1)?;
        assert_eq!(page.count()?, 3);
        assert_eq!(page.update(values!["score"=>22,"rank"=>3])?, 1);
        assert_eq!(q().count_column("rank")?, 1);
        assert_eq!(
            q().filter(col("rank").is_not_null())
                .decrement_each(&[("score", 2), ("rank", 1)], values![])?,
            1
        );
        assert_eq!(page.first::<Row>()?.unwrap().get::<i64>("rank")?, 2);
        assert_eq!(q().order_by("id").pluck::<i64>("score")?, [10, 20, 30]);
        assert_eq!(page.delete()?, 1);
        let scores = q().select(["score"]).order_by("id");
        let mut cursor = scores.cursor::<i64>()?;
        assert_eq!(cursor.next().transpose()?, Some(10));
        assert_eq!(cursor.next().transpose()?, Some(30));
        assert!(cursor.next().is_none());
        assert_eq!(q().update_from(&[("rank", 1.into())])?, 2);
        assert_eq!(q().distinct().count_column("rank")?, 1);
    }
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn joins_use_the_target_rows_and_preserve_binding_order() -> Result<()> {
    use laravel_oracle::query::{Join, exists};
    let cfg = config()?;
    let db = cfg.connect()?;
    let tasks = Table::new(&db, |t| {
        t.id();
        t.integer("cost");
    })?;
    let parts = Table::new(&db, |t| {
        t.id();
        t.integer("task_id");
        t.integer("amount");
    })?;
    db.table(&tasks.1)
        .insert_many(&[values!["cost"=>10], values!["cost"=>20]])?;
    db.table(&parts.1).insert_many(&[
        values!["task_id"=>1,"amount"=>5],
        values!["task_id"=>1,"amount"=>7],
    ])?;
    let main = || db.table(&format!("{} t", tasks.1));
    let sub = || {
        db.table(&parts.1)
            .select(["amount"])
            .filter(col("task_id").eq_column(col("t.id")))
            .filter(col("amount").gt(4))
            .order_by(col("amount").desc())
            .limit(1)
    };
    let saved = main()
        .join_lateral(Join::Left, sub(), "p")
        .select(["t.id", "p.amount"])
        .order_by("t.id")
        .get::<(i64, Option<i64>)>()?;
    assert_eq!(saved, [(1, Some(7)), (2, None)]);
    assert_eq!(main().filter(exists(sub())).count()?, 1);
    let single = db
        .table(&parts.1)
        .select(["amount"])
        .filter(col("amount").eq(5));
    assert_eq!(main().cross_join_sub(single.clone(), "p").count()?, 2);
    assert_eq!(
        db.table("unused")
            .from_sub(single, "s")
            .value::<i64>("s.amount")?,
        Some(5)
    );
    let joined = || {
        main().join(
            Join::Inner,
            &format!("{} p", parts.1),
            col("t.id").eq_column(col("p.task_id")) & col("p.amount").eq(7),
        )
    };
    assert_eq!(
        joined()
            .filter(col("t.cost").lt(11))
            .update_from(&[("t.cost", col("p.amount").into())])?,
        1
    );
    assert_eq!(main().order_by("t.id").pluck::<i64>("t.cost")?, [7, 20]);
    assert_eq!(joined().delete()?, 1);
    assert_eq!(main().pluck::<i64>("t.id")?, [2]);
    assert_eq!(db.table(&parts.1).count()?, 2);
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials and original exp and imp clients"]
fn schema_export_import_omits_rows_and_preserves_existing_files() -> Result<()> {
    let cfg = config()?;
    let db = cfg.connect()?;
    let table = Table::new(&db, |t| {
        t.integer("id");
        t.primary(&["id"]);
        t.string("label", 30);
    })?;
    db.table(&table.1)
        .insert(values!["id"=>1,"label"=>"scratch"])?;
    let path = std::env::temp_dir().join(format!("{} export.dmp", table.1));
    cfg.dump_tables(&path, &[&table.1])?;
    let result = (|| -> Result<()> {
        assert!(cfg.dump_tables(&path, &[&table.1]).is_err());
        db.schema().drop_table(&table.1)?;
        cfg.load_schema(&path)?;
        assert_eq!(db.schema().column_listing(&table.1)?, ["id", "label"]);
        assert_eq!(db.table(&table.1).count()?, 0);
        Ok(())
    })();
    std::fs::remove_file(&path).unwrap();
    result?;
    let missing = cfg
        .dump_tables(&path, &[&unique_name("missing")])
        .unwrap_err();
    assert!(missing.to_string().contains("EXP-00011"));
    assert!(!path.exists());
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn schema_metadata_handles_expressions_comments_and_invisible_columns() -> Result<()> {
    let db = config()?.connect()?;
    let schema = db.schema();
    let t = Table::new(&db, |t| {
        t.id();
        t.column("code", Type::Nvarchar2(15));
        t.column("cost", Type::Decimal(12, 2)).nullable();
        t.integer("twice").virtual_as("cost * 2").nullable();
        t.string("internal", 10).nullable().invisible();
    })?;
    let idx = unique_name("prefix");
    db.execute(
        &format!("create index {idx} on {} (substr(code, 1, 2),cost)", t.1),
        &[],
    )?;
    let expression = schema
        .indexes(&t.1)?
        .into_iter()
        .find(|i| i.name == idx)
        .unwrap();
    assert!(expression.columns[0].starts_with("substr("));
    assert_eq!(expression.columns.len(), 2);
    assert_eq!(expression.columns[1], "cost");
    assert_eq!(schema.column(&t.1, "code")?.length, 15);
    assert!(schema.column(&t.1, "internal")?.invisible);
    let cost = schema.column(&t.1, "cost")?;
    assert_eq!(
        (cost.precision, cost.scale, cost.data_type.as_str()),
        (12, 2, "decimal")
    );
    let virtual_col = schema.column(&t.1, "twice")?;
    assert!(virtual_col.default.is_none());
    assert!(virtual_col.generation.unwrap().expression.contains("COST"));
    let id = db
        .table(&t.1)
        .insert_get_id(values!["code"=>"🇵🇭","cost"=>12.5,"internal"=>"secret"])?;
    let row = db.table(&t.1).find::<Row>(id)?.unwrap();
    assert_eq!(row.get::<i64>("twice")?, 25);
    assert!(row.get::<String>("internal").is_err());
    assert_eq!(
        db.table(&t.1).value::<String>("internal")?.as_deref(),
        Some("secret")
    );
    let mut internal = Column::new("internal", Type::String(20));
    schema.change(&t.1, internal.nullable())?;
    assert!(schema.column(&t.1, "internal")?.invisible);
    schema.change(&t.1, internal.visible())?;
    assert!(!schema.column(&t.1, "internal")?.invisible);
    let row = db.table(&t.1).find::<Row>(id)?.unwrap();
    assert_eq!(row.get::<String>("internal")?, "secret");
    schema.change(&t.1, internal.invisible())?;
    assert!(schema.column(&t.1, "internal")?.invisible);
    let row = db.table(&t.1).find::<Row>(id)?.unwrap();
    assert!(row.get::<String>("internal").is_err());
    assert_eq!(
        db.table(&t.1).value::<String>("internal")?.as_deref(),
        Some("secret")
    );
    schema.set_table_comment(&t.1, "owner's table")?;
    schema.set_column_comment(&t.1, "code", "example")?;
    assert_eq!(
        schema.column(&t.1, "code")?.comment.as_deref(),
        Some("example")
    );
    let listed = schema
        .tables(None)?
        .into_iter()
        .find(|r| r.get::<String>("name").unwrap() == t.1)
        .unwrap();
    assert_eq!(listed.get::<String>("comment")?, "owner's table");
    schema.set_column_comment(&t.1, "code", "")?;
    assert!(schema.column(&t.1, "code")?.comment.is_none());
    schema.set_table_comment(&t.1, "")?;
    let listed = schema
        .tables(None)?
        .into_iter()
        .find(|r| r.get::<String>("name").unwrap() == t.1)
        .unwrap();
    assert_eq!(listed.get::<Option<String>>("comment")?, None);
    schema.drop_index(&idx)?;
    assert!(!schema.has_index(&t.1, &idx)?);
    Ok(())
}

#[test]
#[ignore = "requires Oracle Text and CTXAPP in a dedicated test schema"]
fn full_text_indexes_and_preferences_follow_their_table() -> Result<()> {
    let db = config()?.connect()?;
    assert!(db.schema().has_oracle_text()?);
    let idx = unique_name("fts");
    let table = Table::new(&db, |t| {
        t.id();
        t.string("title", 120);
        t.text("body");
        t.full_text(&["title", "body"]).name(&idx);
    })?;
    let preference = || {
        db.select::<i64>(
        "select count(*) from ctx_user_preferences where pre_name = upper(:1) and pre_object='MULTI_COLUMN_DATASTORE'",
        &[format!("{idx}_preference").into()])
    };
    assert_eq!(preference()?, [1]);
    let q = db.table(&table.1);
    q.insert(values!["title"=>"Annual review","body"=>"Cattails grow in the wetland"])?;
    q.insert(values!["title"=>"Menu","body"=>"Pear tart"])?;
    assert_eq!(
        q.filter(col("title").full_text("wetland"))
            .pluck::<String>("title")?,
        ["Annual review"]
    );
    let unrelated = unique_name("fts");
    let other = Table::new(&db, |t| {
        t.id();
        t.string("title", 120);
        t.text("body");
        t.full_text(&["title", "body"]).name(&unrelated);
    })?;
    db.schema().drop_full_text(&table.1, &["body"])?;
    assert_eq!(preference()?, [1]);
    assert!(db.schema().has_index(&other.1, &format!("{unrelated}_1"))?);
    drop(table);
    assert_eq!(preference()?, [0]);
    assert_eq!(
        db.select::<i64>(
            "select count(*) from ctx_user_preferences where pre_name=upper(:1)",
            &[format!("{unrelated}_preference").into()]
        )?,
        [1]
    );
    db.schema().drop_full_text(&other.1, &["title", "body"])?;
    assert_eq!(
        db.select::<i64>(
            "select count(*) from ctx_user_preferences where pre_name=upper(:1)",
            &[format!("{unrelated}_preference").into()]
        )?,
        [0]
    );
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn lob_batches_are_atomic_in_and_out_of_transactions() -> Result<()> {
    let cfg = config()?;
    let db = cfg.connect()?;
    let table = Table::new(&db, |t| {
        t.integer("id");
        t.primary(&["id"]);
        t.text("notes").nullable();
        t.binary("data").nullable();
    })?;
    let q = || db.table(&table.1);
    let row = |id: i64, marker: u8| values!["id"=>id,"notes"=>"文🪴".repeat(1600),"data"=>vec![marker;5400]];
    let empty = values!["id"=>2,"notes"=>Value::Null,"data"=>Value::Null];
    assert_eq!(q().insert_many(&[row(1, 1), empty])?, 2);
    assert_eq!(
        q().find::<Row>(1)?.unwrap().get::<Vec<u8>>("data")?,
        vec![1; 5400]
    );
    assert_eq!(
        q().find::<Row>(2)?
            .unwrap()
            .get::<Option<Vec<u8>>>("data")?,
        None
    );
    assert!(
        q().insert_many(&[row(3, 3), row(1, 4)])
            .unwrap_err()
            .is_unique_constraint()
    );
    assert_eq!(cfg.connect()?.table(&table.1).count()?, 2);
    db.transaction(|conn| {
        q().insert(row(4, 4))?;
        assert!(
            q().insert_many(&[row(5, 5), row(1, 1)])
                .unwrap_err()
                .is_unique_constraint()
        );
        assert_eq!(conn.transaction_level(), 1);
        assert_eq!(q().order_by("id").pluck::<i64>("id")?, [1, 2, 4]);
        assert_eq!(
            q().upsert(&[row(1, 7), row(6, 8)], &["id"], &["notes", "data"])?,
            2
        );
        Ok(())
    })?;
    let check = cfg.connect()?;
    let q = check.table(&table.1);
    assert_eq!(q.count()?, 4);
    assert!(q.find::<Row>(1)?.unwrap().get::<Vec<u8>>("data")? == vec![7; 5400]);
    assert!(q.find::<Row>(6)?.unwrap().get::<Vec<u8>>("data")? == vec![8; 5400]);
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn failed_transactions_leave_the_session_reusable() -> Result<()> {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let cfg = config()?;
    let db = cfg.connect()?;
    let table = Table::new(&db, |t| {
        t.integer("n");
        t.unique(&["n"]).deferrable(true).initially_immediate(false);
    })?;
    let q = || db.table(&table.1);
    let failed = catch_unwind(AssertUnwindSafe(|| {
        db.transaction(|db| -> Result<()> {
            assert_eq!(db.transaction_level(), 1);
            q().insert(values!["n"=>1])?;
            panic!("caller panicked");
        })
    }));
    assert!(failed.is_err());
    assert_eq!(db.transaction_level(), 0);
    assert_eq!(q().count()?, 0);
    let failed = db
        .transaction(|_| {
            q().insert(values!["n"=>2])?;
            q().insert(values!["n"=>2])
        })
        .unwrap_err();
    assert!(matches!(failed.code(), Some(2091 | 1)), "{failed}");
    q().insert(values!["n"=>3])?;
    assert_eq!(cfg.connect()?.table(&table.1).pluck::<i64>("n")?, [3]);
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn session_changes_are_local_and_presence_checks_restore_original_settings() -> Result<()> {
    let mut cfg = config()?;
    cfg.session.push(("NLS_SORT".into(), "BINARY_AI".into()));
    cfg.session.push(("NLS_COMP".into(), "LINGUISTIC".into()));
    let mut db = cfg.connect()?;
    let settings = |conn: &Connection| {
        conn.select::<(String,String)>(
        "select parameter,value from nls_session_parameters where parameter in ('NLS_SORT','NLS_COMP') order by parameter", &[])
    };
    let original = settings(&db)?;
    assert_eq!(original[1].1, "BINARY_AI");
    assert_eq!(db.table("dual").presence_count("dummy", "x")?, 1);
    assert_eq!(settings(&db)?, original);
    assert!(
        db.table(&unique_name("missing"))
            .presence_count("value", "x")
            .is_err()
    );
    assert_eq!(settings(&db)?, original);
    assert!(!db.server_version()?.is_empty());
    assert!(db.thread_count()?.is_none_or(|n| n > 0));
    db.set_schema(&cfg.username)?;
    db.set_schema_prefix(&cfg.username);
    assert_eq!(db.schema_name(), cfg.username);
    let table = Table::new(&db, |t| {
        t.id();
        t.string("code", 10);
    })?;
    let q = db.table(&table.1);
    q.insert(values!["code"=>"first"])?;
    assert_eq!(q.value::<String>("code")?.as_deref(), Some("first"));
    drop(table);
    db.set_schema_prefix("");
    assert_eq!(db.schema_name(), cfg.username);
    Ok(())
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn application_models_refresh_defaults_and_rollback_failed_decoding() -> Result<()> {
    use laravel_oracle::{FromRow, Model};
    struct File {
        id: i64,
        name: String,
        content: Vec<u8>,
        revision: i64,
    }
    impl Model for File {
        const TABLE: &'static str = "files";
    }
    impl FromRow for File {
        fn from_row(row: Row) -> Result<Self> {
            Ok(Self {
                id: row.get("id")?,
                name: row.get("name")?,
                content: row.get("content")?,
                revision: row.get("revision")?,
            })
        }
    }
    let mut cfg = config()?;
    cfg.prefix = format!("doc{}_", std::process::id());
    let db = cfg.connect()?;
    db.schema().create(File::TABLE, |t| {
        t.id();
        t.string("name", 40).nullable();
        t.binary("content");
        t.integer("revision").default_value(1);
    })?;
    let _guard = Table(&db, File::TABLE.into());
    let bytes = vec![12u8; 150_000];
    let file = File::create(&db, values!["name"=>"first","content"=>bytes.clone()])?;
    assert_eq!(file.revision, 1);
    assert!(file.content == bytes);
    assert!(File::create(&db, values!["content"=>vec![1u8]]).is_err());
    assert_eq!(File::query(&db).count()?, 1);
    assert!(
        File::update(
            &db,
            file.id,
            values!["name"=>Value::Null,"content"=>vec![50u8]]
        )
        .is_err()
    );
    let file = File::find(&cfg.connect()?, file.id)?.unwrap();
    assert!(file.content == bytes);
    assert_eq!(file.name, "first");
    let updated =
        File::update(&db, file.id, values!["content"=>vec![42u8],"revision"=>2])?.unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.content, [42]);
    assert!(File::delete(&db, file.id)?);
    assert!(!File::delete(&db, file.id)?);
    assert!(File::update(&db, file.id, values!["name"=>"missing"])?.is_none());
    assert!(File::delete(&db, Value::Null).is_err());
    Ok(())
}

#[test]
#[ignore = "requires an Oracle login with CREATE SESSION"]
fn forward_join_dependencies_execute_in_sql_order() -> Result<()> {
    use laravel_oracle::query::Join::Inner;
    let db = config()?.connect()?;
    let link = |left: &str, right: &str| {
        col(format!("{left}.dummy")).eq_column(col(format!("{right}.dummy")))
    };
    let base = db.table("dual as d").select(["d.dummy"]);
    let derived = db.table("dual").filter(col("dummy").eq("X"));
    let ordered = base
        .clone()
        .join(Inner, "dual s1", link("s1", "d"))
        .join(Inner, "dual o1", link("o1", "s1"))
        .join(Inner, "dual s2", link("s2", "o1"))
        .join(Inner, "dual o2", link("o2", "s2"))
        .join_sub(Inner, derived.clone(), "ds", link("ds", "d"))
        .join(Inner, "dual o3", link("o3", "ds") & col("o3.dummy").ne("Z"));
    let reversed = base
        .join(Inner, "dual o3", link("o3", "ds") & col("o3.dummy").ne("Z"))
        .join(Inner, "dual o2", link("o2", "s2"))
        .join(Inner, "dual s2", link("s2", "o1"))
        .join(Inner, "dual o1", link("o1", "s1"))
        .join_sub(Inner, derived, "ds", link("ds", "d"))
        .join(Inner, "dual s1", link("s1", "d"));
    for query in [ordered, reversed] {
        assert_eq!(query.get::<String>()?, ["X"]);
        assert_eq!(query.count()?, 1);
    }
    Ok(())
}

#[path = "oracle/cross_schema.rs"]
mod cross_schema;

#[test]
#[ignore = "requires a disposable Oracle schema with trigger privileges"]
fn schema_and_table_prefixes_apply_to_generated_triggers_and_sequences() -> Result<()> {
    let mut cfg = config()?;
    cfg.server_version = Version::V11g;
    cfg.prefix = "my_".into();
    cfg.prefix_schema = cfg.username.clone();
    let db = cfg.connect()?;
    let table = Table::new(&db, |t| {
        t.id();
        t.string("label", 10);
    })?;
    let sequence = db.sequence(&format!("{}_id_seq", table.1));
    let trigger = format!("my_{}_id_trg", table.1);
    let status = db.select::<String>(
        "select status from user_triggers where trigger_name = upper(:1)",
        &[trigger.into()],
    )?;
    assert_eq!(status, ["ENABLED"]);
    assert!(sequence.exists()?);
    assert_eq!(
        db.table(&table.1)
            .insert_get_id(values!["label"=>"first"])?,
        1
    );
    assert_eq!(sequence.current_value()?, 1);
    drop(table);
    assert!(!sequence.exists()?);
    Ok(())
}

#[path = "oracle/read_only.rs"]
mod read_only;

#[test]
#[ignore = "requires a disposable Oracle schema"]
fn identity_steps_current_defaults_and_empty_inserts() -> Result<()> {
    use laravel_oracle::schema::Identity;
    let db = config()?.connect()?;
    for mode in [Identity::Always, Identity::ByDefault, Identity::OnNull] {
        let table = Table::new(&db, |t| {
            t.integer("id")
                .auto_increment()
                .generated_as(mode)
                .starting_value(100)
                .increment_by(10)
                .nocache();
            t.column("run_date", Type::Date).use_current();
            t.column("observed_at", Type::DateTime).use_current();
            t.column("run_year", Type::Year).use_current();
            t.timestamps();
        })?;
        let schema = db.schema();
        assert!(!db.sequence(&format!("{}_id_seq", table.1)).exists()?);
        assert!(schema.column(&table.1, "id")?.auto_increment);
        let query = db.table(&table.1);
        assert_eq!(query.insert_get_id(values![])?, 100);
        assert_eq!(query.insert_get_id(values![])?, 110);
        schema.table(&table.1, |t| {
            t.column("added_at", Type::TimestampTz(Some(6)))
                .use_current();
        })?;
        for (name, expression) in [
            ("run_date", "CURRENT_DATE"),
            ("observed_at", "CURRENT_TIMESTAMP"),
            ("run_year", "EXTRACT(YEAR FROM CURRENT_DATE)"),
            ("added_at", "CURRENT_TIMESTAMP"),
        ] {
            let column = schema.column(&table.1, name)?;
            assert!(
                column
                    .default
                    .as_deref()
                    .unwrap()
                    .to_ascii_uppercase()
                    .contains(expression),
                "{column:?}"
            );
            assert_eq!(query.clone().filter(col(name).is_null()).count()?, 0);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires a disposable Oracle schema with CREATE PROCEDURE"]
fn plsql_text_outputs_support_large_out_and_in_out_buffers() -> Result<()> {
    use laravel_oracle::{Output, Procedure};
    let db = config()?.connect()?;
    let routine = unique_name("large_text");
    db.execute(
        &format!(
            "create procedure {routine}(
        message in out varchar2, payload out varchar2, missing out varchar2
    ) as begin
        payload := rpad('X', 20000, 'Y');
        message := message || payload;
        missing := null;
    end;"
        ),
        &[],
    )?;
    let result = db.call(
        &Procedure::new(&routine)
            .in_out("message", "start-", Output::Text(24_000))
            .out("payload", Output::Text(20_000))
            .out("missing", Output::Text(80)),
    );
    db.execute(&format!("drop procedure {routine}"), &[])?;
    let row = result?;
    let expected = format!("X{}", "Y".repeat(19_999));
    let payload = row.get::<String>("payload")?;
    let message = row.get::<String>("message")?;
    assert_eq!(payload.len(), 20_000);
    assert_eq!(message.len(), 20_006);
    assert!(payload == expected);
    assert!(message == format!("start-{expected}"));
    assert_eq!(row.get::<Option<String>>("missing")?, None);
    Ok(())
}

#[test]
#[ignore = "requires Oracle Spatial"]
fn spatial_registration_survives_later_index_and_failed_drop() -> Result<()> {
    let db = config()?.connect()?;
    let schema = db.schema();
    let table = Table::new(&db, |t| {
        t.id();
        t.geography("location").nullable();
        t.geometry("point", 0).nullable();
    })?;
    let name = table.1.to_uppercase();
    let metadata = || {
        db.select::<(String,Option<u32>)>(
        "select column_name,srid from mdsys.user_sdo_geom_metadata where table_name=:1 order by column_name",
        &[name.clone().into()])
    };
    let expected = [("LOCATION".into(), Some(4326)), ("POINT".into(), None)];
    assert_eq!(metadata()?, expected);
    let idx = unique_name("spatial");
    schema.table(&table.1, |t| {
        t.spatial_index("location").name(&idx);
    })?;
    schema.drop_index(&idx)?;
    assert!(
        schema
            .drop_columns(&table.1, &["point", "missing"])
            .is_err()
    );
    assert_eq!(metadata()?, expected);
    schema.drop_columns(&table.1, &["point"])?;
    assert_eq!(metadata()?, &expected[..1]);
    drop(table);
    assert!(metadata()?.is_empty());
    Ok(())
}

#[test]
#[ignore = "requires Oracle 23ai or newer"]
fn vector_index_and_cosine_similarity() -> Result<()> {
    let cfg = config()?;
    if cfg.server_version < Version::V23ai {
        return Ok(());
    }
    let db = cfg.connect()?;
    let idx = unique_name("vec");
    let table = Table::new(&db, |t| {
        t.id();
        t.vector("embedding", Some(3));
        t.json("metadata").nullable();
        t.vector_index("embedding").name(&idx);
    })?;
    for value in ["[1,0,0]", "[0,1,0]"] {
        db.execute(
            &format!("insert into {} (embedding) values (to_vector(:1))", table.1),
            &[value.into()],
        )?;
    }
    let v = &[1., 0., 0.];
    let docs = db.table(&table.1);
    let rows = docs.clone().order_by("id").get::<Row>()?;
    assert_eq!(rows.len(), 2);
    let embedding = rows[0].get::<String>("embedding")?;
    let values: Vec<f64> = embedding
        .trim_matches(['[', ']'])
        .split(',')
        .map(|s| s.trim().parse().unwrap())
        .collect();
    assert_eq!(values, v);
    assert_eq!(
        docs.find::<Row>(1)?.unwrap().get::<String>("embedding")?,
        embedding
    );
    let alias = db
        .table(&format!("{} as d", table.1))
        .select(["d.embedding as features"])
        .find::<Row>(1)?
        .unwrap();
    assert_eq!(alias.get::<String>("features")?, embedding);
    let mixed = docs
        .select(["embedding"])
        .add_json("metadata")
        .find::<Row>(1)?
        .unwrap();
    assert_eq!(mixed.get::<String>("embedding")?, embedding);
    assert_eq!(mixed.get::<Option<String>>("metadata")?, None);
    let hits = db
        .table(&table.1)
        .select(["id"])
        .select_vector_distance("embedding", v, "distance")
        .where_vector_similar_to("embedding", v, 0.9)
        .get::<(i64, f64)>()?;
    assert_eq!(hits, [(1, 0.)]);
    db.schema().drop_index(&idx)
}

#[test]
#[ignore = "requires Oracle test credentials"]
fn blob_streams_round_trip_through_returning_and_nullable_batches() -> Result<()> {
    use laravel_oracle::BlobStream;
    use std::io::{Read, Seek};
    let mut cfg = config()?;
    cfg.blob_as_stream = true;
    let db = cfg.connect()?;
    let table = Table::new(&db, |t| {
        t.id();
        t.binary("payload").nullable();
    })?;
    let q = db.table(&table.1);
    let bytes = [0, 255, 42, 0].repeat(300_000);
    let stream = BlobStream::new(bytes.as_slice())?;
    let id = q.insert_get_id(values!["payload"=>stream.clone()])?;
    let mut rows = [
        values!["id"=>id+1,"payload"=>Value::Null],
        values!["id"=>id+2,"payload"=>stream.clone()],
    ];
    q.insert_many(&rows)?;
    rows[0][1].1 = BlobStream::new(&b"abc"[..])?.into();
    rows[1][1].1 = Value::Null;
    q.upsert(&rows, &["id"], &["payload"])?;
    let mut data = q.order_by("id").pluck::<Option<BlobStream>>("payload")?;
    assert!(data.pop().unwrap().is_none());
    let mut short = Vec::new();
    data.pop()
        .unwrap()
        .unwrap()
        .read_to_end(&mut short)
        .unwrap();
    assert_eq!(short, b"abc");
    let mut blob = data.pop().unwrap().unwrap();
    let mut result = Vec::new();
    blob.read_to_end(&mut result).unwrap();
    assert!(result == bytes);
    blob.rewind().unwrap();
    let mut prefix = [0; 4];
    blob.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, &bytes[..4]);
    Ok(())
}
