//! Application-owned user types can use Laravel's session guard against Oracle.
use crate::{Decode, Model, Oracle, Result, Value, col, values};
use laravel::{
    auth::{Authenticatable, UserProvider},
    container::Registrar,
    hash::PasswordHash,
};
use std::{marker::PhantomData, sync::Arc};

impl Decode for PasswordHash {
    fn decode(value: &Value) -> Result<Self> {
        String::decode(value).map(Into::into)
    }
}

/// Register with `with_services(OracleUsers::<User>::register)`, then select it in `with_auth`.
pub struct OracleUsers<U> {
    oracle: Arc<Oracle>,
    user: PhantomData<fn() -> U>,
}

impl<U: 'static> OracleUsers<U> {
    pub fn register(app: &mut Registrar) {
        app.singleton(async |app| {
            Ok(Self {
                oracle: app.resolve::<Oracle>().await?,
                user: PhantomData,
            })
        });
    }
}

impl<U> UserProvider for OracleUsers<U>
where
    U: Authenticatable + Model,
    U::Id: Clone + Into<Value>,
{
    type User = U;
    async fn find(&self, id: &U::Id) -> laravel::Result<Option<U>> {
        let id = id.clone();
        self.oracle.run(move |conn| U::find(conn, id)).await
    }
    async fn find_for_login(&self, login: &str) -> laravel::Result<Option<U>> {
        let login = login.to_owned();
        self.oracle
            .run(move |conn| U::query(conn).retrieve_by_credentials(values![U::LOGIN_FIELD=>login]))
            .await
    }
    async fn update_password(&self, user: &U, password: &PasswordHash) -> laravel::Result<()> {
        let hash = password.as_str().to_owned();
        self.store(user.auth_id().into(), "password", hash).await
    }
    async fn update_remember_token(&self, user: &U, token: &str) -> laravel::Result<()> {
        self.store(user.auth_id().into(), "remember_token", token.to_owned())
            .await
    }
}

impl<U: Model> OracleUsers<U> {
    async fn store(&self, id: Value, field: &'static str, value: String) -> laravel::Result<()> {
        self.oracle
            .run(move |conn| {
                conn.transaction(|conn| {
                    let count = U::query(conn)
                        .filter(col(U::KEY).eq(id))
                        .update(values![field=>value])?;
                    if count != 1 {
                        return Err(crate::Error::Invalid(
                            "expected one user to be updated".into(),
                        ));
                    }
                    Ok(())
                })
            })
            .await
    }
}
