//! Отрисовка иконки трея (RGBA) — четыре варианта из ТЗ:
//! компактная капсула, вертикальная шкала, проценты числом, круговой индикатор.
//!
//! Чистые функции без зависимости от Windows: иконка рисуется программно с
//! сглаживанием (4×4 выборки на пиксель), поэтому её можно проверить тестами.
//! Неизвестный заряд рисуется отдельно («?»), а не как пустая шкала 0%.

use wdbm_core::settings::TrayStyle;

/// Что показать в трее.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayVisual {
    /// Есть ли подключённое устройство для отображения.
    pub has_device: bool,
    /// Уровень заряда, если известен.
    pub level: Option<u8>,
    pub charging: bool,
}

impl TrayVisual {
    pub const NONE: TrayVisual = TrayVisual {
        has_device: false,
        level: None,
        charging: false,
    };
}

/// Цвет RGBA.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8, pub u8);

impl Color {
    fn with_alpha(self, a: u8) -> Color {
        Color(self.0, self.1, self.2, a)
    }
}

pub const RED: Color = Color(0xe8, 0x11, 0x23, 0xff);
pub const AMBER: Color = Color(0xff, 0xb9, 0x00, 0xff);
pub const GREEN: Color = Color(0x16, 0xc6, 0x0c, 0xff);
pub const BLUE: Color = Color(0x3a, 0x96, 0xdd, 0xff);

/// Цвет уровня заряда.
pub fn level_color(level: u8, charging: bool) -> Color {
    if charging {
        BLUE
    } else if level <= 20 {
        RED
    } else if level <= 40 {
        AMBER
    } else {
        GREEN
    }
}

/// Цвет контура в зависимости от темы панели задач.
pub fn outline_color(light_taskbar: bool) -> Color {
    if light_taskbar {
        Color(0x1b, 0x1b, 0x1b, 0xff)
    } else {
        Color(0xff, 0xff, 0xff, 0xff)
    }
}

/// Холст RGBA с наложением по альфа-каналу.
pub struct Canvas {
    size: u32,
    data: Vec<u8>,
}

impl Canvas {
    pub fn new(size: u32) -> Canvas {
        let size = size.clamp(8, 256);
        Canvas {
            size,
            data: vec![0; (size * size * 4) as usize],
        }
    }

    pub fn size(&self) -> u32 {
        self.size
    }

    pub fn into_rgba(self) -> Vec<u8> {
        self.data
    }

    pub fn pixel(&self, x: u32, y: u32) -> Color {
        let i = ((y * self.size + x) * 4) as usize;
        Color(
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        )
    }

    /// Закрашивает фигуру, заданную предикатом «точка внутри» в координатах
    /// пикселей (с плавающей точкой). Сглаживание — 4×4 выборки на пиксель.
    pub fn fill(&mut self, color: Color, inside: impl Fn(f32, f32) -> bool) {
        const N: u32 = 4;
        for py in 0..self.size {
            for px in 0..self.size {
                let mut hits = 0u32;
                for sy in 0..N {
                    for sx in 0..N {
                        let x = px as f32 + (sx as f32 + 0.5) / N as f32;
                        let y = py as f32 + (sy as f32 + 0.5) / N as f32;
                        if inside(x, y) {
                            hits += 1;
                        }
                    }
                }
                if hits > 0 {
                    let coverage = hits as f32 / (N * N) as f32;
                    self.blend(px, py, color, coverage);
                }
            }
        }
    }

    fn blend(&mut self, x: u32, y: u32, c: Color, coverage: f32) {
        let i = ((y * self.size + x) * 4) as usize;
        let src_a = (c.3 as f32 / 255.0) * coverage;
        let dst_a = self.data[i + 3] as f32 / 255.0;
        let out_a = src_a + dst_a * (1.0 - src_a);
        if out_a <= 0.0 {
            return;
        }
        for (k, src) in [c.0, c.1, c.2].into_iter().enumerate() {
            let s = src as f32 / 255.0;
            let d = self.data[i + k] as f32 / 255.0;
            let o = (s * src_a + d * dst_a * (1.0 - src_a)) / out_a;
            self.data[i + k] = (o * 255.0).round() as u8;
        }
        self.data[i + 3] = (out_a * 255.0).round() as u8;
    }
}

// ---------------------------------------------------------------------------
// Примитивы
// ---------------------------------------------------------------------------

fn in_rounded_rect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let r = r.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0);
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    let (dx, dy) = (x - cx, y - cy);
    dx * dx + dy * dy <= r * r
}

/// Контур скруглённого прямоугольника толщиной `w`.
fn in_rounded_outline(x: f32, y: f32, rect: [f32; 4], r: f32, w: f32) -> bool {
    let [x0, y0, x1, y1] = rect;
    in_rounded_rect(x, y, x0, y0, x1, y1, r)
        && !in_rounded_rect(x, y, x0 + w, y0 + w, x1 - w, y1 - w, (r - w).max(0.0))
}

/// Растровый шрифт 3×5 для цифр, «?», «-».
fn glyph(c: char) -> Option<[u8; 5]> {
    // Каждая строка — 3 бита (старший — левый пиксель).
    Some(match c {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        '?' => [0b111, 0b001, 0b011, 0b000, 0b010],
        '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        _ => return None,
    })
}

/// Рисует текст растровым шрифтом по центру области `[x0, y0, x1, y1]`
/// с наибольшим целым масштабом, который помещается.
fn draw_text(canvas: &mut Canvas, text: &str, area: [f32; 4], color: Color) {
    let glyphs: Vec<[u8; 5]> = text.chars().filter_map(glyph).collect();
    if glyphs.is_empty() {
        return;
    }
    let units_w = (glyphs.len() * 4 - 1) as f32;
    let [x0, y0, x1, y1] = area;
    let scale = ((x1 - x0) / units_w).min((y1 - y0) / 5.0).floor().max(1.0);
    let w = units_w * scale;
    let h = 5.0 * scale;
    let left = (x0 + (x1 - x0 - w) / 2.0).round();
    let top = (y0 + (y1 - y0 - h) / 2.0).round();
    canvas.fill(color, |x, y| {
        let ux = ((x - left) / scale).floor();
        let uy = ((y - top) / scale).floor();
        if !(0.0..units_w).contains(&ux) || !(0.0..5.0).contains(&uy) {
            return false;
        }
        let (ux, uy) = (ux as usize, uy as usize);
        let gi = ux / 4;
        let col = ux % 4;
        col < 3 && glyphs[gi][uy] & (0b100 >> col) != 0
    });
}

// ---------------------------------------------------------------------------
// Варианты
// ---------------------------------------------------------------------------

/// Рисует иконку трея. Возвращает RGBA размером `size × size`.
pub fn render(style: TrayStyle, v: TrayVisual, size: u32, light_taskbar: bool) -> Vec<u8> {
    let mut c = Canvas::new(size);
    let fg = outline_color(light_taskbar);
    let fg = if v.has_device {
        fg
    } else {
        fg.with_alpha(0x80)
    };
    match style {
        TrayStyle::Capsule => capsule(&mut c, v, fg),
        TrayStyle::VerticalBar => vertical(&mut c, v, fg),
        TrayStyle::Percent => percent(&mut c, v, fg),
        TrayStyle::Ring => ring(&mut c, v, fg),
    }
    c.into_rgba()
}

fn capsule(c: &mut Canvas, v: TrayVisual, fg: Color) {
    let u = c.size() as f32 / 16.0;
    let body = [0.5 * u, 3.5 * u, 13.5 * u, 12.5 * u];
    let stroke = 1.25 * u;
    c.fill(fg, |x, y| in_rounded_outline(x, y, body, 2.0 * u, stroke));
    c.fill(fg, |x, y| {
        in_rounded_rect(x, y, 13.5 * u, 6.0 * u, 15.5 * u, 10.0 * u, 0.8 * u)
    });
    let inner = [
        body[0] + stroke + 0.75 * u,
        body[1] + stroke + 0.75 * u,
        body[2] - stroke - 0.75 * u,
        body[3] - stroke - 0.75 * u,
    ];
    fill_level(c, v, fg, inner, false);
}

fn vertical(c: &mut Canvas, v: TrayVisual, fg: Color) {
    let u = c.size() as f32 / 16.0;
    let body = [3.5 * u, 2.5 * u, 12.5 * u, 15.5 * u];
    let stroke = 1.25 * u;
    c.fill(fg, |x, y| in_rounded_outline(x, y, body, 2.0 * u, stroke));
    c.fill(fg, |x, y| {
        in_rounded_rect(x, y, 6.0 * u, 0.5 * u, 10.0 * u, 2.5 * u, 0.8 * u)
    });
    let inner = [
        body[0] + stroke + 0.75 * u,
        body[1] + stroke + 0.75 * u,
        body[2] - stroke - 0.75 * u,
        body[3] - stroke - 0.75 * u,
    ];
    fill_level(c, v, fg, inner, true);
}

/// Заливка уровня внутри корпуса батареи; неизвестный заряд — «?».
fn fill_level(c: &mut Canvas, v: TrayVisual, fg: Color, inner: [f32; 4], vertical: bool) {
    if !v.has_device {
        return;
    }
    let [x0, y0, x1, y1] = inner;
    match v.level {
        Some(level) => {
            let frac = f32::from(level.min(100)) / 100.0;
            let color = level_color(level, v.charging);
            if level == 0 {
                return;
            }
            if vertical {
                let top = y1 - (y1 - y0) * frac;
                c.fill(color, |x, y| x >= x0 && x <= x1 && y >= top && y <= y1);
            } else {
                let right = x0 + (x1 - x0) * frac;
                c.fill(color, |x, y| x >= x0 && x <= right && y >= y0 && y <= y1);
            }
        }
        None => draw_text(c, "?", inner, fg),
    }
}

fn percent(c: &mut Canvas, v: TrayVisual, fg: Color) {
    let s = c.size() as f32;
    let area = [0.0, 0.0, s, s];
    match (v.has_device, v.level) {
        (false, _) => draw_text(c, "--", area, fg),
        (true, None) => draw_text(c, "?", area, fg),
        (true, Some(level)) => {
            let color = level_color(level, v.charging);
            draw_text(c, &level.min(100).to_string(), area, color);
        }
    }
}

fn ring(c: &mut Canvas, v: TrayVisual, fg: Color) {
    let s = c.size() as f32;
    let center = s / 2.0;
    let r_out = s / 2.0 - s / 32.0;
    let r_in = r_out - s * 0.19;
    let in_ring = move |x: f32, y: f32| {
        let (dx, dy) = (x - center, y - center);
        let d2 = dx * dx + dy * dy;
        d2 <= r_out * r_out && d2 >= r_in * r_in
    };
    // Дорожка.
    c.fill(fg.with_alpha(fg.3 / 3), in_ring);
    match (v.has_device, v.level) {
        (true, Some(level)) if level > 0 => {
            let sweep = f32::from(level.min(100)) / 100.0 * std::f32::consts::TAU;
            let color = level_color(level, v.charging);
            c.fill(color, move |x, y| {
                if !in_ring(x, y) {
                    return false;
                }
                // Угол от «12 часов» по часовой стрелке.
                let a = (x - center).atan2(-(y - center));
                let a = if a < 0.0 {
                    a + std::f32::consts::TAU
                } else {
                    a
                };
                a <= sweep
            });
        }
        (true, None) => {
            let pad = r_in * 0.75;
            draw_text(
                c,
                "?",
                [center - pad, center - pad, center + pad, center + pad],
                fg,
            );
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STYLES: [TrayStyle; 4] = [
        TrayStyle::Capsule,
        TrayStyle::VerticalBar,
        TrayStyle::Percent,
        TrayStyle::Ring,
    ];

    fn vis(level: Option<u8>) -> TrayVisual {
        TrayVisual {
            has_device: true,
            level,
            charging: false,
        }
    }

    fn opaque_count(rgba: &[u8]) -> usize {
        rgba.chunks(4).filter(|p| p[3] > 0).count()
    }

    fn has_color(rgba: &[u8], c: Color) -> bool {
        rgba.chunks(4)
            .any(|p| p[0] == c.0 && p[1] == c.1 && p[2] == c.2 && p[3] == 0xff)
    }

    #[test]
    fn output_size_matches() {
        for style in STYLES {
            for size in [16, 20, 24, 32, 48] {
                let img = render(style, vis(Some(50)), size, false);
                assert_eq!(img.len(), (size * size * 4) as usize);
                assert!(opaque_count(&img) > 0, "{style:?} {size}");
            }
        }
    }

    #[test]
    fn colors_follow_level() {
        for style in STYLES {
            assert!(
                has_color(&render(style, vis(Some(10)), 32, false), RED),
                "{style:?}"
            );
            assert!(
                has_color(&render(style, vis(Some(30)), 32, false), AMBER),
                "{style:?}"
            );
            assert!(
                has_color(&render(style, vis(Some(90)), 32, false), GREEN),
                "{style:?}"
            );
            let charging = TrayVisual {
                charging: true,
                ..vis(Some(50))
            };
            assert!(
                has_color(&render(style, charging, 32, false), BLUE),
                "{style:?}"
            );
        }
    }

    #[test]
    fn unknown_level_differs_from_zero() {
        for style in STYLES {
            let unknown = render(style, vis(None), 32, false);
            let zero = render(style, vis(Some(0)), 32, false);
            assert_ne!(unknown, zero, "{style:?}: неизвестный заряд не равен 0%");
        }
    }

    #[test]
    fn styles_are_distinct() {
        let imgs: Vec<_> = STYLES
            .iter()
            .map(|s| render(*s, vis(Some(60)), 32, false))
            .collect();
        for i in 0..imgs.len() {
            for j in i + 1..imgs.len() {
                assert_ne!(imgs[i], imgs[j]);
            }
        }
    }

    #[test]
    fn fill_grows_with_level() {
        for style in [TrayStyle::Capsule, TrayStyle::VerticalBar, TrayStyle::Ring] {
            let low = render(style, vis(Some(25)), 32, false);
            let high = render(style, vis(Some(100)), 32, false);
            let green_px = |img: &[u8]| {
                img.chunks(4)
                    .filter(|p| p[0] == GREEN.0 && p[1] == GREEN.1 && p[2] == GREEN.2)
                    .count()
            };
            let amber_px = |img: &[u8]| {
                img.chunks(4)
                    .filter(|p| p[0] == AMBER.0 && p[1] == AMBER.1 && p[2] == AMBER.2)
                    .count()
            };
            assert!(green_px(&high) > amber_px(&low), "{style:?}");
        }
    }

    #[test]
    fn no_device_is_dimmed_and_has_no_level_color() {
        for style in STYLES {
            let img = render(style, TrayVisual::NONE, 32, false);
            assert!(opaque_count(&img) > 0);
            assert!(img.chunks(4).all(|p| p[3] <= 0x80), "{style:?}");
            for c in [RED, AMBER, GREEN, BLUE] {
                assert!(!has_color(&img, c));
            }
        }
    }

    #[test]
    fn outline_follows_taskbar_theme() {
        let dark = render(TrayStyle::Capsule, vis(Some(50)), 32, false);
        let light = render(TrayStyle::Capsule, vis(Some(50)), 32, true);
        assert!(has_color(&dark, outline_color(false)));
        assert!(has_color(&light, outline_color(true)));
    }

    #[test]
    fn percent_handles_three_digits() {
        let img = render(TrayStyle::Percent, vis(Some(100)), 16, false);
        assert!(has_color(&img, GREEN));
    }

    #[test]
    fn glyphs_exist_for_all_digits() {
        for c in "0123456789?-".chars() {
            assert!(glyph(c).is_some(), "{c}");
        }
    }
}
