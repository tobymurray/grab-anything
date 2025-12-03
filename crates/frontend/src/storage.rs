use std::rc::Rc;

use indexed_db::{Database, Factory};
use leptos::wasm_bindgen::JsValue;
use once_cell::unsync::OnceCell;
use serde_wasm_bindgen;
use serde_wasm_bindgen::{from_value, to_value};
use shared::Item;
use uuid::Uuid;

const DB_NAME: &str = "grab-anything";
const STORE_NAME: &str = "items";

thread_local! {
    static DB: OnceCell<Rc<Database<JsValue>>> = OnceCell::new();
}

/// Initialize the database and store it in a thread-local cell.
/// This no longer spawns anything — just returns a Future for the caller to await.
pub async fn init_db() -> Result<(), JsValue> {
    let db = open_db().await?;
    DB.with(|cell| {
        cell.set(Rc::new(db)).ok();
    });
    Ok(())
}

pub fn db() -> Rc<Database<JsValue>> {
    DB.with(|cell| cell.get().expect("DB not initialized").clone())
}

pub async fn open_db() -> Result<Database<JsValue>, JsValue> {
    let factory = Factory::<JsValue>::get().map_err(js_error)?;

    let db = factory
        .open(DB_NAME, 1, |evt| async move {
            let db = evt.database();
            db.build_object_store(STORE_NAME)
                .key_path("id")
                .create()
                .map_err(js_error)?;
            Ok(())
        })
        .await
        .map_err(js_error)?;

    Ok(db)
}

/// Retrieve all items from the store.
pub async fn get_all_items(db: &Database<JsValue>) -> Result<Vec<Item>, JsValue> {
    db.transaction(&[STORE_NAME])
        .run(|t| async move {
            let store = t.object_store(STORE_NAME)?;
            let values = store.get_all(None).await?;

            let items = values
                .into_iter()
                .map(|js_val| from_value(js_val).map_err(|e| JsValue::from_str(&e.to_string())))
                .collect::<Result<Vec<Item>, JsValue>>()?;

            Ok(items)
        })
        .await
        .map_err(js_error)
}

/// Add or update an item.
pub async fn put_item(db: &Database<JsValue>, item: &Item) -> Result<(), JsValue> {
    let js_val = to_value(item).map_err(|e| JsValue::from_str(&e.to_string()))?;

    db.transaction(&[STORE_NAME])
        .rw()
        .run(move |t| async move {
            let store = t.object_store(STORE_NAME)?;
            store.put(&js_val).await?;
            Ok(())
        })
        .await
        .map_err(js_error)
}

/// Delete an item by UUID.
pub async fn delete_item(db: &Database<JsValue>, id: Uuid) -> Result<(), JsValue> {
    db.transaction(&[STORE_NAME])
        .rw()
        .run(move |t| async move {
            let store = t.object_store(STORE_NAME)?;
            store.delete(&JsValue::from_str(&id.to_string())).await?;
            Ok(())
        })
        .await
        .map_err(js_error)
}

fn js_error(e: indexed_db::Error<JsValue>) -> JsValue {
    match e {
        indexed_db::Error::User(js_val) => js_val,
        other => JsValue::from_str(&format!("{other:?}")),
    }
}
