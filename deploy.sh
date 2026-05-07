#!/bin/bash
set -e

# Configuration
REMOTE_USER="toby"
REMOTE_HOST="172.105.96.166"
REMOTE_PATH="/home/toby/grab-anything"
DOMAIN="grabanything.technicallyrural.com"
API_URL="https://$DOMAIN/api"

echo "🚀 Deploying Grab Anything to $REMOTE_HOST"

# Step 1: Build backend
echo ""
echo "📦 Building backend..."
cargo build --release -p backend
BACKEND_BINARY="target/release/backend"

if [ ! -f "$BACKEND_BINARY" ]; then
    echo "❌ Backend binary not found at $BACKEND_BINARY"
    exit 1
fi

echo "✅ Backend built: $(ls -lh $BACKEND_BINARY | awk '{print $5}')"

# Step 2: Build frontend
echo ""
echo "📦 Building frontend..."
cd crates/frontend
API_URL=$API_URL ENVIRONMENT=production trunk build --release

if [ ! -f "dist/index.html" ]; then
    echo "❌ Frontend build failed"
    exit 1
fi

# Compress WASM and JS files
echo ""
echo "🗜️  Compressing assets..."
./scripts/compress-wasm.sh

cd ../..

echo "✅ Frontend built and compressed"

# Step 3: Create deployment package
echo ""
echo "📦 Creating deployment package..."
mkdir -p .deploy/backend
mkdir -p .deploy/frontend

# Copy backend binary
cp $BACKEND_BINARY .deploy/backend/grab-anything-backend

# Copy frontend files
rsync -a crates/frontend/dist/ .deploy/frontend/

echo "✅ Deployment package ready"

# Step 4: Copy to remote server
echo ""
echo "🌐 Copying files to $REMOTE_HOST..."

# Create remote directories
ssh $REMOTE_USER@$REMOTE_HOST "mkdir -p $REMOTE_PATH/{backend,frontend,data,logs}"

# Copy backend
echo "  → Backend binary..."
scp .deploy/backend/grab-anything-backend $REMOTE_USER@$REMOTE_HOST:$REMOTE_PATH/backend/

# Copy frontend
echo "  → Frontend files..."
rsync -az --delete .deploy/frontend/ $REMOTE_USER@$REMOTE_HOST:$REMOTE_PATH/frontend/

# Make backend executable
ssh $REMOTE_USER@$REMOTE_HOST "chmod +x $REMOTE_PATH/backend/grab-anything-backend"

echo "✅ Files copied"

# Step 5: Create/update backend .env
echo ""
echo "⚙️  Configuring backend..."
ssh $REMOTE_USER@$REMOTE_HOST "cat > $REMOTE_PATH/backend/.env << 'EOF'
BIND_ADDRESS=127.0.0.1:5000
DATABASE_URL=sqlite:$REMOTE_PATH/data/grocery_list.db
CORS_ORIGINS=https://$DOMAIN
STATIC_FILES_PATH=$REMOTE_PATH/frontend
RUST_LOG=backend=info,tower_http=info
# Set to 'on' once every device has imported its token via /join/{token}
BOOTSTRAP_AUTH=off
EOF"

echo "✅ Backend configured"

# Step 6: Setup systemd service (if not exists)
echo ""
echo "⚙️  Setting up systemd service..."
ssh $REMOTE_USER@$REMOTE_HOST "sudo tee /etc/systemd/system/grab-anything.service > /dev/null << 'EOF'
[Unit]
Description=Grab Anything Backend API
After=network.target

[Service]
Type=simple
User=$REMOTE_USER
WorkingDirectory=$REMOTE_PATH/backend
Environment=\"BIND_ADDRESS=127.0.0.1:5000\"
Environment=\"DATABASE_URL=sqlite:$REMOTE_PATH/data/grocery_list.db\"
Environment=\"CORS_ORIGINS=https://$DOMAIN\"
Environment=\"STATIC_FILES_PATH=$REMOTE_PATH/frontend\"
Environment=\"RUST_LOG=backend=info,tower_http=info\"
Environment=\"BOOTSTRAP_AUTH=off\"
ExecStart=$REMOTE_PATH/backend/grab-anything-backend
Restart=always
RestartSec=5
StandardOutput=append:$REMOTE_PATH/logs/backend.log
StandardError=append:$REMOTE_PATH/logs/backend-error.log

[Install]
WantedBy=multi-user.target
EOF"

echo "✅ Systemd service configured"

# Step 7: Copy reference Caddyfile (don't overwrite existing)
echo ""
echo "⚙️  Copying Caddyfile reference..."
scp deployment/Caddyfile $REMOTE_USER@$REMOTE_HOST:$REMOTE_PATH/Caddyfile.reference

echo ""
echo "⚠️  MANUAL STEP REQUIRED:"
echo "    Your Caddyfile already has other sites configured."
echo "    Reference config copied to: $REMOTE_PATH/Caddyfile.reference"
echo "    Please merge the grabanything.technicallyrural.com block into /etc/caddy/Caddyfile"
echo ""
echo "    Or run: sudo cp $REMOTE_PATH/Caddyfile.reference /etc/caddy/Caddyfile"
echo "    (This will replace your entire Caddyfile - make sure to backup first!)"
echo ""
read -p "Press Enter when Caddyfile is updated..."

echo "✅ Caddyfile ready"

# Step 8: Enable and restart services
echo ""
echo "🔄 Restarting services..."

ssh $REMOTE_USER@$REMOTE_HOST << 'EOFREMOTE'
# Reload systemd
sudo systemctl daemon-reload

# Enable and restart backend
sudo systemctl enable grab-anything
sudo systemctl restart grab-anything

# Validate and reload Caddy
sudo caddy validate --config /etc/caddy/Caddyfile || exit 1
sudo systemctl reload caddy

# Wait a moment for services to start
sleep 2

# Check backend status
echo ""
echo "Backend status:"
sudo systemctl status grab-anything --no-pager | head -10

# Check Caddy status
echo ""
echo "Caddy status:"
sudo systemctl status caddy --no-pager | head -10

# Test backend health
echo ""
echo "Backend health check:"
curl -f http://127.0.0.1:5000/health && echo " ✅ Backend healthy" || echo " ❌ Backend unhealthy"
EOFREMOTE

# Cleanup
echo ""
echo "🧹 Cleaning up..."
rm -rf .deploy

# External smoke test (runs locally, verifies the public URL is reachable via Caddy)
echo ""
echo "🔍 External smoke test..."
sleep 3
if curl -fs --max-time 10 "https://$DOMAIN/health" > /dev/null; then
    echo "✅ https://$DOMAIN/health is reachable"
else
    echo "❌ https://$DOMAIN/health did not respond — check Caddy config and TLS"
    exit 1
fi

echo ""
echo "✅ Deployment complete!"
echo ""
echo "🌐 Your app is live at: https://$DOMAIN"
echo ""
echo "⚠️  NEXT STEP — Enable auth enforcement:"
echo "    BOOTSTRAP_AUTH is currently 'off'. Once every device has visited the app"
echo "    and obtained a token (via the Share / Join flow), flip it to 'on':"
echo ""
echo "    ssh $REMOTE_USER@$REMOTE_HOST"
echo "    sed -i 's/BOOTSTRAP_AUTH=off/BOOTSTRAP_AUTH=on/' $REMOTE_PATH/backend/.env"
echo "    sudo systemctl restart grab-anything"
echo ""
echo "📊 Check logs:"
echo "  Backend: ssh $REMOTE_USER@$REMOTE_HOST 'tail -f $REMOTE_PATH/logs/backend.log'"
echo "  Caddy:   ssh $REMOTE_USER@$REMOTE_HOST 'sudo journalctl -u caddy -f'"
