## Frontend (Leptos + Trunk)

The frontend is built as a WebAssembly application using Trunk.

### Prerequisites

Install Trunk:

``` bash
cargo install trunk
```

Add the required WebAssembly target:

``` bash
rustup target add wasm32-unknown-unknown
```

### Building the frontend

From the project root:

``` bash
cd crates/frontend
trunk build --release
```

The compiled output is written to:

    crates/frontend/dist/

### Development mode

For live-reloading during development:

``` bash
cd crates/frontend
trunk serve
```

This starts a local HTTP server and rebuilds automatically when files
change.

### Deployment

The `dist/` directory contains all files needed for static hosting
(HTML, JS, WASM, and assets). These files can be deployed to any web
server or included in an automated CI build artifact.
