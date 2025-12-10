/// Frontend application configuration
/// These values are set at compile time via environment variables
pub struct FrontendConfig {
    /// API base URL (HTTP)
    pub api_url: &'static str,

    /// WebSocket URL (derived from api_url if not explicitly set)
    pub ws_url: String,

    /// Environment (development/production)
    pub environment: &'static str,
}

impl FrontendConfig {
    /// Get the configuration instance
    pub fn get() -> Self {
        // These are set at compile time via build script or environment variables
        let api_url = option_env!("API_URL").unwrap_or("http://localhost:3000");
        let ws_url = option_env!("WS_URL")
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                // Derive WebSocket URL from API URL
                api_url.replace("http://", "ws://").replace("https://", "wss://")
            });
        let environment = option_env!("ENVIRONMENT").unwrap_or("development");

        Self {
            api_url,
            ws_url,
            environment,
        }
    }

    /// Get the full WebSocket endpoint URL
    pub fn ws_endpoint(&self) -> String {
        format!("{}/api/ws", self.ws_url)
    }

    /// Get the full API endpoint URL
    pub fn api_endpoint(&self, path: &str) -> String {
        format!("{}/api/{}", self.api_url, path.trim_start_matches('/'))
    }

    /// Check if running in development mode
    pub fn is_development(&self) -> bool {
        self.environment == "development"
    }

    /// Print configuration for debugging
    pub fn log_config(&self) {
        web_sys::console::log_1(&"📋 Frontend Configuration:".into());
        web_sys::console::log_1(&format!("   Environment: {}", self.environment).into());
        web_sys::console::log_1(&format!("   API URL: {}", self.api_url).into());
        web_sys::console::log_1(&format!("   WebSocket URL: {}", self.ws_endpoint()).into());
    }
}
