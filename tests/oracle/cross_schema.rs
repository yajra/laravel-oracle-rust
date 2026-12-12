//! Use the second disposable CI login as the object owner. Grant access only to new fixtures.
use super::{Table, config, unique_name};
use laravel_oracle::{Connection, Result, schema::SequenceOptions, values};

fn connections() -> Result<(Connection, Connection)> {
    let mut settings = config()?;
    let user = settings.connect()?;
    settings.username = std::env::var("OCI8_RESET_USER").expect("a second disposable user");
    settings.password = std::env::var("OCI8_RESET_PASSWORD").expect("a second password");
    let owner = settings.connect()?;
    for db in [&owner, &user] {
        let login = db.select::<String>("select user from dual", &[])?;
        assert!(login[0].eq_ignore_ascii_case(&db.config().username));
        assert!(login[0].eq_ignore_ascii_case(db.schema_name()));
    }
    assert!(!owner.schema_name().eq_ignore_ascii_case(user.schema_name()));
    Ok((owner, user))
}

#[test]
#[ignore = "requires two disposable Oracle schemas"]
fn qualified_and_prefixed_sequences_have_session_local_current_values() -> Result<()> {
    let (owner, mut user) = connections()?;
    let name = unique_name("shared_seq");
    let sequence = owner.sequence(&name);
    sequence.create(SequenceOptions::default())?;
    let grant = format!(
        "grant select on {} to {}",
        owner.config().table_name(&name)?,
        user.config().table_name(user.schema_name())?
    );
    owner.execute(&grant, &[])?;
    let qualified = format!("{}.{name}", owner.schema_name());
    let shared = user.sequence(&qualified);
    assert!(shared.exists()?);
    assert_eq!(shared.current_value()?, 0);
    assert_eq!(shared.next_value()?, 1);
    assert_eq!(shared.current_value()?, 1);
    assert_eq!(sequence.current_value()?, 0);
    assert_eq!(sequence.next_value()?, 2);
    user.set_schema_prefix(owner.schema_name());
    let prefixed = user.sequence(&name);
    assert_eq!(prefixed.current_value()?, 1);
    assert_eq!(prefixed.next_value()?, 3);
    sequence.drop_if_exists()?;
    assert!(!prefixed.exists()?);
    Ok(())
}

#[test]
#[ignore = "requires two disposable Oracle schemas"]
fn foreign_keys_and_indexes_preserve_owner_and_composite_column_order() -> Result<()> {
    let (owner, user) = connections()?;
    let index = unique_name("shared_idx");
    let parent = Table::new(&owner, |t| {
        t.integer("tenant_id");
        t.integer("id");
        t.primary(&["tenant_id", "id"]).name(&index);
    })?;
    let qualified = format!("{}.{}", owner.schema_name(), parent.1);
    let table = owner.config().table_name(&parent.1)?;
    let grantee = user.config().table_name(user.schema_name())?;
    owner.execute(&format!("grant references on {table} to {grantee}"), &[])?;
    let child = Table::new(&user, |t| {
        t.integer("parent_tenant");
        t.integer("parent_id");
        t.index(&["parent_id"]).name(&index);
        t.foreign(
            &["parent_tenant", "parent_id"],
            &qualified,
            &["tenant_id", "id"],
        )
        .name("child_parent_fk");
    })?;
    let keys = user.schema().foreign_keys(&child.1)?;
    assert_eq!(keys.len(), 1);
    let key = &keys[0];
    assert_eq!(key.name, "child_parent_fk");
    assert_eq!(key.columns, ["parent_tenant", "parent_id"]);
    assert_eq!(key.foreign_schema, owner.schema_name().to_lowercase());
    assert_eq!(key.foreign_table, parent.1);
    assert_eq!(key.foreign_columns, ["tenant_id", "id"]);

    owner
        .table(&parent.1)
        .insert(values!["tenant_id" => 7, "id" => 42])?;
    user.table(&child.1)
        .insert(values!["parent_tenant" => 7, "parent_id" => 42])?;
    let reversed = user
        .table(&child.1)
        .insert(values!["parent_tenant" => 42, "parent_id" => 7]);
    assert_eq!(reversed.unwrap_err().code(), Some(2291));

    owner.execute(&format!("grant select on {table} to {grantee}"), &[])?;
    let indexes = user.schema().indexes(&qualified)?;
    assert_eq!(indexes.len(), 1);
    assert!(indexes[0].primary && indexes[0].unique, "{indexes:?}");
    assert_eq!(indexes[0].columns, ["tenant_id", "id"]);
    assert!(user.schema().has_index(&qualified, &indexes[0].name)?);
    assert_eq!(indexes, owner.schema().indexes(&parent.1)?);
    let local = user.schema().indexes(&child.1)?;
    assert_eq!(local.len(), 1);
    assert_eq!(local[0].name, index);
    assert!(!local[0].primary);
    assert_eq!(local[0].columns, ["parent_id"]);
    Ok(())
}
