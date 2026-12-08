// SPDX-License-Identifier: GPL-3.0-or-later

//! The picture the sender offers: a resolution and frame rate the user picks
//! (tray or `kastio cast --resolution --fps`), turned into the frame size
//! to advertise and the bitrate limits for congestion control.
//!
//! The resolution is a ceiling, never a reason to upscale: a screen smaller
//! than the choice is sent at its own size.

use kastio_proto::congestion::BitrateLimits;

use super::encode::{fit_screen, letterbox};

/// A picture height the user can pick; TVs get a 16:9 frame of this size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Resolution {
    /// 1280x720.
    P720,
    /// 1920x1080, the spec's default.
    #[default]
    P1080,
    /// 2560x1440; needs the native receiver to decode above 1080p.
    P1440,
    /// 3840x2160; helps only from a screen that large.
    P2160,
}

impl Resolution {
    /// Every choice, smallest first, as the tray lists them.
    pub const ALL: [Self; 4] = [Self::P720, Self::P1080, Self::P1440, Self::P2160];

    /// The name used on the command line, in the tray and in `sender.json`.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::P1440 => "1440p",
            Self::P2160 => "4k",
        }
    }

    /// The 16:9 frame.
    #[must_use]
    pub const fn frame(self) -> (u32, u32) {
        match self {
            Self::P720 => (1280, 720),
            Self::P1080 => (1920, 1080),
            Self::P1440 => (2560, 1440),
            Self::P2160 => (3840, 2160),
        }
    }

    /// The 4:3 frame an iPad gets, and the size of the display added for it:
    /// the 16:9 frame's height, up to the iPad's own 2048x1536 screen.
    #[must_use]
    pub const fn ipad_frame(self) -> (u32, u32) {
        match self {
            Self::P720 => (960, 720),
            Self::P1080 => (1440, 1080),
            Self::P1440 | Self::P2160 => (2048, 1536),
        }
    }

    /// What the tray shows.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::P2160 => "4K",
            other => other.key(),
        }
    }

    /// Reads a key, in any case; "2160p" also means 4K. `None` for anything else.
    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        let key = if key.eq_ignore_ascii_case("2160p") {
            "4k"
        } else {
            key
        };
        Self::ALL
            .into_iter()
            .find(|r| r.key().eq_ignore_ascii_case(key))
    }
}

/// Frame rates the user can pick.
pub const FRAME_RATES: [u32; 2] = [30, 60];
/// The spec's default frame rate.
pub const DEFAULT_FPS: u32 = 30;

/// A frame rate the sender offers, or `None`.
#[must_use]
pub fn parse_fps(text: &str) -> Option<u32> {
    text.parse().ok().filter(|fps| FRAME_RATES.contains(fps))
}

fn even(value: u64) -> u32 {
    u32::try_from(value & !1).unwrap_or(u32::MAX).max(2)
}

/// The frame a TV gets: the chosen 16:9 frame, shrunk (never grown) so the
/// screen inside it is not enlarged. Without a known screen size, the choice.
#[must_use]
pub fn tv_frame(chosen: Resolution, screen: Option<(u32, u32)>) -> (u32, u32) {
    let (fw, fh) = chosen.frame();
    let Some((sw, sh)) = screen.filter(|&(w, h)| w > 0 && h > 0) else {
        return (fw, fh);
    };
    let inner = letterbox((sw, sh), (fw, fh));
    if inner.0 <= sw && inner.1 <= sh {
        return (fw, fh);
    }
    // Scale the frame by the larger of the two ratios: the screen then fills
    // one side of it at its own size.
    let (sw, sh, fw, fh) = (u64::from(sw), u64::from(sh), u64::from(fw), u64::from(fh));
    if sw * fh >= sh * fw {
        (even(sw), even(sw * fh / fw))
    } else {
        (even(sh * fw / fh), even(sh))
    }
}

/// The frame a Kastio desktop sink gets: the screen's own shape within the
/// chosen frame, at most the screen's size.
#[must_use]
pub fn sink_frame(chosen: Resolution, screen: Option<(u32, u32)>) -> (u32, u32) {
    fit_within(chosen.frame(), screen)
}

/// The frame an iPad gets: as [`sink_frame`], within the 4:3
/// [`Resolution::ipad_frame`] instead of the 16:9 frame.
#[must_use]
pub fn ipad_frame(chosen: Resolution, screen: Option<(u32, u32)>) -> (u32, u32) {
    fit_within(chosen.ipad_frame(), screen)
}

/// The screen's own shape within `bounds`, at most the screen's size.
fn fit_within(bounds: (u32, u32), screen: Option<(u32, u32)>) -> (u32, u32) {
    let Some(screen) = screen.filter(|&(w, h)| w > 0 && h > 0) else {
        return bounds;
    };
    let bounds = (bounds.0.min(screen.0), bounds.1.min(screen.1));
    fit_screen(screen, bounds)
}

/// Above this the local network is the limit, not the picture.
const MAX_BITRATE: u32 = 50_000_000;

/// The spec's limits at 1080p30, scaled with the pixel count and, more
/// gently, the frame rate: motion between 60 fps frames is half as large.
#[must_use]
pub fn bitrate_limits(frame: (u32, u32), fps: u32) -> BitrateLimits {
    const REFERENCE: f64 = 1920.0 * 1080.0;
    let base = BitrateLimits::default();
    let pixels = f64::from(frame.0) * f64::from(frame.1) / REFERENCE;
    let motion = (f64::from(fps.max(1)) / f64::from(DEFAULT_FPS)).sqrt();
    let scale = |rate: u32| {
        let scaled = f64::from(rate) * pixels * motion;
        // Rounded to whole kbit/s; the cast keeps it within u32.
        (scaled / 1000.0)
            .round()
            .clamp(0.0, f64::from(u32::MAX / 1000)) as u32
            * 1000
    };
    BitrateLimits {
        start: scale(base.start).clamp(base.min, MAX_BITRATE),
        min: base.min,
        max: scale(base.max).clamp(base.min, MAX_BITRATE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_parse_reads_keys_in_any_case() {
        assert_eq!(Resolution::parse("720P"), Some(Resolution::P720));
    }

    #[test]
    fn resolution_parse_reads_2160p_as_4k() {
        assert_eq!(Resolution::parse("2160p"), Some(Resolution::P2160));
    }

    #[test]
    fn tv_frame_does_not_upscale_a_1440p_screen_to_4k() {
        assert_eq!(
            tv_frame(Resolution::P2160, Some((2560, 1440))),
            (2560, 1440)
        );
    }

    #[test]
    fn bitrate_limits_stop_at_the_network_ceiling_for_4k60() {
        assert_eq!(bitrate_limits((3840, 2160), 60).max, MAX_BITRATE);
    }

    #[test]
    fn resolution_parse_rejects_unknown_sizes() {
        assert_eq!(Resolution::parse("480p"), None);
    }

    #[test]
    fn ipad_frame_should_fill_the_ipad_screen_from_1440p() {
        assert_eq!(
            ipad_frame(Resolution::P1440, Some((2048, 1536))),
            (2048, 1536)
        );
    }

    #[test]
    fn ipad_frame_should_keep_1440x1072_at_1080p() {
        // As before: the height is rounded down to whole 16-pixel blocks.
        assert_eq!(
            ipad_frame(Resolution::P1080, Some((1440, 1080))),
            (1440, 1072)
        );
    }

    #[test]
    fn ipad_frame_should_fit_a_wide_mirrored_screen() {
        assert_eq!(
            ipad_frame(Resolution::P2160, Some((2560, 1440))),
            (2048, 1152)
        );
    }

    #[test]
    fn parse_fps_accepts_sixty() {
        assert_eq!(parse_fps("60"), Some(60));
    }

    #[test]
    fn parse_fps_rejects_other_rates() {
        assert_eq!(parse_fps("50"), None);
    }

    #[test]
    fn tv_frame_keeps_the_choice_for_a_bigger_screen() {
        assert_eq!(
            tv_frame(Resolution::P1080, Some((2560, 1440))),
            (1920, 1080)
        );
    }

    #[test]
    fn tv_frame_does_not_upscale_a_small_screen() {
        assert_eq!(tv_frame(Resolution::P1080, Some((1366, 768))), (1366, 768));
    }

    #[test]
    fn tv_frame_keeps_an_ultrawide_screen_at_its_width() {
        assert_eq!(tv_frame(Resolution::P1080, Some((1680, 720))), (1680, 944));
    }

    #[test]
    fn tv_frame_uses_the_choice_without_a_screen_size() {
        assert_eq!(tv_frame(Resolution::P720, None), (1280, 720));
    }

    #[test]
    fn sink_frame_follows_the_screen_shape_within_the_choice() {
        assert_eq!(
            sink_frame(Resolution::P720, Some((1920, 1200))),
            (1152, 720)
        );
    }

    #[test]
    fn sink_frame_does_not_upscale() {
        assert_eq!(
            sink_frame(Resolution::P1080, Some((1280, 800))),
            (1280, 800)
        );
    }

    #[test]
    fn bitrate_limits_are_the_spec_defaults_at_1080p30() {
        assert_eq!(bitrate_limits((1920, 1080), 30), BitrateLimits::default());
    }

    #[test]
    fn bitrate_limits_grow_less_than_double_at_60_fps() {
        let max = bitrate_limits((1920, 1080), 60).max;
        assert!((16_000_000..18_000_000).contains(&max), "max {max}");
    }

    #[test]
    fn bitrate_limits_shrink_at_720p() {
        assert_eq!(bitrate_limits((1280, 720), 30).max, 5_333_000);
    }
}
