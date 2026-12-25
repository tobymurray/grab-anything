# Vendored third-party scripts

These files are served from `/public/vendor/` and precached by the service
worker so the app has no runtime CDN dependency and reordering works offline.

| File | Library | Version | License |
|------|---------|---------|---------|
| `Sortable.min.js` | [SortableJS](https://github.com/SortableJS/Sortable) | 1.15.7 | MIT |

## Sortable.min.js

- Source URL: `https://cdn.jsdelivr.net/npm/sortablejs@1.15.7/Sortable.min.js`
- SHA-384 (subresource-integrity form):
  `sha384-DgmC6Xe2bSN2WjTDXzWYbUbxyhNP+NNkGDR/g78pCXV7E7rcVTGxVg0uIVCUUcBc`
- Verified 2026-12-25 with
  `openssl dgst -sha384 -binary Sortable.min.js | openssl base64 -A`
  against the file in the `sortablejs@1.15.7` npm tarball.

To upgrade: download the new `Sortable.min.js`, recompute the hash, update this
table and the `Sortable` options in `src/components/item_list_view.rs` if the
API changed, then bump `VERSION` in `public/service-worker.js`.
