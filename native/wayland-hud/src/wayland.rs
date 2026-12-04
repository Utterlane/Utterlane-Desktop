// SPDX-License-Identifier: Apache-2.0
use iced::{
    Size,
    window::raw_window_handle::{RawDisplayHandle, RawWindowHandle},
};
use platform_actions::gnome_hud::Parent;
use std::{
    io,
    os::{fd::IntoRawFd, unix::net::UnixStream},
    path::PathBuf,
};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_compositor::WlCompositor, wl_output, wl_region::WlRegion, wl_registry,
        wl_surface::WlSurface,
    },
};

struct Mode {
    width: i32,
    height: i32,
    scale: i32,
    rotated: bool,
}

impl Default for Mode {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            scale: 1,
            rotated: false,
        }
    }
}

#[derive(Default)]
struct Outputs(Vec<Mode>);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Outputs {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, usize> for Outputs {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let output = &mut state.0[*index];
        match event {
            wl_output::Event::Mode {
                flags: wayland_client::WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => {
                output.width = width;
                output.height = height;
            }
            wl_output::Event::Scale { factor } => output.scale = factor.max(1),
            wl_output::Event::Geometry {
                transform: wayland_client::WEnum::Value(transform),
                ..
            } => {
                output.rotated = matches!(
                    transform,
                    wl_output::Transform::_90
                        | wl_output::Transform::_270
                        | wl_output::Transform::Flipped90
                        | wl_output::Transform::Flipped270
                );
            }
            _ => {}
        }
    }
}

fn socket_path() -> io::Result<PathBuf> {
    let display =
        PathBuf::from(std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into()));
    if display.is_absolute() {
        return Ok(display);
    }
    if display.components().count() != 1 {
        return Err(io::Error::other("Invalid local Wayland display"));
    }
    let runtime = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| io::Error::other("Missing Wayland runtime directory"))?,
    );
    if !runtime.is_absolute() {
        return Err(io::Error::other("Invalid Wayland runtime directory"));
    }
    Ok(runtime.join(display))
}

/// Before the shell event loop starts, bind its connection to the same compositor peer the publisher attested.
pub fn prepare(parent: &Parent) -> Result<(u32, Size), Box<dyn std::error::Error>> {
    let path = socket_path()?;
    let probe = UnixStream::connect(&path)?;
    parent.verify_display(&probe)?;
    let display = Connection::from_socket(probe)?;
    let (globals, mut queue) = registry_queue_init::<Outputs>(&display)?;
    let entries = globals.contents().clone_list();
    let version = entries
        .iter()
        .find(|global| global.interface == "zwlr_layer_shell_v1")
        .map_or(0, |global| global.version);
    if version == 0 {
        return Err(io::Error::other("Layer-shell is not advertised").into());
    }
    let mut outputs = Outputs::default();
    let handle = queue.handle();
    let pins: Vec<wl_output::WlOutput> = entries
        .iter()
        .filter(|global| global.interface == "wl_output")
        .map(|global| {
            let index = outputs.0.len();
            outputs.0.push(Mode::default());
            globals
                .registry()
                .bind(global.name, global.version.min(4), &handle, index)
        })
        .collect();
    queue.roundtrip(&mut outputs)?;
    drop(pins);
    // The initial layer has no explicit output: use conservative bounds until the compositor chooses one.
    let limit = outputs
        .0
        .iter()
        .filter(|mode| mode.width > 0 && mode.height > 0)
        .fold(None, |limit: Option<Size>, mode| {
            let (width, height) = if mode.rotated {
                (mode.height, mode.width)
            } else {
                (mode.width, mode.height)
            };
            let size = Size::new(
                width as f32 / mode.scale as f32,
                height as f32 / mode.scale as f32,
            );
            Some(limit.map_or(size, |prior| {
                Size::new(prior.width.min(size.width), prior.height.min(size.height))
            }))
        })
        .ok_or_else(|| io::Error::other("The compositor has no usable HUD output"))?;
    let socket = UnixStream::connect(path)?;
    parent.verify_display(&socket)?;
    // Called at process entry before the transport worker, Iced or any executor threads exist. The Wayland event loop takes ownership of this FD.
    unsafe { std::env::set_var("WAYLAND_SOCKET", socket.into_raw_fd().to_string()) };
    Ok((version, limit))
}

wayland_client::delegate_noop!(Outputs: ignore WlCompositor);
wayland_client::delegate_noop!(Outputs: ignore WlRegion);

struct Mask {
    connection: Connection,
    surface: WlSurface,
    compositor: WlCompositor,
    queue: QueueHandle<Outputs>,
}

impl Mask {
    fn from_window(window: &dyn iced::window::Window) -> io::Result<Self> {
        let handle = window.window_handle().map_err(io::Error::other)?;
        let display = window.display_handle().map_err(io::Error::other)?;
        let (RawWindowHandle::Wayland(handle), RawDisplayHandle::Wayland(display)) =
            (handle.as_raw(), display.as_raw())
        else {
            return Err(io::Error::other("No Wayland layer surface"));
        };
        // The foreign display and surface belong to the Iced loop, and this handle is only used in callbacks for that window.
        let connection = Connection::from_backend(unsafe {
            Backend::from_foreign_display(display.display.as_ptr().cast())
        });
        let id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }
                .map_err(io::Error::other)?;
        let surface = WlSurface::from_id(&connection, id).map_err(io::Error::other)?;
        let (globals, queue) =
            registry_queue_init::<Outputs>(&connection).map_err(io::Error::other)?;
        let queue = queue.handle();
        let compositor = globals.bind(&queue, 1..=4, ()).map_err(io::Error::other)?;
        Ok(Self {
            connection,
            surface,
            compositor,
            queue,
        })
    }

    fn set(&self, width: u32, height: u32, radius: u32) -> io::Result<()> {
        let region = self.compositor.create_region(&self.queue, ());
        let (width, height) = (width.min(8192) as i32, height.min(8192) as i32);
        let radius = (radius as i32).min(width / 2).min(height / 2);
        if width > 0 && height > 0 {
            if height > radius * 2 {
                region.add(0, radius, width, height - 2 * radius);
            }
            for row in 0..radius {
                let dy = f64::from(radius - row) - 0.5;
                let inset = radius - (f64::from(radius).powi(2) - dy.powi(2)).sqrt().floor() as i32;
                if width > 2 * inset {
                    region.add(inset, row, width - 2 * inset, 1);
                    region.add(inset, height - row - 1, width - 2 * inset, 1);
                }
            }
        }
        self.surface.set_input_region(Some(&region));
        region.destroy();
        self.surface.commit();
        self.connection.flush().map_err(io::Error::other)
    }
}

/// Keep all guest Wayland objects inside the callback borrowing the owning Iced window.
pub fn input_region(
    window: &dyn iced::window::Window,
    width: u32,
    height: u32,
    radius: u32,
) -> io::Result<()> {
    Mask::from_window(window)?.set(width, height, radius)
}
