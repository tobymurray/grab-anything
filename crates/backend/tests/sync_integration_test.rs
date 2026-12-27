use backend::db::Database;
use shared::{Item, ItemField, List, ListField, Mutation};
use uuid::Uuid;

/// Helper to create an in-memory SQLite database for testing
async fn create_test_db() -> Database {
    Database::new(":memory:").await.expect("Failed to create test database")
}

#[tokio::test]
async fn test_list_must_exist_before_items() {
    let db = create_test_db().await;
    let list_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();

    // Try to add an item BEFORE the list exists
    let item_mutation = Mutation::ItemAdd(Item {
        id: item_id,
        list_id,
        title: "Item".to_string(),
        completed: false,
        position: "a0".to_string(),
        notes: String::new(),
        updated_at: 100,
        field_times: shared::FieldTimes::all(100),
    });

    let result = db.apply_mutation(&item_mutation, 100, "test-device", 0).await;

    // Should fail with foreign key error
    assert!(
        result.is_err(),
        "Adding item before list should fail with foreign key error"
    );
    assert!(
        result.unwrap_err().to_string().contains("does not exist"),
        "Error should mention list does not exist"
    );
}

#[tokio::test]
async fn test_dependency_ordered_sync_succeeds() {
    let db = create_test_db().await;
    let list_id = Uuid::new_v4();
    let item1_id = Uuid::new_v4();
    let item2_id = Uuid::new_v4();

    // Simulate client sending dependency-ordered mutations
    let mutations = [
        // Step 1: Create the list FIRST
        Mutation::ListAdd(List {
            id: list_id,
            name: "Shopping".to_string(),
            created_at: 100,
            updated_at: 100,
            position: "a0".to_string(),
            is_default: false,
        }),
        // Step 2: Add items AFTER list exists
        Mutation::ItemAdd(Item {
            id: item1_id,
            list_id,
            title: "Milk".to_string(),
            completed: false,
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: 101,
            field_times: shared::FieldTimes::all(101),
        }),
        Mutation::ItemAdd(Item {
            id: item2_id,
            list_id,
            title: "Eggs".to_string(),
            completed: false,
            position: "a1".to_string(),
            notes: String::new(),
            updated_at: 102,
            field_times: shared::FieldTimes::all(102),
        }),
        // Step 3: Update items
        Mutation::ItemSet {
            id: item1_id,
            list_id,
            field: ItemField::Completed(true),
            updated_at: 103,
        },
        Mutation::ItemSet {
            id: item2_id,
            list_id,
            field: ItemField::Title("Dozen Eggs".to_string()),
            updated_at: 104,
        },
    ];

    // Apply mutations in order (simulating sync handler)
    for (idx, mutation) in mutations.iter().enumerate() {
        let timestamp = 100 + idx as i64;
        let result = db.apply_mutation(mutation, timestamp, "test-device", idx as i64).await;

        assert!(
            result.is_ok(),
            "Mutation {} ({}) should succeed: {:?}",
            idx,
            mutation.mutation_type(),
            result.err()
        );
    }

    // Verify final state
    let lists = db.get_all_lists().await.unwrap();
    assert_eq!(lists.len(), 1, "Should have 1 list (no default list auto-created)");

    let list = db.get_list(list_id).await.unwrap();
    assert!(list.is_some(), "List should exist");
    assert_eq!(list.unwrap().name, "Shopping");

    let items = db.get_items_for_list(list_id).await.unwrap();
    assert_eq!(items.len(), 2, "Should have 2 items");

    // Check item 1 (completed)
    let item1 = items.iter().find(|i| i.id == item1_id).unwrap();
    assert_eq!(item1.title, "Milk");
    assert!(item1.completed, "Item 1 should be completed");

    // Check item 2 (updated title)
    let item2 = items.iter().find(|i| i.id == item2_id).unwrap();
    assert_eq!(item2.title, "Dozen Eggs", "Item 2 title should be updated");
    assert!(!item2.completed);
}

#[tokio::test]
async fn test_out_of_order_mutations_fail() {
    let db = create_test_db().await;
    let list_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();

    // Simulate client sending mutations OUT OF ORDER (bug scenario)
    let mutations = [
        // WRONG: Item BEFORE list
        Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Milk".to_string(),
            completed: false,
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: 100,
            field_times: shared::FieldTimes::all(100),
        }),
        // List comes second (too late!)
        Mutation::ListAdd(List {
            id: list_id,
            name: "Shopping".to_string(),
            created_at: 100,
            updated_at: 100,
            position: "a0".to_string(),
            is_default: false,
        }),
    ];

    // Apply mutations in this wrong order
    let result = db.apply_mutation(&mutations[0], 100, "test-device", 0).await;

    // First mutation (ItemAdd) should FAIL
    assert!(result.is_err(), "Out-of-order sync should fail with foreign key error");

    // Second mutation (ListAdd) would succeed if we tried it
    let result = db.apply_mutation(&mutations[1], 101, "test-device", 1).await;
    assert!(result.is_ok(), "List creation should succeed");

    // But the item was never created
    let items = db.get_items_for_list(list_id).await.unwrap();
    assert_eq!(items.len(), 0, "Item should not exist due to failed insertion");
}

#[tokio::test]
async fn test_idempotent_mutations() {
    let db = create_test_db().await;
    let list_id = Uuid::new_v4();

    let list_mutation = Mutation::ListAdd(List {
        id: list_id,
        name: "Test".to_string(),
        created_at: 100,
        updated_at: 100,
        position: "a0".to_string(),
        is_default: false,
    });

    // Apply the same mutation 3 times
    for i in 0..3 {
        let result = db.apply_mutation(&list_mutation, 100, "test-device", i).await;
        assert!(result.is_ok(), "Idempotent mutation {} should succeed", i);
    }

    // Should still have only 1 list (no default list auto-created)
    let lists = db.get_all_lists().await.unwrap();
    assert_eq!(
        lists.len(),
        1,
        "Applying same ListAdd 3 times should only create 1 list"
    );
}

#[tokio::test]
async fn test_delete_list_cascades_to_items() {
    let db = create_test_db().await;
    let list_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();

    // Create list and item
    let mutations = [
        Mutation::ListAdd(List {
            id: list_id,
            name: "Shopping".to_string(),
            created_at: 100,
            updated_at: 100,
            position: "a0".to_string(),
            is_default: false,
        }),
        Mutation::ItemAdd(Item {
            id: item_id,
            list_id,
            title: "Milk".to_string(),
            completed: false,
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: 100,
            field_times: shared::FieldTimes::all(100),
        }),
    ];

    for (idx, mutation) in mutations.iter().enumerate() {
        db.apply_mutation(mutation, 100 + idx as i64, "test-device", idx as i64)
            .await
            .unwrap();
    }

    // Verify both exist
    assert!(db.get_list(list_id).await.unwrap().is_some());
    assert_eq!(db.get_items_for_list(list_id).await.unwrap().len(), 1);

    // Delete the list
    let delete_mutation = Mutation::ListDelete(list_id);
    db.apply_mutation(&delete_mutation, 200, "test-device", 2)
        .await
        .unwrap();

    // List should be deleted
    assert!(db.get_list(list_id).await.unwrap().is_none(), "List should be deleted");

    // Items should be CASCADE deleted
    assert_eq!(
        db.get_items_for_list(list_id).await.unwrap().len(),
        0,
        "Items should be cascade deleted"
    );

    // Tombstone should exist
    assert!(
        db.is_list_deleted(list_id).await.unwrap(),
        "Tombstone should prevent resurrection"
    );
}

#[tokio::test]
async fn test_tombstone_prevents_resurrection() {
    let db = create_test_db().await;
    let list_id = Uuid::new_v4();

    // Create and delete a list
    let mutations = [
        Mutation::ListAdd(List {
            id: list_id,
            name: "Deleted List".to_string(),
            created_at: 100,
            updated_at: 100,
            position: "a0".to_string(),
            is_default: false,
        }),
        Mutation::ListDelete(list_id),
    ];

    for (idx, mutation) in mutations.iter().enumerate() {
        db.apply_mutation(mutation, 100 + idx as i64, "test-device", idx as i64)
            .await
            .unwrap();
    }

    // Try to add an item to the deleted list
    let item_mutation = Mutation::ItemAdd(Item {
        id: Uuid::new_v4(),
        list_id,
        title: "Orphan Item".to_string(),
        completed: false,
        position: "a0".to_string(),
        notes: String::new(),
        updated_at: 200,
        field_times: shared::FieldTimes::all(200),
    });

    let result = db.apply_mutation(&item_mutation, 200, "test-device", 2).await;

    // Should fail due to tombstone check
    assert!(result.is_err(), "Adding item to deleted list should fail");
    assert!(
        result.unwrap_err().to_string().contains("deleted"),
        "Error should mention list is deleted"
    );
}

#[tokio::test]
async fn test_real_world_offline_scenario() {
    let db = create_test_db().await;
    let list_id = Uuid::new_v4();

    // Pre-generate item IDs so we can reference them in later mutations
    let milk_id = Uuid::new_v4();
    let eggs_id = Uuid::new_v4();
    let bread_id = Uuid::new_v4();

    // Simulate user creating a list and adding 3 items while offline,
    // then making edits. All mutations queued locally.
    let offline_mutations = [
        // Create list
        Mutation::ListAdd(List {
            id: list_id,
            name: "Weekend Shopping".to_string(),
            created_at: 1000,
            updated_at: 1000,
            position: "a0".to_string(),
            is_default: false,
        }),
        // Add 3 items
        Mutation::ItemAdd(Item {
            id: milk_id,
            list_id,
            title: "Milk".to_string(),
            completed: false,
            position: "a0".to_string(),
            notes: String::new(),
            updated_at: 1001,
            field_times: shared::FieldTimes::all(1001),
        }),
        Mutation::ItemAdd(Item {
            id: eggs_id,
            list_id,
            title: "Eggs".to_string(),
            completed: false,
            position: "a1".to_string(),
            notes: String::new(),
            updated_at: 1002,
            field_times: shared::FieldTimes::all(1002),
        }),
        Mutation::ItemAdd(Item {
            id: bread_id,
            list_id,
            title: "Bread".to_string(),
            completed: false,
            position: "a2".to_string(),
            notes: String::new(),
            updated_at: 1003,
            field_times: shared::FieldTimes::all(1003),
        }),
        // User completes the milk item
        Mutation::ItemSet {
            id: milk_id,
            list_id,
            field: ItemField::Completed(true),
            updated_at: 1004,
        },
        // User updates list name
        Mutation::ListSet {
            id: list_id,
            field: ListField::Name("Weekend Shopping (Updated)".to_string()),
            updated_at: 1005,
        },
    ];

    // When online, frontend sorts mutations by dependency and syncs
    // (sorting is tested separately, here we assume they're already sorted)

    // Apply all mutations
    for (idx, mutation) in offline_mutations.iter().enumerate() {
        let result = db
            .apply_mutation(mutation, 1000 + idx as i64, "client-device", idx as i64)
            .await;

        assert!(
            result.is_ok(),
            "Real-world offline mutation {} should succeed: {:?}",
            idx,
            result.err()
        );
    }

    // Verify final state
    let list = db.get_list(list_id).await.unwrap().unwrap();
    assert_eq!(list.name, "Weekend Shopping (Updated)");

    let items = db.get_items_for_list(list_id).await.unwrap();
    assert_eq!(items.len(), 3, "Should have 3 items");

    let completed_count = items.iter().filter(|i| i.completed).count();
    assert_eq!(completed_count, 1, "Should have 1 completed item");
}
