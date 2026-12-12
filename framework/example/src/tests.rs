use super::*;
use laravel::{
    cache,
    db::{Driver, col, values},
    model::model,
    prelude::Session,
    queue::{Queueable, job},
    testing::prelude::*,
    time::{Timestamp, ToSpan},
};

fn test_app() -> laravel::foundation::ApplicationBuilder {
    application()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DB_CONNECTION", "oracle")
}

#[tokio::test]
async fn oracle_is_the_lazy_default_and_compiles_native_sql() -> laravel::Result<()> {
    let app = test_app()
        .with_env("DB_MAX_CONNECTIONS", "3")
        .with_env("DB_PASSWORD", "")
        .create();
    app.scope(async || {
        let conn = db::default_connection()?;
        assert_eq!(conn.name(), "oracle");
        assert_eq!(conn.driver(), Driver::Oracle);
        assert_eq!(conn.configuration().max_connections, 3);
        assert_eq!(db::connection("oracle")?.driver_name(), "Oracle");
        let sql = db::table("notes")
            .select(["id", "title"])
            .filter(col("title").eq("a'b") & col("published").eq(true))
            .order_by("id")
            .offset(2)
            .limit(3)
            .to_sql()?;
        assert_eq!(
            sql.text(),
            concat!(
                r#"select "ID", "TITLE" from "NOTES" where "TITLE" = :1 and "PUBLISHED" = :2 "#,
                r#"order by "ID" asc offset 2 rows fetch next 3 rows only"#,
            )
        );
        assert_eq!(sql.bindings().len(), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_stale_database_url_cannot_redirect_oracle_to_another_backend() {
    let app = test_app()
        .with_env("DATABASE_URL", "sqlite::memory:")
        .create();
    let error = app.boot().await.unwrap_err().to_string();
    assert!(error.contains("DATABASE_URL"), "{error}");
}

#[tokio::test]
async fn oracle_rejects_mixed_read_write_endpoints() {
    for key in ["DB_READ_HOSTS", "DB_WRITE_URL"] {
        let app = test_app().with_env(key, "sqlite://ignored").create();
        let error = app.boot().await.unwrap_err().to_string();
        assert!(error.contains(key), "{error}");
    }
}

#[tokio::test]
async fn missing_provider_fails_before_opening_a_session() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DB_CONNECTION", "oracle")
        .create();
    let error = app
        .scope(async || db::table("dual").count().await.unwrap_err())
        .await;
    assert!(
        format!("{error:#}").contains("OracleServiceProvider"),
        "{error:#}"
    );
}

#[model]
pub struct Note {
    pub id: i64,
    pub title: String,
    pub body: Option<String>,
    #[default]
    pub published: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Queueable)]
struct PublishNote {
    id: i64,
}

#[job]
impl PublishNote {
    async fn handle(self) -> laravel::Result<()> {
        let mut note = Note::find_or_fail(self.id).await?;
        note.update().published(true).await?;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "creates the example tables in a disposable Oracle schema"]
async fn laravel_uses_the_default_oracle_connection() -> laravel::Result<()> {
    assert_eq!(std::env::var("OCI8_TEST").as_deref(), Ok("1"));
    let app = test_app()
        .with_envs([
            ("CACHE_STORE", "database"),
            ("QUEUE_CONNECTION", "database"),
            ("SESSION_DRIVER", "database"),
        ])
        .with_routing(|routing, _| {
            routing.web(|routes| {
                routes.get("/visits", async |session: Session| {
                    let count = session.get::<i64>("visits").unwrap_or(0) + 1;
                    session.put("visits", count);
                    count.to_string()
                });
            });
        })
        .create();
    app.command("migrate").await.assert_successful();
    app.command("migrate:status").await.assert_successful();
    app.command("migrate").await.assert_successful();
    app.get("/api/oracle")
        .await
        .assert_ok()
        .assert_json_path("0", "X");
    let id = app.scope(verify_database).await?;
    app.scope(verify_locking_and_bulk_writes).await?;
    app.scope(async || verify_schema_and_bindings(id).await)
        .await?;
    let first = app.get("/visits").await;
    first.assert_ok().assert_see("1");
    app.get("/visits")
        .with_cookies_from(&first)
        .await
        .assert_ok()
        .assert_see("2");
    app.scope(verify_cache).await?;
    app.scope(async || -> laravel::Result<()> {
        assert!(db::table("sessions").count().await? > 0);
        PublishNote { id }.dispatch().on_queue("notes").await?;
        assert_eq!(
            db::table("jobs")
                .filter(col("queue").eq("notes"))
                .count()
                .await?,
            1
        );
        Ok(())
    })
    .await?;
    app.command("queue:work --queue=notes --stop-when-empty")
        .await
        .assert_successful();
    app.scope(async || {
        let note = Note::find_or_fail(id).await?;
        assert!(note.published);
        assert!(
            !db::table("jobs")
                .filter(col("queue").eq("notes"))
                .exists()
                .await?
        );
        note.delete().await?;
        assert!(Note::find(id).await?.is_none());
        Ok(())
    })
    .await
}

async fn verify_database() -> laravel::Result<i64> {
    let conn = db::default_connection()?;
    assert_eq!(conn.driver(), Driver::Oracle);
    assert!(conn.schema().has_table("notes").await?);
    assert!(conn.schema().has_column("notes", "published").await?);
    assert!(
        conn.schema()
            .indexes("notes")
            .await?
            .iter()
            .any(|i| i.primary)
    );
    assert!(
        conn.schema()
            .tables()
            .await?
            .iter()
            .any(|t| t.name == "notes")
    );
    assert_eq!(db::table("migrations").count().await?, 4);
    let input = "quoted ' text";
    assert_eq!(
        db::query!("select {input} as value from dual")
            .scalar::<String>()
            .await?
            .as_deref(),
        Some(input)
    );
    let title = format!("note {}", std::process::id());
    let body = "text 🌱".repeat(2000);
    let mut note = Note::create()
        .title(title.clone())
        .body(Some(body.clone()))
        .await?;
    assert!(note.id > 0);
    assert_eq!(note.body.as_deref(), Some(body.as_str()));
    assert!(!note.published);
    note.update().body(None::<String>).await?;
    assert!(Note::find_or_fail(note.id).await?.body.is_none());
    let id = note.id;
    let mut outer = db::begin().await?;
    db::query!(
        &mut outer,
        "update notes set title = 'outer' where id = {id}"
    )
    .update()
    .await?;
    let mut nested = outer.begin().await?;
    db::query!(
        &mut nested,
        "update notes set title = 'nested' where id = {id}"
    )
    .update()
    .await?;
    nested.rollback().await?;
    let committed = outer.begin().await?;
    committed.commit().await?;
    {
        let mut abandoned = outer.begin().await?;
        db::query!(
            &mut abandoned,
            "update notes set title = 'abandoned' where id = {id}"
        )
        .update()
        .await?;
    }
    assert_eq!(
        db::query!(&mut outer, "select title from notes where id = {id}")
            .scalar::<String>()
            .await?
            .as_deref(),
        Some("outer")
    );
    outer.rollback().await?;
    assert_eq!(Note::find_or_fail(id).await?.title, title);
    Ok(id)
}

async fn verify_cache() -> laravel::Result<()> {
    let key = format!("visits-{}", std::process::id());
    cache::put(&key, 1, 5.minutes()).await?;
    assert_eq!(cache::get::<i64>(&key).await?, Some(1));
    cache::put(&key, 2, 5.minutes()).await?;
    assert!(!cache::add(&key, 4, 5.minutes()).await?);
    assert_eq!(cache::increment(&key, 1).await?, Some(3));
    assert!(db::table("cache").count().await? > 0);
    let large = "abc🌱".repeat(1500);
    cache::put(&key, large.clone(), 5.minutes()).await?;
    assert_eq!(cache::get::<String>(&key).await?, Some(large));
    assert!(cache::forget(&key).await?);
    let lock = cache::lock(&key, 30.seconds())?;
    assert!(lock.acquire().await?);
    assert!(!cache::lock(&key, 30.seconds())?.acquire().await?);
    lock.release().await?;
    Ok(())
}

async fn verify_locking_and_bulk_writes() -> laravel::Result<()> {
    let a = format!("first-{}", std::process::id());
    let b = format!("second-{}", std::process::id());
    let c = format!("third-{}", std::process::id());
    let now = Timestamp::now();
    let row = |name: &str, published: bool| {
        values! { title: name, published: published, created_at: now, updated_at: now }
    };
    let notes = db::table("notes");
    assert_eq!(notes.insert([row(&a, false), row(&b, false)]).await?, 2);
    assert_eq!(
        notes
            .insert_or_ignore([row(&a, true), row(&c, false)])
            .await?,
        1
    );
    assert_eq!(
        notes
            .upsert([row(&a, true), row(&b, true)], ["title"], ["published"])
            .await?,
        2
    );

    // A non-unique error must abort the entire batch. Oracle treats "" as NULL.
    let invalid = format!("must-rollback-{}", std::process::id());
    let failed = notes
        .insert_or_ignore([row(&invalid, false), row("", false)])
        .await;
    assert!(failed.is_err());
    assert!(
        !notes
            .clone()
            .filter(col("title").eq(invalid))
            .exists()
            .await?
    );

    let pair = db::table("notes")
        .filter(col("title").is_in([a.clone(), b.clone()]) & col("published").eq(true))
        .order_by("id");
    let ids = pair.pluck::<i64>("id").await?;
    assert_eq!(ids.len(), 2);
    let next = || pair.clone().select(["id"]).skip_locked().first::<(i64,)>();
    let mut first = db::begin().await?;
    let mut second = db::begin().await?;
    assert_eq!(first.scope(async |_| next().await).await?, Some((ids[0],)));
    assert_eq!(second.scope(async |_| next().await).await?, Some((ids[1],)));
    second.rollback().await?;
    first.commit().await?;

    // The locking read outside a transaction must release its locks before reuse.
    assert_eq!(next().await?, Some((ids[0],)));
    let reserved = db::begin().await?;
    let mut other = db::begin().await?;
    assert_eq!(other.scope(async |_| next().await).await?, Some((ids[0],)));
    other.rollback().await?;
    reserved.rollback().await?;
    assert_eq!(
        notes.filter(col("title").is_in([a, b, c])).delete().await?,
        3
    );
    Ok(())
}

async fn verify_schema_and_bindings(note_id: i64) -> laravel::Result<()> {
    let db = db::default_connection()?;
    let table = format!("files_{}", std::process::id());
    db.schema()
        .create(&table, |t| {
            t.id();
            t.foreign_id("note_id").constrained().cascade_on_delete();
            t.binary("data");
            t.json("metadata").nullable();
        })
        .await?;
    db.schema()
        .alter(&table, |t| {
            t.string("label").nullable().comment("File's label");
        })
        .await?;
    assert!(db.schema().has_column(&table, "label").await?);
    let foreign = db.schema().foreign_keys(&table).await?;
    assert_eq!(foreign.len(), 1);
    assert_eq!(foreign[0].columns, ["note_id"]);
    assert_eq!(foreign[0].foreign_table, "notes");
    let payload = vec![0xab_u8; 9000];
    let metadata = r#"{"name":"invoice","pages":[1,2]}"#;
    let files = db::table(table.clone());
    let id = files
        .insert_get_id(
            values! {
                note_id: note_id, data: payload.clone(), metadata: metadata
            },
            "id",
        )
        .await?;
    let file = files.filter(col("id").eq(id));
    assert_eq!(file.value::<Vec<u8>>("data").await?, Some(payload));
    assert_eq!(
        file.value::<String>("metadata->name").await?.as_deref(),
        Some("invoice")
    );
    assert_eq!(
        file.value::<i64>(col("metadata->pages").json_length())
            .await?,
        Some(2)
    );
    db.schema().drop_if_exists(&table).await?;
    db.schema().drop_if_exists(&table).await?;
    assert!(!db.schema().has_table(&table).await?);
    Ok(())
}
