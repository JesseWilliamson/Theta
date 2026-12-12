//! Native Meridian rendering loop. Coalesce input before each GL frame, and
//! wake for completed meshes even if the pointer has stopped moving.
use crate::{
    Camera, Key,
    archive::{Archive, Limits},
    context::{Context, Output},
    gpu::{Renderer, Tile},
    mesh::{self, Style},
    transition,
};
use anyhow::Result;
use async_channel::{Receiver, Sender};
use lru::LruCache;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Clone, Copy)]
pub struct View {
    pub camera: Camera,
    pub theme: crate::Theme,
    pub pixel_ratio: f32,
    pub background: [f32; 3],
    pub destination: Option<Camera>,
}

const SETTLE: Duration = Duration::from_millis(100);

impl View {
    // Logical pixels while moving keep readback and GPUI upload bounded on
    // HiDPI screens. Camera coordinates and stroke widths never change units.
    fn render_view(mut self, moving: bool) -> Self {
        if moving {
            self.pixel_ratio = self.pixel_ratio.min(1.);
        }
        self
    }

    pub fn pixel_size(&self) -> [i32; 2] {
        [self.camera.w, self.camera.h].map(|n| (n as f32 * self.pixel_ratio).round().max(1.) as i32)
    }
}

pub struct Frame {
    pub view: View,
    pub bgra: Vec<u8>,
    pub drawn: usize,
    pub cached: usize,
    pub bytes: usize,
    pub error: Option<String>,
}

pub struct Engine {
    request: Sender<View>,
    worker: thread::Thread,
    last: Option<View>,
}

impl Engine {
    pub fn start(
        path: String,
        cache: Option<PathBuf>,
    ) -> std::io::Result<(Self, Receiver<Result<Frame, String>>)> {
        let (request, views) = async_channel::bounded(1);
        let (tx, frames) = async_channel::bounded(1);
        let worker = thread::Builder::new().name("meridian".into()).spawn(move || {
            if let Err(error) = run(path, cache, views, &tx) {
                let _ = tx.force_send(Err(format!("{error:#}")));
            }
        })?;
        Ok((Self { request, worker: worker.thread().clone(), last: None }, frames))
    }
    pub fn request(&mut self, view: View) {
        if self.last != Some(view) {
            self.last = Some(view);
            let _ = self.request.force_send(view);
            self.worker.unpark();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.request.close();
        self.worker.unpark();
    }
}

// A cold start at world scale must work before a server or a database
// connection exists. Defer the HTTPS header and directory to the tile pool.
struct Sources {
    overview: Option<Archive>,
    path: String,
    dir: Option<PathBuf>,
    main: OnceLock<Result<Archive, String>>,
}
impl Sources {
    fn new(path: String, dir: Option<PathBuf>) -> Result<Self> {
        let overview = (path == crate::PLANET).then(Archive::world).transpose()?;
        Ok(Self { overview, path, dir, main: OnceLock::new() })
    }
    fn main(&self) -> Result<&Archive> {
        self.main
            .get_or_init(|| {
                Archive::open(&self.path, self.dir.clone(), Limits::default()).map_err(|e| format!("{e:#}"))
            })
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
    fn get(&self, key: Key) -> Result<Option<Vec<u8>>> {
        if let Some(low) = &self.overview
            && key.0 <= low.max
        {
            return low.get(key);
        }
        self.main()?.get(key)
    }
}

#[test]
fn overview_needs_no_server() {
    let archives = Sources::new(crate::PLANET.into(), None).unwrap();
    assert!(archives.get(Key(2, 3, 2)).unwrap().is_some());
    assert!(archives.main.get().is_none());
}

#[test]
#[ignore = "Requires an EGL 1.5 display and OpenGL 3.3"]
fn moving_hidpi_view_settles_without_another_request() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/world.pmtiles");
    let (mut engine, frames) = Engine::start(path.into(), None).unwrap();
    let mut camera = Camera::new([0., 0.], 2., 0, 2);
    camera.flat = true;
    camera.update_projection();
    (camera.w, camera.h) = (200, 120);
    let mut view =
        View { camera, theme: crate::Theme::Dark, pixel_ratio: 2., background: [0.; 3], destination: None };
    let receive = |expected: Camera| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(frame) = frames.try_recv() {
                let frame = frame.unwrap();
                if frame.view.camera == expected {
                    let [w, h] = frame.view.pixel_size();
                    assert_eq!(frame.bgra.len(), (w * h * 4) as usize);
                    return frame.view.pixel_ratio;
                }
            }
            assert!(Instant::now() < deadline, "map frame timed out");
            thread::sleep(Duration::from_millis(1));
        }
    };
    engine.request(view);
    assert_eq!(receive(camera), 2.);
    view.camera.pan(10., 0.);
    engine.request(view);
    assert_eq!(receive(view.camera), 1.);
    let deadline = Instant::now() + Duration::from_secs(10);
    while receive(view.camera) != 2. {
        assert!(Instant::now() < deadline, "preview did not settle");
    }
}

fn run(
    path: String,
    dir: Option<PathBuf>,
    views: Receiver<View>,
    tx: &Sender<Result<Frame, String>>,
) -> Result<()> {
    let Ok(mut view) = views.recv_blocking() else { return Ok(()) };
    let style = Arc::new(Style::parse(include_str!("../assets/style.json"))?);
    let archive = Arc::new(Sources::new(path, dir)?);
    let max = if archive.overview.is_some() { 15 } else { archive.main()?.max };
    let context = Context::create()?;
    let g = &context.gl;
    let mut renderer = unsafe { Renderer::new(g)? };
    let mut output: Option<Output> = None;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(6)
        .thread_name(|n| format!("meridian-tile-{n}"))
        .build()?;
    let (done, results) = mpsc::channel::<(Key, Result<mesh::Mesh>)>();
    let mut cache = LruCache::<Key, Tile>::unbounded();
    let mut pending = HashSet::new();
    let mut failed = HashMap::new();
    let mut previous = None;
    let mut redraw = true;
    let mut stationary = Instant::now();
    let mut preview = false;
    let mut warm = None;
    loop {
        if views.is_closed() || tx.is_closed() {
            break;
        }
        if let Ok(latest) = views.try_recv() {
            preview = latest.camera != view.camera && latest.pixel_ratio > 1.;
            view = latest;
            redraw = true;
            stationary = Instant::now();
            warm = None;
        }
        if preview && stationary.elapsed() >= SETTLE {
            preview = false;
            redraw = true;
        }
        let mut c = view.camera;
        c.max = max;
        let visible = c.visible();
        let mut arrived = false;
        for (key, result) in results.try_iter() {
            pending.remove(&key);
            match result {
                Ok(m) => {
                    let tile = unsafe { Tile::upload(g, m) };
                    if let Some(old) = cache.put(key, tile) {
                        unsafe { old.delete(g) }
                    }
                }
                Err(e) => {
                    failed.insert(key, (Instant::now(), e.to_string()));
                }
            }
            arrived |= visible.iter().any(|t| t.key == key);
        }
        failed.retain(|_, (t, _)| t.elapsed() < Duration::from_secs(15));
        let mut ahead = Vec::new();
        if let Some(mut target) = view.destination {
            target.max = c.max;
            ahead = target.visible();
        } else if c.globe && c.z >= 5.45 {
            let mut target = c;
            target.z = 6.;
            target.update_projection();
            ahead = target.visible();
        }
        // Reserve the foreground queue for the current view. Limit speculative
        // traffic once stationary so a new drag can always start immediately.
        let idle = stationary.elapsed() >= Duration::from_millis(180);
        if idle && warm.is_none() {
            warm = Some(transition::zoom_out(&c, |k| cache.contains(&k)));
        }
        let mut foreground = visible.iter().chain(&ahead).map(|t| t.key);
        while pending.len() < 8 {
            let key = if let Some(k) = foreground.next() {
                k
            } else if pending.len() < 2
                && let Some(k) = warm.as_mut().and_then(|q| q.pop_front())
            {
                k
            } else {
                break;
            };
            if cache.contains(&key) || failed.contains_key(&key) || !pending.insert(key) {
                continue;
            }
            let (archive, style, done, worker) =
                (archive.clone(), style.clone(), done.clone(), thread::current());
            pool.spawn(move || {
                let result = archive.get(key).and_then(|bytes| match bytes {
                    Some(data) => mesh::build(&data, &style, key.0),
                    None => Ok(Default::default()),
                });
                let _ = done.send((key, result));
                worker.unpark();
            });
        }
        let ready = |k| cache.contains(&k);
        let fallback = transition::fallback(&c, &visible, previous, ready);
        let scene = fallback.as_ref().unwrap_or(&visible);
        let underlay = transition::underlay(&c, scene, ready);
        transition::retain_tiles(
            &mut cache,
            ahead.iter().chain(&underlay).chain(fallback.iter().flatten()).chain(visible.iter().rev()),
            512 << 20,
            |tile| tile.bytes,
            |old| unsafe { old.delete(g) },
        );
        let error = visible.iter().find_map(|t| failed.get(&t.key).map(|e| e.1.clone()));
        let retry = error.is_some();
        // Siblings arriving behind the same complete fallback change no pixels.
        let changed_tiles =
            arrived && (fallback.is_none() || previous != scene.first().map(|s| s.key.0) || retry);
        if redraw || changed_tiles || renderer.animating() {
            previous = scene.first().map(|s| s.key.0);
            let size = view.pixel_size();
            if output.as_ref().is_none_or(|o| o.size != size) {
                if let Some(old) = output.take() {
                    old.delete(g)
                }
                output = Some(Output::new(g, size)?);
            }
            let out = output.as_ref().unwrap();
            let view = view.render_view(preview);
            let size = view.pixel_size();
            let tiles = |t: &crate::camera::Instance| cache.peek(&t.key).map(|tile| (*t, tile));
            unsafe {
                renderer.draw(
                    g,
                    &c,
                    scene.iter().filter_map(tiles),
                    underlay.iter().filter_map(tiles),
                    style.bg,
                    view.theme,
                    size,
                    view.background,
                    Some(out.draw),
                )
            };
            let frame = Frame {
                view,
                bgra: out.read(g, size),
                drawn: scene.iter().filter_map(tiles).count(),
                cached: cache.len(),
                bytes: cache.iter().map(|(_, t)| t.bytes).sum(),
                error,
            };
            if tx.force_send(Ok(frame)).is_err() {
                break;
            }
            redraw = false;
        }
        if renderer.animating() {
            thread::park_timeout(Duration::from_millis(12))
        } else if preview {
            thread::park_timeout(SETTLE.saturating_sub(stationary.elapsed()))
        } else if !idle {
            thread::park_timeout(Duration::from_millis(180).saturating_sub(stationary.elapsed()))
        } else if retry {
            thread::park_timeout(Duration::from_secs(2))
        } else {
            thread::park()
        }
    }
    Ok(())
}
