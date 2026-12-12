#![cfg(feature = "laravel")]
use laravel::{container::Inject, testing::prelude::*};
use laravel_oracle::{Oracle, OracleConfig, OracleServiceProvider, Row, col};

fn application() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(OracleServiceProvider);
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.get("/settings", async |db: Inject<Oracle>| {
                    let customized = db.dynamic(|config| config.prefix = "other_".into());
                    format!(
                        "{}:{}:{}:{}",
                        db.config().host,
                        db.config().port,
                        db.config().prefix,
                        customized.config().prefix
                    )
                });
                route.get("/oracle", live);
                route.get("/page", async |db: Inject<Oracle>| -> laravel::Result<_> {
                    let page = db
                        .run(|conn| {
                            let dual = || conn.table("dual").select(["dummy"]);
                            dual()
                                .union_all(dual())
                                .union_all(dual())
                                .order_by("dummy")
                                .paginate::<Row>(2)
                        })
                        .await?;
                    Ok(laravel::http::Json(page))
                });
            });
        })
}

pub async fn live(db: Inject<Oracle>) -> laravel::Result<laravel::http::Json<Vec<Row>>> {
    let rows = db
        .run(|conn| conn.table("dual").filter(col("dummy").eq("X")).get::<Row>())
        .await?;
    Ok(laravel::http::Json(rows))
}

#[tokio::test]
async fn provider_reads_the_host_environment_and_allows_overrides() {
    let app = application()
        .with_envs([("DB_HOST", "demo"), ("DB_PORT", "1522")])
        .with_config(|config, _| {
            config.section_mut::<OracleConfig>().prefix = "local_".into();
        })
        .create();
    app.get("/api/settings")
        .await
        .assert_ok()
        .assert_see("demo:1522:local_:other_");
}

#[tokio::test]
async fn missing_oracle_target_is_actionable_when_the_handler_connects() {
    let app = application()
        .with_envs([
            ("DB_TNS", ""),
            ("DB_HOST", "127.0.0.1"),
            ("DB_SERVICE_NAME", ""),
            ("DB_DATABASE", ""),
        ])
        .create();
    let error = app
        .scope(async || {
            let db = laravel::container::resolve::<Oracle>().await.unwrap();
            db.run(|_| Ok(())).await.unwrap_err().to_string()
        })
        .await;
    for key in ["DB_SERVICE_NAME", "DB_DATABASE", "DB_TNS"] {
        assert!(error.contains(key), "{error}");
    }
}

#[tokio::test]
#[ignore = "requires Oracle test credentials"]
async fn handler_uses_real_oracle_session() {
    let app = application().create();
    app.get("/api/oracle")
        .await
        .assert_ok()
        .assert_json_path("0.dummy", "X");
    app.get("/api/page?page=2")
        .await
        .assert_ok()
        .assert_json_path("data.0.dummy", "X")
        .assert_json_path("current_page", 2)
        .assert_json_path("per_page", 2)
        .assert_json_path("from", 3)
        .assert_json_path("last_page", 2)
        .assert_json_path("total", 3);
}

mod accounts {
    use super::*;
    use laravel::{
        auth::{Auth, Authenticatable, UserProvider},
        hash::{Password, PasswordHash},
        validation::{Rule, Rules, ValidationError},
    };
    use laravel_oracle::{FromRow, Model, OracleUsers, values};

    #[derive(Clone)]
    pub struct User {
        id: i64,
        email: String,
        password: PasswordHash,
        token: Option<String>,
    }
    impl Model for User {
        const TABLE: &'static str = "accounts";
        const KEY: &'static str = "account_id";
        const SEQUENCE: Option<&'static str> = Some("account_seq");
    }
    impl FromRow for User {
        fn from_row(row: Row) -> laravel_oracle::Result<Self> {
            Ok(Self {
                id: row.get("account_id")?,
                email: row.get("email")?,
                password: row.get("password")?,
                token: row.get("remember_token")?,
            })
        }
    }
    impl Authenticatable for User {
        type Id = i64;
        fn auth_id(&self) -> i64 {
            self.id
        }
        fn auth_password(&self) -> Option<&PasswordHash> {
            Some(&self.password)
        }
        fn remember_token(&self) -> Option<&str> {
            self.token.as_deref()
        }
    }
    pub async fn login(auth: Auth<User>) -> laravel::Result<String> {
        let user = auth
            .attempt("alex@example.org", &Password::from("fixture-pass"))
            .remember(true)
            .await?;
        Ok(user.email)
    }
    pub async fn profile(auth: Auth<User>) -> laravel::Result<String> {
        Ok(auth.user().await?.map(|u| u.email).unwrap_or_default())
    }

    #[tokio::test]
    #[ignore = "requires Oracle test credentials"]
    async fn authenticates_and_validates_with_an_application_model() -> laravel::Result<()> {
        assert_eq!(std::env::var("OCI8_TEST").as_deref(), Ok("1"));
        let mut config = OracleConfig::from_env()?;
        assert!(config.prefix_schema.is_empty());
        config.prefix = format!("auth{}_", std::process::id());
        let app = application()
            .with_env("BCRYPT_ROUNDS", "4")
            .with_config(move |cfg, _| {
                cfg.set(config.clone());
            })
            .with_services(OracleUsers::<User>::register)
            .with_auth(|auth, _| {
                auth.session::<OracleUsers<User>>();
            })
            .with_routing(|routing, _| {
                routing.web(|routes| {
                    routes.post("/login", login);
                    routes.get("/profile", profile);
                });
            })
            .create();
        let oracle = app.resolve::<Oracle>().await;
        let db = oracle.config().connect()?;
        db.schema().create("accounts", |t| {
            t.integer("account_id");
            t.primary(&["account_id"]);
            t.string("email", 128);
            t.string("password", 255);
            t.string("remember_token", 128).nullable();
        })?;
        struct Cleanup<'a>(&'a laravel_oracle::Connection);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                self.0.schema().drop_if_exists("accounts").unwrap();
                self.0.sequence("account_seq").drop_if_exists().unwrap();
            }
        }
        db.sequence("account_seq").create(Default::default())?;
        let _cleanup = Cleanup(&db);
        let hash = app
            .scope(async || laravel::hash::make("fixture-pass").await)
            .await?;
        let user = User::create(
            &db,
            values!["email"=>"Alex@example.org","password"=>hash.as_str()],
        )?;
        assert_eq!(user.id, 1);
        assert!(
            User::query(&db)
                .retrieve_by_credentials::<User>(values!["password"=>"anything"])?
                .is_none()
        );
        assert_eq!(
            User::query(&db)
                .presence_multi_count("email", ["alex@example.org", "nobody@example.org"])?,
            1
        );
        assert!(
            db.table("no_fixture")
                .presence_count("email", "test")
                .is_err()
        );
        assert_eq!(
            User::query(&db)
                .filter(col("email").eq("alex@example.org"))
                .count()?,
            0
        );
        assert_eq!(
            User::query(&db)
                .filter(col("email").eq_ignore_case("alex@example.org"))
                .count()?,
            1
        );
        let session = app.post("/login").await;
        session
            .assert_ok()
            .assert_see("Alex@example.org")
            .assert_authenticated_as(&user);
        app.get("/profile")
            .with_cookies_from(&session)
            .await
            .assert_ok()
            .assert_see("Alex@example.org");
        assert!(User::find(&db, user.id)?.unwrap().token.is_some());
        let provider = app.resolve::<OracleUsers<User>>().await;
        app.scope(async || -> laravel::Result<()> {
            let new_hash = laravel::hash::make("updated-pass").await?;
            provider.update_password(&user, &new_hash).await?;
            assert_eq!(
                User::find(&db, user.id)?.unwrap().password.as_str(),
                new_hash.as_str()
            );
            assert!(
                provider
                    .find_for_login("missing@example.org")
                    .await?
                    .is_none()
            );
            let input = json!({"email":"aLex@Example.ORG"});
            let input = input.as_object().unwrap();
            let unique =
                Rules::new().field("email", [Rule::custom(oracle.unique("accounts", "email"))]);
            assert!(matches!(
                unique.validate(input).await,
                Err(ValidationError::Invalid(_))
            ));
            let missing = Rules::new().field(
                "email",
                [Rule::custom(oracle.exists("no_fixture", "email"))],
            );
            assert!(matches!(
                missing.validate(input).await,
                Err(ValidationError::Failed(_))
            ));
            let exists =
                Rules::new().field("email", [Rule::custom(oracle.exists("accounts", "email"))]);
            assert!(exists.validate(input).await.is_ok());
            assert!(
                oracle
                    .unique("accounts", "email")
                    .ignore_column("account_id", user.id)
                    .passes("alex@example.org")
                    .await?
            );
            Ok(())
        })
        .await?;
        Ok(())
    }
}

#[tokio::test]
async fn invalid_environment_is_reported_on_resolution_and_can_be_replaced() {
    let invalid = application()
        .with_env("DB_SERVER_VERSION", "invalid")
        .create();
    let resolution = invalid
        .scope(async || laravel::container::resolve::<Oracle>().await)
        .await;
    assert!(resolution.is_err());
    let fixed = application()
        .with_env("DB_SERVER_VERSION", "invalid")
        .with_config(|config, _| {
            config.set(OracleConfig {
                host: "configured".into(),
                ..Default::default()
            });
        })
        .create();
    fixed
        .get("/api/settings")
        .await
        .assert_ok()
        .assert_see("configured:1521::other_");
}
