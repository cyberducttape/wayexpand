//! `wx-e2e-layer-surface exclusive|none`
//!
//! Keep a tiny real wlr-layer-shell surface mapped for compositor focus tests.
//! The surface is transparent and has no input handler; its purpose is to
//! exercise the compositor's layer keyboard-focus metadata, not render UI.

use std::{
    env,
    fs::File,
    io::Write,
    os::fd::{AsFd, OwnedFd},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use anyhow::{bail, Context, Result};
use wayland_client::{
    protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
    Connection, Dispatch, QueueHandle,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};

#[derive(Default)]
struct State {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    layer_shell: Option<ZwlrLayerShellV1>,
    surface: Option<wl_surface::WlSurface>,
    buffer: Option<wl_buffer::WlBuffer>,
    layer_surface: Option<ZwlrLayerSurfaceV1>,
    configured: bool,
    closed: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => state.compositor = Some(registry.bind(name, version.min(4), qh, ())),
            "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
            "zwlr_layer_shell_v1" => {
                state.layer_shell = Some(registry.bind(name, version.min(4), qh, ()))
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_compositor::WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm::WlShm, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrLayerShellV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwlrLayerShellV1,
        _: zwlr_layer_shell_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width: _,
                height: _,
            } => {
                layer_surface.ack_configure(serial);
                let (Some(shm), Some(surface)) = (state.shm.as_ref(), state.surface.as_ref())
                else {
                    state.closed = true;
                    return;
                };
                let fd: OwnedFd =
                    match rustix::fs::memfd_create("wx-e2e-layer", rustix::fs::MemfdFlags::CLOEXEC)
                    {
                        Ok(fd) => fd,
                        Err(error) => {
                            eprintln!("cannot create layer-surface buffer: {error}");
                            state.closed = true;
                            return;
                        }
                    };
                let mut file = File::from(fd);
                if let Err(error) = file.write_all(&[0, 0, 0, 0]) {
                    eprintln!("cannot initialize layer-surface buffer: {error}");
                    state.closed = true;
                    return;
                }
                let pool = shm.create_pool(file.as_fd(), 4, qh, ());
                let buffer = pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Xrgb8888, qh, ());
                pool.destroy();
                surface.attach(Some(&buffer), 0, 0);
                surface.damage(0, 0, 1, 1);
                surface.commit();
                state.buffer = Some(buffer);
                state.configured = true;
            }
            zwlr_layer_surface_v1::Event::Closed => state.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn main() -> Result<()> {
    let mode = env::args()
        .nth(1)
        .context("usage: wx-e2e-layer-surface exclusive|none")?;
    if mode != "exclusive" && mode != "none" {
        bail!("usage: wx-e2e-layer-surface exclusive|none");
    }
    let shutdown = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&shutdown))
        .context("register layer-surface shutdown signal")?;
    let connection = Connection::connect_to_env().context("connect to Wayland compositor")?;
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    let mut state = State::default();
    connection.display().get_registry(&qh, ());
    queue.roundtrip(&mut state)?;

    let (Some(compositor), Some(_shm), Some(layer_shell)) = (
        state.compositor.clone(),
        state.shm.clone(),
        state.layer_shell.clone(),
    ) else {
        bail!("compositor lacks wl_compositor, wl_shm, or wlr layer shell");
    };
    let surface = compositor.create_surface(&qh, ());
    let layer_surface = layer_shell.get_layer_surface(
        &surface,
        None,
        zwlr_layer_shell_v1::Layer::Overlay,
        "wayexpand-e2e-layer".into(),
        &qh,
        (),
    );
    layer_surface.set_size(1, 1);
    layer_surface
        .set_anchor(zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left);
    layer_surface.set_keyboard_interactivity(if mode == "exclusive" {
        zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive
    } else {
        zwlr_layer_surface_v1::KeyboardInteractivity::None
    });
    surface.commit();
    state.surface = Some(surface);
    state.layer_surface = Some(layer_surface);
    connection.flush()?;

    while !state.configured && !state.closed {
        queue.blocking_dispatch(&mut state)?;
    }
    if state.closed {
        bail!("compositor closed the test layer surface before mapping");
    }
    connection.flush()?;
    println!("ready");
    while !state.closed && !shutdown.load(Ordering::Acquire) {
        queue.dispatch_pending(&mut state)?;
        if state.closed || shutdown.load(Ordering::Acquire) {
            break;
        }
        connection.flush()?;
        if let Some(read_guard) = queue.prepare_read() {
            let mut poll_fds = [rustix::event::PollFd::new(
                &queue,
                rustix::event::PollFlags::IN | rustix::event::PollFlags::ERR,
            )];
            let timeout = rustix::time::Timespec {
                tv_sec: 0,
                tv_nsec: 100_000_000,
            };
            match rustix::event::poll(&mut poll_fds, Some(&timeout)) {
                Ok(ready) if ready > 0 => {
                    read_guard.read()?;
                }
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
    if let Some(surface) = state.surface.as_ref() {
        surface.attach(None, 0, 0);
        surface.commit();
    }
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    if let Some(layer_surface) = state.layer_surface.take() {
        layer_surface.destroy();
    }
    if let Some(surface) = state.surface.take() {
        surface.destroy();
    }
    connection.flush()?;
    queue.roundtrip(&mut state)?;
    Ok(())
}
