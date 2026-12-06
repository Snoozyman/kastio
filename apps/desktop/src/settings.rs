// SPDX-License-Identifier: GPL-3.0-or-later

//! `kastio settings`: a window with every cast choice, opened from the
//! tray's "Settings…". Tray menus close on every click, so choices that
//! people change several at a time live here. Each change is saved at once
//! to `sender.json`, where the next cast reads it.
//!
//! Its own process, like the player: the window needs the main thread.
//! Drawn with egui on wgpu, in the desktop's own UI font rather than fonts
//! bundled into the app.

use std::process::ExitCode;
use std::sync::Arc;

use egui_wgpu::{Renderer, RendererOptions, ScreenDescriptor};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowId};

use crate::send::quality::{FRAME_RATES, Resolution};
use crate::send::saved::Saved;
use crate::send::{Screen, Sound};

/// The choices the window shows, as they stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Choices {
    screen: Screen,
    resolution: Resolution,
    fps: u32,
    sound: Sound,
    move_playing: bool,
    check_updates: bool,
}

impl Choices {
    fn from_saved(saved: &Saved) -> Self {
        Self {
            screen: saved.screen(),
            resolution: saved.resolution(),
            fps: saved.fps(),
            sound: saved.sound(),
            move_playing: saved.move_playing(),
            check_updates: saved.check_updates(),
        }
    }

    /// Writes into `saved` what differs from `before`, leaving the rest
    /// (tokens and TVs a cast may have written meanwhile) alone.
    fn apply(self, before: Self, saved: &mut Saved) {
        if self.screen != before.screen {
            saved.screen = Some(self.screen.key().into());
        }
        if self.resolution != before.resolution {
            saved.resolution = Some(self.resolution.key().into());
        }
        if self.fps != before.fps {
            saved.fps = Some(self.fps);
        }
        if self.sound != before.sound {
            saved.sound = Some(self.sound.key().into());
        }
        if self.move_playing != before.move_playing {
            saved.move_playing = Some(self.move_playing);
        }
        if self.check_updates != before.check_updates {
            saved.check_updates = Some(self.check_updates);
            // Turned back on, it checks at the next chance.
            saved.update_checked = None;
            saved.latest_release = None;
        }
    }
}

/// The window's contents.
fn ui(ui: &mut egui::Ui, choices: &mut Choices, can_extend: bool) {
    ui.spacing_mut().item_spacing.y = 6.0;
    ui.heading("Casting the screen");
    ui.label(egui::RichText::new("Changes apply from the next cast.").weak());
    ui.add_space(6.0);

    if can_extend {
        ui.strong("Screen");
        for screen in Screen::ALL {
            ui.radio_value(&mut choices.screen, screen, screen.label());
        }
        ui.add_space(6.0);
    }

    ui.strong("Resolution");
    ui.horizontal_wrapped(|ui| {
        for resolution in Resolution::ALL {
            ui.radio_value(&mut choices.resolution, resolution, resolution.label());
        }
    });
    ui.add_space(6.0);

    ui.strong("Frame rate");
    ui.horizontal(|ui| {
        for fps in FRAME_RATES {
            ui.radio_value(&mut choices.fps, fps, format!("{fps} fps"));
        }
    });
    ui.add_space(6.0);

    ui.strong("Sound");
    for sound in Sound::ALL {
        ui.radio_value(&mut choices.sound, sound, sound.label());
    }
    // Only the Kastio output device has apps to move.
    ui.add_enabled_ui(choices.sound == Sound::Output, |ui| {
        ui.checkbox(&mut choices.move_playing, "Move playing apps to the TV");
    });

    ui.add_space(12.0);
    ui.separator();
    ui.heading("Updates");
    ui.checkbox(
        &mut choices.check_updates,
        "Check for a new version once a day",
    );
}

/// The desktop's UI font: what fontconfig picks for sans-serif on Linux,
/// the system font on macOS, Segoe UI on Windows.
fn system_font() -> Option<Vec<u8>> {
    let mut candidates = Vec::new();
    if cfg!(target_os = "linux") {
        if let Ok(out) = std::process::Command::new("fc-match")
            .args(["-f", "%{file}", "sans-serif"])
            .output()
        {
            candidates.push(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        candidates.extend(
            [
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
            ]
            .map(String::from),
        );
    } else if cfg!(windows) {
        let fonts = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into()) + r"\Fonts\";
        candidates.extend(["segoeui.ttf", "arial.ttf"].map(|name| format!("{fonts}{name}")));
    } else {
        candidates.extend(
            [
                "/System/Library/Fonts/Helvetica.ttc",
                "/System/Library/Fonts/SFNS.ttf",
                "/Library/Fonts/Arial Unicode.ttf",
            ]
            .map(String::from),
        );
    }
    candidates
        .iter()
        .filter(|path| {
            let lower = path.to_ascii_lowercase();
            lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc")
        })
        .find_map(|path| std::fs::read(path).ok())
}

fn fonts(font: Vec<u8>) -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::empty();
    fonts
        .font_data
        .insert("system".into(), Arc::new(egui::FontData::from_owned(font)));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.insert(family, vec!["system".into()]);
    }
    fonts
}

/// The window, its GPU surface and egui's state for it.
struct Shown {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    state: egui_winit::State,
}

impl Shown {
    async fn new(window: Arc<Window>, font: Vec<u8>) -> Result<Self, String> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(
                Box::new(Arc::clone(&window)),
            ));
        let size = window.inner_size();
        let surface = instance
            .create_surface(Arc::clone(&window))
            .map_err(|e| e.to_string())?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                // A settings window has no need to wake a discrete GPU.
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: false,
                compatible_surface: Some(&surface),
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| e.to_string())?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .map_err(|e| e.to_string())?;
        let caps = surface.get_capabilities(&adapter);
        // egui blends in gamma space and wants a non-sRGB target.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or_else(|| caps.formats.first().copied())
            .ok_or("the surface supports no formats")?;
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("the surface cannot be used with this adapter")?;
        config.format = format;
        surface.configure(&device, &config);

        let renderer = Renderer::new(&device, format, RendererOptions::default());
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts(font));
        let max_texture = usize::try_from(device.limits().max_texture_dimension_2d).ok();
        let state = egui_winit::State::new(
            ctx,
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            max_texture,
        );
        Ok(Self {
            window,
            surface,
            device,
            queue,
            config,
            renderer,
            state,
        })
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.config.width = width.max(1);
        self.config.height = height.max(1);
        self.surface.configure(&self.device, &self.config);
    }

    /// Runs the UI once and draws it. Returns whether egui wants another
    /// frame soon (an animation, a hover change).
    fn draw(&mut self, choices: &mut Choices, can_extend: bool) -> bool {
        let input = self.state.take_egui_input(&self.window);
        let ctx = self.state.egui_ctx().clone();
        let mut output = ctx.run_ui(input, |root| {
            egui::Frame::central_panel(root.style())
                .inner_margin(16.0)
                .show(root, |inner| ui(inner, choices, can_extend));
        });
        self.state
            .handle_platform_output(&self.window, output.platform_output);
        let again = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .is_some_and(|v| v.repaint_delay.is_zero());

        // egui insists every texture change is taken: new ones before
        // drawing, freed ones after.
        let mut textures = std::mem::take(&mut output.textures_delta);
        for (id, deltas) in textures.set.drain() {
            for delta in &deltas {
                self.renderer
                    .update_texture(&self.device, &self.queue, id, delta);
            }
        }
        let freed: Vec<_> = textures.free.drain().collect();

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                // Set it up again and draw next time.
                self.surface.configure(&self.device, &self.config);
                for id in &freed {
                    self.renderer.free_texture(id);
                }
                return true;
            }
            // Hidden or timed out: the next event redraws.
            _ => {
                for id in &freed {
                    self.renderer.free_texture(id);
                }
                return false;
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let screen = ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: output.pixels_per_point,
        };
        let shapes = ctx.tessellate(output.shapes, output.pixels_per_point);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("egui"),
            });
        let extra =
            self.renderer
                .update_buffers(&self.device, &self.queue, &mut encoder, &shapes, &screen);
        let background = ctx.style_of(ctx.theme()).visuals.panel_fill;
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(background.r()) / 255.0,
                            g: f64::from(background.g()) / 255.0,
                            b: f64::from(background.b()) / 255.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.renderer
                .render(&mut pass.forget_lifetime(), &shapes, &screen);
        }
        self.queue
            .submit(extra.into_iter().chain([encoder.finish()]));
        self.queue.present(frame);
        for id in &freed {
            self.renderer.free_texture(id);
        }
        again
    }
}

struct App {
    shown: Option<Shown>,
    font: Option<Vec<u8>>,
    choices: Choices,
    can_extend: bool,
    failed: bool,
}

impl App {
    fn redraw(&mut self) {
        let Some(shown) = self.shown.as_mut() else {
            return;
        };
        let before = self.choices;
        let again = shown.draw(&mut self.choices, self.can_extend);
        if self.choices != before {
            // Re-read first: a cast may have saved a token or a TV meanwhile.
            let mut saved = Saved::load();
            self.choices.apply(before, &mut saved);
            saved.store();
        }
        if again || self.choices != before {
            shown.window.request_redraw();
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.shown.is_some() {
            return;
        }
        let Some(font) = self.font.take() else {
            return;
        };
        let attributes = Window::default_attributes()
            .with_title("Kastio settings")
            .with_inner_size(LogicalSize::new(420.0, 470.0))
            .with_min_inner_size(LogicalSize::new(340.0, 360.0));
        // The app id, so the desktop shows Kastio's icon (`kastio.desktop`).
        #[cfg(target_os = "linux")]
        let attributes = {
            use winit::platform::wayland::WindowAttributesExtWayland;
            WindowAttributesExtWayland::with_name(attributes, "kastio", "kastio")
        };
        #[cfg(windows)]
        let attributes = attributes.with_window_icon(crate::tray::window_icon());
        let window = match event_loop.create_window(attributes) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                log::error!("kastio settings: no window: {e}");
                self.failed = true;
                event_loop.exit();
                return;
            }
        };
        match pollster::block_on(Shown::new(Arc::clone(&window), font)) {
            Ok(shown) => self.shown = Some(shown),
            Err(e) => {
                log::error!("kastio settings: no GPU renderer: {e}");
                self.failed = true;
                event_loop.exit();
                return;
            }
        }
        window.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(shown) = self.shown.as_mut() else {
            return;
        };
        let response = shown.state.on_window_event(&shown.window, &event);
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                shown.resize(size.width, size.height);
                shown.window.request_redraw();
            }
            WindowEvent::RedrawRequested => self.redraw(),
            _ if response.repaint => shown.window.request_redraw(),
            _ => {}
        }
    }
}

/// `kastio settings`.
pub fn run() -> ExitCode {
    let Some(font) = system_font() else {
        log::error!("kastio settings: no system font found (fc-match sans-serif)");
        return ExitCode::FAILURE;
    };
    let can_extend = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(crate::send::can_extend()),
        Err(_) => false,
    };
    let event_loop = match EventLoop::new() {
        Ok(l) => l,
        Err(e) => {
            log::error!("kastio settings: no event loop: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut app = App {
        shown: None,
        font: Some(font),
        choices: Choices::from_saved(&Saved::load()),
        can_extend,
        failed: false,
    };
    if let Err(e) = event_loop.run_app(&mut app) {
        log::error!("kastio settings: {e}");
        return ExitCode::FAILURE;
    }
    if app.failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices() -> Choices {
        Choices::from_saved(&Saved::default())
    }

    #[test]
    fn only_the_changed_choice_is_written() {
        let before = choices();
        let after = Choices { fps: 60, ..before };
        let mut saved = Saved::default();
        after.apply(before, &mut saved);
        assert_eq!(
            saved,
            Saved {
                fps: Some(60),
                ..Saved::default()
            }
        );
    }

    #[test]
    fn turning_updates_back_on_checks_at_the_next_chance() {
        let before = Choices {
            check_updates: false,
            ..choices()
        };
        let after = Choices {
            check_updates: true,
            ..before
        };
        let mut saved = Saved {
            update_checked: Some(1),
            latest_release: Some("0.1.0".into()),
            ..Saved::default()
        };
        after.apply(before, &mut saved);
        assert_eq!(saved.update_checked, None);
    }

    #[test]
    fn a_change_keeps_what_a_cast_saved_meanwhile() {
        let before = choices();
        let after = Choices {
            screen: Screen::Extend,
            ..before
        };
        let mut saved = Saved {
            restore_token: Some("token".into()),
            ..Saved::default()
        };
        after.apply(before, &mut saved);
        assert_eq!(saved.restore_token.as_deref(), Some("token"));
    }
}
