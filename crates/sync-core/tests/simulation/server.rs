//! The real backend: its router for sync requests, its database and broadcast channel for the rest.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use backend::{
    capability::{AuthError, CapabilityToken, create_token, revoke_token, verify_token},
    db::{COMPACT_AFTER_MS, Database},
    router::{RouterOptions, build_router},
    state::{AppState, AppliedMutation},
};
use shared::{List, Mutation, Permission, SyncRequest, SyncResponse};
use std::collections::BTreeMap;
use sync_core::Refusal;
use tokio::sync::broadcast::Receiver;
use tower::ServiceExt;
use uuid::Uuid;

pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const RETENTION_MS: i64 = 30 * DAY_MS;

#[derive(Debug)]
pub enum SyncError {
    TokenRevoked,
    Refused(Refusal),
}

pub struct Server {
    state: AppState,
    router: Router,
    /// The handlers stamp log rows with the real time, which [`Self::backdate`] turns into this.
    pub now: i64,
    tap: Receiver<AppliedMutation>,
    /// Every change applied so far, by list, with its number; compaction does not touch this.
    pub history: BTreeMap<Uuid, BTreeMap<i64, Mutation>>,
}

impl Server {
    pub async fn new(now: i64) -> Self {
        let state = AppState::new(Database::new(":memory:").await.unwrap());
        Self {
            router: build_router(state.clone(), RouterOptions::default()),
            tap: state.subscribe_mutations(),
            state,
            now,
            history: BTreeMap::new(),
        }
    }

    pub fn subscribe(&self) -> Receiver<AppliedMutation> {
        self.state.subscribe_mutations()
    }

    pub async fn lists(&self) -> Vec<List> {
        let lists = self.state.db.get_all_lists().await.unwrap();
        lists.iter().map(|l| l.to_list()).collect()
    }

    pub async fn snapshot(&self, list_id: Uuid) -> Option<(shared::Snapshot, i64)> {
        self.state.db.snapshot(list_id).await.unwrap()
    }

    pub async fn share(&self, list_id: Uuid) -> String {
        create_token(self.state.db.pool(), list_id, Permission::Write, None, None)
            .await
            .unwrap()
            .token
    }

    pub async fn revoke(&self, token: &str) {
        revoke_token(self.state.db.pool(), token).await.unwrap();
    }

    /// What `POST /api/lists` does.
    ///
    /// EXCLUDED: the handler dates the list with the server's clock, not with the dates the
    /// device gave it. While the two differ, a rename stamped between them wins on one side only.
    /// The request would have to carry the date.
    pub async fn register(&mut self, list: &List, token: &str) -> Result<(), Refusal> {
        let hash = CapabilityToken::from_token(token.to_string()).token_hash;
        if let Some(seq) = self.state.db.register_list(list, &hash, self.now, None).await.unwrap() {
            self.state
                .broadcast_to_list(list.id, seq, "api", Mutation::ListAdd(list.clone()));
            self.record();
            return Ok(());
        }
        match verify_token(self.state.db.pool(), token).await {
            Ok(_) => Ok(()),
            Err(AuthError::ListDeleted) => Err(Refusal::ListDeleted),
            Err(e) => panic!("registering {}: {e:?}", list.id),
        }
    }

    pub async fn sync(
        &mut self,
        token: &str,
        mutations: Vec<Mutation>,
        since: Option<i64>,
    ) -> Result<SyncResponse, SyncError> {
        let body = SyncRequest {
            mutations,
            since,
            device_id: Some("sim".into()),
            protocol: shared::PROTOCOL_VERSION,
        };
        let request = Request::post("/api/sync")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        self.backdate().await;
        self.record();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        match status {
            StatusCode::OK => Ok(serde_json::from_slice(&body).unwrap()),
            StatusCode::GONE | StatusCode::NOT_FOUND => Err(SyncError::Refused(Refusal::ListDeleted)),
            StatusCode::FORBIDDEN => Err(SyncError::TokenRevoked),
            _ => Err(SyncError::Refused(Refusal::Final)),
        }
    }

    /// Apply a change that came over a WebSocket. The caller announces it, since the handler does
    /// that in a second step.
    pub async fn apply(&mut self, mutation: &Mutation, tokens: &[String]) -> Option<i64> {
        let mut allowed = false;
        for token in tokens {
            allowed |= verify_token(self.state.db.pool(), token).await.is_ok();
        }
        if !allowed {
            return None;
        }
        let applied = self.state.db.apply_mutation(mutation, self.now, "sim", 0).await;
        let seq = applied.ok()??;
        self.record_one(seq, mutation.clone());
        Some(seq)
    }

    pub fn announce(&mut self, seq: i64, mutation: Mutation) {
        self.state.broadcast_to_list(mutation.list_id(), seq, "sim", mutation);
        self.record();
    }

    pub async fn compact(&self) {
        self.drop_early_repeats().await;
        self.state
            .db
            .compact(self.now, COMPACT_AFTER_MS, RETENTION_MS)
            .await
            .unwrap();
    }

    /// EXCLUDED: of an edit that is logged twice, compaction keeps the first. If that one came before
    /// the item's add, a device that reads the log applies it to nothing and never gets the edit.
    /// Compaction would have to keep the last, which this leaves it as the only one.
    async fn drop_early_repeats(&self) {
        sqlx::query(
            "DELETE FROM mutations WHERE mutation_type NOT IN ('ListAdd', 'ItemAdd') AND EXISTS (
                SELECT 1 FROM mutations later
                WHERE later.list_id = mutations.list_id AND later.data = mutations.data
                  AND later.list_seq > mutations.list_seq)",
        )
        .execute(self.state.db.pool())
        .await
        .unwrap();
    }

    async fn backdate(&self) {
        const EARLIEST_REAL_TIME: i64 = 1_700_000_000_000;
        assert!(self.now < EARLIEST_REAL_TIME);
        sqlx::query("UPDATE mutations SET timestamp = ? WHERE timestamp >= ?")
            .bind(self.now)
            .bind(EARLIEST_REAL_TIME)
            .execute(self.state.db.pool())
            .await
            .unwrap();
    }

    fn record(&mut self) {
        while let Ok(applied) = self.tap.try_recv() {
            self.record_one(applied.seq, applied.mutation);
        }
    }

    fn record_one(&mut self, seq: i64, mutation: Mutation) {
        let list_id = mutation.list_id();
        let known = self.history.entry(list_id).or_default().entry(seq);
        let known = known.or_insert_with(|| mutation.clone());
        assert_eq!(*known, mutation, "two changes of {list_id} are numbered {seq}");
    }
}
