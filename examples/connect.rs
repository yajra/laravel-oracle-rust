use laravel_oracle::{OracleConfig, Result};

fn main() -> Result<()> {
    let db = OracleConfig::from_env()?.connect()?;
    let rows: Vec<(i64, String)> = db.select(
        "select :1, upper(:2) from dual",
        &[42.into(), "hello".into()],
    )?;
    println!("{rows:?}");
    Ok(())
}
