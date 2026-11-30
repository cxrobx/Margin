// Not run. Margin 0.1.x's Alfred workflow looks for this file inside the app
// before calling `Contents/MacOS/Margin Notes <this path>` with
// ELECTRON_RUN_AS_NODE=1; the app hands that call to `margin-mcp capture`
// (src-tauri/src/main.rs). Keep it so installed 0.1.x workflows still find Margin.
