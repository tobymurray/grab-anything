use std::net::SocketAddr;

#[derive(Debug, Clone)]
pub struct Config {
    /// Server bind address (e.g., "0.0.0.0:3000")
    pub bind_address: SocketAddr,

    /// Database URL (e.g., "sqlite:grocery.db")
    pub database_url: String,

    /// Allowed CORS origins (e.g., "http://localhost:8080,https://myapp.com")
    pub cors_origins: Vec<String>,

    /// Path to serve static files from
    pub static_files_path: String,

    pub auth_required: bool,
    pub rate_limit_per_minute: u32,
    pub rate_limit_unauth_per_minute: u32,
    /// WebSocket connections one client may hold open; 0 disables the cap.
    pub ws_max_connections_per_client: u32,
    pub trust_proxy_headers: bool,
    /// Mutation log rows older than this are pruned; 0 keeps the whole log.
    pub mutation_retention_days: u32,
    /// Seconds between compaction passes; 0 disables compaction.
    pub compaction_interval_secs: u32,
}

impl Config {
    /// Load configuration from environment variables
    pub fn from_env() -> anyhow::Result<Self> {
        let bind_address = std::env::var("BIND_ADDRESS")
            .unwrap_or_else(|_| "0.0.0.0:3000".to_string())
            .parse()
            .map_err(|e| anyhow::anyhow!("Invalid BIND_ADDRESS format: {}", e))?;

        let database_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite:grocery.db".to_string());

        let cors_origins = std::env::var("CORS_ORIGINS")
            .unwrap_or_else(|_| "http://localhost:8080".to_string())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let static_files_path = std::env::var("STATIC_FILES_PATH").unwrap_or_else(|_| "../frontend/dist".to_string());

        let auth_required = std::env::var("BOOTSTRAP_AUTH")
            .map(|v| v.to_lowercase() != "off")
            .unwrap_or(true);

        let rate_limit_per_minute = parse_u32_env("RATE_LIMIT_PER_MINUTE", 600)?;
        let rate_limit_unauth_per_minute = parse_u32_env("RATE_LIMIT_UNAUTH_PER_MINUTE", 60)?;
        let ws_max_connections_per_client = parse_u32_env("WS_MAX_CONNECTIONS_PER_CLIENT", 50)?;
        let trust_proxy_headers = std::env::var("TRUST_PROXY_HEADERS")
            .map(|v| matches!(v.to_lowercase().as_str(), "on" | "true" | "1" | "yes"))
            .unwrap_or(false);
        let mutation_retention_days = parse_u32_env("MUTATION_RETENTION_DAYS", 30)?;
        let compaction_interval_secs = parse_u32_env("COMPACTION_INTERVAL_SECS", 3600)?;

        Ok(Config {
            bind_address,
            database_url,
            cors_origins,
            static_files_path,
            auth_required,
            rate_limit_per_minute,
            rate_limit_unauth_per_minute,
            ws_max_connections_per_client,
            trust_proxy_headers,
            mutation_retention_days,
            compaction_interval_secs,
        })
    }

    /// Validate configuration and log warnings
    pub fn validate(&self) -> anyhow::Result<()> {
        // Validate database URL format
        if !self.database_url.starts_with("sqlite:") {
            anyhow::bail!(
                "Invalid DATABASE_URL: must start with 'sqlite:'. Got: {}",
                self.database_url
            );
        }

        // Warn about permissive CORS in production
        if self.cors_origins.iter().any(|o| o == "*") {
            tracing::warn!(
                "⚠️  CORS_ORIGINS set to '*' - this allows all origins! \
                 This is insecure for production. Set specific origins instead."
            );
        }

        // Warn about auth bypass
        if !self.auth_required {
            tracing::warn!(
                "⚠️  BOOTSTRAP_AUTH=off — authentication bypassed. Set to 'on' after all devices have tokens."
            );
        }

        if self.rate_limit_per_minute == 0 || self.rate_limit_unauth_per_minute == 0 {
            tracing::warn!(
                "⚠️  Rate limiting disabled (RATE_LIMIT_PER_MINUTE={}, RATE_LIMIT_UNAUTH_PER_MINUTE={}). \
                 Make sure a reverse proxy limits requests instead.",
                self.rate_limit_per_minute,
                self.rate_limit_unauth_per_minute
            );
        }

        if !self.trust_proxy_headers && self.bind_address.ip().is_loopback() {
            tracing::info!(
                "ℹ️  Bound to loopback without TRUST_PROXY_HEADERS=on: every client behind the proxy \
                 shares one rate-limit bucket. Set TRUST_PROXY_HEADERS=on if a reverse proxy sets X-Forwarded-For."
            );
        }

        if self.bind_address.ip().is_unspecified() {
            tracing::warn!(
                "⚠️  Binding to 0.0.0.0 (all interfaces) on port {}. \
                 Make sure this is behind a reverse proxy in production!",
                self.bind_address.port()
            );
        }

        // Warn if the static files directory doesn't exist — ServeDir silently serves nothing
        if !std::path::Path::new(&self.static_files_path).is_dir() {
            tracing::warn!(
                "⚠️  STATIC_FILES_PATH '{}' does not exist or is not a directory. \
                 The backend ServeDir fallback will serve nothing. \
                 Set STATIC_FILES_PATH to the frontend dist directory, \
                 or ensure a reverse proxy handles static files.",
                self.static_files_path
            );
        }

        Ok(())
    }

    /// Print configuration summary
    pub fn print_summary(&self) {
        tracing::info!("📋 Configuration:");
        tracing::info!("   Bind address: {}", self.bind_address);
        tracing::info!("   Database: {}", self.database_url);
        tracing::info!("   CORS origins: {:?}", self.cors_origins);
        tracing::info!("   Static files: {}", self.static_files_path);
        tracing::info!("   Auth required: {}", self.auth_required);
        tracing::info!(
            "   Rate limits: {}/min general, {}/min unauthenticated, {} WebSockets per client, trust proxy headers: {}",
            self.rate_limit_per_minute,
            self.rate_limit_unauth_per_minute,
            self.ws_max_connections_per_client,
            self.trust_proxy_headers
        );
        tracing::info!(
            "   Mutation log: retention {} days, compaction every {} s",
            self.mutation_retention_days,
            self.compaction_interval_secs
        );
    }
}

fn parse_u32_env(name: &str, default: u32) -> anyhow::Result<u32> {
    match std::env::var(name) {
        Ok(v) => v
            .trim()
            .parse::<u32>()
            .map_err(|e| anyhow::anyhow!("Invalid {name}: {e}")),
        Err(_) => Ok(default),
    }
}
