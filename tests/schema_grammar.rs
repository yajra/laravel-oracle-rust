//! Oracle-specific migration cases from Oci8SchemaGrammarTest and UseCurrentTest.
use laravel_oracle::{
    OracleConfig, Result, Version,
    schema::{Blueprint, Identity, OnDelete, Type},
};

fn config(server_version: Version) -> OracleConfig {
    OracleConfig {
        server_version,
        ..Default::default()
    }
}

#[test]
fn column_types_have_oracle_storage_and_precision() -> Result<()> {
    let db = config(Version::V19c);
    for (kind, expected) in [
        (Type::BigInteger, "number(19,0)"),
        (Type::Integer, "number(10,0)"),
        (Type::MediumInteger, "number(7,0)"),
        (Type::SmallInteger, "number(5,0)"),
        (Type::TinyInteger, "number(3,0)"),
        (Type::Year, "number(10,0)"),
        (Type::Decimal(5, 2), "number(5, 2)"),
        (Type::Float(5), "float(5)"),
        (Type::Float(126), "float(126)"),
        (Type::Boolean, "char(1)"),
        (Type::Char(255), "char(255)"),
        (Type::String(100), "varchar2(100)"),
        (Type::Nvarchar2(100), "nvarchar2(100)"),
        (Type::Text, "clob"),
        (Type::Binary, "blob"),
        (Type::Date, "date"),
        (Type::DateTime, "date"),
        (Type::Time, "date"),
        (Type::Timestamp(None), "timestamp"),
        (Type::Timestamp(Some(0)), "timestamp(0)"),
        (Type::Timestamp(Some(6)), "timestamp(6)"),
        (Type::TimestampTz(Some(3)), "timestamp(3) with time zone"),
        (Type::TimestampTz(Some(9)), "timestamp(9) with time zone"),
        (Type::Uuid, "char(36)"),
        (Type::Ulid, "char(26)"),
        (Type::IpAddress, "varchar(45)"),
        (Type::MacAddress, "varchar(17)"),
        (Type::Raw("binary_float".into()), "binary_float"),
    ] {
        let mut t = Blueprint::new("users");
        t.column("foo", kind);
        assert_eq!(
            t.alter_sql(&db)?,
            [format!(
                r#"alter table "USERS" add ( "FOO" {expected} not null )"#
            )]
        );
    }
    Ok(())
}

#[test]
fn invalid_sizes_and_precision_fail_before_ddl() {
    for kind in [
        Type::String(0),
        Type::Nvarchar2(0),
        Type::Char(0),
        Type::Decimal(0, 0),
        Type::Decimal(39, 0),
        Type::Float(0),
        Type::Float(127),
        Type::Timestamp(Some(10)),
        Type::TimestampTz(Some(10)),
        Type::Enum(vec![]),
        Type::Raw(String::new()),
    ] {
        let mut t = Blueprint::new("users");
        t.column("foo", kind);
        assert!(t.to_sql(&config(Version::V19c)).is_err());
    }
}

#[test]
fn current_defaults_distinguish_calendar_dates_from_timestamps() -> Result<()> {
    for (kind, expected) in [
        (
            Type::Year,
            "number(10,0) default EXTRACT(YEAR FROM CURRENT_DATE)",
        ),
        (Type::Date, "date default CURRENT_DATE"),
        (Type::DateTime, "date default CURRENT_TIMESTAMP"),
        (
            Type::Timestamp(Some(0)),
            "timestamp(0) default CURRENT_TIMESTAMP",
        ),
        (
            Type::TimestampTz(Some(0)),
            "timestamp(0) with time zone default CURRENT_TIMESTAMP",
        ),
    ] {
        let mut t = Blueprint::new("users");
        t.column("foo", kind).use_current();
        assert_eq!(
            t.alter_sql(&config(Version::V11g))?,
            [format!(
                r#"alter table "USERS" add ( "FOO" {expected} not null )"#
            )]
        );
    }
    Ok(())
}

#[test]
fn timestamps_are_nullable_with_zero_fractional_seconds() -> Result<()> {
    let mut t = Blueprint::new("events");
    t.timestamps();
    assert_eq!(
        t.to_sql(&config(Version::V19c))?,
        [
            r#"create table "EVENTS" ( "CREATED_AT" timestamp(0) null, "UPDATED_AT" timestamp(0) null )"#
        ]
    );
    Ok(())
}

#[test]
fn identifiers_enum_literals_and_comments_are_escaped_separately() -> Result<()> {
    let mut t = Blueprint::new("order");
    t.column(
        "role",
        Type::Enum(vec!["manager's".into(), "'quoted'".into()]),
    )
    .default_value("manager's");
    t.string("display name", 20)
        .nullable()
        .comment("manager's name");
    t.comment("people's roles");
    assert_eq!(
        t.to_sql(&config(Version::V19c))?,
        [
            r#"create table "ORDER" ( "ROLE" varchar2(255) default 'manager''s' not null check ("ROLE" in ('manager''s', '''quoted''')), "DISPLAY NAME" varchar2(20) null )"#,
            r#"comment on column "ORDER"."DISPLAY NAME" is 'manager''s name'"#,
            r#"comment on table "ORDER" is 'people''s roles'"#
        ]
    );
    Ok(())
}

#[test]
fn visibility_collation_and_virtual_columns_obey_version_gates() -> Result<()> {
    let mut visible = Blueprint::new("events");
    visible.string("name", 32).visible();
    assert_eq!(
        visible.alter_sql(&config(Version::V11g))?,
        [r#"alter table "EVENTS" add ( "NAME" varchar2(32) not null )"#]
    );
    let mut t = Blueprint::new("events");
    t.string("name", 32).invisible();
    assert!(t.to_sql(&config(Version::V11g)).is_err());
    assert!(t.alter_sql(&config(Version::V12c))?[0].contains("varchar2(32) invisible not null"));
    t.string("group", 20).collate("binary_ci");
    assert!(t.alter_sql(&config(Version::V12c)).is_err());
    t.integer("total").virtual_as("amount * quantity");
    let sql = t.to_sql(&config(Version::V12cR2))?;
    assert!(sql[0].contains(r#""GROUP" varchar2(20) collate "BINARY_CI""#));
    assert!(sql[0].contains("generated always as (amount * quantity) virtual"));
    Ok(())
}

#[test]
fn generated_key_names_are_shortened_and_explicit_names_are_preserved() -> Result<()> {
    let mut db = config(Version::V19c);
    assert_eq!(
        db.index_name("users", &["reset_password_secret_code".into()], "pk")?,
        "user_rese_passwor_secre_cod_pk"
    );
    db.prefix = "app_".into();
    assert_eq!(
        db.index_name("staff-list", &["display name".into()], "uk")?,
        "app_staff_list_display_name_uk"
    );
    let mut t = Blueprint::new("users");
    t.index(&["email"]).online();
    t.unique(&["role"])
        .name("group")
        .online()
        .deferrable(true)
        .initially_immediate(false);
    assert_eq!(
        t.alter_sql(&db)?,
        [
            r#"create index "APP_USERS_EMAIL_INDEX" on "APP_USERS" ( "EMAIL" ) online"#,
            r#"alter table "APP_USERS" add constraint "GROUP" unique ( "ROLE" ) deferrable initially deferred using index (create index "GROUP" on "APP_USERS" ( "ROLE" ) online)"#,
        ]
    );
    Ok(())
}

#[test]
fn composite_foreign_key_uses_explicit_owner_and_preserves_column_order() -> Result<()> {
    let db = OracleConfig {
        prefix_schema: "sales".into(),
        prefix: "p_".into(),
        ..Default::default()
    };
    let mut t = Blueprint::new("children");
    t.foreign(
        &["parent_tenant", "parent_id"],
        "hr.parents",
        &["tenant", "id"],
    )
    .name("order")
    .on_delete(OnDelete::SetNull)
    .deferrable(true)
    .initially_immediate(false)
    .not_valid();
    assert_eq!(
        t.alter_sql(&db)?,
        [
            r#"alter table "SALES"."P_CHILDREN" add ( constraint "ORDER" foreign key ( "PARENT_TENANT", "PARENT_ID" ) references "HR"."P_PARENTS" ( "TENANT", "ID" ) on delete set null deferrable initially deferred enable novalidate )"#
        ]
    );
    let mut bad = Blueprint::new("children");
    bad.foreign(&["parent_tenant", "parent_id"], "parents", &["id"]);
    assert!(bad.alter_sql(&db).is_err());
    Ok(())
}

#[test]
fn identity_modes_never_emit_a_legacy_sequence_or_trigger() -> Result<()> {
    for (mode, clause) in [
        (Identity::Always, "always"),
        (Identity::ByDefault, "by default"),
        (Identity::OnNull, "by default on null"),
    ] {
        let mut t = Blueprint::new("users");
        t.integer("id")
            .auto_increment()
            .generated_as(mode)
            .starting_value(100);
        assert!(t.to_sql(&config(Version::V11g)).is_err());
        let ddl = t.to_sql(&config(Version::V12c))?;
        assert_eq!(ddl.len(), 1);
        assert!(ddl[0].contains(&format!("generated {clause} as identity (start with 100)")));
    }
    let mut t = Blueprint::new("users");
    t.id().auto_increment();
    assert_eq!(t.to_sql(&config(Version::V12c))?.len(), 1);
    assert_eq!(t.to_sql(&config(Version::V11g))?.len(), 3);
    Ok(())
}

#[test]
fn drop_if_exists_escapes_legacy_dynamic_sql_and_uses_native_ddl_on_23ai() -> Result<()> {
    let db = config(Version::V21c);
    let sql = db.drop_if_exists_sql("staff's")?;
    assert!(sql.contains(r#"execute immediate 'drop table "STAFF''S"'"#));
    assert!(sql.contains("sqlcode not in (-942, -972)"));
    assert_eq!(
        config(Version::V23ai).drop_if_exists_sql("users")?,
        r#"drop table if exists "USERS""#
    );
    Ok(())
}

#[test]
fn identity_options_and_legacy_sequences_share_the_configured_increment() -> Result<()> {
    let mut t = Blueprint::new("orders");
    t.id().increment_by(10).starting_value(100).nocache();
    let modern = t.to_sql(&config(Version::V12c))?;
    assert_eq!(modern.len(), 1);
    assert!(modern[0].contains(
        "generated by default on null as identity (increment by 10 start with 100 nocache)"
    ));
    let legacy = t.to_sql(&config(Version::V11g))?;
    assert_eq!(
        legacy[1],
        r#"create sequence "ORDERS_ID_SEQ" minvalue 1 start with 100 increment by 10 nocache"#
    );
    assert!(legacy[2].contains(r#""ORDERS_ID_SEQ".nextval"#));
    for version in [Version::V11g, Version::V12c] {
        let mut invalid = Blueprint::new("orders");
        invalid.id().increment_by(0);
        assert!(invalid.to_sql(&config(version)).is_err());
        let mut plain = Blueprint::new("orders");
        plain.integer("amount").increment_by(2);
        assert!(plain.to_sql(&config(version)).is_err());
    }
    Ok(())
}

#[test]
fn spatial_metadata_and_indexes_use_the_writer_schema_and_qualified_view() -> Result<()> {
    let mut db = config(Version::V11g);
    db.prefix = "p_".into();
    let mut places = Blueprint::new("places");
    places.geography("location");
    places.spatial_index("location").name("geo_idx");
    let sql = places.to_sql(&db)?;
    assert_eq!(sql.len(), 2);
    assert!(sql[0].contains("mdsys.sdo_geometry"));
    assert!(sql[1].contains("sys_context('USERENV','CURRENT_SCHEMA') = user"));
    assert!(sql[1].contains("delete from mdsys.user_sdo_geom_metadata where table_name = 'P_PLACES' and column_name = 'LOCATION'"));
    assert!(sql[1].contains("srid = 4326"));
    assert!(sql[1].contains("indextype is mdsys.spatial_index'"));
    db.server_version = Version::V12cR2;
    let mut later = Blueprint::new("other.places");
    later.spatial_index("location");
    let sql = later.alter_sql(&db)?;
    assert!(sql[0].contains("if 'OTHER' = user"));
    assert!(sql[0].contains("raise_application_error"));
    assert!(sql[0].contains("where not exists (select 1 from mdsys.user_sdo_geom_metadata"));
    assert!(sql[0].contains("mdsys.spatial_index_v2"));
    assert!(!sql[0].contains("delete from"));
    Ok(())
}

#[test]
fn vector_ddl_requires_23ai() -> Result<()> {
    let mut docs = Blueprint::new("docs");
    docs.vector("embedding", Some(3));
    docs.vector("flexible", None);
    let mut index = Blueprint::new("docs");
    index.vector_index("embedding").name("v_idx");
    assert!(docs.to_sql(&config(Version::V21c)).is_err());
    assert!(index.alter_sql(&config(Version::V21c)).is_err());
    let db = config(Version::V23ai);
    let sql = docs.to_sql(&db)?;
    assert!(sql[0].contains("vector(3)"));
    assert!(sql[0].contains("\"FLEXIBLE\" vector "));
    assert_eq!(
        index.alter_sql(&db)?,
        [
            r#"create vector index "V_IDX" on "DOCS" ( "EMBEDDING" ) organization neighbor partitions distance cosine"#
        ]
    );
    Ok(())
}

#[test]
fn text_preference_names_and_foreign_keys_match_php() -> Result<()> {
    for action in [OnDelete::Restrict, OnDelete::NoAction] {
        let mut b = Blueprint::new("articles");
        b.integer("user_id");
        b.foreign(&["user_id"], "users", &["id"]).on_delete(action);
        b.full_text(&["subject", "body"])
            .name("article_subject_body_ft");
        let sql = b.to_sql(&config(Version::V11g))?;
        assert!(!sql[0].contains("on delete"));
        assert!(
            sql[1..]
                .iter()
                .all(|s| s.contains("article_su_b7f3fa50_preference"))
        );
    }
    Ok(())
}
