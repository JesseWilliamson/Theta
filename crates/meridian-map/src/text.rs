use ab_glyph_rasterizer::{Point, Rasterizer, point};
use glow::{Context as Gl, HasContext};
use rustybuzz::{
    Direction, Face, UnicodeBuffer,
    ttf_parser::{GlyphId, OutlineBuilder},
};
use std::{collections::HashMap, rc::Rc};
// Sample twice per logical pixel, including along curved roads. Keep
// layout and collision boxes in logical pixels at every display scale.
const SCALE: f32 = 2.;
const FONT: f32 = 12.;
const CELL: usize = 48;
pub const SIZE: i32 = CELL as i32 * 64;
struct Pen {
    r: Rasterizer,
    last: Point,
    start: Point,
    scale: f32,
    x: f32,
    y: f32,
}
impl Pen {
    fn xy(&self, x: f32, y: f32) -> Point {
        point(self.x + x * self.scale, self.y - y * self.scale)
    }
}
impl OutlineBuilder for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.last = self.xy(x, y);
        self.start = self.last
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.xy(x, y);
        self.r.draw_line(self.last, p);
        self.last = p
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        let p = self.xy(x, y);
        self.r.draw_quad(self.last, self.xy(a, b), p);
        self.last = p
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        let p = self.xy(x, y);
        self.r.draw_cubic(self.last, self.xy(a, b), self.xy(c, d), p);
        self.last = p
    }
    fn close(&mut self) {
        self.r.draw_line(self.last, self.start);
        self.last = self.start
    }
}
#[derive(Clone, Copy)]
struct Image {
    u: f32,
    v: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}
pub struct Glyph {
    pub pos: f32,
    pub y: f32,
    img: Image,
}
pub struct Run {
    pub width: f32,
    pub glyphs: Vec<Glyph>,
}
pub struct Atlas {
    faces: Vec<Face<'static>>,
    images: HashMap<(usize, u16), Image>,
    runs: lru::LruCache<String, Rc<Run>>,
    updates: Vec<(i32, i32, Vec<u8>)>,
    pub texture: glow::Texture,
}
fn fonts() -> Vec<Face<'static>> {
    let bytes: &[&[u8]] = &[
        include_bytes!("../assets/DejaVuSans-Bold.ttf"),
        include_bytes!(concat!(env!("OUT_DIR"), "/cjk.ttc")),
        include_bytes!("../assets/fonts/NotoSansArmenian-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansBengali-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansDevanagari-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansEthiopic-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansGeorgian-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansGujarati-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansGurmukhi-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansKannada-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansKhmer-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansLao-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansMalayalam-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansMyanmar-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansOriya-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansSinhala-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansTamil-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansTelugu-Bold.ttf"),
        include_bytes!("../assets/fonts/NotoSansThai-Bold.ttf"),
    ];
    bytes.iter().filter_map(|b| Face::from_slice(b, 0)).collect()
}
fn shape(faces: &[Face<'_>], s: &str) -> (f32, Vec<(usize, u16, f32, f32)>) {
    let mut x = 0.;
    let mut glyphs = vec![];
    let bidi = unicode_bidi::BidiInfo::new(s, None);
    for para in &bidi.paragraphs {
        let (levels, runs) = bidi.visual_runs(para, para.range.clone());
        for r in runs {
            let rtl = levels[r.start].is_rtl();
            let mut chunks: Vec<(usize, usize, usize)> = vec![];
            for (offset, ch) in s[r.clone()].char_indices() {
                let start = r.start + offset;
                let face = if ch.is_whitespace() || matches!(ch, '\u{200c}' | '\u{200d}' | '\u{fe0f}') {
                    chunks.last().map_or(0, |a| a.0)
                } else {
                    faces.iter().position(|f| f.glyph_index(ch).is_some()).unwrap_or(0)
                };
                if let Some(last) = chunks.last_mut()
                    && last.0 == face
                {
                    last.2 = start + ch.len_utf8()
                } else {
                    chunks.push((face, start, start + ch.len_utf8()))
                }
            }
            if rtl {
                chunks.reverse()
            }
            for (id, a, b) in chunks {
                let mut buf = UnicodeBuffer::new();
                buf.push_str(&s[a..b]);
                buf.set_direction(if rtl { Direction::RightToLeft } else { Direction::LeftToRight });
                buf.guess_segment_properties();
                let face = &faces[id];
                let scale = FONT / face.units_per_em() as f32;
                let shaped = rustybuzz::shape(face, &[], buf);
                for (info, pos) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
                    glyphs.push((
                        id,
                        info.glyph_id as u16,
                        x + pos.x_offset as f32 * scale,
                        -pos.y_offset as f32 * scale,
                    ));
                    x += pos.x_advance as f32 * scale;
                }
            }
        }
    }
    (x, glyphs)
}
impl Atlas {
    pub fn new(texture: glow::Texture) -> Self {
        Self {
            faces: fonts(),
            images: HashMap::new(),
            runs: lru::LruCache::new(8192.try_into().unwrap()),
            updates: vec![],
            texture,
        }
    }
    pub fn begin(&mut self) -> bool {
        if self.images.len() > 3700 {
            self.runs.clear();
            self.images.clear();
            true
        } else {
            false
        }
    }
    fn image(&mut self, id: usize, glyph: u16) -> Option<Image> {
        if let Some(i) = self.images.get(&(id, glyph)) {
            return Some(*i);
        }
        let face = &self.faces[id];
        let gid = GlyphId(glyph);
        let bbox = face.glyph_bounding_box(gid)?;
        let scale = FONT * SCALE / face.units_per_em() as f32;
        let x = (bbox.x_min as f32 * scale).floor() - 3.;
        let y = (-bbox.y_max as f32 * scale).floor() - 3.;
        let slot = self.images.len();
        if slot >= 4096 {
            return None;
        }
        let mut pen = Pen {
            r: Rasterizer::new(CELL, CELL),
            scale,
            x: -x,
            y: -y,
            start: point(0., 0.),
            last: point(0., 0.),
        };
        face.outline_glyph(gid, &mut pen)?;
        let mut data = vec![0u8; CELL * CELL * 2];
        pen.r.for_each_pixel_2d(|x, y, a| {
            let alpha = (a * 255.).round() as u8;
            if alpha == 0 {
                return;
            }
            data[(y as usize * CELL + x as usize) * 2] = alpha;
            for i in -2i32..=2 {
                for j in -2i32..=2 {
                    let (u, v) = (x as i32 + i, y as i32 + j);
                    if i * i + j * j <= 5 && (0..CELL as i32).contains(&u) && (0..CELL as i32).contains(&v) {
                        let k = (v as usize * CELL + u as usize) * 2 + 1;
                        data[k] = data[k].max(alpha);
                    }
                }
            }
        });
        let (u, v) = ((slot % 64 * CELL) as i32, (slot / 64 * CELL) as i32);
        self.updates.push((u, v, data));
        let img = Image {
            x,
            y,
            u: u as f32,
            v: v as f32,
            w: ((bbox.x_max as f32 * scale).ceil() + 3. - x).min(CELL as f32),
            h: ((-bbox.y_min as f32 * scale).ceil() + 3. - y).min(CELL as f32),
        };
        self.images.insert((id, glyph), img);
        Some(img)
    }
    pub fn run(&mut self, s: &str) -> Rc<Run> {
        if let Some(r) = self.runs.get(s) {
            return r.clone();
        }
        let (width, items) = shape(&self.faces, s);
        let glyphs = items
            .into_iter()
            .filter_map(|(id, gid, x, y)| {
                let img = self.image(id, gid)?;
                Some(Glyph { pos: x + (img.x + img.w * 0.5) / SCALE, y: y + img.y / SCALE + 4.5, img })
            })
            .collect();
        let r = Rc::new(Run { width, glyphs });
        self.runs.put(s.into(), r.clone());
        r
    }
    pub fn upload(&mut self, g: &Gl) {
        unsafe {
            g.active_texture(glow::TEXTURE0);
            g.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            for (x, y, data) in self.updates.drain(..) {
                g.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    x,
                    y,
                    CELL as i32,
                    CELL as i32,
                    glow::RG,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&data)),
                )
            }
        }
    }
}
impl Glyph {
    pub fn emit(&self, verts: &mut Vec<[f32; 6]>, [x, y, co, si]: [f32; 4]) {
        let Image { u, v, w, h, .. } = self.img;
        for (a, b) in [(0., 0.), (w, 0.), (w, h), (0., 0.), (w, h), (0., h)] {
            let (dx, dy) = ((a - w * 0.5) / SCALE, b / SCALE + self.y);
            verts.push([
                x + dx * co - dy * si,
                y + dx * si + dy * co,
                (u + a) / SIZE as f32,
                (v + b) / SIZE as f32,
                0.,
                1.,
            ])
        }
    }
}
pub fn along(path: &[[f32; 3]], d: f32) -> [f32; 2] {
    let i = path.partition_point(|p| p[2] < d).clamp(1, path.len() - 1);
    let a = path[i - 1];
    let b = path[i];
    let t = ((d - a[2]) / (b[2] - a[2]).max(0.001)).clamp(0., 1.);
    [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]
}
#[test]
fn languages() {
    let f = fonts();
    for s in [
        "Hà Nội",
        "東京",
        "上海",
        "서울",
        "العربية",
        "भारत",
        "বাংলা",
        "กรุงเทพ",
        "Ελλάδα",
        "Київ",
        "ירושלים",
        "Auckland دبي 42",
    ] {
        let (w, g) = shape(&f, s);
        assert!(w > 0. && g.iter().all(|i| i.1 != 0), "{s}")
    }
    assert!(shape(&f, "لا").1.len() < 2);
}
#[test]
fn curved() {
    let path = [[0., 0., 0.], [10., 0., 10.], [18., 6., 20.]];
    assert_eq!(along(&path, 5.), [5., 0.]);
    assert_eq!(along(&path, 15.), [14., 3.])
}
