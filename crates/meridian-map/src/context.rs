//! The GL context and every GL object live on the map thread. GPUI only sees
//! completed, top-down BGRA frames and never waits on a GPU fence or a tile.
use anyhow::{Context as _, Result, ensure};
use glow::{Context as Gl, HasContext};
use khronos_egl as egl;

pub struct Context {
    egl: egl::DynamicInstance<egl::EGL1_5>,
    display: egl::Display,
    context: egl::Context,
    surface: egl::Surface,
    pub gl: Gl,
}

impl Context {
    pub fn create() -> Result<Self> {
        // Prefer a display-independent EGL connection so Wayland and X11 use
        // the same rendering path, including headless Mesa.
        unsafe {
            let egl = egl::DynamicInstance::<egl::EGL1_5>::load_required()?;
            let display = egl
                .get_platform_display(0x31dd, egl::DEFAULT_DISPLAY, &[egl::ATTRIB_NONE])
                .ok()
                .filter(|&d| egl.initialize(d).is_ok())
                .or_else(|| egl.get_display(egl::DEFAULT_DISPLAY).filter(|&d| egl.initialize(d).is_ok()))
                .context("No EGL display for Meridian")?;
            egl.bind_api(egl::OPENGL_API)?;
            let config = egl
                .choose_first_config(
                    display,
                    &[
                        egl::SURFACE_TYPE,
                        egl::PBUFFER_BIT,
                        egl::RENDERABLE_TYPE,
                        egl::OPENGL_BIT,
                        egl::RED_SIZE,
                        8,
                        egl::GREEN_SIZE,
                        8,
                        egl::BLUE_SIZE,
                        8,
                        egl::NONE,
                    ],
                )?
                .context("No OpenGL pbuffer configuration")?;
            let context = egl.create_context(
                display,
                config,
                None,
                &[
                    egl::CONTEXT_MAJOR_VERSION,
                    3,
                    egl::CONTEXT_MINOR_VERSION,
                    3,
                    egl::CONTEXT_OPENGL_PROFILE_MASK,
                    egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
                    egl::NONE,
                ],
            )?;
            let surface =
                egl.create_pbuffer_surface(display, config, &[egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE])?;
            egl.make_current(display, Some(surface), Some(surface), Some(context))?;
            let gl = Gl::from_loader_function(|name| {
                egl.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const _)
            });
            Ok(Self { egl, display, context, surface, gl })
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // Displays can be shared by multiple panels. Terminating one would
        // tear down the other panels' contexts.
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_surface(self.display, self.surface);
        let _ = self.egl.destroy_context(self.display, self.context);
    }
}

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
