use crate::{Connection, Error, OracleConfig, Result};
use laravel::{
    config::{Config, Env},
    container::Registrar,
    foundation::ServiceProvider,
};
use std::sync::Arc;

// The opt-in Laravel 0.3 driver resolves this type from the application's container.
// A factory avoids a dependency cycle and gives Laravel ownership of each pooled session.
type OracleConnector = dyn Fn() -> laravel::Result<oracle::Connection> + Send + Sync;

/// Installs Oracle settings and the lazy Oracle service. No session is opened at boot.
pub struct OracleServiceProvider;

struct InvalidConfig(Error);

impl ServiceProvider for OracleServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        match OracleConfig::from_lookup(|key| env.get(key)) {
            Ok(settings) => {
                config.set(settings);
            }
            Err(error) => {
                config.set(InvalidConfig(error));
            }
        }
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(async |app| {
            let config = app.config();
            // An application can replace invalid environment defaults via with_config.
            if let Some(settings) = config.get::<OracleConfig>() {
                return Ok(Oracle::new(settings.clone()));
            }
            let error = config
                .get::<InvalidConfig>()
                .map(|invalid| invalid.0.clone())
                .unwrap_or_else(|| Error::Config("missing Oracle configuration".into()));
            Err(error.into())
        });
        app.singleton_as::<OracleConnector, _, _>(async |app| {
            let service = app.resolve::<Oracle>().await?;
            let connect: Arc<OracleConnector> = Arc::new(move || {
                let config = service.config();
                if !config.prefix.is_empty() || !config.prefix_schema.is_empty() {
                    return Err(Error::Config(
                        "Laravel's Oracle driver requires empty DB_PREFIX and DB_SCHEMA_PREFIX"
                            .into(),
                    )
                    .into());
                }
                Ok(config.connect()?.raw)
            });
            Ok(connect)
        });
    }
}

/// A clonable factory, safe to inject into concurrent Laravel requests.
#[derive(Debug, Clone)]
pub struct Oracle(OracleConfig);

impl Oracle {
    pub fn new(config: OracleConfig) -> Self {
        Self(config)
    }
    pub fn config(&self) -> &OracleConfig {
        &self.0
    }

    /// Override the configuration for one connection without changing another request.
    pub fn dynamic(&self, configure: impl FnOnce(&mut OracleConfig)) -> Self {
        let mut copy = self.clone();
        configure(&mut copy.0);
        copy
    }

    /// Connect and run synchronous Oracle work on a Laravel blocking worker.
    /// Return owned results to the async handler.
    pub async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> laravel::Result<T> {
        let config = self.0.clone();
        Ok(laravel::task::spawn_blocking(move || {
            let mut db = config.connect()?;
            work(&mut db)
        })
        .await??)
    }
}
