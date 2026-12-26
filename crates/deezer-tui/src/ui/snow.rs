use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ratatui::prelude::*;
use ratatui::Frame;

use crate::theme::Theme;

/// Wall-clock origin for smooth stateless New Year celebration animation.
static NEW_YEAR_ORIGIN: LazyLock<Instant> = LazyLock::new(Instant::now);

/// True during the New Year festive window (December and January 1–15).
/// Automatically turns off on January 16th.
pub fn is_december() -> bool {
    #[cfg(unix)]
    {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as libc::time_t);
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ptr = unsafe { libc::localtime_r(&secs, &mut tm) };
        if !ptr.is_null() {
            let month = tm.tm_mon + 1;
            let day = tm.tm_mday;
            return month == 12 || (month == 1 && day <= 15);
        }
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    is_new_year_season_utc_secs(secs)
}

/// Pure-Rust UTC date check (Howard Hinnant's civil-from-days algorithm) used
/// as a non-Unix fallback and for deterministic unit testing.
/// Active throughout December and January 1–15.
fn is_new_year_season_utc_secs(unix_secs: u64) -> bool {
    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    month == 12 || (month == 1 && day <= 15)
}

/// Deterministic fast mixer so each particle/burst gets stable properties
/// without allocating per-frame state.
fn hash_u64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn unit_f64(seed: u64) -> f64 {
    (hash_u64(seed) >> 11) as f64 / ((1_u64 << 53) as f64)
}

/// Render festive New Year animation (rising champagne bubbles, twinkling
/// gold/silver stars, and subtle firework bursts) exclusively on empty
/// background cells inside the central content `area`. Never overwrites text,
/// borders, highlight bars, filter pills, or `protect` (cover artwork).
pub fn draw(frame: &mut Frame, area: Rect, protect: Option<Rect>) {
    draw_at(frame, area, protect, NEW_YEAR_ORIGIN.elapsed().as_secs_f64());
}

fn paint_if_empty(
    buf: &mut Buffer,
    area: Rect,
    px: u16,
    py: u16,
    protect: Option<Rect>,
    expected_bg: Color,
    glyph: &str,
    fg: Color,
) {
    if protect.is_some_and(|p| p.contains(Position::new(px, py))) {
        return;
    }
    // Avoid painting on a single space between words (e.g. "Ever Dream - Nightwish"):
    // require both immediate horizontal neighbors inside `area` to also be blank.
    if px > area.x && buf.cell((px - 1, py)).is_some_and(|c| c.symbol() != " ") {
        return;
    }
    if px + 1 < area.right() && buf.cell((px + 1, py)).is_some_and(|c| c.symbol() != " ") {
        return;
    }
    if let Some(cell) = buf.cell_mut((px, py)) {
        // Only paint on untouched empty background cells so text, selected
        // rows, borders, and surface pills stay 100% crisp.
        if cell.symbol() == " " && cell.bg == expected_bg {
            cell.set_symbol(glyph);
            cell.set_fg(fg);
        }
    }
}

fn draw_at(frame: &mut Frame, area: Rect, protect: Option<Rect>, elapsed_secs: f64) {
    if area.width < 4 || area.height < 3 {
        return;
    }

    let expected_bg = Theme::bg_with_opacity();
    let w = f64::from(area.width);
    let h = f64::from(area.height);
    let count = ((usize::from(area.width) * usize::from(area.height)) / 52).clamp(10, 64);

    let buf = frame.buffer_mut();

    // 1. Rising champagne bubbles & twinkling New Year gold/silver sparkles
    for i in 0..count {
        let seed = (i as u64 + 1).wrapping_mul(0x517c_c1b7_2722_0a95);
        let layer = i % 3;

        let x0 = unit_f64(seed ^ 1) * w;
        let y0 = unit_f64(seed ^ 2) * h;
        let sway_amp = 0.6 + unit_f64(seed ^ 3) * 1.4;
        let sway_freq = 0.5 + unit_f64(seed ^ 4) * 0.7;
        let phase = unit_f64(seed ^ 5) * std::f64::consts::TAU;

        let (speed, glyph, fg) = match layer {
            // Layer 0: soft rising champagne bubbles
            0 => {
                let sym = if hash_u64(seed ^ 7).is_multiple_of(2) {
                    "·"
                } else {
                    "°"
                };
                (1.4, sym, Color::Rgb(215, 185, 105))
            }
            // Layer 1: golden/champagne rising confetti sparkles
            1 => {
                let color = match hash_u64(seed ^ 11) % 3 {
                    0 => Color::Rgb(255, 215, 85),  // warm gold
                    1 => Color::Rgb(245, 228, 175), // champagne
                    _ => Color::Rgb(215, 224, 240), // silver
                };
                (2.1, "✦", color)
            }
            // Layer 2: twinkling festive stars
            _ => {
                let twinkle = (elapsed_secs * 2.4 + phase).sin();
                let sym = if twinkle > 0.25 {
                    "✧"
                } else if twinkle > -0.35 {
                    "⋆"
                } else {
                    "·"
                };
                let color = match hash_u64(seed ^ 13) % 4 {
                    0 => Color::Rgb(255, 220, 95),  // bright gold
                    1 => Color::Rgb(255, 145, 200), // festive rose
                    2 => Color::Rgb(120, 220, 255), // festive cyan
                    _ => Color::Rgb(235, 240, 255), // bright silver
                };
                (0.9, sym, color)
            }
        };

        // Rise gently upward like champagne bubbles & celebration confetti
        let fy = (y0 - elapsed_secs * speed).rem_euclid(h);
        let fx = (x0 + (elapsed_secs * sway_freq + phase).sin() * sway_amp).rem_euclid(w);

        let px = area.x + (fx as u16).min(area.width - 1);
        let py = area.y + (fy as u16).min(area.height - 1);
        paint_if_empty(buf, area, px, py, protect, expected_bg, glyph, fg);
    }

    // 2. Subtle periodic firework bursts in the background
    let burst_slots = if area.width >= 60 { 3 } else { 2 };
    const CYCLE_SECS: f64 = 4.2;
    const BURST_LIFE: f64 = 1.9;

    for slot in 0..burst_slots {
        let offset = (slot as f64) * (CYCLE_SECS / burst_slots as f64);
        let t = elapsed_secs + offset;
        let cycle = (t / CYCLE_SECS).floor() as u64;
        let local_t = t.rem_euclid(CYCLE_SECS);
        if local_t > BURST_LIFE {
            continue;
        }

        let progress = local_t / BURST_LIFE; // 0.0 ..= 1.0
        let bseed = hash_u64(cycle.wrapping_mul(0x9e37_79b9) ^ ((slot as u64 + 1) * 0x10001));

        // Keep burst center comfortably inside the central panel
        let cx = 6.0 + unit_f64(bseed ^ 1) * (w - 12.0).max(1.0);
        let cy = 3.0 + unit_f64(bseed ^ 2) * (h - 6.0).max(1.0);

        let (base_r, base_g, base_b) = match bseed % 4 {
            0 => (255.0_f64, 215.0_f64, 75.0_f64),  // gold
            1 => (255.0_f64, 125.0_f64, 195.0_f64), // magenta/rose
            2 => (105.0_f64, 220.0_f64, 255.0_f64), // electric cyan
            _ => (235.0_f64, 240.0_f64, 255.0_f64), // silver white
        };

        // Fade brightness smoothly as sparks expand
        let fade = (1.0 - progress * 0.65).clamp(0.35, 1.0);
        let fg = Color::Rgb(
            (base_r * fade) as u8,
            (base_g * fade) as u8,
            (base_b * fade) as u8,
        );

        let glyph = if progress < 0.28 {
            "✦"
        } else if progress < 0.65 {
            "✧"
        } else {
            "·"
        };

        // Terminal cells are ~2x taller than wide, so scale X by 2.0 for a round burst
        let radius = 1.0 + progress * 4.2;
        let gravity = progress * progress * 1.4;
        let rays = 8_usize;

        for r in 0..rays {
            let angle = (r as f64) * (std::f64::consts::TAU / rays as f64)
                + unit_f64(bseed ^ 5) * 0.4;
            let sx = cx + angle.cos() * radius * 2.0;
            let sy = cy + angle.sin() * radius + gravity;
            if sx >= 0.0 && sx < w && sy >= 0.0 && sy < h {
                let px = area.x + (sx as u16).min(area.width - 1);
                let py = area.y + (sy as u16).min(area.height - 1);
                paint_if_empty(buf, area, px, py, protect, expected_bg, glyph, fg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::widgets::Paragraph;
    use ratatui::Terminal;

    #[test]
    fn new_year_date_check_covers_december_and_early_january() {
        // 2026-11-30 23:59:59 UTC
        assert!(!is_new_year_season_utc_secs(1_796_083_199));
        // 2026-12-01 00:00:00 UTC
        assert!(is_new_year_season_utc_secs(1_796_083_200));
        // 2026-12-31 23:59:59 UTC
        assert!(is_new_year_season_utc_secs(1_798_761_599));
        // 2027-01-01 00:00:00 UTC
        assert!(is_new_year_season_utc_secs(1_798_761_600));
        // 2027-01-15 23:59:59 UTC
        assert!(is_new_year_season_utc_secs(1_800_057_599));
        // 2027-01-16 00:00:00 UTC
        assert!(!is_new_year_season_utc_secs(1_800_057_600));
    }

    #[test]
    fn new_year_draws_only_on_empty_background_cells_and_preserves_text() {
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        let bg = Theme::bg_with_opacity();
        terminal
            .draw(|frame| {
                let area = frame.area();
                frame.render_widget(
                    ratatui::widgets::Block::default().style(Style::default().bg(bg)),
                    area,
                );
                frame.render_widget(
                    Paragraph::new("Ever Dream - Nightwish"),
                    Rect::new(0, 0, 30, 1),
                );
                draw_at(frame, area, None, 1.5);
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let row0: String = (0..22).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(row0, "Ever Dream - Nightwish");

        let sparkles = (0..20)
            .flat_map(|y| (0..60).map(move |x| buf[(x, y)].symbol()))
            .filter(|&s| matches!(s, "·" | "°" | "✦" | "✧" | "⋆"))
            .count();
        assert!(
            sparkles > 0,
            "expected New Year sparkles on empty background cells"
        );
    }
}
