//! The mutation log under compaction and retention, and against the client's rules.

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use backend::{
    db::{COMPACT_AFTER_MS, Database},
    router::{RouterOptions, build_router},
    state::AppState,
};
use proptest::prelude::*;
use shared::{Item, ItemField, List, ListField, Mutation, SyncResponse};
use std::collections::HashSet;
use tower::ServiceExt;
use uuid::Uuid;

fn item_field() -> impl Strategy<Value = ItemField> {
    let position = prop::sample::select(vec!["Zz", "a0", "a0V", "a1", "a2"]);
    prop_oneof![
        "[a-c]{1,2}".prop_map(ItemField::Title),
        any::<bool>().prop_map(ItemField::Completed),
        position.prop_map(|p| ItemField::Position(p.into())),
        "[a-c]{0,2}".prop_map(ItemField::Notes),
    ]
}

fn list_field() -> impl Strategy<Value = ListField> {
    prop_oneof![
        "[a-c]{1,2}".prop_map(ListField::Name),
        prop::sample::select(vec!["a0", "a1", "a2"]).prop_map(|p| ListField::Position(p.into())),
    ]
}

const LISTS: [Uuid; 2] = [Uuid::from_u128(11), Uuid::from_u128(12)];
const ITEMS: [Uuid; 3] = [Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3)];

/// Everything exists since 100, so the stamps give stale, tied and newer updates. The list is picked
/// apart from the item, so some changes name a list the item is not in.
fn change() -> impl Strategy<Value = Mutation> {
    let id = prop::sample::select(ITEMS.to_vec());
    let list_id = prop::sample::select(LISTS.to_vec());
    let at = 97..108i64;
    prop_oneof![
        12 => (id.clone(), list_id.clone(), item_field(), at.clone())
            .prop_map(|(id, list_id, field, updated_at)| Mutation::ItemSet { id, list_id, field, updated_at }),
        4 => (list_id.clone(), list_field(), at.clone())
            .prop_map(|(id, field, updated_at)| Mutation::ListSet { id, field, updated_at }),
        1 => (id.clone(), list_id.clone()).prop_map(|(id, list_id)| Mutation::ItemDelete { id, list_id }),
        2 => (id, list_id, "[a-c]{1,2}", at)
            .prop_map(|(id, list_id, title, at)| Mutation::ItemAdd(Item { id, ..Item::new_with_timestamp(list_id, title, "a0", at) })),
    ]
}

/// Two lists; the first two items are in the first, the third in the second.
fn setup() -> Vec<Mutation> {
    let list = |id| List {
        id,
        updated_at: 100,
        ..List::new("list", "a0", false)
    };
    let item = |i: usize| Item {
        id: ITEMS[i],
        ..Item::new_with_timestamp(LISTS[i / 2], "item", "a0", 100)
    };
    LISTS
        .map(|id| Mutation::ListAdd(list(id)))
        .into_iter()
        .chain([0, 1, 2].map(|i| Mutation::ItemAdd(item(i))))
        .collect()
}

#[derive(Default, Debug, PartialEq)]
struct State {
    lists: Vec<List>,
    items: Vec<Item>,
}

impl State {
    fn apply(&mut self, mutation: &Mutation) {
        mutation.apply_to_lists(&mut self.lists);
        mutation.apply_to_items(&mut self.items);
    }

    fn sorted(mut self) -> Self {
        self.lists.sort_by_key(|l| l.id);
        self.items.sort_by_key(|i| i.id);
        self
    }
}

async fn on_server(db: &Database) -> State {
    let mut state = State::default();
    for id in LISTS {
        let (snapshot, _) = db.snapshot(id).await.unwrap().unwrap();
        state.lists.push(snapshot.list);
        state.items.extend(snapshot.items);
    }
    state.sorted()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn server_client_and_compacted_log_agree(changes in prop::collection::vec(change(), 1..40)) {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let db = Database::new(":memory:").await.unwrap();
            let mut client = State::default();
            let mut deleted = HashSet::new();
            // The changes may add the third item, and edit it before that.
            for (i, mutation) in setup()[..4].iter().chain(&changes).enumerate() {
                let refused = deleted.contains(&(mutation.list_id(), mutation.target_id()));
                let applied = db.apply_mutation(mutation, 0, "d", i as i64).await;
                if refused {
                    prop_assert!(matches!(applied, Ok(None)), "{:?} was not refused", mutation);
                    continue;
                }
                let elsewhere = client
                    .items
                    .iter()
                    .any(|item| item.id == mutation.target_id() && item.list_id != mutation.list_id());
                prop_assert_eq!(applied.is_err(), elsewhere, "{:?}", mutation);
                if !elsewhere && let Mutation::ItemDelete { id, list_id } = mutation {
                    deleted.insert((*list_id, *id));
                }
                client.apply(mutation);
            }
            let client = client.sorted();
            prop_assert_eq!(&on_server(&db).await, &client);

            db.compact(COMPACT_AFTER_MS + 1, COMPACT_AFTER_MS, 0).await.unwrap();
            // Items only: a list resolves as a whole, so dropping a beaten rename can let a move that
            // lost to it win on replay.
            let mut replayed = State::default();
            for list in LISTS {
                let mut one_list = State::default();
                for (mutation, _) in db.mutations_after(list, 0).await.unwrap() {
                    one_list.apply(&mutation);
                }
                replayed.items.extend(one_list.items);
            }
            prop_assert_eq!(replayed.sorted().items, client.items);
            Ok(())
        })?;
    }
}

#[tokio::test]
async fn compaction_keeps_one_update_per_field_and_everything_else() {
    let db = Database::new(":memory:").await.unwrap();
    for m in setup() {
        db.apply_mutation(&m, 0, "d", 0).await.unwrap();
    }
    let item_updates = [
        ["a", "b"].map(|v| ItemField::Title(v.into())),
        [true, false].map(ItemField::Completed),
        ["a1", "a2"].map(|v| ItemField::Position(v.into())),
        ["c", "d"].map(|v| ItemField::Notes(v.into())),
    ];
    let list_updates = [
        ["a", "b"].map(|v| ListField::Name(v.into())),
        ["a1", "a2"].map(|v| ListField::Position(v.into())),
    ];
    let mut winners = Vec::new();
    // The later row loses in each pair, so keeping the last one would be wrong.
    for (n, updated_at) in [(0, 300), (1, 200)] {
        let item_sets = item_updates.iter().map(|f| Mutation::ItemSet {
            id: ITEMS[0],
            list_id: LISTS[0],
            field: f[n].clone(),
            updated_at,
        });
        let list_sets = list_updates.iter().map(|f| Mutation::ListSet {
            id: LISTS[0],
            field: f[n].clone(),
            updated_at,
        });
        for m in item_sets.chain(list_sets) {
            db.apply_mutation(&m, 0, "d", 0).await.unwrap();
            if n == 0 {
                winners.push(m);
            }
        }
    }
    let kept_whatever_happens = Mutation::ItemDelete {
        id: ITEMS[1],
        list_id: LISTS[0],
    };
    db.apply_mutation(&kept_whatever_happens, 0, "d", 0).await.unwrap();

    let stats = db.compact(COMPACT_AFTER_MS + 1, COMPACT_AFTER_MS, 0).await.unwrap();
    assert_eq!((stats.superseded, stats.deleted_targets, stats.expired), (6, 1, 0));
    let log: Vec<Mutation> = db
        .mutations_after(LISTS[0], 0)
        .await
        .unwrap()
        .into_iter()
        .map(|(m, _)| m)
        .collect();
    assert_eq!(log.len(), 2 + winners.len() + 1);
    assert_eq!(log[2..log.len() - 1], winners);
    assert_eq!(log.last(), Some(&kept_whatever_happens));
}

/// The two values with the same time are there because keeping the last of equals would be wrong too.
#[tokio::test]
async fn compaction_keeps_the_edit_that_counted_not_the_one_from_before_the_add() {
    let db = Database::new(":memory:").await.unwrap();
    let [list, _, add, ..] = &setup()[..] else {
        unreachable!()
    };
    let rename = |title: &str| Mutation::ItemSet {
        id: ITEMS[0],
        list_id: LISTS[0],
        field: ItemField::Title(title.into()),
        updated_at: 200,
    };
    for m in [list, &rename("a"), add, &rename("b"), &rename("a")] {
        db.apply_mutation(m, 0, "d", 0).await.unwrap();
    }
    db.compact(COMPACT_AFTER_MS + 1, COMPACT_AFTER_MS, 0).await.unwrap();
    let mut replayed = State::default();
    for (mutation, _) in db.mutations_after(LISTS[0], 0).await.unwrap() {
        replayed.apply(&mutation);
    }
    assert_eq!(replayed.items[0].title, "b");
    assert_eq!(db.get_item(ITEMS[0]).await.unwrap().unwrap().title, "b");
}

#[tokio::test]
async fn compaction_ignores_an_edit_from_before_an_add_that_is_no_longer_logged() {
    let db = Database::new(":memory:").await.unwrap();
    let [list, _, add, ..] = &setup()[..] else {
        unreachable!()
    };
    let rename = |title: &str, updated_at| Mutation::ItemSet {
        id: ITEMS[0],
        list_id: LISTS[0],
        field: ItemField::Title(title.into()),
        updated_at,
    };
    let now = 2 * COMPACT_AFTER_MS;
    // The clock was set back between the first edit and the add.
    for (m, at) in [
        (list, 0),
        (&rename("before", 300), COMPACT_AFTER_MS - 1),
        (add, 0),
        (&rename("after", 200), COMPACT_AFTER_MS - 1),
        (add, now),
    ] {
        db.apply_mutation(m, at, "d", 0).await.unwrap();
    }
    for _ in 0..2 {
        db.compact(now, COMPACT_AFTER_MS, now - 1).await.unwrap();
    }
    let floor = db.compaction_floor(LISTS[0]).await.unwrap();
    assert_eq!(floor, 3, "the add");
    let mut away = State::default();
    away.apply(add);
    for (mutation, _) in db.mutations_after(LISTS[0], floor).await.unwrap() {
        away.apply(&mutation);
    }
    assert_eq!(away.items[0].title, "after");
}

/// A device that lost the answer sends its changes again, the adds included.
#[tokio::test]
async fn compaction_drops_what_was_sent_twice() {
    let db = Database::new(":memory:").await.unwrap();
    let [list, _, add, ..] = &setup()[..] else {
        unreachable!()
    };
    let edit = Mutation::ItemSet {
        id: ITEMS[0],
        list_id: LISTS[0],
        field: ItemField::Title("a".into()),
        updated_at: 200,
    };
    let newest = Mutation::ListSet {
        id: LISTS[0],
        field: ListField::Name("b".into()),
        updated_at: 200,
    };
    for m in [list, add, &edit, add, &edit, &newest] {
        db.apply_mutation(m, 0, "d", 0).await.unwrap();
    }
    let stats = db.compact(COMPACT_AFTER_MS + 1, COMPACT_AFTER_MS, 0).await.unwrap();
    assert_eq!(stats.superseded, 1);
}

/// What a device without a cursor is sent.
async fn first_sync(state: AppState) -> Vec<Mutation> {
    let body = serde_json::json!({ "mutations": [], "since": null, "protocol": shared::PROTOCOL_VERSION });
    let request = Request::post("/api/sync")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let app = build_router(state, RouterOptions::default());
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice::<SyncResponse>(&body).unwrap().mutations
}

#[tokio::test]
async fn without_token_checks_a_new_device_gets_what_the_log_no_longer_holds() {
    let mut state = AppState::new(Database::new(":memory:").await.unwrap());
    state.auth_required = false;
    let db = state.db.clone();
    for m in setup() {
        db.apply_mutation(&m, 0, "d", 0).await.unwrap();
    }
    db.compact(COMPACT_AFTER_MS + 1, COMPACT_AFTER_MS, 1).await.unwrap();
    let rename = Mutation::ItemSet {
        id: ITEMS[0],
        list_id: LISTS[0],
        field: ItemField::Title("renamed".into()),
        updated_at: 200,
    };
    db.apply_mutation(&rename, COMPACT_AFTER_MS, "d", 0).await.unwrap();
    assert_eq!(db.mutations_after_any_list(0).await.unwrap().len(), 1);

    let mut device = State::default();
    for mutation in &first_sync(state).await {
        device.apply(mutation);
    }
    assert_eq!(device.sorted(), on_server(&db).await);
}

#[tokio::test]
async fn without_token_checks_a_device_that_lost_its_cursor_gets_changes_to_what_it_still_holds() {
    let mut state = AppState::new(Database::new(":memory:").await.unwrap());
    state.auth_required = false;
    let db = state.db.clone();
    let mut device = State::default();
    for m in setup() {
        db.apply_mutation(&m, 0, "d", 0).await.unwrap();
        device.apply(&m);
    }
    let missed = [
        Mutation::ItemSet {
            id: ITEMS[0],
            list_id: LISTS[0],
            field: ItemField::Title("renamed".into()),
            updated_at: 200,
        },
        Mutation::ListSet {
            id: LISTS[0],
            field: ListField::Name("renamed".into()),
            updated_at: 200,
        },
    ];
    for m in &missed {
        db.apply_mutation(m, 0, "d", 0).await.unwrap();
    }

    for mutation in &first_sync(state).await {
        device.apply(mutation);
    }
    assert_eq!(device.sorted(), on_server(&db).await);
}
