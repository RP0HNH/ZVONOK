use super::*;
use egui::{vec2, FontFamily, FontId, Stroke, TextStyle};
pub(super) const PRESETS: [(&str, &str, [u8; 3]); 4] = [
    ("amber", "Янтарь", [255, 195, 91]),
    ("green", "Фосфор", [125, 255, 143]),
    ("ice", "Лёд", [117, 218, 255]),
    ("white", "Белый", [235, 239, 226]),
];

pub(super) fn terminal(ui: &Ui) -> bool {
    terminal_active(ui.ctx())
}

pub(super) fn terminal_active(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::new("terminal")))
        .unwrap_or_default()
}

pub(crate) fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, file) in [
        ("body", "segoeui"),
        ("title", "seguisb"),
        ("display", "arialnb"),
        ("console", "consola"),
        ("console-bold", "consolab"),
        ("controls", "bahnschrift"),
        ("icons", "segmdl2"),
        ("symbols", "seguisym"),
    ] {
        if let Ok(bytes) = std::fs::read(format!(r"C:\Windows\Fonts\{file}.ttf")) {
            fonts
                .font_data
                .insert(name.into(), egui::FontData::from_owned(bytes));
        }
    }
    // Classic Console Neue (clacon2.ttf) встроен в EXE: терминальная тема,
    // моноширинные блоки кода и редактор символьной заставки.
    fonts.font_data.insert(
        "classic".into(),
        egui::FontData::from_static(include_bytes!("../../../../assets/fonts/clacon2.ttf")),
    );
    let family = |preferred: &[&str]| {
        let mut list = preferred
            .iter()
            .filter(|&&key| fonts.font_data.contains_key(key))
            .map(|&key| key.to_owned())
            .collect::<Vec<_>>();
        list.extend(fonts.families[&FontFamily::Proportional].clone());
        for key in ["icons", "symbols"] {
            if fonts.font_data.contains_key(key) {
                list.push(key.to_owned());
            }
        }
        list
    };
    let body = family(&["classic", "console", "body"]);
    let heading = family(&["classic", "display", "console-bold", "title", "body"]);
    let controls = family(&["classic", "controls", "body"]);
    let bold = family(&["classic", "console-bold", "title"]);
    fonts.families.insert(FontFamily::Proportional, body);
    for (name, list) in [("title", heading), ("controls", controls), ("bold", bold)] {
        fonts.families.insert(FontFamily::Name(name.into()), list);
    }
    let mut mono = vec!["classic".to_owned()];
    mono.extend(fonts.families[&FontFamily::Monospace].clone());
    fonts.families.insert(FontFamily::Monospace, mono);
    ctx.set_fonts(fonts);
}
pub(super) fn title(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, FontFamily::Name("title".into())))
}
pub(super) fn accent(ui: &Ui) -> Color32 {
    ui.visuals().hyperlink_color
}
pub(super) fn radius(_ui: &Ui, _normal: f32) -> f32 {
    0.0
}

fn mix(from: Color32, to: Color32, weight: f32) -> Color32 {
    let channel = |a: u8, b: u8| (a as f32 * (1.0 - weight) + b as f32 * weight).round() as u8;
    Color32::from_rgb(
        channel(from.r(), to.r()),
        channel(from.g(), to.g()),
        channel(from.b(), to.b()),
    )
}

fn phosphor(theme: &str, custom: [u8; 3]) -> Color32 {
    let [r, g, b] = if theme == "custom" {
        custom
    } else {
        PRESETS
            .iter()
            .find(|p| p.0 == theme)
            .unwrap_or(&PRESETS[0])
            .2
    };
    // Preserve the chosen hue but lift very dark colours for legibility.
    let color = Color32::from_rgb(r, g, b);
    let luma = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
    mix(
        color,
        Color32::WHITE,
        ((180.0 - luma) / (255.0 - luma).max(1.0)).max(0.0),
    )
}

pub(super) fn avatar_color(label: &str) -> Color32 {
    let colors = [
        [33, 121, 119],
        [93, 88, 176],
        [47, 103, 170],
        [156, 76, 108],
        [147, 91, 46],
    ];
    let [r, g, b] = colors[egui::util::hash(label) as usize % colors.len()];
    Color32::from_rgb(r, g, b)
}
pub(super) fn apply_theme(ctx: &egui::Context, settings: &Settings) {
    let theme = settings.theme.as_str();
    let changed = ctx.data_mut(|d| {
        let id = egui::Id::new("terminal");
        let previous = d.get_temp::<bool>(id);
        d.insert_temp(id, true);
        previous != Some(true)
    });
    if changed {
        install_fonts(ctx);
    }
    let mut v = egui::Visuals::dark();
    terminal_visuals(&mut v, phosphor(theme, settings.custom_color));
    ctx.set_visuals(v);
    ctx.style_mut(|style| {
        style.animation_time = 0.13;
        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(10.0, 5.0);
        style.spacing.interact_size.y = 30.0;
        style.spacing.window_margin = 16.0.into();
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(16.5));
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(15.0, FontFamily::Name("controls".into())),
        );
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(14.0));
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(20.0, FontFamily::Name("title".into())),
        );
    });
}
fn terminal_visuals(v: &mut egui::Visuals, a: Color32) {
    let base = Color32::from_rgb(6, 10, 8);
    let tint = |amount| mix(base, a, amount);
    let line = Stroke::new(1.0_f32, tint(0.35));
    v.extreme_bg_color = base;
    v.panel_fill = tint(0.033);
    v.window_fill = tint(0.055);
    v.window_stroke = Stroke::new(1.0_f32, tint(0.71));
    v.window_rounding = egui::Rounding::ZERO;
    v.menu_rounding = egui::Rounding::ZERO;
    v.code_bg_color = tint(0.14);
    v.faint_bg_color = tint(0.07);
    v.hyperlink_color = a;
    v.selection.bg_fill = tint(0.19);
    v.selection.stroke = Stroke::new(1.0_f32, a);
    v.text_cursor.stroke = Stroke::new(2.0_f32, a);
    v.warn_fg_color = mix(a, Color32::WHITE, 0.35);
    v.error_fg_color = Color32::from_rgb(255, 136, 104);
    v.widgets.noninteractive.bg_stroke = line;
    v.widgets.noninteractive.bg_fill = tint(0.09);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, mix(a, Color32::WHITE, 0.25));
    for widget in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        widget.rounding = egui::Rounding::ZERO;
        widget.fg_stroke = Stroke::new(1.35_f32, a);
        widget.bg_stroke = v.selection.stroke;
        widget.weak_bg_fill = tint(0.15);
        widget.bg_fill = tint(0.24);
    }
    v.widgets.inactive.bg_stroke = line;
    v.widgets.inactive.weak_bg_fill = tint(0.06);
    v.widgets.inactive.bg_fill = tint(0.10);
    v.widgets.active.weak_bg_fill = tint(0.25);
    v.widgets.active.fg_stroke.color = mix(a, Color32::WHITE, 0.50);
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);
}

pub(super) fn surface(ctx: &egui::Context, center: bool, x: f32, y: f32) -> egui::Frame {
    let fill = ctx.style().visuals.panel_fill;
    egui::Frame::none()
        .inner_margin(egui::Margin::symmetric(x, y))
        .fill(if center {
            ctx.style().visuals.extreme_bg_color
        } else {
            fill
        })
}
pub(super) fn primary(ui: &Ui, text: &str) -> egui::Button<'static> {
    egui::Button::new(title(text.to_uppercase(), 16.0).color(ui.visuals().extreme_bg_color))
        .fill(accent(ui))
        .min_size(vec2(34.0, 34.0))
}
pub(super) fn icon(ui: &mut Ui, glyph: &str, hint: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(glyph).size(16.0))
            .min_size(vec2(32.0, 32.0))
            .frame(false),
    )
    .on_hover_text(hint)
}
pub(super) fn logo(ui: &mut Ui, size: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    // Same silhouette as the Windows icon, tinted by the active palette.
    let fill = accent(ui);
    let polygon = |points: &[(f32, f32)]| {
        let vertices = points
            .iter()
            .map(|&(x, y)| r.min + vec2(x, y) * (size / 256.0))
            .collect();
        ui.painter().add(egui::Shape::convex_polygon(
            vertices,
            fill,
            egui::Stroke::NONE,
        ));
    };
    polygon(&[(20., 80.), (58., 38.), (196., 38.), (166., 80.)]);
    polygon(&[
        (26., 182.),
        (164., 38.),
        (196., 38.),
        (224., 66.),
        (81., 215.),
        (59., 215.),
    ]);
    polygon(&[(59., 215.), (99., 174.), (202., 174.), (163., 215.)]);
    polygon(&[(41., 97.), (89., 97.), (65., 122.)]);
    polygon(&[(161., 157.), (188., 129.), (215., 157.)]);
}

pub(super) fn muted(ui: &Ui, text: &str) -> RichText {
    RichText::new(text).color(secondary(ui))
}

pub(super) fn secondary(ui: &Ui) -> Color32 {
    mix(ui.visuals().extreme_bg_color, accent(ui), 0.76)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_console_font_installed() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            ctx.fonts(|f| {
                assert!(f.families().contains(&FontFamily::Monospace));
                // кириллица и символы рисунков доступны через classic + fallback
                assert!(f.has_glyph(&egui::FontId::proportional(16.0), 'Ж'));
                assert!(f.has_glyph(&egui::FontId::monospace(16.0), '⣿'));
                assert!(f.has_glyph(&egui::FontId::monospace(16.0), '█'));
            });
        });
    }
    #[test]
    fn palette_fallback_and_dark_custom_colours() {
        let amber = phosphor("amber", [0; 3]);
        assert_eq!(phosphor("dark", [0; 3]), amber);
        assert_eq!(phosphor("unknown", [0; 3]), amber);
        assert_eq!(phosphor("custom", [0; 3]), Color32::from_gray(180));
        assert_eq!(phosphor("custom", [255; 3]), Color32::WHITE);
        for (id, _, [r, g, b]) in PRESETS {
            assert_eq!(phosphor(id, [0; 3]), Color32::from_rgb(r, g, b));
        }
    }
}
