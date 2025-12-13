use leptos::{logging::debug_log, prelude::*};

/// Application configuration
/// Can be toggled at runtime in development, always enabled in production
#[derive(Clone, Copy, Debug)]
pub struct AppConfig {
    /// Enable/disable server sync (fetch and push)
    pub enable_server_sync: RwSignal<bool>,
    /// Sync interval in milliseconds
    pub sync_interval_ms: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        // In production, always enable sync. In development, check user preference
        let enable_sync = Self::get_sync_preference();

        debug_log!(
            "🔧 Config: Server sync is {}",
            if enable_sync { "ENABLED" } else { "DISABLED" },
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
    /// In production, always returns true (sync cannot be disabled)
    fn get_sync_preference() -> bool {
        // In production, always enable sync
        let environment = option_env!("ENVIRONMENT").unwrap_or("development");
        if environment == "production" {
            return true;
        }

        // In development, check localStorage preference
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
            debug_log!("💾 Saved sync preference: {}", enabled);
        }
    }

    /// Toggle server sync on/off (only works in development)
    pub fn toggle_server_sync(&self) {
        let environment = option_env!("ENVIRONMENT").unwrap_or("development");
        if environment == "production" {
            debug_log!("⚠️ Cannot toggle sync in production - always enabled");
            return;
        }

        self.enable_server_sync.update(|enabled| {
            *enabled = !*enabled;
            self.save_sync_preference(*enabled);
            debug_log!(
                "🔄 Server sync toggled: {}",
                if *enabled { "ON" } else { "OFF" },
            );
        });
    }

    /// Set server sync explicitly (only works in development)
    pub fn set_server_sync(&self, enabled: bool) {
        let environment = option_env!("ENVIRONMENT").unwrap_or("development");
        if environment == "production" && !enabled {
            debug_log!("⚠️ Cannot disable sync in production");
            return;
        }

        self.enable_server_sync.set(enabled);
        self.save_sync_preference(enabled);
    }
}
