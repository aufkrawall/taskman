//! Premultiplied `wl_shm` presentation. The compositor owns an attached slot until release.
#![expect(unsafe_code)]

use raw_window_handle::{
    HasDisplayHandle as _, HasWindowHandle as _, RawDisplayHandle, RawWindowHandle,
};
use sctk::shm::{
    Shm,
    slot::{Buffer, SlotPool},
};
use std::sync::Arc;
use wayland_client::{
    Connection, EventQueue, Proxy as _,
    backend::{Backend, ObjectId},
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry, wl_shm, wl_surface},
};
use winit::window::Window;

struct Events;
wayland_client::delegate_noop!(Events: ignore wl_shm::WlShm);
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for Events {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}

pub(super) struct Surface {
    buffers: [Option<(Buffer, u8)>; 2],
    next: usize,
    pool: SlotPool,
    surface: wl_surface::WlSurface,
    events: EventQueue<Events>,
    _window: Arc<Window>,
}

impl Surface {
    pub fn new(window: &Arc<Window>) -> Result<Self, Box<dyn core::error::Error + Send + Sync>> {
        let RawDisplayHandle::Wayland(display) = window.display_handle()?.as_raw() else {
            return Err("expected Wayland display".into());
        };
        let RawWindowHandle::Wayland(handle) = window.window_handle()?.as_raw() else {
            return Err("expected Wayland surface".into());
        };
        // SAFETY: the retained winit window owns both handles and outlives all foreign proxies.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        // SAFETY: winit supplies a live wl_surface on this same display.
        let id = unsafe {
            ObjectId::from_ptr(
                wl_surface::WlSurface::interface(),
                handle.surface.as_ptr().cast(),
            )
        }?;
        let surface = wl_surface::WlSurface::from_id(&conn, id)?;
        let (globals, events) = registry_queue_init(&conn)?;
        let shm: wl_shm::WlShm = globals.bind(&events.handle(), 1..=1, ())?;
        let pool = SlotPool::new(4096, &Shm::from(shm))?;
        Ok(Self {
            buffers: [None, None],
            next: 0,
            pool,
            surface,
            events,
            _window: Arc::clone(window),
        })
    }

    pub fn acquire(&mut self, size: (u32, u32)) -> Result<&mut Self, String> {
        let (w, h) = size;
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 64 * 1024 * 1024 {
            return Err(format!("invalid wl_shm surface size {w}x{h}"));
        }
        let slot = &mut self.buffers[self.next];
        if let Some((buffer, _)) = slot {
            while buffer.canvas(&mut self.pool).is_none() {
                self.events
                    .blocking_dispatch(&mut Events)
                    .map_err(|e| e.to_string())?;
            }
            if buffer.stride() != (w * 4) as i32 || buffer.height() != h as i32 {
                *slot = None;
            }
        }
        if slot.is_none() {
            let (buffer, _) = self
                .pool
                .create_buffer(w as i32, h as i32, (w * 4) as i32, wl_shm::Format::Argb8888)
                .map_err(|e| e.to_string())?;
            *slot = Some((buffer, 0));
        }
        Ok(self)
    }

    pub fn age(&self) -> u8 {
        self.buffers[self.next].as_ref().expect("acquired").1
    }
    pub fn stride(&self) -> u32 {
        self.buffers[self.next]
            .as_ref()
            .expect("acquired")
            .0
            .stride() as u32
            / 4
    }
    pub fn pixels(&mut self) -> &mut [u32] {
        let (buffer, _) = self.buffers[self.next].as_ref().expect("acquired");
        // SlotPool allocations are page-backed and aligned to 64 bytes.
        bytemuck::cast_slice_mut(buffer.canvas(&mut self.pool).expect("acquired slot"))
    }

    pub fn present(
        &mut self,
        damage: &[egui_software::PixelRect],
        full: bool,
    ) -> Result<(), String> {
        let (buffer, age) = self.buffers[self.next].as_mut().expect("acquired");
        *age = 0;
        buffer.attach_to(&self.surface).map_err(|e| e.to_string())?;
        if self.surface.version() < 4 || full || damage.is_empty() {
            self.surface.damage(0, 0, i32::MAX, i32::MAX);
        } else {
            for rect in damage {
                self.surface
                    .damage_buffer(rect.min_x, rect.min_y, rect.width(), rect.height());
            }
        }
        self.surface.commit();
        self.events.flush().map_err(|e| e.to_string())?;
        *age = 1;
        self.next ^= 1;
        if let Some((_, age)) = &mut self.buffers[self.next]
            && *age != 0
        {
            *age = age.saturating_add(1);
        }
        Ok(())
    }
}
