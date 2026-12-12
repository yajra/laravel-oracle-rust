use laravel::{Application, container::Inject, http::Json};
use laravel_oracle::{Oracle, OracleServiceProvider, Row, col};
use std::process::ExitCode;

async fn oracle(db: Inject<Oracle>) -> laravel::Result<Json<Vec<Row>>> {
    let rows = db
        .run(|conn| conn.table("dual").filter(col("dummy").eq("X")).get::<Row>())
        .await?;
    Ok(Json(rows))
}

fn main() -> ExitCode {
    Application::configure()
        .with_providers(|providers| {
            providers.add(OracleServiceProvider);
        })
        .with_routing(|routing, _| {
            routing.api(|routes| {
                routes.get("/oracle", oracle);
            });
        })
        .run()
}
