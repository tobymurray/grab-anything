use backend::db::Database;
use shared::{Item, List, Mutation};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edits_that_arrive_together_all_land() {
    let file = std::env::temp_dir().join(format!("concurrent-writes-{}.db", Uuid::new_v4()));
    let db = Database::new(&format!("sqlite:{}", file.display())).await.unwrap();
    let list = List::new("L", "a0", false);
    let id = list.id;
    db.apply_mutation(&Mutation::ListAdd(list), 1, "d", 0).await.unwrap();

    let writes: Vec<_> = (0..50)
        .map(|_| {
            let db = db.clone();
            let add = Mutation::ItemAdd(Item::new(id, "milk", "a0"));
            tokio::spawn(async move { db.apply_mutation(&add, 1, "d", 0).await.map_err(|e| e.to_string()) })
        })
        .collect();
    let mut errors = Vec::new();
    for write in writes {
        errors.extend(write.await.unwrap().err());
    }
    db.pool().close().await;
    let _ = std::fs::remove_file(file);
    assert_eq!(errors, Vec::<String>::new());
}
