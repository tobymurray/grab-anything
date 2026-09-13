const VERSION = 'v2';
const CACHE_PREFIX = 'grab-anything-';
let CACHE_NAME = `${CACHE_PREFIX}${VERSION}`;

const STATIC_ASSETS = [
  '/',
  '/index.html',
  '/public/manifest.json',
  '/public/style.css',
  '/public/vendor/Sortable.min.js',
  '/public/grocery-icon-192.png',
  '/public/grocery-icon-512.png',
  '/public/grocery-icon-maskable-512.png'
];

const HTML_COMMENT_RE = /<!--[\s\S]*?-->/g;
const SCRIPT_SRC_OR_LINK_HREF_RE = /<(?:script|link)\b[^>]*?\b(?:src|href)\s*=\s*["']([^"']+)["']/gi;
const QUOTED_WASM_PATH_RE = /["'](\/[^"']+_bg\.wasm)["']/g;
const HASHED_ASSET_RE = /\/frontend-[a-f0-9]+/;

/** @returns {Promise<string[]>} sorted, de-duplicated paths: STATIC_ASSETS plus every same-origin asset index.html references */
async function discoverAssets() {
  const found = new Set(STATIC_ASSETS);

  try {
    const response = await fetch('/index.html', { cache: 'no-cache' });
    if (!response.ok) {
      throw new Error(`index.html fetch returned ${response.status}`);
    }
    const html = (await response.text()).replace(HTML_COMMENT_RE, '');

    for (const match of html.matchAll(SCRIPT_SRC_OR_LINK_HREF_RE)) {
      addIfLocal(found, match[1]);
    }
    for (const match of html.matchAll(QUOTED_WASM_PATH_RE)) {
      addIfLocal(found, match[1]);
    }

    const hashed = [...found].filter(p => HASHED_ASSET_RE.test(p));
    if (hashed.length === 0) {
      console.warn('[SW] No hashed Trunk assets found in index.html; precaching static list only');
    }
  } catch (error) {
    console.error('[SW] Asset discovery from index.html failed, using static list:', error);
  }

  return [...found].sort();
}

function addIfLocal(set, value) {
  if (typeof value !== 'string') return;
  if (!value.startsWith('/') || value.startsWith('//')) return;
  const pathOnly = value.split('#')[0].split('?')[0];
  if (pathOnly.length > 1 || pathOnly === '/') set.add(pathOnly);
}

async function hashAssetList(assets) {
  const text = assets.join('\n');
  try {
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
    return [...new Uint8Array(digest)]
      .slice(0, 6)
      .map(b => b.toString(16).padStart(2, '0'))
      .join('');
  } catch (_) {
    return fnv1aHex(text);
  }
}

function fnv1aHex(text) {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h.toString(16).padStart(8, '0');
}

self.addEventListener('install', (event) => {
  console.log('[SW] Installing service worker...');

  event.waitUntil(
    (async () => {
      try {
        const assets = await discoverAssets();
        const hash = await hashAssetList(assets);
        CACHE_NAME = `${CACHE_PREFIX}${VERSION}-${hash}`;

        console.log(`[SW] Caching ${assets.length} assets to ${CACHE_NAME}`);

        // Open cache and add all assets atomically
        const cache = await caches.open(CACHE_NAME);
        await cache.addAll(assets);

        console.log('[SW] All assets cached successfully');
        console.log('[SW] Cache name:', CACHE_NAME);
        console.log('[SW] Cached assets:', assets);

        // Skip waiting to activate immediately (auto-update strategy)
        await self.skipWaiting();
      } catch (error) {
        console.error('[SW] Install failed:', error);
        throw error;
      }
    })()
  );
});

/**
 * Activate Event
 * - Delete old caches
 * - Take control of all clients
 * - Notify clients of update
 */
self.addEventListener('activate', (event) => {
  console.log('[SW] Activating service worker...');

  event.waitUntil(
    (async () => {
      const cacheNames = await caches.keys();
      const deletePromises = cacheNames
        .filter(name => name.startsWith(CACHE_PREFIX) && name !== CACHE_NAME)
        .map(name => {
          console.log(`[SW] Deleting old cache: ${name}`);
          return caches.delete(name);
        });

      await Promise.all(deletePromises);
      console.log(`[SW] Deleted ${deletePromises.length} old cache(s)`);

      // Take control of all clients immediately
      await self.clients.claim();
      console.log('[SW] Claimed all clients');

      // Notify all clients that update is complete
      const clients = await self.clients.matchAll({ type: 'window' });
      clients.forEach(client => {
        client.postMessage({
          type: 'SW_UPDATED',
          cacheName: CACHE_NAME
        });
      });

      console.log('[SW] Activation complete');
      console.log('[SW] Active cache:', CACHE_NAME);
    })()
  );
});

/**
 * Fetch Event
 * Strategy:
 * - API requests (/api/*): Network-only (never cache mutations)
 * - WebSocket upgrades: Don't intercept
 * - All other resources: Cache-first with network fallback
 */
self.addEventListener('fetch', (event) => {
  const url = new URL(event.request.url);

  // API requests: Network-only (don't cache sync/mutation endpoints)
  if (url.pathname.startsWith('/api/')) {
    event.respondWith(fetch(event.request));
    return;
  }

  // WebSocket upgrade requests: Don't intercept
  if (event.request.headers.get('upgrade') === 'websocket') {
    return;
  }

  // All other requests: Cache-first with network fallback
  event.respondWith(
    (async () => {
      try {
        // Try cache first
        const cachedResponse = await caches.match(event.request);
        if (cachedResponse) {
          return cachedResponse;
        }

        // Cache miss: Fetch from network
        const networkResponse = await fetch(event.request);

        // Cache successful responses (runtime caching)
        if (networkResponse.ok && event.request.method === 'GET') {
          const cache = await caches.open(CACHE_NAME);
          cache.put(event.request, networkResponse.clone());
        }

        return networkResponse;
      } catch (error) {
        console.error('[SW] Fetch failed:', error);

        // For navigation requests, try to serve cached index.html
        if (event.request.mode === 'navigate') {
          const cachedIndex = await caches.match('/index.html');
          if (cachedIndex) {
            return cachedIndex;
          }
        }

        throw error;
      }
    })()
  );
});

/**
 * Message Event
 * Listen for messages from app (e.g., manual update trigger)
 */
self.addEventListener('message', (event) => {
  if (event.data.type === 'SKIP_WAITING') {
    console.log('[SW] Received SKIP_WAITING message');
    self.skipWaiting();
  }
});
