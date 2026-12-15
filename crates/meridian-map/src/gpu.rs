// All GL calls run on the thread owning the current GL context.
#![allow(unsafe_op_in_unsafe_fn)]
use crate::{
    camera::{Camera, Instance},
    mesh::Mesh,
};
use anyhow::{Result, bail};
use glow::{Context as Gl, HasContext};
#[cfg(feature = "labels")]
use std::collections::HashSet;
pub(crate) unsafe fn program(g: &Gl, v: &str, f: &str) -> Result<glow::Program> {
    let p = g.create_program().unwrap();
    for (kind, src) in [(glow::VERTEX_SHADER, v), (glow::FRAGMENT_SHADER, f)] {
        let sh = g.create_shader(kind).unwrap();
        g.shader_source(sh, src);
        g.compile_shader(sh);
        if !g.get_shader_compile_status(sh) {
            bail!("{}", g.get_shader_info_log(sh))
        }
        g.attach_shader(p, sh);
        g.delete_shader(sh)
    }
    g.link_program(p);
    if !g.get_program_link_status(p) {
        bail!("{}", g.get_program_info_log(p))
    }
    Ok(p)
}
pub struct Tile {
    pub bytes: usize,
    routes: Vec<crate::routes::Route>,
    #[cfg(feature = "labels")]
    roads: Vec<(Vec<[f32; 2]>, String, u8)>,
    vao: glow::VertexArray,
    v: glow::Buffer,
    i: glow::Buffer,
    count: i32,
    labels: Vec<([f32; 2], String, u8)>,
}
impl Tile {
    pub unsafe fn upload(g: &Gl, m: Mesh) -> Self {
        use std::mem::size_of_val;
        let bytes = size_of::<Self>()
            + size_of_val(m.buf.vertices.as_slice())
            + size_of_val(m.buf.indices.as_slice())
            + size_of_val(m.routes.as_slice())
            + m.routes.iter().map(|r| size_of_val(r.points.as_slice())).sum::<usize>()
            + size_of_val(m.roads.as_slice())
            + size_of_val(m.labels.as_slice())
            + m.roads.iter().map(|(p, s, _)| size_of_val(p.as_slice()) + s.len()).sum::<usize>()
            + m.labels.iter().map(|(_, s, _)| s.len()).sum::<usize>();
        let vao = g.create_vertex_array().unwrap();
        g.bind_vertex_array(Some(vao));
        let v = g.create_buffer().unwrap();
        let i = g.create_buffer().unwrap();
        g.bind_buffer(glow::ARRAY_BUFFER, Some(v));
        g.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(&m.buf.vertices), glow::STATIC_DRAW);
        g.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(i));
        g.buffer_data_u8_slice(
            glow::ELEMENT_ARRAY_BUFFER,
            bytemuck::cast_slice(&m.buf.indices),
            glow::STATIC_DRAW,
        );
        g.enable_vertex_attrib_array(0);
        g.enable_vertex_attrib_array(1);
        g.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 20, 0);
        g.enable_vertex_attrib_array(2);
        g.vertex_attrib_pointer_f32(2, 2, glow::FLOAT, false, 20, 12);
        g.vertex_attrib_pointer_i32(1, 1, glow::UNSIGNED_INT, 20, 8);
        Self {
            vao,
            v,
            i,
            bytes,
            count: m.buf.indices.len() as i32,
            #[cfg(feature = "labels")]
            roads: m.roads,
            routes: m.routes,
            labels: m.labels,
        }
    }
    pub unsafe fn delete(self, g: &Gl) {
        g.delete_vertex_array(self.vao);
        g.delete_buffer(self.v);
        g.delete_buffer(self.i)
    }
}
use crate::archive::Key;
struct Surface {
    fb: glow::Framebuffer,
}
impl Surface {
    unsafe fn new(g: &Gl, size: i32, samples: i32) -> Self {
        let fb = g.create_framebuffer().unwrap();
        g.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
        let rb = g.create_renderbuffer().unwrap();
        g.bind_renderbuffer(glow::RENDERBUFFER, Some(rb));
        g.renderbuffer_storage_multisample(glow::RENDERBUFFER, samples, glow::RGBA8, size, size);
        g.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb));
        assert_eq!(g.check_framebuffer_status(glow::FRAMEBUFFER), glow::FRAMEBUFFER_COMPLETE);
        g.bind_framebuffer(glow::FRAMEBUFFER, None);
        // Release the name after unbinding. The attachment keeps its storage alive.
        g.delete_renderbuffer(rb);
        Self { fb }
    }
}
pub struct Renderer {
    map_dark: glow::UniformLocation,
    palette: glow::UniformLocation,
    pass: glow::UniformLocation,
    base: glow::VertexArray,
    globe: Option<crate::globe::Globe>,
    scratch: Option<Surface>,
    theme: crate::Theme,
    text_dark: glow::UniformLocation,
    water: glow::UniformLocation,
    map: glow::Program,
    view: glow::UniformLocation,
    origin: glow::UniformLocation,
    stroke: glow::UniformLocation,
    lens: glow::UniformLocation,
    text: glow::Program,
    screen: glow::UniformLocation,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    #[cfg(feature = "labels")]
    atlas: crate::text::Atlas,
    verts: Vec<[f32; 6]>,
    strips: Vec<crate::routes::Vertex>,
    route_paint: glow::UniformLocation,
    route_ink: glow::UniformLocation,
    pub placement: crate::placement::Placement,
    limit: usize,
}
impl Renderer {
    pub unsafe fn new(g: &Gl) -> Result<Self> {
        let map = program(g, include_str!("map.vert"), include_str!("map.frag"))?;
        let text = program(
            g,
            r#"#version 330 core
 layout(location=0) in vec4 vertex;
 uniform vec2 screen;
 layout(location=1) in float style;layout(location=2) in float opacity;flat out float alpha;flat out int kind;out vec2 uv;out float invDepth;
 void main(){gl_Position=vec4(vertex.xy*screen+vec2(-1,1),0,1);uv=vertex.zw;kind=int(style);invDepth=opacity;alpha=kind==40?1.:opacity;
 // Track positions are relative to the viewport centre. The last lane holds clip w.
 if(kind==42||kind==43){gl_Position=vec4(vertex.xy*screen,0.,opacity);alpha=1.;}}"#,
            include_str!("symbol.frag"),
        )?;
        #[cfg(feature = "labels")]
        let tex = {
            let tex = g.create_texture().unwrap();
            g.bind_texture(glow::TEXTURE_2D, Some(tex));
            g.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RG8 as i32,
                crate::text::SIZE,
                crate::text::SIZE,
                0,
                glow::RG,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            for p in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                g.tex_parameter_i32(glow::TEXTURE_2D, p, glow::LINEAR as i32)
            }
            tex
        };
        let vao = g.create_vertex_array().unwrap();
        g.bind_vertex_array(Some(vao));
        let vbo = g.create_buffer().unwrap();
        g.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        g.enable_vertex_attrib_array(0);
        g.vertex_attrib_pointer_f32(0, 4, glow::FLOAT, false, 24, 0);
        g.enable_vertex_attrib_array(1);
        g.vertex_attrib_pointer_f32(1, 1, glow::FLOAT, false, 24, 16);
        g.enable_vertex_attrib_array(2);
        g.vertex_attrib_pointer_f32(2, 1, glow::FLOAT, false, 24, 20);
        g.use_program(Some(map));
        Ok(Self {
            globe: None,
            scratch: None,
            pass: g.get_uniform_location(map, "passKind").unwrap(),
            base: g.create_vertex_array().unwrap(),
            palette: g.get_uniform_location(map, "paints[0]").unwrap(),
            map_dark: g.get_uniform_location(map, "dark").unwrap(),
            theme: crate::Theme::Default,
            text_dark: g.get_uniform_location(text, "dark").unwrap(),
            water: g.get_uniform_location(map, "water").unwrap(),
            map,
            view: g.get_uniform_location(map, "view").unwrap(),
            stroke: g.get_uniform_location(map, "stroke").unwrap(),
            lens: g.get_uniform_location(map, "lens").unwrap(),
            origin: g.get_uniform_location(map, "origin").unwrap(),
            text,
            screen: g.get_uniform_location(text, "screen").unwrap(),
            vao,
            vbo,
            #[cfg(feature = "labels")]
            atlas: crate::text::Atlas::new(tex),
            verts: vec![],
            placement: Default::default(),
            strips: vec![],
            route_paint: g.get_uniform_location(text, "routePaint").unwrap(),
            route_ink: g.get_uniform_location(text, "routeInk").unwrap(),
            limit: 0,
        })
    }
    fn badge(&mut self, x: f32, y: f32, w: f32, h: f32, id: u8) {
        for (a, b) in [(-w, -h), (w, -h), (w, h), (-w, -h), (w, h), (-w, h)] {
            self.verts.push([x + a, y + b, a, b, id as f32, 1.]);
        }
    }
    fn points(&mut self, mut candidates: Vec<(f32, f32, &str, u8)>, camera: &Camera) {
        candidates.sort_by_cached_key(|a| {
            let rank = |v: &(f32, f32, &str, u8)| {
                let priority = match v.3 {
                    12 => 0,
                    0..=2 => 1,
                    3 | 4 | 10 => 2,
                    5..=7 => 3,
                    _ => 4,
                };
                // Reserve scarce overview labels for the region in focus.
                let distance = if camera.z < 6. {
                    (v.0 - camera.w as f32 * 0.5).hypot(v.1 - camera.h as f32 * 0.5) as u32
                } else {
                    0
                };
                (
                    v.3 != 12,
                    distance / 150,
                    !self.placement.retained(v.2, v.3, [v.0, v.1]),
                    priority,
                    distance,
                    v.2.len(),
                )
            };
            (rank(a), a.2)
        });
        for (x, y, name, icon) in candidates {
            if self.placement.len() >= if camera.z < 6. { self.limit } else { self.limit * 2 / 3 } {
                break;
            }
            self.label(x, y, name, false, None, icon);
        }
    }
    fn label(
        &mut self,
        x: f32,
        y: f32,
        s: &str,
        force: bool,
        path: Option<(&[[f32; 3]], f32)>,
        icon: u8,
    ) -> bool {
        if !force && (self.placement.len() >= self.limit || self.placement.duplicate(s, [x, y])) {
            return false;
        }
        let anchor = [x, y];
        let marker = cfg!(feature = "icons") && matches!(icon, 1..=7 | 10);
        let padding = if self.placement.retained(s, icon, anchor) { 0. } else { 4. };
        #[cfg(not(feature = "labels"))]
        {
            let _ = path;
            // Centre the badge on the feature without shaping or reserving text.
            if !marker || !self.placement.reserve([x, y, 12. + padding, 12. + padding], false) {
                return false;
            }
            let start = self.verts.len();
            self.badge(x, y, 12., 12., 20 + icon);
            self.placement.place(s, icon, anchor, &mut self.verts[start..]);
            true
        }
        #[cfg(feature = "labels")]
        {
            let y = if marker { y + 14. } else { y };
            let run = self.atlas.run(s);
            let (mut rx, mut ry) =
                (run.width * 0.5 + 17. + padding, if marker { 35. } else { 21f32 } + padding);
            let start = self.verts.len();
            if let Some((path, mid)) = path {
                use crate::text::along;

                if mid.min(path.last().unwrap()[2] - mid) < run.width / 2. + 5. {
                    return false;
                }
                let sign = if along(path, mid - 6.)[0] > along(path, mid + 6.)[0] { -1. } else { 1. };
                rx = 0.;
                ry = 0.;
                let mut prev = None;
                for glyph in &run.glyphs {
                    let d = mid + sign * (glyph.pos - run.width * 0.5);
                    let [x0, y0] = along(path, d - 6. * sign);
                    let [x1, y1] = along(path, d + 6. * sign);
                    let len = (x1 - x0).hypot(y1 - y0);
                    let (co, si) = ((x1 - x0) / len, (y1 - y0) / len);
                    if len < 8. || co < -0.1 || prev.is_some_and(|(a, b): (f32, f32)| a * co + b * si < 0.88)
                    {
                        self.verts.truncate(start);
                        return false;
                    }
                    prev = Some((co, si));
                    let [u, v] = along(path, d);
                    rx = rx.max((u - x).abs() + 12.);
                    ry = ry.max((v - y).abs() + 12.);
                    glyph.emit(&mut self.verts, [u, v, co, si]);
                }
            }
            if !self.placement.reserve(
                [x, if marker { y - 9. } else { y }, rx + if path.is_some() { padding } else { 0. }, ry],
                force,
            ) {
                self.verts.truncate(start);
                return false;
            }
            if path.is_none() {
                for glyph in &run.glyphs {
                    glyph.emit(&mut self.verts, [x - run.width * 0.5 + glyph.pos, y, 1., 0.])
                }
            }
            for v in &mut self.verts[start..] {
                v[4] = icon as f32;
            }
            if marker {
                self.badge(x, y - 18., 12., 12., 20 + icon);
            }
            if !force {
                self.placement.place(s, icon, anchor, &mut self.verts[start..]);
            }
            true
        }
    }
    unsafe fn draw_routes(
        &self,
        g: &Gl,
        w: f32,
        h: f32,
        palette: &crate::mesh::Palette,
        (color, width, dash): (u32, f32, [f32; 2]),
    ) {
        if self.strips.is_empty() {
            return;
        }
        g.enable(glow::BLEND);
        g.blend_func_separate(
            glow::SRC_ALPHA,
            glow::ONE_MINUS_SRC_ALPHA,
            glow::ONE,
            glow::ONE_MINUS_SRC_ALPHA,
        );
        g.use_program(Some(self.text));
        g.uniform_2_f32(Some(&self.screen), 2. / w, -2. / h);
        g.uniform_3_f32(Some(&self.route_paint), width * 0.5, dash[0], dash[0] + dash[1]);
        let [red, green, blue, opacity] = palette[color as usize];
        g.uniform_4_f32(Some(&self.route_ink), red, green, blue, opacity);
        g.bind_vertex_array(Some(self.vao));
        g.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
        g.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(&self.strips), glow::STREAM_DRAW);
        g.draw_arrays(glow::TRIANGLES, 0, self.strips.len() as i32);
        g.disable(glow::BLEND);
        g.use_program(Some(self.map));
    }
    unsafe fn draw_ground(&self, g: &Gl, c: &Camera, t: Instance, tile: &Tile) {
        let factor = crate::mesh::stroke_factor(c.z, t.key.0, t.scale);
        g.uniform_1_f32(Some(&self.stroke), factor - 1.);
        g.uniform_3_f32(Some(&self.origin), t.x, t.y, t.scale);
        // Loaded tiles own their ocean fill. Uncovered pixels keep the theme backdrop.
        g.uniform_1_i32(Some(&self.pass), 1);
        g.bind_vertex_array(Some(self.base));
        g.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        g.uniform_1_i32(Some(&self.pass), 0);
        g.bind_vertex_array(Some(tile.vao));
        g.draw_elements(glow::TRIANGLES, tile.count, glow::UNSIGNED_INT, 0);
    }

    pub fn animating(&self) -> bool {
        self.placement.animating
    }
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn draw<'a>(
        &mut self,
        g: &Gl,
        c: &Camera,
        tiles: impl Iterator<Item = (Instance, &'a Tile)> + Clone,
        underlay: impl Iterator<Item = (Instance, &'a Tile)>,
        style: &crate::mesh::Style,
        theme: crate::Theme,
        size: [i32; 2],
        backing: [f32; 3],
        target: Option<glow::Framebuffer>,
    ) {
        let (w, h) = (c.w as f32, c.h as f32);
        let (s, co) = (c.angle as f32).sin_cos();
        g.viewport(0, 0, size[0], size[1]);
        let changed = theme != self.theme;
        if changed {
            self.theme = theme;
            if let Some(o) = self.globe.take() {
                o.free(g);
            }
        }
        let z = c.z as f32;
        let [red, green, blue, _] = style.bg.at(z, theme.dark());
        let bg = [red, green, blue];
        let palette = style.palette(z, theme.dark());
        g.use_program(Some(self.text));
        g.uniform_1_i32(Some(&self.text_dark), i32::from(theme.dark()));
        g.bind_framebuffer(glow::FRAMEBUFFER, target);
        g.clear_color(backing[0], backing[1], backing[2], 1.);
        g.enable(glow::SCISSOR_TEST);
        g.scissor(0, 0, size[0], size[1]);
        g.clear(glow::COLOR_BUFFER_BIT);
        g.disable(glow::SCISSOR_TEST);
        g.use_program(Some(self.map));
        g.clear_color(bg[0], bg[1], bg[2], 1.);
        g.uniform_1_i32(Some(&self.pass), 0);
        g.uniform_4_f32_slice(Some(&self.palette), palette.as_flattened());
        g.uniform_1_i32(Some(&self.map_dark), i32::from(theme.dark()));
        g.uniform_3_f32(Some(&self.water), bg[0], bg[1], bg[2]);
        g.uniform_1_f32(Some(&self.stroke), 0.);
        g.uniform_4_f32(Some(&self.view), 2. / w, -2. / h, co, s);
        let (sp, cp) = (c.pitch as f32).sin_cos();
        let inv = c.lens() as f32;
        g.uniform_3_f32(Some(&self.lens), sp, cp, inv);
        let atmosphere = cfg!(feature = "atmosphere") && !c.globe && cp - sp / 3. < 0.228;
        let level = tiles.clone().next().map_or(0, |(t, _)| t.key.0);
        #[cfg(feature = "labels")]
        let roads = tiles.clone();
        let routes = tiles.clone();
        let labels = cfg!(any(feature = "labels", feature = "icons"));
        #[cfg(feature = "labels")]
        let changed = self.atlas.begin() || changed;
        self.placement.begin(c, true, changed);
        self.verts.clear();
        // A small globe in a wide pane only has room for labels on the disc.
        let area =
            if c.globe { (w * h).min(std::f32::consts::PI * (c.radius() as f32).powi(2)) } else { w * h };
        self.limit = ((area / if c.z < 6. { 39000. } else { 32000. }) as usize).clamp(9, 180);
        let mut points = Vec::new();
        if c.globe {
            let scratch = self
                .scratch
                .get_or_insert_with(|| Surface::new(g, 1024, g.get_parameter_i32(glow::MAX_SAMPLES).min(4)));
            let globe = self
                .globe
                .get_or_insert_with(|| crate::globe::Globe::new(g, c.max.min(2), bg).expect("globe shader"));
            g.clear_color(bg[0], bg[1], bg[2], 1.);
            let n = 1 << globe.z;
            let prev = globe.loaded;
            g.bind_framebuffer(glow::FRAMEBUFFER, Some(globe.fb));
            g.uniform_4_f32(Some(&self.view), 1. / 256., 1. / 256., 1., 0.);
            g.uniform_3_f32(Some(&self.lens), 0., 1., 0.);
            g.uniform_3_f32(Some(&self.origin), -256., -256., 1.);
            let mut reserved = [false; crate::globe::DETAIL_PAGES];
            globe.lookup.fill(-1);
            for (t, _) in tiles.clone() {
                if let Some(i) = globe.pages.iter().position(|k| *k == Some(t.key)) {
                    reserved[i] = true;
                }
            }
            for i in 0..4 {
                g.enable(glow::CLIP_DISTANCE0 + i);
            }
            for (t, tile) in tiles.clone() {
                let Key(z, x, y) = t.key;
                let (dest, dx, dy) = if z >= 3 {
                    // Wide and polar views can contain tiles eight columns
                    // apart. Probe in the same order as sampleLevel in GLSL.
                    let mut idx = ((x & 7) + 8 * (y & 7) + 64 * u32::from(z & 1)) as usize;
                    while globe.lookup[idx] >= 0 {
                        idx = (idx + 1) % globe.lookup.len();
                    }
                    let tag = ((x + 64 * y + 4096 * u32::from(z)) << 5) as i32;
                    if let Some(i) = globe.pages.iter().position(|k| *k == Some(t.key)) {
                        globe.lookup[idx] = tag + i as i32;
                        continue;
                    }
                    let Some(i) = reserved.iter().position(|v| !*v) else {
                        continue;
                    };
                    reserved[i] = true;
                    globe.pages[i] = Some(t.key);
                    globe.lookup[idx] = tag + i as i32;
                    g.bind_framebuffer(glow::FRAMEBUFFER, Some(globe.detail_fb));
                    g.framebuffer_texture_layer(
                        glow::FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        Some(globe.detail),
                        0,
                        i as i32,
                    );
                    (globe.detail_fb, 0, 0)
                } else {
                    if z != globe.z {
                        continue;
                    }
                    let bit = 1u64 << (y * n + x);
                    if globe.loaded & bit != 0 {
                        continue;
                    }
                    globe.loaded |= bit;
                    (globe.fb, x as i32 * 1024, y as i32 * 1024)
                };
                // Resolve the multisampled vector tile once, then reuse it during camera motion.
                g.bind_framebuffer(glow::FRAMEBUFFER, Some(scratch.fb));
                g.viewport(0, 0, 1024, 1024);
                g.clear(glow::COLOR_BUFFER_BIT);
                g.bind_vertex_array(Some(tile.vao));
                g.draw_elements(glow::TRIANGLES, tile.count, glow::UNSIGNED_INT, 0);
                g.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(dest));
                g.blit_framebuffer(
                    0,
                    0,
                    1024,
                    1024,
                    dx,
                    dy,
                    dx + 1024,
                    dy + 1024,
                    glow::COLOR_BUFFER_BIT,
                    glow::NEAREST,
                );
            }
            for i in 0..4 {
                g.disable(glow::CLIP_DISTANCE0 + i);
            }
            g.bind_vertex_array(Some(self.vao));
            globe.display(g, c, prev != globe.loaded, backing, target, size);
            if labels {
                let (lo, hi, tween) = c.globe_levels();
                let target = if tween >= 0.5 { hi } else { lo };
                let ready = tiles.clone().any(|(t, _)| t.key.0 == target);
                for (t, tile) in tiles {
                    if ready && t.key.0 != target {
                        continue;
                    }
                    for (pt, name, icon) in &tile.labels {
                        if let Some([x, y]) = c.project_globe(t.key, *pt)
                            && x > 0.
                            && y > 0.
                            && x < w
                            && y < h
                        {
                            points.push((x, y, name.as_str(), *icon))
                        }
                    }
                }
                self.points(points, c);
            }
        } else {
            let fading = palette.iter().any(|p| p[3] > 0. && p[3] < 1.);
            if fading {
                g.enable(glow::BLEND);
                g.blend_func_separate(
                    glow::SRC_ALPHA,
                    glow::ONE_MINUS_SRC_ALPHA,
                    glow::ONE,
                    glow::ONE_MINUS_SRC_ALPHA,
                );
            }
            for i in 0..4 {
                g.enable(glow::CLIP_DISTANCE0 + i);
            }
            for (t, tile) in underlay.chain(tiles) {
                self.draw_ground(g, c, t, tile);
                if labels && t.key.0 == level {
                    for ([x, y], name, icon) in &tile.labels {
                        if c.z < 15. && (5..=11).contains(icon) || c.z < 16.5 && *icon == 11 {
                            continue;
                        }
                        let (a, b) = (t.x + x * t.scale, t.y + y * t.scale);
                        let dy = a * s + b * co;
                        let depth = 1. - dy * sp * inv;
                        if depth <= 0.1 || (atmosphere && cp / depth < 0.165) {
                            continue;
                        }
                        let (x, y) = (w / 2. + (a * co - b * s) / depth, h / 2. + dy * cp / depth);
                        if x > -36. && x < w + 36. && y > -24. && y < h + 24. {
                            points.push((x, y, name.as_str(), *icon));
                        }
                    }
                }
            }
            for i in 0..4 {
                g.disable(glow::CLIP_DISTANCE0 + i);
            }
            if fading {
                g.disable(glow::BLEND);
            }
            if labels {
                self.points(points, c);
            }
            #[cfg(feature = "labels")]
            if c.z >= 15. {
                let mut used = HashSet::new();
                let mut routes = Vec::new();
                for (t, tile) in roads {
                    for (line, name, icon) in &tile.roads {
                        // Try the segment under the previous label before allowing
                        // another tile with the same street name to claim it.
                        if let Some(previous) = self.placement.route(name, *icon) {
                            routes.push((t, line, name, icon, Some(previous)));
                        }
                        routes.push((t, line, name, icon, None));
                    }
                }
                routes.sort_by_key(|(t, _, _, icon, previous)| {
                    (previous.is_none(), **icon, t.key.0 != level, t.key.1, t.key.2)
                });
                let mut path: Vec<[f32; 3]> = vec![];
                for (t, line, name, icon, previous) in routes {
                    if self.placement.len() >= self.limit {
                        break;
                    }
                    let project = |x: f32, y: f32| {
                        let (a, b) = (t.x + x * t.scale, t.y + y * t.scale);
                        let dy = a * s + b * co;
                        let d = 1. - dy * sp * inv;
                        (w * 0.5 + (a * co - b * s) / d, h * 0.5 + dy * cp / d, d)
                    };
                    if used.contains(name) {
                        continue;
                    }
                    path.clear();
                    let mut total = 0.;
                    for &[u, v] in line {
                        let (x, y, d) = project(u, v);
                        if d < 0.1 {
                            path.clear();
                            break;
                        }
                        if let Some(last) = path.last() {
                            total += (x - last[0]).hypot(y - last[1])
                        }
                        path.push([x, y, total]);
                    }
                    if path.len() < 2 || total < 24. {
                        continue;
                    }
                    let mut mid = total * 0.5;
                    if let Some([a, b]) = previous {
                        let mut best = 12. * 12.;
                        for pair in path.windows(2) {
                            let [[x, y, d], [u, v, e]] = [pair[0], pair[1]];
                            if e <= d {
                                continue;
                            }
                            let k = (((a - x) * (u - x) + (b - y) * (v - y)) / (e - d).powi(2)).clamp(0., 1.);
                            let error = (a - x - k * (u - x)).powi(2) + (b - y - k * (v - y)).powi(2);
                            if error < best {
                                best = error;
                                mid = d + k * (e - d);
                            }
                        }
                        if best >= 12. * 12. {
                            continue;
                        }
                    }
                    let [x, y] = crate::text::along(&path, mid);
                    if (!atmosphere || cp + (y - h * 0.5) * sp * inv > 0.165)
                        && x > -40.
                        && x < w + 40.
                        && y > -24.
                        && y < h + 24.
                        && self.label(x, y, name, false, Some((&path, mid)), *icon)
                    {
                        used.insert(name);
                    }
                }
            }
            g.bind_framebuffer(glow::READ_FRAMEBUFFER, target);
            g.viewport(0, 0, size[0], size[1]);

            // One screen-space batch per paint across all visible tiles.
            for kind in [crate::routes::Kind::Path, crate::routes::Kind::Crossing, crate::routes::Kind::Track]
            {
                self.strips.clear();
                let mut paint = None;
                for (t, tile) in routes.clone() {
                    if t.key.0 != level {
                        continue;
                    }
                    for r in &tile.routes {
                        if r.kind != kind || palette[r.color as usize][3] == 0. {
                            continue;
                        }
                        let next = r.paint(c.z);
                        if let Some(old) = paint
                            && old != next
                        {
                            self.draw_routes(g, w, h, &palette, old);
                            self.strips.clear();
                        }
                        crate::routes::append(&mut self.strips, c, t, r);
                        paint = Some(next);
                    }
                }
                if let Some(p) = paint {
                    self.draw_routes(g, w, h, &palette, p);
                }
            }
            if atmosphere {
                g.use_program(Some(self.map));
                g.uniform_1_i32(Some(&self.pass), 3);
                g.bind_vertex_array(Some(self.base));
                g.enable(glow::BLEND);
                g.blend_func_separate(
                    glow::SRC_ALPHA,
                    glow::ONE_MINUS_SRC_ALPHA,
                    glow::ONE,
                    glow::ONE_MINUS_SRC_ALPHA,
                );
                g.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                g.disable(glow::BLEND);
                g.uniform_1_i32(Some(&self.pass), 0);
            }
        }
        g.enable(glow::BLEND);
        g.blend_func_separate(
            glow::SRC_ALPHA,
            glow::ONE_MINUS_SRC_ALPHA,
            glow::ONE,
            glow::ONE_MINUS_SRC_ALPHA,
        );
        self.placement.finish(&mut self.verts);
        #[cfg(feature = "labels")]
        self.atlas.upload(g);
        g.use_program(Some(self.text));
        g.uniform_2_f32(Some(&self.screen), 2. / w, -2. / h);
        g.bind_vertex_array(Some(self.vao));
        g.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
        g.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(&self.verts), glow::STREAM_DRAW);
        g.draw_arrays(glow::TRIANGLES, 0, self.verts.len() as i32);
        g.disable(glow::BLEND);
    }
}

#[test]
#[ignore = "Requires an offscreen OpenGL 3.3 context"]
fn offscreen_projections_and_theme_switch() -> Result<()> {
    use crate::context::{Context, Output};
    let context = Context::create()?;
    let g = &context.gl;
    if let Ok(expected) = std::env::var("THETA_TEST_GL_RENDERER") {
        let renderer = unsafe { g.get_parameter_string(glow::RENDERER) };
        assert!(renderer.contains(&expected), "expected {expected}, actually running {renderer}");
    }
    let out = Output::new(g, [192, 128])?;
    let mut renderer = unsafe { Renderer::new(g)? };
    let style = crate::mesh::Style::parse(include_str!("../assets/style.json"))?;
    let green = style.palette(2., false).iter().position(|[r, g, b, _]| g > r && g > b).unwrap() as u32;
    let mut mesh = Mesh::default();
    // One green tile covering the left half of the world. An edge at the
    // prime meridian checks the shader and CPU camera agree in both views.
    for [x, y] in [[0f32, 0.], [256., 0.], [256., 512.], [0., 512.]] {
        mesh.buf.vertices.push([x.to_bits(), y.to_bits(), green, 0, 0]);
    }
    mesh.buf.indices.extend([0, 1, 2, 0, 2, 3]);
    let tile = unsafe { Tile::upload(g, mesh) };
    for z in [2., 8.] {
        let mut c = Camera::new([0., 0.], z, 0, 0);
        (c.w, c.h) = (192, 128);
        c.tilt = if c.globe { 0. } else { 1.2 };
        c.update_projection();
        let visible = c.visible();
        for dark in [false, true] {
            unsafe {
                renderer.draw(
                    g,
                    &c,
                    visible.iter().map(|t| (*t, &tile)),
                    std::iter::empty(),
                    &style,
                    if dark { crate::Theme::Dark } else { crate::Theme::Default },
                    out.size,
                    [0.2, 0.4, 0.6],
                    Some(out.draw),
                );
            }
            let pixels = out.read(g, out.size);
            if c.globe {
                assert_eq!(&pixels[..4], &[153, 102, 51, 255]);
            } else if cfg!(feature = "atmosphere") {
                // At this pitch the top edge sees the horizon, independent of the editor surface.
                let horizon = if dark { [75, 52, 41] } else { [254, 249, 245] };
                for (actual, expected) in pixels[..3].iter().zip(horizon) {
                    assert!(actual.abs_diff(expected) <= 1, "horizon {:?}", &pixels[..3]);
                }
            }
            assert_eq!(unsafe { g.get_error() }, glow::NO_ERROR);
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
            let pixel = |x: usize| &pixels[4 * (64 * 192 + x)..][..4];
            let land = pixel(80);
            let water = pixel(112);
            assert!(land[1] > land[0] && land[1] > land[2], "{land:?}, z={z}");
            assert!(water[0] > water[1] && water[1] > water[2], "{water:?}, z={z}");
            assert_eq!(water[0] < 120, dark);
        }
    }
    // Render identical coastlines from adjacent XYZ levels, in motion. The
    // old and new meshes must both agree with picking to within one pixel.
    let mut land = Mesh::default();
    for [x, y] in [[0f32, 0.], [512., 0.], [512., 512.], [0., 512.]] {
        land.buf.vertices.push([x.to_bits(), y.to_bits(), green, 0, 0]);
    }
    land.buf.indices.extend([0, 1, 2, 0, 2, 3]);
    let solid = unsafe { Tile::upload(g, land) };
    let blank = unsafe { Tile::upload(g, Mesh::default()) };
    let at = |crate::Key(z, x, _)| if x < (1 << z) / 2 { &solid } else { &blank };
    for (w, h, theme) in
        [(96, 64, crate::Theme::Default), (128, 85, crate::Theme::Dark), (192, 128, crate::Theme::Default)]
    {
        let mut c = Camera::new([0., 0.], 1.95, 1, 2);
        c.flat = true;
        (c.w, c.h) = (w, h);
        c.update_projection();
        for (step, lon) in [0., 4., -3., -3., 6., 0.3, 0.2, 0.1, 0., -0.1].into_iter().enumerate() {
            // Follow the same edge across the globe-to-plane handoff.
            if step >= 5 {
                c.flat = false;
                c.max = 6;
                c.z = [4.9, 5.6, 5.97, 5.999, 6.01][step - 5];
                c.update_projection();
            }
            if step == 1 {
                c.zoom(0.18, w as f64 * 0.3, h as f64 * 0.7);
            }
            if step == 2 {
                c.rotate(30., -78.);
            }
            c.x = 0.5 + lon / 360.;
            let visible = c.visible();
            unsafe {
                renderer.draw(
                    g,
                    &c,
                    visible.iter().map(|t| (*t, at(t.key))),
                    std::iter::empty(),
                    &style,
                    theme,
                    out.size,
                    [0.2, 0.4, 0.6],
                    Some(out.draw),
                );
            }
            let pixels = out.read(g, out.size);
            for y in (8..120).step_by(7) {
                for x in 8..184 {
                    let [u, _] = c.at((x as f64 + 0.5) * w as f64 / 192., (y as f64 + 0.5) * h as f64 / 128.);
                    if u.abs() * c.world() / 360. < 1. {
                        continue;
                    }
                    let [blue, green, red, _] = pixels.as_chunks::<4>().0[y * 192 + x];
                    assert_eq!(
                        green > blue && green > red,
                        u < 0.,
                        "misaligned at {x},{y} lng={u} color={red}/{green}/{blue} ({theme:?}, step {step})"
                    );
                }
            }
            assert_eq!(unsafe { g.get_error() }, glow::NO_ERROR);
        }
    }
    // The second page shares a lookup slot with a distant tile. A collision
    // must not replace the land under the camera with the overview.
    let mut c = Camera::new([10., -10.], 4., 0, 15);
    (c.w, c.h) = (192, 128);
    let pages = [crate::Key(4, 0, 8), crate::Key(4, 8, 8)];
    unsafe {
        renderer.draw(
            g,
            &c,
            pages.into_iter().map(|key| {
                (Instance { key, x: 0., y: 0., scale: 1. }, if key.1 == 0 { &blank } else { &solid })
            }),
            std::iter::empty(),
            &style,
            crate::Theme::Default,
            out.size,
            [0.2, 0.4, 0.6],
            Some(out.draw),
        );
    }
    let pixels = out.read(g, out.size);
    let [blue, green, red, _] = pixels.as_chunks::<4>().0[64 * 192 + 96];
    assert!(green > blue && green > red, "missing globe page after collision");
    unsafe {
        solid.delete(g);
        blank.delete(g);
        tile.delete(g)
    }
    out.delete(g);
    Ok(())
}
