use crate::{Camera, Key, camera::Instance};
use lru::LruCache;

// A large pitched viewport can exceed the normal cache size. Evict only
// after touching every tile we need, including the previous level while
// its replacement loads. Return GPU resources to the owning thread.
pub fn retain_tiles<'a, T>(
    cache: &mut LruCache<Key, T>,
    active: impl Iterator<Item = &'a Instance>,
    budget: usize,
    weight: impl Fn(&T) -> usize,
    mut release: impl FnMut(T),
) {
    let mut count = 0;
    for tile in active {
        if cache.contains(&tile.key) {
            cache.promote(&tile.key);
            count += 1;
        }
    }
    let mut bytes = 0usize;
    let mut keep = 0;
    for (_, tile) in cache.iter() {
        bytes = bytes.saturating_add(weight(tile));
        if keep >= count && (keep >= 512 || bytes > budget) {
            break;
        }
        keep += 1;
    }
    while cache.len() > keep {
        let (_, tile) = cache.pop_lru().unwrap();
        release(tile);
    }
}

// Plan the next zoom out. At street scale several zoom steps can fit inside
// the same tile, so look far enough ahead to include its neighbours.
pub fn zoom_out(c: &Camera, ready: impl Fn(Key) -> bool) -> std::collections::VecDeque<Key> {
    let mut next = *c;
    let target = (c.z - 1.).min(c.max as f64 + 1.);
    next.zoom(target - c.z, c.w as f64 / 2., c.h as f64 / 2.);
    if next.globe || next.z == c.z {
        return Default::default();
    }
    next.visible().into_iter().map(|t| t.key).filter(|&k| !ready(k)).take(16).collect()
}

// Fill gaps with nearby cached ground even if no single level covers the
// viewport. Draw coarser parents first, then children. The main layer owns
// all 3D, text and routes so mixed zooms never produce duplicate buildings.
pub fn underlay(c: &Camera, tiles: &[Instance], ready: impl Fn(Key) -> bool) -> Vec<Instance> {
    let mut out = vec![];
    if c.globe || tiles.is_empty() {
        return out;
    }
    let z = tiles[0].key.0;
    let missing: Vec<_> = tiles.iter().filter(|t| !ready(t.key)).map(|t| t.key).collect();
    if missing.is_empty() {
        return out;
    }
    let mut camera = *c;
    for level in z.saturating_sub(2).max(c.min)..=(z + 1).min(c.max) {
        if level == z {
            continue;
        }
        camera.min = level;
        camera.max = level;
        out.extend(camera.visible().into_iter().filter(|t| {
            let Key(_, x, y) = t.key;
            ready(t.key)
                && missing.iter().any(|&Key(_, u, v)| {
                    let shared = level.min(z);
                    (x >> (level - shared), y >> (level - shared)) == (u >> (z - shared), v >> (z - shared))
                })
        }));
    }
    out
}

// When a source zoom changes, retain one complete level until all replacement
// tiles are available. Sharing this list across passes prevents double roofs,
// missing rails and shadows from the wrong level.
pub fn fallback(
    c: &Camera,
    wanted: &[Instance],
    previous: Option<u8>,
    ready: impl Fn(Key) -> bool,
) -> Option<Vec<Instance>> {
    if c.globe || wanted.iter().all(|t| ready(t.key)) {
        return None;
    }
    let z = wanted.first()?.key.0;
    // Once we have switched, an edge tile appearing mid-pan should not
    // revert the entire view. Only backfill the new strip.
    if previous == Some(z) && wanted.iter().any(|t| ready(t.key)) {
        return None;
    }
    let mut camera = *c;
    // A wider view can expose missing neighbours even at the same source zoom.
    // Avoid stretching a distant globe tile over a street-level view.
    let low = c.min.max(z.saturating_sub(2));
    for level in previous
        .into_iter()
        .filter(|&n| n != z && n >= low && n <= z + 1)
        .chain((low..z).rev().filter(|n| Some(*n) != previous))
    {
        camera.min = level;
        camera.max = level;
        let cover = camera.visible();
        if !cover.is_empty() && cover.iter().all(|t| ready(t.key)) {
            return Some(cover);
        }
    }
    None
}

#[test]
fn steep_high_resolution_view_does_not_evict_its_own_tiles() {
    let mut camera = Camera::new([151.214, -33.864], 13.35, 0, 15);
    (camera.w, camera.h) = (3158, 1884);
    camera.pitch = 70f64.to_radians();
    camera.angle = 41f64.to_radians();
    let view = camera.visible();
    assert!(view.len() > 128);
    let mut cache = LruCache::unbounded();
    for batch in view.chunks(8) {
        for tile in batch {
            cache.put(tile.key, ());
        }
        retain_tiles(&mut cache, view.iter(), 128, |_| 1, |_| panic!("evicted an active tile"));
    }
    // Old requests can still complete after a camera change.
    let stale = Key(12, 0, 0);
    cache.put(stale, ());
    retain_tiles(&mut cache, view.iter(), 128, |_| 1, |_| {});
    assert!(!cache.contains(&stale));
    assert!(view.iter().all(|tile| cache.contains(&tile.key)));

    camera.pitch = 0.;
    let flat = camera.visible();
    for tile in &flat {
        cache.put(tile.key, ());
    }
    let before = cache.len();
    let mut released = 0;
    retain_tiles(&mut cache, flat.iter(), 128, |_| 1, |_| released += 1);
    assert_eq!(cache.len(), 128);
    assert_eq!(released, before - 128);
    assert!(flat.iter().all(|tile| cache.contains(&tile.key)));
}
#[test]
fn delayed_siblings_swap_together() {
    use std::collections::HashSet;
    let c = Camera::new([151.211, -33.86], 15.1, 0, 15);
    let v = c.visible();
    let mut ready = HashSet::new();
    for t in &v {
        let frame = fallback(&c, &v, Some(14), |k| k.0 == 14 || ready.contains(&k)).unwrap();
        assert!(frame.iter().all(|s| s.key.0 == 14));
        ready.insert(t.key);
    }
    assert!(fallback(&c, &v, Some(14), |k| ready.contains(&k)).is_none());
}
#[test]
fn retain_recent_history_until_the_memory_or_count_limit() {
    let mut cache = LruCache::unbounded();
    for i in 0..600 {
        cache.put(Key(15, i, 0), 3usize);
    }
    retain_tiles(&mut cache, std::iter::empty(), usize::MAX, |v| *v, |_| {});
    assert_eq!(cache.len(), 512);
    retain_tiles(&mut cache, std::iter::empty(), 601, |v| *v, |_| {});
    assert_eq!(cache.len(), 200);
    assert!(cache.contains(&Key(15, 400, 0)));
    assert!(!cache.contains(&Key(15, 399, 0)));
}

#[test]
fn warm_parents_and_neighbours_before_a_zoom_out() {
    let mut c = Camera::new([151.214, -33.864], 15.6, 0, 15);
    let warm = zoom_out(&c, |_| false);
    assert!(!warm.is_empty() && warm.len() <= 16);
    assert!(warm.iter().all(|k| k.0 == 14));
    let v = c.visible();
    let cover = fallback(&c, &v, Some(15), |k| warm.contains(&k)).unwrap();
    assert!(cover.iter().all(|t| t.key.0 == 14));
    c.z = 16.6;
    let ready = c.visible();
    let neighbours = zoom_out(&c, |k| ready.iter().any(|t| t.key == k));
    assert!(!neighbours.is_empty());
    assert!(neighbours.iter().all(|k| k.0 == 15 && !ready.iter().any(|t| t.key == *k)));
    assert!(zoom_out(&c, |_| true).is_empty());
    c.z = 20.;
    let street = c.visible();
    let warm = zoom_out(&c, |k| street.iter().any(|t| t.key == k));
    assert!(!warm.is_empty() && warm.iter().all(|k| k.0 == 15));
}

#[test]
fn a_missing_strip_does_not_flip_the_whole_scene() {
    let c = Camera::new([151.214, -33.864], 14.1, 0, 15);
    let v = c.visible();
    let k = v.last().unwrap().key;
    let ready = |key: Key| key != k;
    assert!(fallback(&c, &v, Some(14), ready).is_none());
    let fill = underlay(&c, &v, ready);
    assert!(fill.iter().any(|t| t.key == Key(13, k.1 / 2, k.2 / 2)));
    assert!(fill.iter().any(|t| t.key.0 == 15));
    assert!(fill.iter().all(|t| t.key.0 != 14));
    assert!(underlay(&c, &v, |_| true).is_empty());
}
