use laravel_oracle::{
    OracleConfig, Result, Statement, Value, col,
    query::{DatePart, Join, Op, RegexMode},
};

fn fixture(key: &str) -> (&'static str, &'static str) {
    let line = include_str!("reference.tsv")
        .lines()
        .find(|line| line.split_once('\t').unwrap().0 == key)
        .unwrap_or_else(|| panic!("missing PHP fixture {key}"));
    line.split_once('\t').unwrap().1.split_once('\t').unwrap()
}

fn check(key: &str, stmt: Statement) {
    let (expected_sql, expected_bindings) = fixture(key);
    assert_eq!(stmt.sql, expected_sql, "{key}");
    let bindings = stmt
        .bindings
        .into_iter()
        .map(|v| match v {
            Value::Text(s) => format!("{s:?}"),
            Value::Integer(n) => n.to_string(),
            Value::Null => "null".into(),
            other => panic!("unexpected binding {other:?}"),
        })
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(format!("[{bindings}]"), expected_bindings, "{key}");
}

const VERSIONS: [&str; 6] = ["11g", "12c", "12cR2", "19c", "21c", "23ai"];

#[test]
fn php_connect_descriptors() -> Result<()> {
    for version in VERSIONS {
        let mut db = OracleConfig {
            host: "db".into(),
            database: "xe".into(),
            connect_timeout: "8".into(),
            expire_time: "5".into(),
            server_version: version.parse()?,
            ..Default::default()
        };
        assert_eq!(db.descriptor()?, fixture(&format!("{version}/sid")).0);
        db.host = "db, db2".into();
        db.service_name = "service".into();
        db.load_balance = "no".into();
        assert_eq!(db.descriptor()?, fixture(&format!("{version}/cluster")).0);
    }
    Ok(())
}

#[test]
fn php_select_sql_and_bindings() -> Result<()> {
    for version in VERSIONS {
        let db = OracleConfig {
            server_version: version.parse()?,
            ..Default::default()
        };
        let users = || db.table("users");
        let cases = [
            (
                "page",
                users()
                    .select(["id", "email"])
                    .filter(col("name").like("A%"))
                    .order_by("id")
                    .limit(2)
                    .offset(1),
            ),
            ("single", users().filter(col("id").eq(7)).limit(1)),
            ("offset", users().order_by(col("id").desc()).offset(4)),
            (
                "null",
                users()
                    .filter(col("deleted_at").is_null())
                    .filter(col("id").not_in_list(Vec::<i32>::new())),
            ),
            (
                "alias",
                db.table("sales.users as u")
                    .select(["u.id as user_id", "u.name"])
                    .filter(col("u.id").in_list([2, 8]))
                    .limit(2),
            ),
            (
                "date",
                users()
                    .filter(col("created_at").date_part(DatePart::Date, Op::Eq, "2024-01-10"))
                    .filter(col("created_at").date_part(DatePart::Time, Op::Ge, "18:20"))
                    .filter(col("updated_at").date_part(DatePart::Year, Op::Eq, 2025)),
            ),
            (
                "regex",
                users()
                    .filter(col("name").regex("a.*", RegexMode::Insensitive))
                    .filter(col("name").not_regex("b", RegexMode::Default)),
            ),
            (
                "group",
                users()
                    .select(["org_id"])
                    .group_by("org_id")
                    .having(col("org_id").gt(1))
                    .order_by("org_id"),
            ),
            (
                "join",
                db.table("users as u")
                    .join(
                        Join::Left,
                        "orders as o",
                        col("u.id").eq_column(col("o.user_id")),
                    )
                    .select(["u.id", "o.total"]),
            ),
            (
                "or",
                users()
                    .filter(col("active").eq(1))
                    .filter(col("id").lt(5) | col("id").gt(10)),
            ),
            (
                "lock",
                users().filter(col("id").eq(1)).lock_for_update().limit(1),
            ),
        ];
        for (name, q) in cases {
            check(&format!("{version}/{name}"), q.to_sql()?);
        }
        let json = users()
            .select(["data->name as name"])
            .filter(col("data->nested->key").json_contains_key())
            .filter(col("data->items").json_length(Op::Gt, 1))
            .to_sql();
        if version == "11g" {
            assert_eq!(
                json.unwrap_err().to_string(),
                "JSON query operations require Oracle 12c or newer."
            );
        } else {
            check(&format!("{version}/json"), json?);
        }
    }
    let db = OracleConfig {
        prefix: "app_".into(),
        prefix_schema: "hr".into(),
        ..Default::default()
    };
    check("prefix", db.table("users as u").select(["u.id"]).to_sql()?);
    Ok(())
}

#[test]
fn php_schema_grammar() -> Result<()> {
    let mut table = laravel_oracle::schema::Blueprint::new("jobs");
    table.id();
    table.string("name", 50);
    table.json("settings").nullable();
    table.binary("payload").nullable();
    for version in VERSIONS {
        let db = OracleConfig {
            server_version: version.parse()?,
            ..Default::default()
        };
        let ddl = table.to_sql(&db)?;
        assert_eq!(ddl[0], fixture(&format!("{version}/ddl")).0);
        assert_eq!(ddl.len(), if version == "11g" { 3 } else { 1 });
    }
    Ok(())
}

#[test]
fn php_procedure_names_order_and_cursor() -> Result<()> {
    use laravel_oracle::{Output, Procedure};
    let call = Procedure::new("billing.sync")
        .input("account", 3)
        .input("mode", "all")
        .cursor(":cursor");
    assert_eq!(call.to_sql()?, fixture("proc").0);
    assert_eq!(
        Procedure::new("pkg.f")
            .input("a", 1)
            .input("b", 2)
            .returns(Output::Number)
            .to_sql()?,
        "begin :result := pkg.f(:a, :b); end;"
    );
    assert!(Procedure::new("bad); end;").to_sql().is_err());
    assert!(
        Procedure::new("pkg.f")
            .input("a", 1)
            .out("A", Output::Number)
            .to_sql()
            .is_err()
    );
    Ok(())
}
