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
        let ws_url = option_env!("WS_URL").map(|s| s.to_string()).unwrap_or_else(|| {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_config(api_url: &'static str, ws_url: &str) -> FrontendConfig {
        FrontendConfig {
            api_url,
            ws_url: ws_url.to_string(),
            environment: "test",
        }
    }

    #[test]
    fn test_api_endpoint_no_leading_slash() {
        let config = make_config("http://localhost:3000", "ws://localhost:3000");
        assert_eq!(config.api_endpoint("sync"), "http://localhost:3000/api/sync");
    }

    #[test]
    fn test_api_endpoint_strips_leading_slash() {
        let config = make_config("http://localhost:3000", "ws://localhost:3000");
        assert_eq!(config.api_endpoint("/sync"), "http://localhost:3000/api/sync");
    }

    #[test]
    fn test_api_endpoint_nested_path() {
        let config = make_config("http://localhost:3000", "ws://localhost:3000");
        assert_eq!(
            config.api_endpoint("lists/abc/tokens"),
            "http://localhost:3000/api/lists/abc/tokens"
        );
    }

    #[test]
    fn test_ws_endpoint_format() {
        let config = make_config("http://localhost:3000", "ws://localhost:3000");
        assert_eq!(config.ws_endpoint(), "ws://localhost:3000/api/ws");
    }

    #[test]
    fn test_http_to_ws_url_derivation() {
        let api_url = "http://example.com";
        let ws_url = api_url.replace("http://", "ws://").replace("https://", "wss://");
        assert_eq!(ws_url, "ws://example.com");
    }

    #[test]
    fn test_https_to_wss_url_derivation() {
        let api_url = "https://example.com";
        let ws_url = api_url.replace("http://", "ws://").replace("https://", "wss://");
        assert_eq!(ws_url, "wss://example.com");
    }
}
