use leptos::prelude::*;

/// Application configuration
/// Can be toggled at runtime or set via environment variables
#[derive(Clone, Copy, Debug)]
pub struct AppConfig {
    /// Enable/disable server sync (fetch and push)
    pub enable_server_sync: RwSignal<bool>,
    /// Sync interval in milliseconds
    pub sync_interval_ms: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        // Check environment variable or localStorage for default
        let enable_sync = Self::get_sync_preference();

        web_sys::console::log_1(
            &format!(
                "🔧 Config: Server sync is {}",
                if enable_sync { "ENABLED" } else { "DISABLED" }
            )
            .into(),
        );

        Self {
            enable_server_sync: RwSignal::new(enable_sync),
            sync_interval_ms: 5000,
        }
    }
}

impl AppConfig {
    pub fn new(enable_server_sync: bool) -> Self {
        Self {
            enable_server_sync: RwSignal::new(enable_server_sync),
            sync_interval_ms: 5000,
        }
    }

    /// Get sync preference from localStorage or default to true
    fn get_sync_preference() -> bool {
        if let Some(window) = web_sys::window()
            && let Ok(Some(storage)) = window.local_storage()
            && let Ok(Some(value)) = storage.get_item("enable_server_sync")
        {
            return value == "true";
        }
        // Default to true (sync enabled)
        true
    }

    /// Save sync preference to localStorage
    pub fn save_sync_preference(&self, enabled: bool) {
        if let Some(window) = web_sys::window()
            && let Ok(Some(storage)) = window.local_storage()
        {
            let _ = storage.set_item("enable_server_sync", if enabled { "true" } else { "false" });
            web_sys::console::log_1(&format!("💾 Saved sync preference: {}", enabled).into());
        }
    }

    /// Toggle server sync on/off
    pub fn toggle_server_sync(&self) {
        self.enable_server_sync.update(|enabled| {
            *enabled = !*enabled;
            self.save_sync_preference(*enabled);
            web_sys::console::log_1(
                &format!(
                    "🔄 Server sync toggled: {}",
                    if *enabled { "ON" } else { "OFF" }
                )
                .into(),
            );
        });
    }

    /// Set server sync explicitly
    pub fn set_server_sync(&self, enabled: bool) {
        self.enable_server_sync.set(enabled);
        self.save_sync_preference(enabled);
    }
}
