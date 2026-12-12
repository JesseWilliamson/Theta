use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use lru::LruCache;
use std::sync::Arc;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    sync::Mutex,
};
#[derive(Debug, Copy, Clone, Hash, PartialEq, Eq)]
pub struct Key(pub u8, pub u32, pub u32);
impl Key {
    pub fn id(self) -> u64 {
        let Key(z, x, y) = self;
        let mut d = ((1u64 << (2 * z)) - 1) / 3;
        let (mut x, mut y) = (x as i64, y as i64);
        for i in (0..z).rev() {
            let s = 1i64 << i;
            let (a, b) = (((x & s) != 0) as i64, ((y & s) != 0) as i64);
            d += (s * s * ((3 * a) ^ b)) as u64;
            if b == 0 {
                if a == 1 {
                    x = s - 1 - x;
                    y = s - 1 - y
                }
                std::mem::swap(&mut x, &mut y)
            }
        }
        d
    }
}
#[derive(Default, Clone, Copy)]
struct Entry {
    id: u64,
    run: u64,
    len: u64,
    pos: u64,
}
fn unpack(bytes: Vec<u8>, codec: u8) -> Result<Vec<u8>> {
    match codec {
        1 => Ok(bytes),
        2 => {
            let mut v = Vec::with_capacity(bytes.len() * 2);
            GzDecoder::new(&bytes[..]).take(32 << 20).read_to_end(&mut v)?;
            ensure!(v.len() < 32 << 20);
            Ok(v)
        }
        _ => bail!("expected raw or gzip"),
    }
}
fn directory(data: Vec<u8>) -> Result<Vec<Entry>> {
    let mut c = data.as_slice();
    let mut next = || prost::encoding::decode_varint(&mut c);
    let n = next()?;
    ensure!(n <= 1_000_000);
    let mut entries = vec![Entry::default(); n as usize];
    let mut id = 0u64;
    for e in &mut entries {
        id = id.checked_add(next()?).context("bad id")?;
        e.id = id
    }
    for e in &mut entries {
        e.run = next()?
    }
    for e in &mut entries {
        e.len = next()?
    }
    let mut end = 0;
    for e in &mut entries {
        let p = next()?;
        e.pos = if p == 0 { end } else { p - 1 };
        end = e.pos.checked_add(e.len).context("bad offset")?
    }
    Ok(entries)
}
type Leaf = Arc<Mutex<Option<Arc<Vec<Entry>>>>>;
pub struct Archive {
    file: Source,
    root: Arc<Vec<Entry>>,
    cache: Mutex<LruCache<u64, Leaf>>,
    leaf: u64,
    data: u64,
    internal: u8,
    codec: u8,
    pub min: u8,
    pub max: u8,
    pub center: [f64; 2],
}
impl Archive {
    pub fn open(path: &str, disk: Option<PathBuf>, limits: Limits) -> Result<Self> {
        Self::from_source(Source::new(path,disk,limits)?)
    }

    pub(crate) fn world()->Result<Self>{
        Self::from_source(Source::Embedded(include_bytes!("../assets/world.pmtiles")))
    }

    fn from_source(file:Source)->Result<Self>{
        let mut h = [0; 127];
        file.read(0, &mut h)?;
        ensure!(&h[..8] == b"PMTiles\x03" && h[99] == 1, "expected PMTiles v3 MVT");
        ensure!(
            h[100] <= h[101] && h[101] <= 30 && matches!(h[98], 1 | 2),
            "unsupported zoom or compression"
        );
        let num = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap());
        let deg = |i: usize| i32::from_le_bytes(h[i..i + 4].try_into().unwrap()) as f64 / 1e7;
        let mut this = Self {
            file,
            root: Default::default(),
            cache: Mutex::new(LruCache::new(16.try_into()?)),
            leaf: num(40),
            data: num(56),
            internal: h[97],
            codec: h[98],
            min: h[100],
            max: h[101],
            center: [deg(119), deg(123)],
        };
        this.root = Arc::new(directory(unpack(this.read(num(8), num(16))?, h[97])?)?);
        Ok(this)
    }
    fn read(&self, pos: u64, len: u64) -> Result<Vec<u8>> {
        ensure!(len <= 16 << 20);
        let mut buf = vec![0; len as usize];
        self.file.read(pos, &mut buf)?;
        Ok(buf)
    }
    pub fn offline(&self) -> bool {
        matches!(&self.file,Source::Remote(_,b,..) if b.lock().unwrap().limits.offline)
    }
    pub fn get(&self, key: Key) -> Result<Option<Vec<u8>>> {
        let id = key.id();
        let mut dir = self.root.clone();
        for _ in 0..4 {
            let i = dir.partition_point(|e| e.id <= id);
            if i == 0 {
                return Ok(None);
            }
            let e = dir[i - 1];
            if e.run != 0 {
                return if id - e.id < e.run {
                    Ok(Some(unpack(
                        self.read(self.data.checked_add(e.pos).context("offset")?, e.len)?,
                        self.codec,
                    )?))
                } else {
                    Ok(None)
                };
            }
            // Coalesce simultaneous reads for the same leaf without blocking unrelated leaves.
            let cell = self.cache.lock().unwrap().get_or_insert(e.pos, Default::default).clone();
            let mut slot = cell.lock().unwrap();
            if slot.is_none() {
                *slot = Some(Arc::new(directory(unpack(
                    self.read(self.leaf.checked_add(e.pos).context("leaf")?, e.len)?,
                    self.internal,
                )?)?));
            }
            dir = slot.as_ref().unwrap().clone();
        }
        bail!("too many directory levels")
    }
}
#[test]
fn hilbert() {
    assert_eq!(Key(0, 0, 0).id(), 0);
    assert_eq!(Key(1, 1, 0).id(), 4);
    assert_eq!(Key(2, 0, 1).id(), 8);
    assert_eq!(Key(12, 3423, 1763).id(), 19078479);
}
use curl::easy::Easy;
use std::{cell::RefCell, time::Duration};
thread_local! {static HTTP:RefCell<Easy>=RefCell::new(Easy::new());}
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    path::{Path, PathBuf},
    sync::OnceLock,
};
struct Disk {
    dir: PathBuf,
    limit: u64,
    size: Mutex<u64>,
}
impl Disk {
    fn new(dir: PathBuf, limit: u64) -> Self {
        // Offline reads need no directory scan. If the cache is read-only
        // or cannot be measured, keep serving hits but admit no new files.
        let measure = || -> std::io::Result<u64> {
            fs::create_dir_all(&dir)?;
            let mut size = 0u64;
            for entry in fs::read_dir(&dir)? {
                let meta = entry?.metadata()?;
                if meta.is_file() {
                    size = size.saturating_add(meta.len());
                }
            }
            Ok(size)
        };
        let (limit, size) = if limit > 0
            && let Ok(size) = measure()
        {
            (limit, size)
        } else {
            (0, 0)
        };
        Self { dir, limit, size: Mutex::new(size) }
    }
    fn path(&self, url: &str, tag: &str, range: &str) -> PathBuf {
        let mut h = DefaultHasher::new();
        (url, tag).hash(&mut h);
        self.dir.join(format!("{:016x}-{range}", h.finish()))
    }
    fn store(&self, path: &Path, bytes: &[u8]) {
        // Only writers share this lock. Duplicate ranges and updates to
        // the latest ETag header replace their old charge atomically.
        let mut size = self.size.lock().unwrap();
        if self.limit == 0 || *size > self.limit {
            return;
        }
        let old = match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => m.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            _ => return,
        };
        let Some(next) = size.checked_sub(old).and_then(|n| n.checked_add(bytes.len() as u64)) else {
            return;
        };
        if next > self.limit {
            return;
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let Ok(mut f) = File::create_new(&tmp) else {
            return;
        };
        let written = f.write_all(bytes);
        drop(f);
        if written.is_ok() && fs::rename(&tmp, path).is_ok() {
            *size = next;
        } else {
            let _ = fs::remove_file(tmp);
        }
    }
}
#[derive(Clone, Copy)]
pub struct Limits {
    pub mib: u64,
    pub requests: u64,
    pub disk_mib: u64,
    pub offline: bool,
}
impl Default for Limits {
    fn default() -> Self {
        Self { mib: u64::MAX, requests: u64::MAX, disk_mib: 2048, offline: false }
    }
}
struct Budget {
    limits: Limits,
    bytes: u64,
    count: u64,
    pause: Option<std::time::Instant>,
}
impl Budget {
    fn reserve(&mut self, len: u64) -> Result<()> {
        ensure!(!self.limits.offline, "offline cache miss");
        if let Some(t) = self.pause {
            ensure!(std::time::Instant::now() >= t, "server cooldown active, press R later")
        }
        ensure!(
            self.count < self.limits.requests,
            "session request limit reached ({}), adjust --max-requests",
            self.limits.requests
        );
        ensure!(
            self.bytes + len <= self.limits.mib.saturating_mul(1 << 20),
            "session byte limit reached ({} MiB), adjust --max-mib",
            self.limits.mib
        );
        self.bytes += len;
        self.count += 1;
        Ok(())
    }
}
enum Source {
    Embedded(&'static [u8]),
    Local(Mutex<File>),
    Remote(String, Mutex<Budget>, OnceLock<String>, Option<Disk>),
}
impl Source {
    fn new(path: &str, disk: Option<PathBuf>, limits: Limits) -> Result<Self> {
        Ok(if path.starts_with("https://") {
            Self::Remote(
                path.into(),
                Mutex::new(Budget { limits, count: 0, bytes: 0, pause: None }),
                OnceLock::new(),
                disk.map(|dir| {
                    let limit = if limits.offline { 0 } else { limits.disk_mib.saturating_mul(1 << 20) };
                    Disk::new(dir, limit)
                }),
            )
        } else {
            Self::Local(Mutex::new(File::open(path)?))
        })
    }
    fn read(&self, pos: u64, out: &mut [u8]) -> Result<()> {
        match self {
            Self::Embedded(bytes)=>{
                let offset=usize::try_from(pos)?;
                bytes.get(offset..).context("Invalid embedded tile offset")?.read_exact(out)?;
            }
            Self::Local(f) => {
                let mut f = f.lock().unwrap();
                f.seek(SeekFrom::Start(pos))?;
                f.read_exact(out)?;
            }
            Self::Remote(url, budget, etag, disk) => {
                let len = out.len() as u64;
                ensure!(len > 0);
                let end = pos.checked_add(len - 1).context("range overflow")?;
                let range = format!("{pos}-{end}");
                let cached = disk.as_ref().zip(etag.get()).map(|(d, tag)| (d, d.path(url, tag, &range)));
                if let Some((_, p)) = &cached
                    && let Ok(mut f) = File::open(p)
                    && f.metadata()?.len() == len
                    && f.read_exact(out).is_ok()
                {
                    return Ok(());
                }
                let mut tag = None;
                let expected = format!("bytes {range}/");
                let header = disk.as_ref().map(|d| d.path(url, "header", "latest"));
                let fetched = (|| -> Result<()> {
                    budget.lock().unwrap().reserve(len)?;
                    HTTP.with(|handle| -> Result<()> {
                        let mut h = handle.borrow_mut();
                        h.reset();
                        h.url(url)?;
                        if let Some(path) = std::env::var_os("CURL_CA_BUNDLE") {
                            h.cainfo(std::path::Path::new(&path))?;
                        }
                        h.range(&range)?;
                        h.useragent("Meridian/0.3")?;
                        let mut mime = String::new();
                        let mut retry = 60;
                        let mut too_long = false;
                        let transfer;
                        h.timeout(Duration::from_secs(18))?;
                        let mut ok = false;
                        let mut offset = 0;
                        {
                            let mut t = h.transfer();
                            t.header_function(|line| {
                                if let Ok(line) = std::str::from_utf8(line)
                                    && let Some((k, v)) = line.split_once(':')
                                {
                                    if k.eq_ignore_ascii_case("content-type") {
                                        mime = v.trim().chars().take(80).collect()
                                    }
                                    if k.eq_ignore_ascii_case("retry-after") {
                                        retry = v.trim().parse::<u64>().unwrap_or(60).clamp(1, 3600)
                                    }
                                    if k.eq_ignore_ascii_case("etag") {
                                        tag = Some(v.trim().to_owned())
                                    }
                                    if k.eq_ignore_ascii_case("content-range") {
                                        ok = v.trim().starts_with(&expected)
                                    }
                                }
                                true
                            })?;
                            t.write_function(|b| {
                                if offset + b.len() > out.len() {
                                    too_long = true;
                                    return Ok(0);
                                }
                                out[offset..offset + b.len()].copy_from_slice(b);
                                offset += b.len();
                                Ok(b.len())
                            })?;
                            transfer = t.perform();
                        }
                        let status = h.response_code()?;
                        if matches!(status, 403 | 429 | 503) {
                            budget.lock().unwrap().pause =
                                Some(std::time::Instant::now() + Duration::from_secs(retry));
                        }
                        if status != 0 && status != 206 {
                            bail!(
                                "HTTP {status} ({mime}) for bytes {range}, expected 206 Partial Content. {}",
                                match status {
                                    403 | 429 | 503 =>
                                        "Requests paused. Wait for the server cooldown before retrying.",
                                    200 => "Server ignored Range. Full response refused.",
                                    _ => "Check the archive URL and service status.",
                                }
                            )
                        }
                        ensure!(!too_long, "HTTP {status}: oversized body for bytes {range}");
                        transfer.context("HTTPS range transfer")?;
                        ensure!(
                            ok && status == 206 && offset == out.len(),
                            "HTTP {status}: wrong Content-Range or length for bytes {range}"
                        );
                        Ok(())
                    })
                })();
                if let Err(e) = fetched {
                    if pos == 0
                        && len == 127
                        && let Some(p) = &header
                        && let Ok(v) = std::fs::read(p)
                        && v.len() > 127
                        && v.starts_with(b"PMTiles\x03")
                        && let Ok(t) = std::str::from_utf8(&v[127..])
                    {
                        out.copy_from_slice(&v[..127]);
                        let _ = etag.set(t.to_owned());
                        let limits_offline = budget.lock().unwrap().limits.offline;
                        budget.lock().unwrap().limits.offline = true;
                        if limits_offline {
                            eprintln!("Using cached archive offline.")
                        } else {
                            eprintln!("{e:#}. Using cached archive offline.")
                        }
                        return Ok(());
                    }
                    return Err(e);
                }
                if let Some(prev) = etag.get() {
                    ensure!(Some(prev) == tag.as_ref(), "archive changed, restart viewer")
                } else if pos == 0
                    && let Some(v) = tag.filter(|v| v.starts_with('"'))
                {
                    if let (Some(d), Some(p)) = (disk, header)
                        && out.starts_with(b"PMTiles\x03")
                    {
                        d.store(&p, &[&*out, v.as_bytes()].concat());
                    }
                    let _ = etag.set(v);
                }
                if let Some((d, p)) = cached {
                    d.store(&p, out)
                }
            }
        }
        Ok(())
    }
}
#[test]
fn budget_check() {
    let mut b = Budget {
        limits: Limits { mib: 1, requests: 2, ..Limits::default() },
        count: 0,
        bytes: 0,
        pause: None,
    };
    assert!(b.reserve(2 << 20).is_err());
    b.reserve(128).unwrap();
    b.reserve(256).unwrap();
    assert!(b.reserve(1).is_err());
    assert_eq!((b.count, b.bytes), (2, 384));
}
#[test]
fn unlimited_default() {
    let mut b = Budget { limits: Limits::default(), bytes: 128 << 20, count: 4096, pause: None };
    b.reserve(127).unwrap();
}

#[cfg(test)]
mod disk_tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let stamp =
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("meridian-{}-{stamp}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cap_counts_replacements_and_preserves_existing_ranges() {
        assert_eq!(Limits::default().disk_mib, 2048);
        let dir = TempDir::new();
        let header = dir.0.join("latest");
        let range = dir.0.join("range");
        fs::write(&header, b"abc").unwrap();
        let disk = Disk::new(dir.0.clone(), 6);
        disk.store(&range, b"xxxx");
        assert!(!range.exists());
        disk.store(&header, b"ab");
        disk.store(&range, b"data");
        disk.store(&header, b"too long");
        assert_eq!(fs::read(&header).unwrap(), b"ab");
        assert_eq!(fs::read(&range).unwrap(), b"data");
        assert_eq!(*disk.size.lock().unwrap(), 6);
        // Lowering the cap never removes old entries.
        for limit in [0, 1] {
            let disk = Disk::new(dir.0.clone(), limit);
            disk.store(&dir.0.join("extra"), b"x");
            assert_eq!(fs::read(&range).unwrap(), b"data");
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
        }
    }

    #[test]
    fn failed_store_does_not_use_space_or_remove_another_writers_temp() {
        let dir = TempDir::new();
        let disk = Disk::new(dir.0.clone(), 4);
        let path = dir.0.join("range");
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&tmp, b"busy").unwrap();
        disk.store(&path, b"data");
        assert!(!path.exists());
        assert_eq!(fs::read(&tmp).unwrap(), b"busy");
        fs::remove_file(tmp).unwrap();
        disk.store(&path, b"data");
        assert_eq!(fs::read(path).unwrap(), b"data");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn concurrent_writes_charge_each_path_once() {
        let dir = TempDir::new();
        let disk = Disk::new(dir.0.clone(), 12);
        std::thread::scope(|scope| {
            for i in 0..12 {
                let disk = &disk;
                scope.spawn(move || {
                    disk.store(&disk.dir.join("shared"), b"same");
                    disk.store(&disk.dir.join(i.to_string()), &[i; 4]);
                });
            }
        });
        assert_eq!(fs::read(dir.0.join("shared")).unwrap(), b"same");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 3);
        assert_eq!(*disk.size.lock().unwrap(), 12);
    }

    #[test]
    fn offline_reads_header_and_ranges_without_reserving_requests() {
        let dir = TempDir::new();
        let disk = Disk::new(dir.0.clone(), 0);
        let url = "https://example.invalid/map.pmtiles";
        let tag = "\"example\"";
        let mut header = [0u8; 127];
        header[..8].copy_from_slice(b"PMTiles\x03");
        fs::write(disk.path(url, "header", "latest"), [&header[..], tag.as_bytes()].concat()).unwrap();
        fs::write(disk.path(url, tag, "127-130"), b"data").unwrap();
        let limits = Limits { offline: true, ..Limits::default() };
        let mut source = Source::new(url, None, limits).unwrap();
        let mut bytes = [0; 127];
        assert!(source.read(0, &mut bytes).is_err());
        if let Source::Remote(_, _, _, cache) = &mut source {
            *cache = Some(disk);
        }
        source.read(0, &mut bytes).unwrap();
        assert_eq!(bytes, header);
        source.read(127, &mut bytes[..4]).unwrap();
        assert_eq!(&bytes[..4], b"data");
        assert!(source.read(131, &mut bytes[..4]).is_err());
        if let Source::Remote(_, budget, ..) = &source {
            assert_eq!(budget.lock().unwrap().count, 0);
        }
    }
}
