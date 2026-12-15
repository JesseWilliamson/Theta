use anyhow::{Context as _, Result, ensure};
use glow::Context as Gl;
use std::{
    ffi::{CString, c_void},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HWND, PROC},
    Graphics::{
        Gdi::{GetDC, HDC, ReleaseDC},
        OpenGL::{
            ChoosePixelFormat, HGLRC, PFD_DRAW_TO_WINDOW, PFD_SUPPORT_OPENGL, PFD_TYPE_RGBA,
            PIXELFORMATDESCRIPTOR, SetPixelFormat, wglCreateContext, wglDeleteContext, wglGetProcAddress,
            wglMakeCurrent,
        },
    },
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
    UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP},
};
use windows_sys::core::w;

// The hidden window, DC and both contexts belong to the map worker. Hold them
// in a guard from the moment they are created so a failed driver probe cleans up too.
struct Surface {
    window: HWND,
    dc: HDC,
    bootstrap: HGLRC,
    core: HGLRC,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.bootstrap.is_null() || !self.core.is_null() {
                wglMakeCurrent(null_mut(), null_mut());
            }
            for context in [self.core, self.bootstrap] {
                if !context.is_null() {
                    wglDeleteContext(context);
                }
            }
            if !self.dc.is_null() {
                ReleaseDC(self.window, self.dc);
            }
            DestroyWindow(self.window);
        }
    }
}

pub struct Context {
    pub gl: Gl,
    _surface: Surface,
}

fn valid_proc(proc: PROC) -> Option<unsafe extern "system" fn() -> isize> {
    proc.filter(|p| !matches!(*p as usize, 0..=3 | usize::MAX))
}

impl Context {
    pub fn create() -> Result<Self> {
        unsafe {
            let window = CreateWindowExW(
                0,
                w!("STATIC"),
                w!("Theta map"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            ensure!(!window.is_null(), "Could not create the hidden Windows map surface");
            let mut surface = Surface { window, dc: GetDC(window), bootstrap: null_mut(), core: null_mut() };
            ensure!(!surface.dc.is_null(), "Could not acquire a Windows map device context");
            let format = PIXELFORMATDESCRIPTOR {
                nSize: std::mem::size_of::<PIXELFORMATDESCRIPTOR>() as u16,
                nVersion: 1,
                dwFlags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL,
                iPixelType: PFD_TYPE_RGBA,
                cColorBits: 24,
                ..Default::default()
            };
            let opengl = GetModuleHandleW(w!("opengl32.dll"));
            ensure!(!opengl.is_null(), "Windows OpenGL module unavailable");
            // Use pixel-format negotiation from the same implementation as
            // WGL (including an app-local software driver in headless CI).
            type Choose = unsafe extern "system" fn(HDC, *const PIXELFORMATDESCRIPTOR) -> i32;
            type Set = unsafe extern "system" fn(HDC, i32, *const PIXELFORMATDESCRIPTOR) -> i32;
            let choose: Choose = GetProcAddress(opengl, c"wglChoosePixelFormat".as_ptr().cast())
                .map_or(ChoosePixelFormat as Choose, |p| std::mem::transmute(p));
            let set: Set = GetProcAddress(opengl, c"wglSetPixelFormat".as_ptr().cast())
                .map_or(SetPixelFormat as Set, |p| std::mem::transmute(p));
            let index = choose(surface.dc, &format);
            ensure!(index != 0 && set(surface.dc, index, &format) != 0, "No Windows OpenGL pixel format");
            surface.bootstrap = wglCreateContext(surface.dc);
            ensure!(
                !surface.bootstrap.is_null() && wglMakeCurrent(surface.dc, surface.bootstrap) != 0,
                "Could not start Windows OpenGL"
            );
            type CreateCore = unsafe extern "system" fn(HDC, HGLRC, *const i32) -> HGLRC;
            let create = valid_proc(wglGetProcAddress(c"wglCreateContextAttribsARB".as_ptr().cast()))
                .context("The Windows map requires a graphics driver with OpenGL 3.3")?;
            let create: CreateCore = std::mem::transmute(create);
            // WGL_CONTEXT_MAJOR_VERSION_ARB, ...MINOR_VERSION_ARB,
            // ...PROFILE_MASK_ARB, WGL_CONTEXT_CORE_PROFILE_BIT_ARB.
            let attributes = [0x2091, 3, 0x2092, 3, 0x9126, 1, 0];
            surface.core = create(surface.dc, null_mut(), attributes.as_ptr());
            ensure!(
                !surface.core.is_null() && wglMakeCurrent(surface.dc, surface.core) != 0,
                "Could not create an OpenGL 3.3 core context; check your Windows graphics driver"
            );
            // WGL supplies extensions; OpenGL 1.1 entry points live in the
            // already-loaded system module and are not returned by all drivers.
            let gl = Gl::from_loader_function(|name| {
                let name = CString::new(name).expect("GL symbol contains no NUL");
                let name = name.as_ptr().cast();
                valid_proc(wglGetProcAddress(name))
                    .or_else(|| GetProcAddress(opengl, name))
                    .map_or(null(), |p| p as *const c_void)
            });
            Ok(Self { gl, _surface: surface })
        }
    }
}
