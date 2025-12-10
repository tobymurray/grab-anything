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
}

impl Config {
    /// Load configuration from environment variables
    pub fn from_env() -> anyhow::Result<Self> {
        let bind_address = std::env::var("BIND_ADDRESS")
            .unwrap_or_else(|_| "0.0.0.0:3000".to_string())
            .parse()
            .map_err(|e| anyhow::anyhow!("Invalid BIND_ADDRESS format: {}", e))?;

        let database_url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "sqlite:grocery.db".to_string());

        let cors_origins = std::env::var("CORS_ORIGINS")
            .unwrap_or_else(|_| "http://localhost:8080".to_string())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let static_files_path = std::env::var("STATIC_FILES_PATH")
            .unwrap_or_else(|_| "../frontend/dist".to_string());

        Ok(Config {
            bind_address,
            database_url,
            cors_origins,
            static_files_path,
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

        // Warn about binding to all interfaces
        if self.bind_address.ip().is_unspecified() {
            tracing::warn!(
                "⚠️  Binding to 0.0.0.0 (all interfaces) on port {}. \
                 Make sure this is behind a reverse proxy in production!",
                self.bind_address.port()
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
    }
}
