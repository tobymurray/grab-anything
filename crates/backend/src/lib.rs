// Library interface for the backend crate
// This allows integration tests and other crates to import backend modules

pub mod capability;
pub mod config;
pub mod db;
pub mod handlers;
pub mod models;
pub mod rate_limit;
pub mod router;
pub mod state;
