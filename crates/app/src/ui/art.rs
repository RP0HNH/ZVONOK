//! Символьная заставка (ASCII-art) вместо векторной иллюстрации.
//! Предустановленные пресеты + свой рисунок в настройках. Только символы,
//! моноширинный шрифт, цвет акцента темы. Маска глифов строится один раз.

use super::*;
use std::borrow::Cow;

pub(super) const ART_PRESETS: [(&str, &str, &str); 4] = [
    (
        "tower",
        "Радиовышка",
        r#"         +                .            *        .
                .  ) | (         ___
    .         ((  (( o ))  )) .-:::::-.       +
                '  ) | (    .:::::::::::.
          *         /x\    /=============\   .
     .        ___  /-+-\   |-------------|
             /   \/\/|\/\  |=============|   _.
   | |     _/    /-- + --\_ \-----___---/   | |
  \| |/ .-'   . / \ /|\ / \ '.___/   \_    \| |/
   | |-'   _.-'/---\ | /---\   /       '-._ | |
  _|_|_.--'   /___/_\|/_\___\-'    .    _.-'|_|__
-'     '---.___   .   .     __..---'---'   .     '-
      .        '----...----'         .
      -----------  ---  [+]  ---  -----------"#,
    ),
    (
        "antenna",
        "Антенна",
        r#"   .      +        .                .     *
                            .-'
            .           .-'  /    +      .
     +                .'    /
                  .-'     .'    ((  o  ))
              _.-'      .'       .-'
            .'        .'/    _.-'     *
    .       '-.______/-+----'        .
                  _|==|_        .-.
      __      ___/ /  \ \___   /___\     __
  ___/  \____/   /______\   \__|_#_|____/  \_
-'         [____/__|__|__\____]              '-.
            ------  --   [*]   --  ------"#,
    ),
    (
        "wave",
        "Сигнал",
        r#"   .-----------------------------------------.
  /  .----.----.----.----.----.----.----.  o  \
 |   |    :    :   /\    :    :    :    |  _  |
 |   |....:....:../..\...:....:./\.:....| (_) |
 |   |    : /\ : /   :\  :    :/  \:    |     |
 |   +---.-'  \ /    : \ : .--'    '----+  _  |
 |   |...:.....V.....:..\:/...:....:....| (_) |
 |   |    :    :     :   V    :    :    |     |
 |   '----'----'-----'----'---'----'----'  +  |
  \___[ ||||||| : : : ]____.____.____._______/
      |_|                               |_|"#,
    ),
    (
        "logo",
        "ZVONOK",
        r#"            .          (( * ))          .
       +           .     /|\       .         *
    ____________________/ | \____________________
   /                                             \
  |  ###### #    #  ####  #    #  ####  #    #   |
  |      #  #    # #    # ##   # #    # #   #    |
  |     #    #  #  #    # # #  # #    # ####     |
  |    #     #  #  #    # #  # # #    # #  #     |
  |   #      #  #  #    # #   ## #    # #   #    |
  |  ######   ##    ####  #    #  ####  #    #   |
   \______________   __________   _______________/
                  \_/   +  +   \_/
            ---    ---   o   ---    ---"#,
    ),
];

pub(super) const MAX_ART_LINES: usize = 120;
pub(super) const MAX_ART_COLS: usize = 200;

/// Очистка пользовательского рисунка: переносы, табы, управляющие символы,
/// ограничение строк и колонок. Пустой результат откатывается к пресету.
pub(super) fn sanitize(text: &str) -> String {
    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    let mut lines: Vec<String> = normalized
        .lines()
        .take(MAX_ART_LINES)
        .map(|l| {
            l.chars()
                .filter(|c| !c.is_control())
                .take(MAX_ART_COLS)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();
    while lines.last().map(|l| l.is_empty()).unwrap_or(false) {
        lines.pop();
    }
    while lines.first().map(|l| l.is_empty()).unwrap_or(false) {
        lines.remove(0);
    }
    lines.join("\n")
}

/// Текущий текст заставки: пресет или свой рисунок (с откатом к «Радиовышке»).
pub(super) fn resolve(settings: &Settings) -> Cow<'static, str> {
    if settings.art_preset == "custom" {
        let own = sanitize(&settings.art_custom);
        if !own.is_empty() {
            return Cow::Owned(own);
        }
    }
    ART_PRESETS
        .iter()
        .find(|(id, _, _)| *id == settings.art_preset)
        .or_else(|| ART_PRESETS.first())
        .map(|(_, _, text)| Cow::Borrowed(*text))
        .unwrap_or_default()
}

/// Размер рисунка в отведённой области: масштаб подбирается так, чтобы рисунок
/// поместился ЦЕЛИКОМ и по ширине, и по высоте (без обрезки строк и колонок).
pub(super) fn layout(ui: &Ui, text: &str, width: f32, height: f32) -> (f32, f32) {
    let (gw, gh) = reference_size(ui, text);
    let scale = (width / gw).min(height / gh).min(15.0 / REF_SIZE);
    (gw * scale, gh * scale)
}

const REF_SIZE: f32 = 16.0;

fn reference_size(ui: &Ui, text: &str) -> (f32, f32) {
    let g = ui.painter().layout_no_wrap(
        text.into(),
        egui::FontId::new(REF_SIZE, egui::FontFamily::Proportional),
        Color32::WHITE,
    );
    (g.size().x.max(1.0), g.size().y.max(1.0))
}

/// Рисунок рисуется штатным текстовым движком egui (galley с fallback-шрифтами):
/// брайль и прочие символы не теряются, ведущие пробелы сохраняются.
/// Масштаб — размером шрифта, чтобы вписаться в область целиком.
pub(super) fn render(ui: &mut Ui, text: &str, width: f32, height: f32) {
    if text.is_empty() {
        return;
    }
    let (gw, gh) = reference_size(ui, text);
    let scale = (width / gw).min(height / gh).min(15.0 / REF_SIZE);
    let galley = ui.painter().layout_no_wrap(
        text.into(),
        egui::FontId::new(REF_SIZE * scale, egui::FontFamily::Proportional),
        accent(ui),
    );
    let (r, _) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
    if ui.is_rect_visible(r) {
        ui.painter().galley(r.min, galley, accent(ui));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_printable_ascii() {
        for (id, label, text) in ART_PRESETS {
            assert!(!id.is_empty() && !label.is_empty());
            let clean = sanitize(text);
            assert!(!clean.is_empty(), "пресет {id} пуст");
            assert!(clean.is_ascii(), "пресет {id} содержит не-ASCII");
            assert!(clean.lines().count() <= MAX_ART_LINES);
            assert!(clean.lines().all(|l| l.chars().count() <= MAX_ART_COLS));
        }
    }

    #[test]
    fn resolve_fallback_and_custom() {
        let mut s = Settings {
            art_preset: "неизвестный".into(),
            ..Default::default()
        };
        assert_eq!(resolve(&s), resolve(&Settings::default()));
        s.art_preset = "custom".into();
        s.art_custom = String::new();
        assert_eq!(
            resolve(&s),
            resolve(&Settings::default()),
            "пустой свой рисунок — откат"
        );
        s.art_custom = "  /\\  \n /__\\ ".into();
        // ведущие пробелы сохраняются (выравнивание рисунка), хвостовые срезаются
        assert_eq!(resolve(&s), "  /\\\n /__\\");
    }

    #[test]
    fn sanitize_limits_and_controls() {
        let long = "x".repeat(300);
        let many = vec!["line"; 100].join("\n");
        let out = sanitize(&format!("{long}\n\ttab\u{7}\n{many}"));
        assert!(out.lines().count() <= MAX_ART_LINES);
        assert!(out.lines().all(|l| l.chars().count() <= MAX_ART_COLS));
        assert!(!out.contains('\u{7}'));
        assert!(out.contains("    tab"));
    }

    #[test]
    fn layout_fits_area_without_cropping() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let text = resolve(&Settings::default());
                let (w, h) = layout(ui, &text, 300.0, 200.0);
                assert!(w <= 300.0 + 0.5 && h <= 200.0 + 0.5);
                assert!(w > 0.0 && h > 0.0);
                // узкая область: рисунок уменьшается целиком, а не режется
                let (w2, h2) = layout(ui, &text, 120.0, 90.0);
                assert!(w2 <= 120.0 + 0.5 && h2 <= 90.0 + 0.5);
                assert!((w / h - w2 / h2).abs() < 0.01, "пропорции сохранены");
            });
        });
    }

    #[test]
    fn braille_custom_art_kept_and_scaled() {
        let jeep = "⠄⣀⣠⣤⣤⣄⡀\n⠄⣠⣴⣶⣾⣿⢿⣿⠟⢿⣿⡟⠛⠛⠿⠿⢿⡆\n⠄⠙⠿⣿⡿⠿⠋⠄⠄⠙⢿⣿⣿⣿⣿⠟⠁";
        let clean = sanitize(jeep);
        assert_eq!(clean.lines().count(), 3, "строки не обрезаны");
        assert!(clean.lines().all(|l| l.chars().count() <= MAX_ART_COLS));
        assert!(clean.contains('⣿'), "символы брайля сохранены");
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let (w, h) = layout(ui, &clean, 150.0, 60.0);
                assert!(w <= 150.0 + 0.5 && h <= 60.0 + 0.5);
                render(ui, &clean, 150.0, 60.0);
            });
        });
    }

    #[test]
    fn render_in_egui() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render(ui, &resolve(&Settings::default()), 300.0, 200.0);
                render(ui, "", 300.0, 200.0);
            });
        });
    }

    #[test]
    fn jeep_fixture_renders_full_height() {
        let jeep = include_str!("../../../../tests/fixtures/jeep.txt");
        let ctx = egui::Context::default();
        super::theme::install_fonts(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let text = sanitize(jeep);
                assert_eq!(text.lines().count(), 12);
                let (w, h) = layout(ui, &text, 400.0, 300.0);
                assert!(w <= 400.0 + 0.5 && h <= 300.0 + 0.5);
                let one = layout(ui, text.lines().next().unwrap(), 400.0, 300.0).1;
                assert!(h > one * 10.0, "высота всех 12 строк");
                render(ui, &text, 400.0, 300.0);
            });
        });
    }
}
