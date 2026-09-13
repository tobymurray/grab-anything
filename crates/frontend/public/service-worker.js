// Service Worker for Grab Anything PWA
// Provides offline-first functionality with intelligent caching

const VERSION = 'v2';
const CACHE_PREFIX = 'grab-anything-';
let CACHE_NAME = `${CACHE_PREFIX}${VERSION}`;

/**
 * Assets that are always precached regardless of what index.html references.
 * Everything under /public/ is copied verbatim by Trunk (`copy-dir`), so these
 * paths are stable across builds. The vendored SortableJS lives here so
 * drag-and-drop reordering works offline without a CDN round-trip.
 */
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

/**
 * Discover the current asset list by parsing index.html.
 *
 * Trunk emits hashed filenames (e.g. /frontend-5b960478.js and
 * /frontend-5b960478_bg.wasm) and references them as <link rel="modulepreload">,
 * <link rel="preload"> and inside the bootstrap module script
 * (`init({ module_or_path: '/frontend-..._bg.wasm' })`). Rather than pinning a
 * single regex to one of those shapes, collect EVERY same-origin `<script src>`
 * and `<link href>` value that starts with '/', plus any quoted '/..._bg.wasm'
 * string, and union it with STATIC_ASSETS. If Trunk changes its output format
 * we still precache the static list instead of failing the install outright.
 *
 * Returns a de-duplicated, sorted array of asset paths.
 */
async function discoverAssets() {
  const found = new Set(STATIC_ASSETS);

  try {
    const response = await fetch('/index.html', { cache: 'no-cache' });
    if (!response.ok) {
      throw new Error(`index.html fetch returned ${response.status}`);
    }
    // Drop HTML comments first: a commented-out <link href="/public/favicon.ico">
    // would otherwise be precached, and one 404 makes cache.addAll() reject and
    // abort the whole install.
    const html = (await response.text()).replace(/<!--[\s\S]*?-->/g, '');

    // <script ... src="/x"> and <link ... href="/x">
    const attrRe = /<(?:script|link)\b[^>]*?\b(?:src|href)\s*=\s*["']([^"']+)["']/gi;
    for (const match of html.matchAll(attrRe)) {
      addIfLocal(found, match[1]);
    }

    // Quoted wasm path inside Trunk's bootstrap script.
    const wasmRe = /["'](\/[^"']+_bg\.wasm)["']/g;
    for (const match of html.matchAll(wasmRe)) {
      addIfLocal(found, match[1]);
    }

    const hashed = [...found].filter(p => /\/frontend-[a-f0-9]+/.test(p));
    if (hashed.length === 0) {
      console.warn('[SW] No hashed Trunk assets found in index.html; precaching static list only');
    }
  } catch (error) {
    // Degrade to the static list rather than aborting install: an install that
    // never completes leaves the previous worker (and its stale cache) active.
    console.error('[SW] Asset discovery from index.html failed, using static list:', error);
  }

  return [...found].sort();
}

/** Add `value` to `set` if it is a same-origin absolute path (not a URL or protocol-relative). */
function addIfLocal(set, value) {
  if (typeof value !== 'string') return;
  if (!value.startsWith('/') || value.startsWith('//')) return;
  // Strip query/fragment so cache keys match the requests the page will make.
  const clean = value.split('#')[0].split('?')[0];
  if (clean.length > 1 || clean === '/') set.add(clean);
}

/**
 * Derive a short, stable hash of the whole asset list so that ANY change to it
 * (a new Trunk hash, an added vendored file, a removed icon) yields a new cache
 * name and evicts the old cache on activate.
 */
async function hashAssetList(assets) {
  const text = assets.join('\n');
  try {
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
    return [...new Uint8Array(digest)]
      .slice(0, 6)
      .map(b => b.toString(16).padStart(2, '0'))
      .join('');
  } catch (_) {
    // crypto.subtle unavailable (should not happen in a SW, but be safe): FNV-1a.
    let h = 0x811c9dc5;
    for (let i = 0; i < text.length; i++) {
      h ^= text.charCodeAt(i);
      h = Math.imul(h, 0x01000193) >>> 0;
    }
    return h.toString(16).padStart(8, '0');
  }
}

/**
 * Install Event
 * - Discover current asset list (static list + everything index.html references)
 * - Cache all assets atomically
 * - Skip waiting to activate immediately
 */
self.addEventListener('install', (event) => {
  console.log('[SW] Installing service worker...');

  event.waitUntil(
    (async () => {
      try {
        // Discover current assets by parsing index.html
        const assets = await discoverAssets();

        // Cache name is derived from the full asset list so any asset change
        // (not just the main JS hash) invalidates the cache.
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
      // Delete all old caches (different cache names)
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
