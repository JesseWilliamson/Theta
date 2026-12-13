# Meridian for Theta

Theta embeds its own copy of the Meridian vector renderer. The library uses a worker-owned OpenGL 3.3 core context via EGL 1.5. It needs no SDL window or external source checkout. The map uses Protomaps vector tiles, including flat building footprints. It has no extrusion or model pass.

```toml
meridian-map = { path = "../meridian-map", default-features = false, features = ["atmosphere", "labels", "icons"] }
```

Meridian Light uses the colours in `assets/style.json`. Meridian Dark shades the same geometry in the native shaders. Theta’s **Follow editor** setting selects the matching appearance.

The Mercator plane, perspective camera, globe and tile loader are always included. Atmosphere, labels and icons are independent Cargo features. Turning off labels omits the bundled fonts and shaping dependencies.

Call `engine::Engine::start` with a vector PMTiles path or HTTPS URL and an optional cache directory. Submit an `engine::View` using `Engine::request` after camera changes. The worker coalesces requests, keeps drawing while tiles or labels change, and sends top-down BGRA frames. Project data against the camera returned with the frame so the overlay follows the imagery even during a fast drag. Drop the engine to stop the worker.

The built-in globe opens from the bundled Natural Earth vector overview. Detail above zoom 2 streams from the Protomaps archive. Each renderer retains recently used meshes in memory up to 512 tiles or 512 MiB, keeping active tiles even if the view exceeds that budget. Theta shares up to 2 GiB of compressed archive ranges across sessions under `$THETA_CACHE_DIR/meridian` or the system cache directory for `theta/meridian`. A strong ETag separates archive versions. If the server is unreachable, a cached header and matching ranges let previously visited areas load offline.

The built-in style is in `assets/style.json`. All presets share decoded geometry. Set `View::theme` and `View::pixel_ratio` when submitting a view. Read `frame.view.pixel_size()` for the returned dimensions. While the camera moves, HiDPI frames use logical resolution and automatically return to device resolution at rest. Set `Camera::flat` and call `update_projection()` to keep Web Mercator at world scale. The host draws attribution for the archive, including © OpenStreetMap contributors under [ODbL](https://opendatacommons.org/licenses/odbl/1-0/), Protomaps and Natural Earth. See `assets/font-license` for DejaVu Sans and `assets/fonts/LICENSE-*` for the Noto fonts.
