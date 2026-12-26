# Spark GPUI preview

This opt-in client opens existing local conversations. It shares the conversation view, composer and live HTTP client between a native window and a WebAssembly preview. The shipping desktop, browser and server builds do not build this standalone Cargo workspace.

## Run the window

Use Rust 1.101 or newer and the GPUI platform build dependencies. On Ubuntu the X11 build needs the development packages for XCB, xkbcommon, xkbcommon-x11, FreeType and fontconfig. Run these commands from the repository root.

Use an ordinary owner terminal and point at a **running development server** you trust. Give both processes the same explicit Spark home. For example, to start a separate server with the regular browser UI, build `frontend/dist` and run the following.

```sh
export SPARK_HOME="$PWD/target/gpui-home"
export SPARK_API_BASE_URL=http://127.0.0.1:8048
cargo run --locked --bin spark-server -- serve --host 127.0.0.1 --port 8048 --ui-dir "$PWD/frontend/dist"
```

On a new home, sign in at the server root with the private token from `$SPARK_HOME/runtime/owner.token`, configure an agent and start a chat there. In another terminal run the client.

```sh
SPARK_HOME="$PWD/target/gpui-home" SPARK_API_BASE_URL=http://127.0.0.1:8048 \
  cargo run --locked --manifest-path apps/spark-gpui/Cargo.toml
```

The native client accepts a numeric loopback HTTP origin only. It reads the owner token locally and refuses managed agent sessions, proxies and redirects. **Sending starts real agent work** under the selected conversation's existing settings. Enter sends, Shift+Enter adds a line. Unsent drafts survive chat switches until exit. If the live connection stops, use Reload. Restart the client after server credentials rotate.

## Try the same views in a browser

Install the `wasm32-unknown-unknown` Rust target, wasm-bindgen CLI 0.2.131 (matching this lockfile) and DejaVu Sans and DejaVu Sans Mono fonts. This example stages a separate UI directory using Ubuntu's font locations. The regular browser remains at the root.

```sh
cd apps/spark-gpui
cargo build --locked --release --target wasm32-unknown-unknown
ui=$(mktemp -d)
cp -R ../../frontend/dist/. "$ui/"
out="$ui/assets/gpui"
mkdir "$out"
wasm-bindgen --target web --out-dir "$out" --out-name spark \
  target/wasm32-unknown-unknown/release/spark-gpui.wasm
cp gpui.html /usr/share/fonts/truetype/dejavu/DejaVuSans.ttf /usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf \
  /usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf "$out/"
cd ../..
```

Use `--ui-dir "$ui"` on the development server above. Sign in at its root, then open `/assets/gpui/gpui.html` in the same browser. It uses the existing same-origin session cookie. Use a fresh browser profile or clear the cache between builds because the server marks assets immutable.

This is a desktop-sized WebGL experiment. It requires local fonts for canvas text and a large Wasm download. In headless Chromium here, software WebGPU produced a blank canvas and WebGL worked. Browser accessibility, mobile input and hardware GPU coverage still need validation.

## Scope and checks

The client consumes Spark's summary and conversation streams, loads older pages on demand, and submits text turns with a client ID for safe retries. Use the shipping UI for account setup, chat creation, other machines, attachments, approvals, interruptions and runs. Rich rendering is partial, including source display for math and Mermaid. No installer or replacement browser entry point is included.

```sh
cargo test --locked --manifest-path apps/spark-gpui/Cargo.toml
```
