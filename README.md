# lan-drop

A lightweight, zero-dependency Rust server for transferring files from your phone to your Mac over local Wi-Fi, with a terminal and in-browser QR code.

## Features

- PIN sign-in: a random 8-digit PIN is printed in the terminal at each start; every page, upload, file view and API call needs a signed-in session (5 wrong PINs per minute locks sign-in for a minute)
- Zero external Rust crates — compiles directly with `rustc`
- Drag-and-drop and multi-file upload with live progress bars
- Built-in QR code (terminal ANSI + SVG via `/api/qr`)
- Minimal exposure: binds only to `127.0.0.1` and the single primary local LAN IP (never `0.0.0.0`), and exposes only `local_url` plus `tailscale_url` (no MAC addresses, extra interfaces, or full filesystem paths)
- Automatic Tailscale Funnel detection: prints a public `https://*.ts.net` URL & QR code (and exposes a **Tailscale QR** button and `/api/qr?tailscale=1`) only when Tailscale Funnel is active for the server's port
- Preview, filter, download, and delete uploaded files
- Embedded frontend (`static/index.html`, `static/styles.css`, `static/app.js`) compiled into the binary via `include_str!`

## Build

```sh
rustc -O lan_drop.rs -o lan-drop
```

## Usage

```sh
./lan-drop [port] [upload_dir]
```

Or with [`just`](https://github.com/casey/just):

```sh
just start        # local Wi-Fi only (default port 8000, ./uploads)
just tailscale    # enable Tailscale Funnel, start server, stop Funnel on exit
just funnel-off   # stop Tailscale Funnel manually
just funnel-status
```

Defaults:
- `port`: `8000`
- `upload_dir`: `./uploads` (created automatically)

Open the printed URL (or scan the QR code) from a device on the same Wi-Fi network, then enter the PIN shown in the terminal. The PIN and all sessions change when the server restarts.

## Optional: Public URL via Tailscale Funnel

To expose `lan-drop` on a public `https://<host>.<tailnet>.ts.net` URL, enable Tailscale Funnel for the same port before starting `lan-drop`:

```sh
tailscale funnel --bg 8000
./lan-drop 8000
```

When Funnel is active for that port, `lan-drop` prints a second terminal QR code for the public URL and enables the **Tailscale QR** button in the web UI. When Funnel is off, no Tailscale QR is generated.

## Project Structure

```
lan-drop/
├── justfile           # Convenience recipes for start, tailscale, and funnel-off
├── lan_drop.rs        # HTTP server, upload/file APIs, and QR generator
└── static/
    ├── index.html     # Web UI markup
    ├── login.html     # PIN sign-in page
    ├── styles.css     # Stylesheet
    └── app.js         # Client-side upload/preview logic
```

> Because the frontend files are embedded with `include_str!`, rebuild with `rustc -O lan_drop.rs -o lan-drop` after editing files in `static/`.
