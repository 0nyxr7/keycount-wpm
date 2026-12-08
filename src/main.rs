//! keycount-wpm
//!
//! Real-time typing speed (WPM) as a single number, vertically centered on the
//! right edge of the screen. Layer-shell `overlay` layer, click-through.
//!
//! Only a running total of typing key presses is kept in memory. No key names,
//! no order, no logs, no persistence. Restart resets to zero.
//!
//! WPM uses the standard definition: 5 keystrokes = 1 word, measured over a
//! smoothed window (exponential decay, about 5 seconds), so it reacts quickly
//! and goes back to 0 when you stop.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use evdev::{Device, EventType, Key};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_shm,
    output::{OutputHandler, OutputState},
    reexports::calloop::EventLoop,
    reexports::calloop_wayland_source::WaylandSource,
    reexports::client::{
        globals::registry_queue_init,
        protocol::{wl_output, wl_shm, wl_surface},
        Connection, QueueHandle,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, slot::Buffer, Shm, ShmHandler},
};

const WIDTH: u32 = 72;
const HEIGHT: u32 = 32;
const MARGIN_RIGHT: i32 = 16;

const TICK_MS: u64 = 250; // how often we recompute and maybe redraw
const TAU_SECS: f64 = 5.0; // smoothing window for the live rate

// Running total of typing key presses (modifiers excluded). Written by input
// threads, read by the UI thread.
static TYPED: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------- input ----

fn spawn_input_threads() {
    let mut found = 0usize;
    for (_path, dev) in evdev::enumerate() {
        let Some(keys) = dev.supported_keys() else {
            continue;
        };
        // Keyboards report KEY_A. Mice and touchpads do not count here.
        if !keys.contains(Key::KEY_A) {
            continue;
        }
        found += 1;
        std::thread::spawn(move || input_loop(dev));
    }
    if found == 0 {
        eprintln!("keycount-wpm: no readable keyboard (see README: input group / udev)");
    }
}

/// Shift, Ctrl, Alt, Meta, Caps Lock. These are not "typing" for WPM.
fn is_modifier(code: u16) -> bool {
    matches!(code, 29 | 42 | 54 | 56 | 58 | 97 | 100 | 125 | 126)
}

fn input_loop(mut dev: Device) {
    loop {
        let events = match dev.fetch_events() {
            Ok(ev) => ev,
            Err(_) => return, // unplugged or read error: thread ends
        };
        for ev in events {
            if ev.event_type() != EventType::KEY || ev.value() != 1 {
                continue; // key-down edges only, not auto-repeat
            }
            let code = ev.code();
            // Keyboard keys live below 0x100. Mouse buttons do not.
            if code < 0x100 && !is_modifier(code) {
                TYPED.fetch_add(1, Relaxed);
            }
        }
    }
}

// --------------------------------------------------------------- font -----
// 5x7 bitmap digits. Each row is 5 bits, MSB = left.

fn glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        _ => [0; 7],
    }
}

// ------------------------------------------------------------ painting ----

const BG: u32 = 0xE00E_0E0E; // premultiplied ARGB, ~88% opaque dark
const FG: u32 = 0xFFFF_FFFF;
const SCALE: usize = 3;
const ADVANCE: usize = 6 * SCALE; // 5 px glyph + 1 px spacing

fn paint(canvas: &mut [u8], w: usize, h: usize, value: u32) {
    for px in canvas.chunks_exact_mut(4) {
        px.copy_from_slice(&BG.to_le_bytes());
    }
    let text = value.to_string();
    let text_w = (text.len() * ADVANCE).saturating_sub(SCALE); // no trailing gap
    let text_h = 7 * SCALE;
    let x0 = w.saturating_sub(text_w) / 2;
    let y0 = h.saturating_sub(text_h) / 2;
    draw_text(canvas, w, h, x0, y0, &text);
}

fn draw_text(canvas: &mut [u8], w: usize, h: usize, x0: usize, y0: usize, text: &str) {
    for (ci, ch) in text.chars().enumerate() {
        for (ry, &bits) in glyph(ch).iter().enumerate() {
            for cx in 0..5 {
                if bits & (0x10 >> cx) == 0 {
                    continue;
                }
                let px0 = x0 + ci * ADVANCE + cx * SCALE;
                let py0 = y0 + ry * SCALE;
                for dy in 0..SCALE {
                    for dx in 0..SCALE {
                        let (x, y) = (px0 + dx, py0 + dy);
                        if x < w && y < h {
                            let i = (y * w + x) * 4;
                            canvas[i..i + 4].copy_from_slice(&FG.to_le_bytes());
                        }
                    }
                }
            }
        }
    }
}

// --------------------------------------------------------------- state ----

struct State {
    registry_state: RegistryState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    layer: LayerSurface,
    buffer: Option<Buffer>,
    width: u32,
    height: u32,
    configured: bool,
    last_shown: Option<u32>,
    ema_keys_per_sec: f64,
    last_typed: u64,
    last_tick: Instant,
}

impl State {
    fn wpm(&self) -> u32 {
        // keys/sec * 60 sec / 5 keys per word = keys/sec * 12
        (self.ema_keys_per_sec * 12.0).round() as u32
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;

        let typed = TYPED.load(Relaxed);
        let delta = typed - self.last_typed;
        self.last_typed = typed;

        if dt > 0.0 {
            let alpha = 1.0 - (-dt / TAU_SECS).exp();
            let instant_rate = delta as f64 / dt;
            self.ema_keys_per_sec += alpha * (instant_rate - self.ema_keys_per_sec);
        }

        let wpm = self.wpm();
        if self.configured && self.last_shown != Some(wpm) {
            self.draw(wpm);
        }
    }

    fn draw(&mut self, wpm: u32) {
        let (w, h) = (self.width as usize, self.height as usize);
        let (buffer, canvas) = match self.pool.create_buffer(
            w as i32,
            h as i32,
            (w * 4) as i32,
            wl_shm::Format::Argb8888,
        ) {
            Ok(v) => v,
            Err(_) => return,
        };
        paint(canvas, w, h, wpm);

        let surface = self.layer.wl_surface();
        let _ = buffer.attach_to(surface);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        self.layer.commit();

        // Keep the buffer alive until the next frame replaces it.
        self.buffer = Some(buffer);
        self.last_shown = Some(wpm);
    }
}

// ------------------------------------------------------------ handlers ----

impl CompositorHandler for State {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        std::process::exit(0);
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let (w, h) = configure.new_size;
        self.width = if w == 0 { WIDTH } else { w };
        self.height = if h == 0 { HEIGHT } else { h };
        self.configured = true;
        let wpm = self.wpm();
        self.draw(wpm);
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_compositor!(State);
delegate_output!(State);
delegate_shm!(State);
delegate_layer!(State);
delegate_registry!(State);

// ---------------------------------------------------------------- main ----

fn main() -> Result<(), Box<dyn std::error::Error>> {
    spawn_input_threads();

    let conn = Connection::connect_to_env()?;
    let (globals, event_queue) = registry_queue_init(&conn)?;
    let qh = event_queue.handle();

    let compositor_state = CompositorState::bind(&globals, &qh)?;
    let layer_shell = LayerShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;

    let surface = compositor_state.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(
        &qh,
        surface,
        Layer::Overlay,
        Some("keycount-wpm"),
        None,
    );
    // Only the RIGHT anchor: the compositor centers it vertically.
    layer.set_anchor(Anchor::RIGHT);
    layer.set_margin(0, MARGIN_RIGHT, 0, 0);
    layer.set_size(WIDTH, HEIGHT);
    layer.set_exclusive_zone(0);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);

    // Empty input region = clicks pass through to whatever is underneath.
    let region = Region::new(&compositor_state)?;
    layer.wl_surface().set_input_region(Some(region.wl_region()));
    layer.commit();

    let pool = SlotPool::new((WIDTH * HEIGHT * 4 * 2) as usize, &shm)?;

    let mut state = State {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        shm,
        pool,
        layer,
        buffer: None,
        width: WIDTH,
        height: HEIGHT,
        configured: false,
        last_shown: None,
        ema_keys_per_sec: 0.0,
        last_typed: 0,
        last_tick: Instant::now(),
    };

    let mut event_loop: EventLoop<State> = EventLoop::try_new()?;
    WaylandSource::new(conn, event_queue)
        .insert(event_loop.handle())
        .expect("insert wayland source");

    event_loop.run(Duration::from_millis(TICK_MS), &mut state, |s| s.tick())?;
    Ok(())
}
