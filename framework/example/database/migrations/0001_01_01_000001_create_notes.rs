use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("notes", |table| {
            table.id();
            table.string("title").unique();
            table.long_text("body").nullable();
            table.boolean("published").default(false);
            table.timestamps();
        })
        .await
}
