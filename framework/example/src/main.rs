use laravel::{Application, db, http::Json};
use laravel_oracle::OracleServiceProvider;
use std::process::ExitCode;

db::migrations!(fn migrations = "database/migrations");

async fn oracle() -> laravel::Result<Json<Vec<String>>> {
    let rows = db::table("dual").pluck("dummy").await?;
    Ok(Json(rows))
}

fn application() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(OracleServiceProvider);
        })
        .with_migrations(migrations())
        .with_routing(|routing, _| {
            routing.api(|routes| {
                routes.get("/oracle", oracle);
            });
        })
}

fn main() -> ExitCode {
    application().run()
}

#[cfg(test)]
mod tests;
