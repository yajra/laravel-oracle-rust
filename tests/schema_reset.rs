#![cfg(feature = "oci")]
//! This target requires its own empty, disposable login. Never run against an existing schema.
use laravel_oracle::{
    Error, OracleConfig, Result, col,
    schema::{OnDelete, SequenceOptions},
    values,
};

#[test]
#[ignore = "requires a second empty disposable user in OCI8_RESET_USER/OCI8_RESET_PASSWORD"]
fn schema_wide_foreign_keys_and_removal() -> Result<()> {
    assert_eq!(std::env::var("OCI8_TEST").as_deref(), Ok("1"));
    let mut config = OracleConfig::from_env()?;
    let user = std::env::var("OCI8_RESET_USER").expect("set a separate empty schema for this test");
    assert!(!user.is_empty() && !user.eq_ignore_ascii_case(&config.username));
    config.username = user;
    config.password = std::env::var("OCI8_RESET_PASSWORD").unwrap();
    let db = config.connect()?;
    let actual = db.select::<String>("select user from dual", &[])?.remove(0);
    assert!(actual.eq_ignore_ascii_case(&config.username));
    assert_eq!(
        db.select::<i64>("select count(*) from user_objects", &[])?,
        [0],
        "refusing to reset a non-empty schema"
    );
    let schema = db.schema();
    schema.create("parents", |t| {
        t.integer("id");
        t.primary(&["id"]);
    })?;
    schema.create("children", |t| {
        t.integer("id");
        t.integer("parent_id");
    })?;
    schema.table("children", |t| {
        t.foreign(&["parent_id"], "parents", &["id"])
            .on_delete(OnDelete::Cascade);
        t.index(&["parent_id"]);
        t.string("label", 30).nullable().comment("nickname");
    })?;
    assert_eq!(
        schema.column("children", "label")?.comment.as_deref(),
        Some("nickname")
    );
    let fk = || -> Result<_> { Ok(schema.foreign_keys("children")?.remove(0)) };
    let key = fk()?;
    assert_eq!(key.columns, ["parent_id"]);
    assert_eq!(key.foreign_columns, ["id"]);
    assert_eq!(key.foreign_table, "parents");
    assert_eq!(key.on_delete, "CASCADE");
    assert!(key.enabled);
    let add_invalid = || {
        db.table("children")
            .insert(values!["id"=>2,"parent_id"=>999])
    };
    assert_eq!(add_invalid().unwrap_err().code(), Some(2291));
    let failed: Result<()> = schema.without_foreign_key_constraints(|| {
        assert!(!fk()?.enabled);
        add_invalid()?;
        db.table("children")
            .filter(col("parent_id").eq(999))
            .delete()?;
        Err(Error::Invalid("abort".into()))
    });
    assert!(matches!(failed, Err(Error::Invalid(_))));
    assert!(fk()?.enabled);
    assert_eq!(add_invalid().unwrap_err().code(), Some(2291));
    schema.disable_foreign_key_constraints()?;
    schema.without_foreign_key_constraints(|| Ok(()))?;
    assert!(!fk()?.enabled);
    schema.enable_foreign_key_constraints()?;
    assert!(fk()?.enabled);
    db.table("parents").insert(values!["id"=>7])?;
    db.table("children")
        .insert(values!["id"=>1,"parent_id"=>7])?;
    db.table("parents").truncate(true)?;
    assert_eq!(db.table("children").count()?, 0);
    db.execute("create view child_view as select id from children", &[])?;
    db.execute("create type test_label as object (label varchar2(10))", &[])?;
    db.execute("create type labels as table of varchar2(25)", &[])?;
    db.sequence("ids").create(SequenceOptions::default())?;
    assert!(schema.has_view("child_view")?);
    assert_eq!(schema.views(None)?.len(), 1);
    assert_eq!(schema.types(None)?.len(), 2);
    assert_eq!(schema.tables(None)?.len(), 2);
    db.transaction(|_| {
        assert!(schema.drop_all_tables().is_err());
        Ok(())
    })?;
    assert_eq!(schema.tables(None)?.len(), 2);
    schema.drop_all_views()?;
    schema.drop_all_types()?;
    schema.drop_all_tables()?;
    assert_eq!(
        db.select::<i64>("select count(*) from user_objects", &[])?,
        [0]
    );
    Ok(())
}
