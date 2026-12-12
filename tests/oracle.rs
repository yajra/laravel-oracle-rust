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
        schema.columns(&jobs.1)?[1].get::<String>("comment")?,
        "team's name"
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
