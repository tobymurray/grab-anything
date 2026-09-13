#!/bin/bash
set -e

# Configuration
REMOTE_USER="toby"
REMOTE_HOST="172.105.96.166"
REMOTE_PATH="/home/toby/grab-anything"
DOMAIN="grabanything.technicallyrural.com"
API_URL="https://$DOMAIN"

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

# Create remote directories; ensure home dir is traversable by caddy
ssh $REMOTE_USER@$REMOTE_HOST "mkdir -p $REMOTE_PATH/{backend,frontend,data,logs} && chmod o+x ~"

# Copy backend — scp to a temp name then mv so the replacement is atomic.
# Avoids "Text file busy" when systemd tries to restart while scp is writing.
echo "  → Backend binary..."
scp .deploy/backend/grab-anything-backend $REMOTE_USER@$REMOTE_HOST:$REMOTE_PATH/backend/grab-anything-backend.new
ssh $REMOTE_USER@$REMOTE_HOST "chmod +x $REMOTE_PATH/backend/grab-anything-backend.new \
  && mv $REMOTE_PATH/backend/grab-anything-backend.new $REMOTE_PATH/backend/grab-anything-backend"

# Copy frontend
echo "  → Frontend files..."
rsync -az --delete .deploy/frontend/ $REMOTE_USER@$REMOTE_HOST:$REMOTE_PATH/frontend/

echo "✅ Files copied"

# Step 5: Create/update backend .env
# Auth is ON by default. If the server's existing .env explicitly says 'off'
# (an instance still being bootstrapped), keep that so a redeploy does not
# lock out devices that have no token yet — but say so loudly.
echo ""
echo "⚙️  Configuring backend..."
BOOTSTRAP_AUTH=$(ssh $REMOTE_USER@$REMOTE_HOST \
    "grep '^BOOTSTRAP_AUTH=' $REMOTE_PATH/backend/.env 2>/dev/null | cut -d= -f2 || echo 'on'")
BOOTSTRAP_AUTH=${BOOTSTRAP_AUTH:-on}
echo "  BOOTSTRAP_AUTH=${BOOTSTRAP_AUTH} (preserved from server; default: on)"
if [ "$BOOTSTRAP_AUTH" = "off" ]; then
    echo "  ⚠️  Auth bypass is active on the server. Flip it to 'on' once every device holds a token."
fi
ssh $REMOTE_USER@$REMOTE_HOST "cat > $REMOTE_PATH/backend/.env << 'EOF'
BIND_ADDRESS=127.0.0.1:5000
DATABASE_URL=sqlite:$REMOTE_PATH/data/grocery_list.db
CORS_ORIGINS=https://$DOMAIN
STATIC_FILES_PATH=$REMOTE_PATH/frontend
RUST_LOG=backend=info,tower_http=info
BOOTSTRAP_AUTH=$BOOTSTRAP_AUTH
# Caddy sits in front and sets X-Forwarded-For; trust it so rate limits are per client.
TRUST_PROXY_HEADERS=on
EOF"

echo "✅ Backend configured"

# Step 6: Setup systemd service
echo ""
echo "⚙️  Setting up systemd service..."

# Build the unit file locally (variable substitution happens here, on the local shell)
SERVICE_TMP=$(mktemp)
cat > "$SERVICE_TMP" << EOF
[Unit]
Description=Grab Anything Backend API
After=network.target

[Service]
Type=simple
User=$REMOTE_USER
WorkingDirectory=$REMOTE_PATH/backend
Environment="BIND_ADDRESS=127.0.0.1:5000"
Environment="DATABASE_URL=sqlite:$REMOTE_PATH/data/grocery_list.db"
Environment="CORS_ORIGINS=https://$DOMAIN"
Environment="STATIC_FILES_PATH=$REMOTE_PATH/frontend"
Environment="RUST_LOG=backend=info,tower_http=info"
Environment="BOOTSTRAP_AUTH=$BOOTSTRAP_AUTH"
Environment="TRUST_PROXY_HEADERS=on"
ExecStart=$REMOTE_PATH/backend/grab-anything-backend
Restart=always
RestartSec=5
StandardOutput=append:$REMOTE_PATH/logs/backend.log
StandardError=append:$REMOTE_PATH/logs/backend-error.log

[Install]
WantedBy=multi-user.target
EOF

scp "$SERVICE_TMP" $REMOTE_USER@$REMOTE_HOST:/tmp/grab-anything.service
rm "$SERVICE_TMP"
ssh -t $REMOTE_USER@$REMOTE_HOST \
    "sudo mv /tmp/grab-anything.service /etc/systemd/system/grab-anything.service \
  && sudo chmod 644 /etc/systemd/system/grab-anything.service"

echo "✅ Systemd service configured"

# Step 7: Install Caddyfile
# deploy.sh owns the full Caddyfile (all sites). It backs up the existing one
# and replaces it atomically. Edit deployment/Caddyfile to add/change sites.
echo ""
echo "⚙️  Installing Caddyfile..."
scp deployment/Caddyfile $REMOTE_USER@$REMOTE_HOST:/tmp/Caddyfile.new
ssh -t $REMOTE_USER@$REMOTE_HOST \
    "sudo cp /etc/caddy/Caddyfile /etc/caddy/Caddyfile.bak \
  && sudo mv /tmp/Caddyfile.new /etc/caddy/Caddyfile \
  && echo '✅ Caddyfile installed (backup at /etc/caddy/Caddyfile.bak)'"

# Step 8: Enable and restart services
echo ""
echo "🔄 Restarting services..."

# Build the restart script locally so we can run it with a single ssh -t call
RESTART_TMP=$(mktemp)
cat > "$RESTART_TMP" << 'EOFSCRIPT'
#!/bin/bash
set -e
sudo systemctl daemon-reload
sudo systemctl enable grab-anything
sudo systemctl restart grab-anything
sudo caddy validate --config /etc/caddy/Caddyfile
sudo systemctl reload caddy
sleep 2
echo ""
echo "Backend status:"
sudo systemctl status grab-anything --no-pager | head -10
echo ""
echo "Caddy status:"
sudo systemctl status caddy --no-pager | head -10
echo ""
echo "Backend health check:"
curl -f http://127.0.0.1:5000/health && echo " ✅ Backend healthy" || echo " ❌ Backend unhealthy"
rm -- "$0"
EOFSCRIPT

scp "$RESTART_TMP" $REMOTE_USER@$REMOTE_HOST:/tmp/deploy-restart.sh
rm "$RESTART_TMP"
ssh -t $REMOTE_USER@$REMOTE_HOST "bash /tmp/deploy-restart.sh"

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
if [ "$BOOTSTRAP_AUTH" = "off" ]; then
echo "⚠️  NEXT STEP — Enable auth enforcement:"
echo "    BOOTSTRAP_AUTH is 'off' on this server. Once every device has visited the app"
echo "    and obtained a token (the client bootstraps one per list automatically), flip it to 'on':"
echo ""
echo "    ssh $REMOTE_USER@$REMOTE_HOST"
echo "    sed -i 's/BOOTSTRAP_AUTH=off/BOOTSTRAP_AUTH=on/' $REMOTE_PATH/backend/.env"
echo "    sudo systemctl restart grab-anything"
echo ""
fi
echo "📊 Check logs:"
echo "  Backend: ssh $REMOTE_USER@$REMOTE_HOST 'tail -f $REMOTE_PATH/logs/backend.log'"
echo "  Caddy:   ssh $REMOTE_USER@$REMOTE_HOST 'sudo journalctl -u caddy -f'"
