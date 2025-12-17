#!/bin/bash
set -e

DIST=dist

# Find the generated wasm file (there should be exactly one *_bg.wasm)
WASM=$(find "$DIST" -maxdepth 1 -name '*_bg.wasm' | head -n 1)
JS=$(find "$DIST" -maxdepth 1 -name 'frontend-*.js' -not -name '*.gz' -not -name '*.br' | head -n 1)

if [ -z "$WASM" ]; then
    echo "No wasm file found in $DIST"
    exit 1
fi

if [ -z "$JS" ]; then
    echo "No JS file found in $DIST"
    exit 1
fi

echo "Compressing $WASM..."
gzip -kf -9 "$WASM"
brotli -f -q 11 "$WASM"
echo "✓ Created $WASM.gz / $WASM.br"

echo "Compressing $JS..."
gzip -kf -9 "$JS"
brotli -f -q 11 "$JS"
echo "✓ Created $JS.gz / $JS.br"

echo ""
echo "Compression complete!"
echo "WASM: $(du -h "$WASM" | cut -f1) → $(du -h "$WASM.gz" | cut -f1) (gzip) / $(du -h "$WASM.br" | cut -f1) (brotli)"
echo "JS:   $(du -h "$JS" | cut -f1) → $(du -h "$JS.gz" | cut -f1) (gzip) / $(du -h "$JS.br" | cut -f1) (brotli)"