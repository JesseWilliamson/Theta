//! The GL context and every GL object live on the map thread. GPUI only sees
//! completed, top-down BGRA frames and never waits on a GPU fence or a tile.
use anyhow::{Result, ensure};
use glow::{Context as Gl, HasContext};

#[cfg(not(target_os = "windows"))]
#[path = "context_egl.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "context_wgl.rs"]
mod platform;

pub use platform::Context;

pub struct Output {
    pub size: [i32; 2],
    pub draw: glow::Framebuffer,
    read: glow::Framebuffer,
    buffers: [glow::Renderbuffer; 2],
}

impl Output {
    pub fn new(g: &Gl, size: [i32; 2]) -> Result<Self> {
        let [w, h] = size;
        unsafe {
            let samples = g.get_parameter_i32(glow::MAX_SAMPLES).min(4);
            let make = |n| -> Result<_> {
                let f = g.create_framebuffer().map_err(anyhow::Error::msg)?;
                let b = g.create_renderbuffer().map_err(anyhow::Error::msg)?;
                g.bind_framebuffer(glow::FRAMEBUFFER, Some(f));
                g.bind_renderbuffer(glow::RENDERBUFFER, Some(b));
                g.renderbuffer_storage_multisample(glow::RENDERBUFFER, n, glow::RGBA8, w, h);
                g.framebuffer_renderbuffer(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::RENDERBUFFER,
                    Some(b),
                );
                ensure!(
                    g.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE,
                    "Meridian framebuffer incomplete"
                );
                Ok((f, b))
            };
            let (draw, a) = make(samples)?;
            let (read, b) = make(0)?;
            Ok(Self { size, draw, read, buffers: [a, b] })
        }
    }
    // During interaction the viewport can use just the lower-left region.
    // Keep the full-size framebuffer allocated so settling never reallocates it.
    pub fn read(&self, g: &Gl, [w, h]: [i32; 2]) -> Vec<u8> {
        assert!(w > 0 && h > 0 && w <= self.size[0] && h <= self.size[1]);
        let mut pixels = vec![0; w as usize * h as usize * 4];
        unsafe {
            g.disable(glow::SCISSOR_TEST);
            g.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.draw));
            g.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.read));
            g.blit_framebuffer(0, 0, w, h, 0, h, w, 0, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            g.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.read));
            g.read_pixels(
                0,
                0,
                w,
                h,
                glow::BGRA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
        }
        pixels
    }
    pub fn delete(&self, g: &Gl) {
        unsafe {
            for f in [self.draw, self.read] {
                g.delete_framebuffer(f)
            }
            for b in self.buffers {
                g.delete_renderbuffer(b)
            }
        }
    }
}
