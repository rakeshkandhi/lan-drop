# lan-drop

A lightweight, zero-dependency Rust server for transferring files from your phone to your Mac over local Wi-Fi, with a terminal and in-browser QR code.

## Features

- Zero external Rust crates — compiles directly with `rustc`
- Drag-and-drop and multi-file upload with live progress bars
- Built-in QR code (terminal ANSI + SVG via `/api/qr`)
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

Defaults:
- `port`: `8000`
- `upload_dir`: current directory

Open the printed URL (or scan the QR code) from a device on the same Wi-Fi network.

## Project Structure

```
lan-drop/
├── lan_drop.rs        # HTTP server, upload/file APIs, and QR generator
└── static/
    ├── index.html     # Web UI markup
    ├── styles.css     # Stylesheet
    └── app.js         # Client-side upload/preview logic
```

> Because the frontend files are embedded with `include_str!`, rebuild with `rustc -O lan_drop.rs -o lan-drop` after editing files in `static/`.
