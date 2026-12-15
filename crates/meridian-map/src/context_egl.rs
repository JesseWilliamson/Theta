use anyhow::{Context as _, Result};
use glow::Context as Gl;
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
