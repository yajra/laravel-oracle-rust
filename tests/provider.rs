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
#[ignore = "requires Oracle test credentials"]
async fn handler_uses_real_oracle_session() {
    let app = application()
        .with_config(|config, _| {
            config.set(OracleConfig::from_env().unwrap());
        })
        .create();
    app.get("/api/oracle")
        .await
        .assert_ok()
        .assert_json_path("0.dummy", "X");
}
