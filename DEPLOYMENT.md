# Deployment Guide

This guide explains how to configure and deploy the Grab Anything PWA.

## Configuration

### Backend Configuration

The backend is configured via environment variables. Create a `.env` file in the project root:

```bash
cp .env.example .env
```

Edit `.env` with your production values:

```env
# Production example
BIND_ADDRESS=0.0.0.0:3000
DATABASE_URL=sqlite:/var/lib/grab-anything/production.db
CORS_ORIGINS=https://grab-anything.com,https://www.grab-anything.com
STATIC_FILES_PATH=/var/www/grab-anything/dist
RUST_LOG=backend=info,tower_http=warn
```

**Important settings for production:**

- `BIND_ADDRESS`: Use `0.0.0.0` to accept connections from all interfaces, but put behind a reverse proxy (nginx, caddy, etc.)
- `CORS_ORIGINS`: Set to your actual domain(s), NEVER use `*` in production
- `DATABASE_URL`: Use an absolute path for the database in production
- `RUST_LOG`: Use `info` or `warn` level to reduce log spam

### Frontend Configuration

The frontend is configured at **build time** via environment variables:

```bash
cp .env.frontend.example .env.frontend
```

Edit `.env.frontend`:

```env
# Production example
API_URL=https://api.grab-anything.com
ENVIRONMENT=production
```

To build with custom configuration:

```bash
# Load environment variables and build
export $(cat .env.frontend | xargs)
trunk build --release
```

**Or use a build script:**

```bash
#!/bin/bash
# build-frontend.sh
source .env.frontend
trunk build --release
```

## Development

### Backend

```bash
# Uses .env file automatically
cargo run -p backend
```

The backend will:
- ✅ Load configuration from `.env`
- ✅ Validate settings and warn about security issues
- ✅ Print configuration summary on startup
- ✅ Show clear errors if misconfigured

### Frontend

```bash
# Development mode (uses defaults)
trunk serve

# Or with custom API URL
API_URL=http://localhost:3000 trunk serve
```

## Production Deployment

### 1. Build Frontend

```bash
# Set production environment variables
export API_URL=https://api.yourdomain.com
export ENVIRONMENT=production

# Build optimized frontend
cd crates/frontend
trunk build --release

# Output will be in dist/
```

### 2. Build Backend

```bash
# Build optimized backend
cargo build --release -p backend

# Binary will be at: target/release/backend
```

### 3. Deploy

**Option A: Single server (serves both frontend and backend)**

```bash
# Copy frontend to backend's static files directory
mkdir -p /var/www/grab-anything
cp -r crates/frontend/dist/* /var/www/grab-anything/

# Create .env for backend
cat > /etc/grab-anything/.env << EOF
BIND_ADDRESS=0.0.0.0:3000
DATABASE_URL=sqlite:/var/lib/grab-anything/production.db
CORS_ORIGINS=https://yourdomain.com
STATIC_FILES_PATH=/var/www/grab-anything
RUST_LOG=backend=info
EOF

# Run backend (it serves frontend as static files)
cd /etc/grab-anything
/usr/local/bin/backend
```

**Option B: Separate frontend and backend servers**

Backend:
```bash
# .env
BIND_ADDRESS=0.0.0.0:3000
CORS_ORIGINS=https://frontend.yourdomain.com
STATIC_FILES_PATH=/dev/null  # Not serving frontend
```

Frontend (nginx):
```nginx
server {
    listen 80;
    server_name yourdomain.com;

    root /var/www/grab-anything;
    index index.html;

    location / {
        try_files $uri $uri/ /index.html;
    }

    # Proxy API requests to backend
    location /api/ {
        proxy_pass http://backend:3000;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
    }
}
```

### 4. Systemd Service (Linux)

```ini
# /etc/systemd/system/grab-anything.service
[Unit]
Description=Grab Anything Backend
After=network.target

[Service]
Type=simple
User=grab-anything
WorkingDirectory=/etc/grab-anything
EnvironmentFile=/etc/grab-anything/.env
ExecStart=/usr/local/bin/backend
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

Enable and start:
```bash
systemctl enable grab-anything
systemctl start grab-anything
systemctl status grab-anything
```

## Troubleshooting

### WebSocket Connection Issues

**Symptom:** Console shows "WEBSOCKET CONNECTION FAILED"

**Check:**
1. Backend is running and accessible
2. Frontend `API_URL` matches backend address
3. CORS origins include frontend domain
4. Firewall allows WebSocket connections
5. Reverse proxy (if used) supports WebSocket upgrades

**Debug commands:**
```bash
# Test backend health
curl http://backend:3000/health

# Test WebSocket (websocat tool)
websocat ws://backend:3000/api/ws

# Check backend logs
journalctl -u grab-anything -f
```

### CORS Errors

**Symptom:** Browser console shows "CORS policy" errors

**Fix:**
1. Add frontend domain to `CORS_ORIGINS`
2. Restart backend
3. Clear browser cache

### Configuration Not Loading

**Symptom:** Backend uses wrong settings

**Check:**
1. `.env` file exists in working directory
2. Variables have correct names (case-sensitive)
3. No syntax errors in `.env` file
4. Backend logs show "Configuration:" on startup

## Monitoring

The backend logs all important events:

```
🚀 Starting Grab Anything Backend
📋 Configuration:
   Bind address: 0.0.0.0:3000
   Database: sqlite:production.db
   CORS origins: ["https://yourdomain.com"]
   Static files: /var/www/grab-anything
✅ Database initialized successfully
✅ Server running at http://0.0.0.0:3000
📡 WebSocket endpoint: ws://0.0.0.0:3000/api/ws
🎯 Ready to accept connections!
```

Watch logs for:
- ⚠️ Warnings about insecure settings
- ❌ Connection errors
- 📡 WebSocket connection/disconnection events
